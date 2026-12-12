//! rextexview: a PDF viewer for writing LaTeX, built to run in a terminal block of Rex.
mod app;
mod config;
mod doc;
mod ipc;
mod kitty;
mod layout;
mod rex;
mod synctex;
mod term;

use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(
    version,
    about = "A PDF viewer for writing LaTeX, built to run in a terminal block of Rex"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

/// Arguments of `open`
#[derive(Args)]
pub struct OpenArgs {
    /// PDF to show
    pub pdf: PathBuf,
    /// First page to show (1-based)
    #[arg(long, default_value_t = 1)]
    pub page: usize,
    /// Directory of the .synctex.gz, when it is not next to the PDF (synctex -d)
    #[arg(long)]
    pub synctex_dir: Option<PathBuf>,
    /// Rex block to focus again after inverse search (passed when forward starts the viewer with rex split)
    #[arg(long)]
    pub origin_block: Option<String>,
    /// .tex to forward search right after start (absolute path; passed when forward starts the viewer with rex split)
    #[arg(long, requires = "forward_line")]
    pub forward_tex: Option<String>,
    /// Line of the .tex to forward search right after start
    #[arg(long, requires = "forward_tex")]
    pub forward_line: Option<u32>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open a PDF and show it
    Open(OpenArgs),
    /// Show a dot at the position of a .tex line in the viewer that has the PDF open (forward search).
    /// If no viewer is running inside Rex, start one with rex split
    Forward {
        /// PDF the viewer has open
        pdf: PathBuf,
        /// Line of the .tex (1-based)
        #[arg(long)]
        line: u32,
        /// The .tex file
        #[arg(long)]
        tex: PathBuf,
        /// Column of the .tex
        #[arg(long, default_value_t = 0)]
        col: u32,
    },
    /// Call the socket API of the viewer that has the PDF open and print the resulting JSON
    Call {
        /// info / goto_page / forward_search / search / reload
        method: String,
        /// PDF the viewer has open
        #[arg(long)]
        pdf: PathBuf,
        /// Arguments (a JSON object, e.g. '{"page": 3}')
        #[arg(default_value = "{}")]
        args: String,
    },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().cmd {
        Cmd::Open(o) => {
            // A viewer started with rex split closes its block when it exits, so keep a startup error on screen until Enter
            let launched = o.forward_tex.is_some();
            let r = config::load().and_then(|c| app::run(c, o));
            if let Some(e) = r.as_ref().err().filter(|_| launched) {
                eprintln!("Error: {e:#} (press Enter to close)");
                _ = std::io::stdin().read_line(&mut String::new());
            }
            r
        }
        Cmd::Forward {
            pdf,
            line,
            tex,
            col,
        } => {
            // The viewer may have a different working directory, so pass an absolute path
            let tex = std::path::absolute(&tex)?.to_string_lossy().into_owned();
            let origin_block = rex::block();
            // If no viewer is running inside Rex, start one with rex split (the new viewer does the forward search)
            if let Some(b) = &origin_block
                && !ipc::running(&pdf, 1)?
            {
                let (what, mut c) = rex::launch(&config::load()?, b, &pdf, &tex, line)?;
                return app::wait(what, &mut c).map_err(anyhow::Error::msg);
            }
            let call = ipc::Call::ForwardSearch {
                tex,
                line,
                col,
                origin_block,
            };
            ipc::request(&pdf, &call).map(drop)
        }
        Cmd::Call { method, pdf, args } => {
            let args: serde_json::Value =
                serde_json::from_str(&args).context("pass the arguments as a JSON object")?;
            let call = ipc::parse(&json!({ "method": method, "args": args }).to_string())
                .map_err(anyhow::Error::msg)?;
            println!("{}", ipc::request(&pdf, &call)?);
            Ok(())
        }
    }
}

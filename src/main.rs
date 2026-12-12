//! rextexview: Rex のターミナルブロックで動く、LaTeX 執筆用の PDF ビューワ。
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
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(
    version,
    about = "Rex のターミナルブロックで動く、LaTeX 執筆用の PDF ビューワ"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// PDF を開いて表示する
    Open {
        /// 表示する PDF
        pdf: PathBuf,
        /// 最初に表示するページ（1 始まり）
        #[arg(long, default_value_t = 1)]
        page: usize,
        /// .synctex.gz のあるディレクトリ（PDF と別の場所にあるとき。synctex の -d）
        #[arg(long)]
        synctex_dir: Option<PathBuf>,
    },
    /// PDF を開いているビューワで、.tex の行にあたる位置を強調する（順方向 SyncTeX）
    Forward {
        /// ビューワが開いている PDF
        pdf: PathBuf,
        /// .tex の行（1 始まり）
        #[arg(long)]
        line: u32,
        /// .tex のファイル
        #[arg(long)]
        tex: PathBuf,
        /// .tex の列
        #[arg(long, default_value_t = 0)]
        col: u32,
    },
    /// PDF を開いているビューワのソケット API を呼び、結果の JSON を出す
    Call {
        /// info / goto_page / forward_search / search / reload
        method: String,
        /// ビューワが開いている PDF
        #[arg(long)]
        pdf: PathBuf,
        /// 引数（JSON のオブジェクト。例: '{"page": 3}'）
        #[arg(default_value = "{}")]
        args: String,
    },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().cmd {
        Cmd::Open {
            pdf,
            page,
            synctex_dir,
        } => app::run(config::load()?, &pdf, page, synctex_dir),
        Cmd::Forward {
            pdf,
            line,
            tex,
            col,
        } => {
            // ビューワとは作業ディレクトリが違うことがあるので、絶対パスにして渡す
            let tex = std::path::absolute(&tex)?.to_string_lossy().into_owned();
            ipc::request(&pdf, &ipc::Call::ForwardSearch { tex, line, col }).map(drop)
        }
        Cmd::Call { method, pdf, args } => {
            let args: serde_json::Value = serde_json::from_str(&args)
                .context("引数は JSON のオブジェクトで渡してください")?;
            let call = ipc::parse(&json!({ "method": method, "args": args }).to_string())
                .map_err(anyhow::Error::msg)?;
            println!("{}", ipc::request(&pdf, &call)?);
            Ok(())
        }
    }
}

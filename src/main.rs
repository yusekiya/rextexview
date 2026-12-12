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
use clap::{Args, Parser, Subcommand};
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

/// `open` の引数
#[derive(Args)]
pub struct OpenArgs {
    /// 表示する PDF
    pub pdf: PathBuf,
    /// 最初に表示するページ（1 始まり）
    #[arg(long, default_value_t = 1)]
    pub page: usize,
    /// .synctex.gz のあるディレクトリ（PDF と別の場所にあるとき。synctex の -d）
    #[arg(long)]
    pub synctex_dir: Option<PathBuf>,
    /// 逆方向のあとでフォーカスを戻す Rex のブロック（forward が rex split で起動するときに渡す）
    #[arg(long)]
    pub origin_block: Option<String>,
    /// 起動した直後に順方向をする .tex（絶対パス。forward が rex split で起動するときに渡す）
    #[arg(long, requires = "forward_line")]
    pub forward_tex: Option<String>,
    /// 起動した直後に順方向をする .tex の行
    #[arg(long, requires = "forward_tex")]
    pub forward_line: Option<u32>,
}

#[derive(Subcommand)]
enum Cmd {
    /// PDF を開いて表示する
    Open(OpenArgs),
    /// PDF を開いているビューワで、.tex の行にあたる位置に丸を出す（順方向 SyncTeX）。
    /// Rex の中でビューワが動いていなければ、rex split で起動する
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
        Cmd::Open(o) => {
            // rex split で起動したビューワは、終わるとブロックが閉じるので、起動の失敗を Enter まで見せる
            let launched = o.forward_tex.is_some();
            let r = config::load().and_then(|c| app::run(c, o));
            if let Some(e) = r.as_ref().err().filter(|_| launched) {
                eprintln!("Error: {e:#}（Enter で閉じます）");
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
            // ビューワとは作業ディレクトリが違うことがあるので、絶対パスにして渡す
            let tex = std::path::absolute(&tex)?.to_string_lossy().into_owned();
            let origin_block = rex::block();
            // Rex の中でビューワが動いていなければ rex split で起動する（起動したビューワが順方向をする）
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
            let args: serde_json::Value = serde_json::from_str(&args)
                .context("引数は JSON のオブジェクトで渡してください")?;
            let call = ipc::parse(&json!({ "method": method, "args": args }).to_string())
                .map_err(anyhow::Error::msg)?;
            println!("{}", ipc::request(&pdf, &call)?);
            Ok(())
        }
    }
}

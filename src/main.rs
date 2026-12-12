//! rextexview: Rex のターミナルブロックで動く、LaTeX 執筆用の PDF ビューワ。
mod app;
mod config;
mod doc;
mod kitty;
mod layout;
mod rex;
mod term;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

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
    },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().cmd {
        Cmd::Open { pdf, page } => app::run(config::load()?, &pdf, page),
    }
}

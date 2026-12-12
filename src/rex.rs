//! Rex 連携。Rex 外（`TERM_PROGRAM=rex` と `REX_BLOCK` がない）では何もしない。
//! ブロックのラベル、OSC 7501（Program Status）、OSC 7577（Program Resume）、`rex` CLI の split / block focus / block rename。
//! `rex api call` の内部メソッドには依存しない。
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use sha2::{Digest, Sha256};

use crate::config::Config;

/// Rex に状態を知らせる間隔の下限（ページ送りが続くときにまとめる）
const REPORT: Duration = Duration::from_secs(1);

/// app.rs の spawn / wait で実行する (知らせの文に使う名前, コマンド)
pub type Job = (&'static str, Command);

/// Rex のブロックの中で動いていれば、そのブロックの ID（`REX_BLOCK`）。
pub fn block() -> Option<String> {
    if std::env::var("TERM_PROGRAM").ok()? != "rex" {
        return None;
    }
    std::env::var("REX_BLOCK").ok().filter(|b| !b.is_empty())
}

/// ブロックのラベル `tex:<PDF のファイル名>`（`rex block focus tex:main.pdf` で引ける）
fn label(pdf: &Path) -> String {
    let name = pdf.file_name().unwrap_or_default();
    format!("tex:{}", name.to_string_lossy())
}

/// `rex block rename`: ブロックのラベルを付け替える
fn rename(block: &str, label: &str) -> Job {
    let mut c = Command::new("rex");
    c.args(["block", "rename", block, label]);
    ("rex block rename ", c)
}

/// `rex block focus`
pub fn focus(block: &str) -> Job {
    let mut c = Command::new("rex");
    c.args(["block", "focus", block]);
    ("rex block focus ", c)
}

/// 順方向でビューワが動いていないとき、`rex split` で origin（エディタのブロック）の隣にビューワを開くコマンド。
/// ビューワは起動した直後に .tex の line 行へ順方向をし、逆方向のあとで origin へフォーカスを戻す。
/// ビューワは PATH から探さず、自分の実行ファイルの絶対パスで起動する（COMMAND は対話用のシェルの設定を読まない）
pub fn launch(cfg: &Config, origin: &str, pdf: &Path, tex: &str, line: u32) -> anyhow::Result<Job> {
    let exe = std::path::absolute(std::env::current_exe()?)?;
    let pdf = std::path::absolute(pdf)?;
    let mut c = Command::new("rex");
    c.args(["split", "-b", origin, "--split", &cfg.open.split]);
    c.args(["--ratio", &cfg.open.ratio.to_string()]);
    c.args(["--label", &label(&pdf)]);
    if !cfg.forward.focus_viewer {
        c.arg("--focus=false");
    }
    c.arg("--").arg(exe).arg("open").arg(pdf);
    c.args(["--origin-block", origin, "--forward-tex", tex]);
    c.args(["--forward-line", &line.to_string()]);
    Ok(("rex split ", c))
}

/// Rex の中で動くビューワが Rex に知らせること（OSC 7501 / 7577）
pub struct Rex {
    /// 自分のブロック（`REX_BLOCK`）
    pub block: String,
    /// OSC 7577 のトークンと、再起動で開き直すコマンドの `--page` より前の部分、作業ディレクトリ
    cmd: Option<(String, Vec<String>, String)>,
    /// 最後に送った状態の文と、次に送ってよい時刻
    sent: (String, Instant),
}

impl Rex {
    /// Rex の中なら作る。再起動で開き直すコマンドは `<自分の絶対パス> open <PDF> [--synctex-dir <DIR>] --page <N>`。
    /// `OSC7577_TOKEN` は、子プロセスに渡らないよう環境から消す（仕様の推奨。ほかのスレッドを起こす前に呼ぶこと）。
    /// トークンがないか、UTF-8 でないパスがあれば、OSC 7577 は送らない
    pub fn new(pdf: &Path, dir: Option<&Path>) -> Option<Rex> {
        let token = std::env::var("OSC7577_TOKEN").ok();
        // SAFETY: 起動の最初、ほかのスレッドがまだ環境を読んでいないときに呼ぶ
        unsafe { std::env::remove_var("OSC7577_TOKEN") };
        let abs = |p: &Path| Some(String::from(std::path::absolute(p).ok()?.to_str()?));
        let make = || {
            let exe = abs(&std::env::current_exe().ok()?)?;
            let mut argv = vec![exe, "open".into(), abs(pdf)?];
            if let Some(d) = dir {
                argv.extend(["--synctex-dir".into(), abs(d)?]);
            }
            let cwd = abs(&std::env::current_dir().ok()?)?;
            Some((token?, argv, cwd))
        };
        let (block, cmd, sent) = (block()?, make(), (String::new(), Instant::now()));
        Some(Rex { block, cmd, sent })
    }

    /// 状態（OSC 7501）と、ページ page（1 始まり）で開き直すコマンド（OSC 7577）。msg は状態の文で、
    /// 前に送ったものと同じか、前に送ってから REPORT たっていなければ None（ページ送りが続くときは、止まってから送る）
    pub fn report(&mut self, msg: &str, error: bool, page: usize) -> Option<String> {
        if msg == self.sent.0 || Instant::now() < self.sent.1 {
            return None;
        }
        self.sent = (msg.into(), Instant::now() + REPORT);
        let mut s = status(msg, error);
        if let Some((token, argv, cwd)) = &self.cmd {
            let argv = [argv.clone(), vec!["--page".into(), page.to_string()]].concat();
            s += &resume(token, std::process::id(), now(), Some((&argv, cwd)));
        }
        Some(s)
    }

    /// 自分のブロックにラベル `tex:<PDF のファイル名>` を付ける（起動したとき）
    pub fn label_pdf(&self, pdf: &Path) -> Job {
        rename(&self.block, &label(pdf))
    }

    /// `q` で終えたあと、ブロックはシェルに戻るので、ラベルを Rex が新しいシェルのブロックに付ける `shell` にする
    pub fn label_shell(&self) -> Job {
        rename(&self.block, "shell")
    }

    /// `q` で終わるときに、状態と再起動のコマンドの記録を消す
    pub fn bye(&self) -> String {
        let r = self.cmd.as_ref();
        let r = r.map(|(t, ..)| resume(t, std::process::id(), now(), None));
        format!("\x1b]7501;state=clear\x1b\\{}", r.unwrap_or_default())
    }
}

/// Unix 秒（OSC 7577 の time。端末は 60 秒ほどの窓で確かめるので、送る直前に求める）
fn now() -> u64 {
    UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs())
}

/// OSC 7501（Program Status）。state は idle か error。msg は 1 行にする（制御文字を除き、長ければ切る）
fn status(msg: &str, error: bool) -> String {
    let state = if error { "error" } else { "idle" };
    let msg: String = msg.chars().filter(|c| !c.is_control()).take(300).collect();
    let msg = B64.encode(msg);
    format!("\x1b]7501;state={state}:app=rextexview:msg={msg}\x1b\\")
}

/// OSC 7577（Program Resume）。cmd が Some((argv, cwd)) なら再起動で実行するコマンド、None なら記録を消す（clear=1）。
/// mac は「mac より前の本体:トークン」の SHA-256 を 16 進 64 文字で書いたもの（HMAC ではない）。トークンは送らない
fn resume(token: &str, pid: u32, time: u64, cmd: Option<(&[String], &str)>) -> String {
    let body = match cmd {
        Some((argv, cwd)) => {
            let argv: Vec<String> = argv.iter().map(|a| B64.encode(a)).collect();
            let (argv, cwd) = (argv.join(","), B64.encode(cwd));
            format!("pid={pid}:time={time}:argv={argv}:cwd={cwd}")
        }
        None => format!("pid={pid}:time={time}:clear=1"),
    };
    let mac = Sha256::digest(format!("{body}:{token}"));
    let mac: String = mac.iter().map(|b| format!("{b:02x}")).collect();
    format!("\x1b]7577;{body}:mac={mac}\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Program Resume Protocol の「Examples」にある報告（トークン dummy-token-replace-me、mac は仕様に載っている値）
    const TOKEN: &str = "dummy-token-replace-me";
    const T: u64 = 1795543200;

    #[test]
    fn resume_matches_spec_examples() {
        assert_eq!(
            resume(TOKEN, 74877, T, None),
            "\x1b]7577;pid=74877:time=1795543200:clear=1\
             :mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93\x1b\\"
        );
        let argv = ["lazygit".to_string()];
        assert_eq!(
            resume(TOKEN, 74877, T, Some((&argv, "/home/user/src/project"))),
            "\x1b]7577;pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==\
             :mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1\x1b\\"
        );
    }

    #[test]
    fn resume_encodes_each_argument() {
        let argv = ["/b/rextexview", "open", "/d/論文 1.pdf", "--page", "3"].map(String::from);
        let s = resume(TOKEN, 1, 2, Some((&argv, "/d")));
        let body = s.strip_prefix("\x1b]7577;pid=1:time=2:argv=").unwrap();
        let (args, rest) = body.split_once(":cwd=").unwrap();
        let args: Vec<Vec<u8>> = args.split(',').map(|a| B64.decode(a).unwrap()).collect();
        assert_eq!(args, argv.map(String::into_bytes));
        assert!(rest.starts_with("L2Q=:mac=")); // "/d"
    }

    #[test]
    fn label_is_the_pdf_file_name() {
        assert_eq!(label(Path::new("/d/論文 1.pdf")), "tex:論文 1.pdf");
    }

    #[test]
    fn status_is_one_line() {
        assert_eq!(
            status("a.pdf p.3/12", false),
            "\x1b]7501;state=idle:app=rextexview:msg=YS5wZGYgcC4zLzEy\x1b\\"
        );
        let s = status("失敗\nした\t", true);
        assert!(s.starts_with("\x1b]7501;state=error:app=rextexview:msg="));
        let msg = s
            .split("msg=")
            .nth(1)
            .unwrap()
            .strip_suffix("\x1b\\")
            .unwrap();
        assert_eq!(B64.decode(msg).unwrap(), "失敗した".as_bytes());
        let long = status(&"あ".repeat(1000), false);
        assert!(long.len() < 4096);
    }
}

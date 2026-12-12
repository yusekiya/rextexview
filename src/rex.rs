//! Rex integration. Does nothing outside Rex (without `TERM_PROGRAM=rex` and `REX_BLOCK`).
//! Block labels, OSC 7501 (Program Status), OSC 7577 (Program Resume), and the `rex` CLI's split / block focus /
//! block rename. Does not depend on the internal methods of `rex api call`.
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use sha2::{Digest, Sha256};

use crate::config::Config;

/// Minimum interval between status reports to Rex (merges reports while pages keep turning)
const REPORT: Duration = Duration::from_secs(1);

/// A child process for spawn / wait in app.rs: (name used in messages, command)
pub type Job = (&'static str, Command);

/// The ID of the Rex block this runs in (`REX_BLOCK`), if any.
pub fn block() -> Option<String> {
    if std::env::var("TERM_PROGRAM").ok()? != "rex" {
        return None;
    }
    std::env::var("REX_BLOCK").ok().filter(|b| !b.is_empty())
}

/// The block label `tex:<PDF file name>` (so `rex block focus tex:main.pdf` finds it)
fn label(pdf: &Path) -> String {
    let name = pdf.file_name().unwrap_or_default();
    format!("tex:{}", name.to_string_lossy())
}

/// `rex block rename`: changes the block's label
fn rename(block: &str, label: &str) -> Job {
    let mut c = Command::new("rex");
    c.args(["block", "rename", block, label]);
    ("rex block rename", c)
}

/// `rex block focus`
pub fn focus(block: &str) -> Job {
    let mut c = Command::new("rex");
    c.args(["block", "focus", block]);
    ("rex block focus", c)
}

/// The command that opens a viewer next to origin (the editor's block) with `rex split`, for a forward search
/// when no viewer is running. Right after starting, the viewer runs a forward search to line `line` of the .tex,
/// and after an inverse search it returns focus to origin.
/// The viewer is started by the absolute path of this executable, not looked up in PATH (COMMAND does not read
/// the interactive shell's configuration)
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
    Ok(("rex split", c))
}

/// What a viewer running inside Rex reports to Rex (OSC 7501 / 7577)
pub struct Rex {
    /// This viewer's block (`REX_BLOCK`)
    pub block: String,
    /// The OSC 7577 token, the part before `--page` of the command that reopens the viewer after a restart,
    /// and the working directory
    cmd: Option<(String, Vec<String>, String)>,
    /// The last status message sent, and the earliest time the next one may be sent
    sent: (String, Instant),
}

impl Rex {
    /// Created only inside Rex. The command that reopens the viewer after a restart is
    /// `<absolute path of this executable> open <PDF> [--synctex-dir <DIR>] --page <N>`.
    /// `OSC7577_TOKEN` is removed from the environment so child processes do not get it (as the spec recommends;
    /// call this before starting other threads). Without a token, or with a path that is not UTF-8, no OSC 7577 is sent
    pub fn new(pdf: &Path, dir: Option<&Path>) -> Option<Rex> {
        let token = std::env::var("OSC7577_TOKEN").ok();
        // SAFETY: called first thing at startup, before any other thread reads the environment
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

    /// The status (OSC 7501) and the command that reopens the viewer at page `page` (1-based; OSC 7577). msg is the
    /// status message. None if it equals the last one sent or REPORT has not passed since then (while pages keep
    /// turning, the report is sent once they stop)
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

    /// Labels this viewer's block `tex:<PDF file name>` (at startup)
    pub fn label_pdf(&self, pdf: &Path) -> Job {
        rename(&self.block, &label(pdf))
    }

    /// After quitting with `q` the block returns to the shell, so set its label to `shell`, the label Rex gives
    /// a new shell block
    pub fn label_shell(&self) -> Job {
        rename(&self.block, "shell")
    }

    /// When quitting with `q`, clears the status and the recorded restart command
    pub fn bye(&self) -> String {
        let r = self.cmd.as_ref();
        let r = r.map(|(t, ..)| resume(t, std::process::id(), now(), None));
        format!("\x1b]7501;state=clear\x1b\\{}", r.unwrap_or_default())
    }
}

/// Unix seconds (OSC 7577's time; the terminal checks it against a window of about 60 s, so take it right before sending)
fn now() -> u64 {
    UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs())
}

/// OSC 7501 (Program Status). state is idle or error. msg is made one line (control chars removed, cut if long)
fn status(msg: &str, error: bool) -> String {
    let state = if error { "error" } else { "idle" };
    let msg: String = msg.chars().filter(|c| !c.is_control()).take(300).collect();
    let msg = B64.encode(msg);
    format!("\x1b]7501;state={state}:app=rextexview:msg={msg}\x1b\\")
}

/// OSC 7577 (Program Resume). With cmd = Some((argv, cwd)) it is the command to run on restart; None clears the
/// record (clear=1). mac is the SHA-256 of "<body before mac>:<token>" as 64 hex digits (not an HMAC). The token
/// itself is never sent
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

    // the reports in the Program Resume Protocol's "Examples" (token dummy-token-replace-me; mac values from the spec)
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

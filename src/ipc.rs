//! Socket API: one JSON object per line over a Unix socket. A request has the same shape as a Rex block method,
//! `{"method": ..., "args": {...}}`, and the reply is the result object on one line (`{"error": "..."}` on failure).
//! The socket path is derived from the PDF's real path.
//! A mupdf document cannot cross threads, so each request is passed to the main loop over mpsc and the
//! connection thread waits for the result and writes it back.
use std::fs::{File, TryLockError};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How long to wait for the viewer's reply (includes running synctex and rasterizing)
const WAIT: Duration = Duration::from_secs(10);

unsafe extern "C" {
    /// libc's getuid (from the libc that std already links; no extra crate)
    safe fn getuid() -> u32;
    /// libc's kill. With sig = 0 nothing is sent; it only checks whether the process exists
    safe fn kill(pid: i32, sig: i32) -> i32;
}

/// Where the main loop sends back the result of a request (on failure, the message to show)
pub type Reply = Sender<Result<Value, String>>;

/// Socket API methods (docs/architecture.md "Socket API"). The sending side (forward / call) builds requests with the same type
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "args", rename_all = "snake_case")]
pub enum Call {
    Info {},
    GotoPage {
        page: usize,
    },
    ForwardSearch {
        tex: String,
        line: u32,
        #[serde(default)]
        col: u32,
        /// The sender's block (the editor that ran forward). Focus returns there after an inverse search
        origin_block: Option<String>,
    },
    Search {
        query: String,
        #[serde(default)]
        backward: bool,
    },
    Reload {},
}

/// Turns one request line into a Call (dispatch). args may be omitted or null
pub fn parse(line: &str) -> Result<Call, String> {
    let mut v: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
    if let Some(o) = v.as_object_mut()
        && o.get("args").is_none_or(Value::is_null)
    {
        o.insert("args".into(), json!({}));
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// FNV-1a (64 bit). DefaultHasher is not used, so the socket path does not change between Rust versions
pub fn fnv1a(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, &c| {
        (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The directory for the sockets and the PNGs passed with t=f: `${TMPDIR:-/tmp}/rextexview-<uid>`.
/// Only dir and private_dir use it, because they run check
fn base() -> PathBuf {
    std::env::temp_dir().join(format!("rextexview-{}", getuid()))
}

/// The directory, after check (not created if it does not exist yet)
fn dir() -> anyhow::Result<PathBuf> {
    let d = base();
    check(&d)?;
    Ok(d)
}

/// Err unless the directory is private to this user. Rejects one owned by another user, one other users can
/// access (e.g. created first by someone else in a shared /tmp), and a symlink (not followed, so a link made
/// first by another user cannot point the directory at another of this user's directories)
fn check(dir: &Path) -> anyhow::Result<()> {
    let bad = |m: std::fs::Metadata| !m.is_dir() || m.uid() != getuid() || m.mode() & 0o077 != 0;
    if std::fs::symlink_metadata(dir).is_ok_and(bad) {
        bail!("{} is not a directory private to this user", dir.display());
    }
    Ok(())
}

/// Creates the private directory (0700) and returns it
pub fn private_dir() -> anyhow::Result<PathBuf> {
    let d = base();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&d)
        .with_context(|| format!("cannot create {}", d.display()))?;
    dir()
}

/// Removes the image directories `<pid>/` left by viewers that were killed (block closed, Rex restarted).
/// Only those whose process is gone (`kill(pid, 0)` gives ESRCH) are removed. dir is the one private_dir returned
pub fn sweep(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let pid = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok());
        // ESRCH is 3 on macOS and Linux. pid <= 0 means a process group or all processes, so skip it
        let gone = pid.is_some_and(|p| p > 0 && kill(p, 0) != 0);
        if gone && std::io::Error::last_os_error().raw_os_error() == Some(3) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The socket name `<FNV-1a of the PDF's real path>.sock`
fn socket_name(pdf: &Path) -> anyhow::Result<String> {
    let real =
        std::fs::canonicalize(pdf).with_context(|| format!("{} not found", pdf.display()))?;
    Ok(format!("{:016x}.sock", fnv1a(real.as_os_str().as_bytes())))
}

/// The socket server and the lock held while it runs. Drop removes the socket and lock files
pub struct Server(PathBuf, #[allow(dead_code)] File); // the File is kept only to hold the lock

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("lock"));
    }
}

/// Creates the PDF's socket and starts the thread that accepts connections. Requests are wrapped and sent to tx,
/// and the results that come back are written to the client.
/// Err if a viewer for the same PDF is already running (the lock cannot be taken). A stale socket left by an
/// earlier viewer is removed and recreated. The lock keeps viewers started at almost the same time from removing
/// each other's sockets (the OS releases it even on a crash)
pub fn serve<T: Send + 'static>(
    pdf: &Path,
    tx: Sender<T>,
    wrap: fn(Call, Reply) -> T,
) -> anyhow::Result<Server> {
    let path = private_dir()?.join(socket_name(pdf)?);
    let lock = File::create(path.with_extension("lock"))?;
    match lock.try_lock() {
        Err(TryLockError::WouldBlock) => bail!("a viewer for this PDF is already running"),
        r => r?,
    }
    let _ = std::fs::remove_file(&path);
    let l =
        UnixListener::bind(&path).with_context(|| format!("cannot create {}", path.display()))?;
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            // so a connection that sends nothing does not block the thread
            let _ = s.set_read_timeout(Some(WAIT));
            let _ = answer(&s, &tx, wrap);
        }
    });
    Ok(Server(path, lock))
}

/// Handles the requests of one connection, one line at a time, until it is closed
fn answer<T>(
    mut s: &UnixStream,
    tx: &Sender<T>,
    wrap: fn(Call, Reply) -> T,
) -> std::io::Result<()> {
    for line in BufReader::new(s).lines() {
        let r = parse(&line?).and_then(|c| {
            let (rtx, rrx) = mpsc::channel();
            // if the main loop has ended, no reply comes (recv_timeout fails at once)
            let _ = tx.send(wrap(c, rtx));
            rrx.recv_timeout(WAIT)
                .unwrap_or_else(|_| Err("the viewer is not responding".into()))
        });
        let v = r.unwrap_or_else(|e| json!({ "error": e }));
        writeln!(s, "{v}")?;
    }
    Ok(())
}

/// Whether a viewer for the PDF is running (its socket accepts a connection). Tries up to tries times, 50 ms apart
/// (to wait for a starting viewer to create its socket). Err if the PDF does not exist
pub fn running(pdf: &Path, tries: u32) -> anyhow::Result<bool> {
    let path = dir()?.join(socket_name(pdf)?);
    for i in 0..tries {
        std::thread::sleep(Duration::from_millis(50) * i.min(1)); // wait from the second try on
        if UnixStream::connect(&path).is_ok() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Sends one request to the viewer that has the PDF open and returns the result. Err if no viewer is running
/// or it replies with an error
pub fn request(pdf: &Path, call: &Call) -> anyhow::Result<Value> {
    let path = dir()?.join(socket_name(pdf)?);
    let s = UnixStream::connect(&path).with_context(|| {
        format!(
            "no viewer has {} open (open it with rextexview open)",
            pdf.display()
        )
    })?;
    s.set_read_timeout(Some(WAIT + Duration::from_secs(1)))?;
    writeln!(&mut &s, "{}", serde_json::to_string(call)?)?;
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line)?;
    let v: Value = serde_json::from_str(&line).context("cannot read the viewer's reply")?;
    match v.get("error") {
        Some(e) => bail!("{}", e.as_str().unwrap_or_default()),
        None => Ok(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dispatches_methods() {
        assert_eq!(parse(r#"{"method":"info"}"#), Ok(Call::Info {}));
        assert_eq!(parse(r#"{"method":"info","args":{}}"#), Ok(Call::Info {}));
        assert_eq!(
            parse(r#"{"method":"reload","args":null}"#),
            Ok(Call::Reload {})
        );
        assert_eq!(
            parse(r#"{"method":"goto_page","args":{"page":3}}"#),
            Ok(Call::GotoPage { page: 3 })
        );
        assert_eq!(
            parse(r#"{"method":"forward_search","args":{"tex":"/a/main.tex","line":12}}"#),
            Ok(Call::ForwardSearch {
                tex: "/a/main.tex".into(),
                line: 12,
                col: 0,
                origin_block: None
            })
        );
        assert_eq!(
            parse(
                r#"{"method":"forward_search","args":{"tex":"/a.tex","line":1,"origin_block":"block:x"}}"#
            ),
            Ok(Call::ForwardSearch {
                tex: "/a.tex".into(),
                line: 1,
                col: 0,
                origin_block: Some("block:x".into())
            })
        );
        assert_eq!(
            parse(r#"{"method":"search","args":{"query":"段落","backward":true}}"#),
            Ok(Call::Search {
                query: "段落".into(),
                backward: true
            })
        );
        assert_eq!(
            parse(r#"{"method":"search","args":{"query":"x"}}"#),
            Ok(Call::Search {
                query: "x".into(),
                backward: false
            })
        );
    }

    #[test]
    fn requests_round_trip() {
        assert_eq!(
            serde_json::to_string(&Call::Info {}).unwrap(),
            r#"{"method":"info","args":{}}"#
        );
        for origin_block in [None, Some("block:01".into())] {
            let f = Call::ForwardSearch {
                tex: "/a/b.tex".into(),
                line: 3,
                col: 0,
                origin_block,
            };
            assert_eq!(parse(&serde_json::to_string(&f).unwrap()), Ok(f));
        }
    }

    #[test]
    fn parse_rejects_bad_requests() {
        assert!(parse(r#"{"method":"nope"}"#).unwrap_err().contains("nope"));
        assert!(
            parse(r#"{"method":"goto_page"}"#)
                .unwrap_err()
                .contains("page")
        );
        assert!(parse(r#"{"method":"goto_page","args":{"page":"x"}}"#).is_err());
        assert!(parse("not json").is_err());
        assert!(parse("[1]").is_err());
    }

    #[test]
    fn fnv1a_matches_reference_values() {
        assert_eq!(fnv1a(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a(b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(fnv1a(b"foobar"), 0x85944171f73967e8);
    }
}

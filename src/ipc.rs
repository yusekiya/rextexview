//! ソケット API: Unix ソケットの上の 1 行 1 JSON。要求は Rex の block method と同じ `{"method": ..., "args": {...}}` で、
//! 結果のオブジェクト（失敗なら `{"error": "..."}`）を 1 行で返す。ソケットのパスは PDF の実パスから作る。
//! mupdf の文書はスレッドをまたげないので、受けた要求は mpsc でメインループに渡し、結果を待って書き返す。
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

/// ビューワの返事を待つ時間（synctex の実行とラスタライズを含む）
const WAIT: Duration = Duration::from_secs(10);

unsafe extern "C" {
    /// libc の getuid（std がリンクしている libc を使う。クレートは足さない）
    safe fn getuid() -> u32;
    /// libc の kill。sig = 0 なら送らずに、プロセスがあるかだけを確かめる
    safe fn kill(pid: i32, sig: i32) -> i32;
}

/// メインループが要求の結果（失敗なら知らせる文）を送り返す口
pub type Reply = Sender<Result<Value, String>>;

/// ソケット API のメソッド（docs/architecture.md「Socket API」）。送る側（forward / call）も同じ型で組み立てる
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
        /// 送り手（forward を実行したエディタ）のブロック。逆方向のあとでフォーカスを戻す先にする
        origin_block: Option<String>,
    },
    Search {
        query: String,
        #[serde(default)]
        backward: bool,
    },
    Reload {},
}

/// 要求の 1 行を Call にする（振り分け）。args は省いても null でもよい
pub fn parse(line: &str) -> Result<Call, String> {
    let mut v: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
    if let Some(o) = v.as_object_mut()
        && o.get("args").is_none_or(Value::is_null)
    {
        o.insert("args".into(), json!({}));
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// FNV-1a（64 bit）。Rust のバージョンでソケットのパスが変わらないよう、DefaultHasher は使わない
pub fn fnv1a(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, &c| {
        (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// ソケットと、t=f で渡す PNG の置き場所 `${TMPDIR:-/tmp}/rextexview-<uid>`。使うのは check を通す dir と private_dir だけ
fn base() -> PathBuf {
    std::env::temp_dir().join(format!("rextexview-{}", getuid()))
}

/// 置き場所（check を通ったもの。まだなければ作らない）
fn dir() -> anyhow::Result<PathBuf> {
    let d = base();
    check(&d)?;
    Ok(d)
}

/// 置き場所が自分だけのディレクトリでなければ Err。ほかのユーザーのもの、ほかのユーザーから使えるもの（共有の /tmp で先に作られた場合など）、
/// シンボリックリンク（辿らない。ほかのユーザーが先に作ったリンクで、置き場所を自分の別のディレクトリへ向けられないように）を拒む
fn check(dir: &Path) -> anyhow::Result<()> {
    let bad = |m: std::fs::Metadata| !m.is_dir() || m.uid() != getuid() || m.mode() & 0o077 != 0;
    if std::fs::symlink_metadata(dir).is_ok_and(bad) {
        bail!("{} が自分だけのディレクトリではありません", dir.display());
    }
    Ok(())
}

/// 自分だけが使える置き場所（0700）を作って返す
pub fn private_dir() -> anyhow::Result<PathBuf> {
    let d = base();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&d)
        .with_context(|| format!("{} を作れません", d.display()))?;
    dir()
}

/// 強制終了した（ブロックを閉じた、Rex を再起動した）ビューワが残した画像の置き場所 `<pid>/` を消す。
/// 消すのは、その pid のプロセスがもうない（`kill(pid, 0)` が ESRCH）ものだけ。dir は private_dir が返したもの
pub fn sweep(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let pid = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok());
        // ESRCH は macOS と Linux で 3。0 以下の pid はプロセスグループや全プロセスを指すので見ない
        let gone = pid.is_some_and(|p| p > 0 && kill(p, 0) != 0);
        if gone && std::io::Error::last_os_error().raw_os_error() == Some(3) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// ソケットの名前 `<PDF の実パスの FNV-1a>.sock`
fn socket_name(pdf: &Path) -> anyhow::Result<String> {
    let real =
        std::fs::canonicalize(pdf).with_context(|| format!("{} がありません", pdf.display()))?;
    Ok(format!("{:016x}.sock", fnv1a(real.as_os_str().as_bytes())))
}

/// ソケットのサーバーと、動いている間持ち続けるロック。drop でソケットとロックのファイルを消す
pub struct Server(PathBuf, #[allow(dead_code)] File); // File はロックを持つためだけに置く

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("lock"));
    }
}

/// PDF のソケットを作り、受け付けるスレッドを起こす。要求は wrap して tx に送り、返ってきた結果を書き返す。
/// 同じ PDF のビューワがすでに動いていれば（ロックを取れなければ）Err。前のビューワが残した古いソケットは消して作り直す。
/// ロックは、ほぼ同時に起動したビューワが互いのソケットを消し合わないため（異常終了しても OS が外す）
pub fn serve<T: Send + 'static>(
    pdf: &Path,
    tx: Sender<T>,
    wrap: fn(Call, Reply) -> T,
) -> anyhow::Result<Server> {
    let path = private_dir()?.join(socket_name(pdf)?);
    let lock = File::create(path.with_extension("lock"))?;
    match lock.try_lock() {
        Err(TryLockError::WouldBlock) => bail!("同じ PDF のビューワがすでに動いています"),
        r => r?,
    }
    let _ = std::fs::remove_file(&path);
    let l =
        UnixListener::bind(&path).with_context(|| format!("{} を作れません", path.display()))?;
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            // 何も送らない接続で止まらないように
            let _ = s.set_read_timeout(Some(WAIT));
            let _ = answer(&s, &tx, wrap);
        }
    });
    Ok(Server(path, lock))
}

/// 1 つの接続の要求を、閉じられるまで 1 行ずつ処理する
fn answer<T>(
    mut s: &UnixStream,
    tx: &Sender<T>,
    wrap: fn(Call, Reply) -> T,
) -> std::io::Result<()> {
    for line in BufReader::new(s).lines() {
        let r = parse(&line?).and_then(|c| {
            let (rtx, rrx) = mpsc::channel();
            // メインループが終わっていれば、返事は来ない（recv_timeout がすぐ失敗する）
            let _ = tx.send(wrap(c, rtx));
            rrx.recv_timeout(WAIT)
                .unwrap_or_else(|_| Err("ビューワが応答しません".into()))
        });
        let v = r.unwrap_or_else(|e| json!({ "error": e }));
        writeln!(s, "{v}")?;
    }
    Ok(())
}

/// PDF を開いているビューワが動いているか（ソケットにつながるか）。つながらなければ 50 ms おきに tries 回まで試す
/// （起動中のビューワがソケットを作るのを待つとき）。PDF がなければ Err
pub fn running(pdf: &Path, tries: u32) -> anyhow::Result<bool> {
    let path = dir()?.join(socket_name(pdf)?);
    for i in 0..tries {
        std::thread::sleep(Duration::from_millis(50) * i.min(1)); // 2 回目からは待つ
        if UnixStream::connect(&path).is_ok() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// PDF を開いているビューワに要求を 1 つ送り、結果を返す。ビューワが動いていないか、失敗が返れば Err
pub fn request(pdf: &Path, call: &Call) -> anyhow::Result<Value> {
    let path = dir()?.join(socket_name(pdf)?);
    let s = UnixStream::connect(&path).with_context(|| {
        format!(
            "{} を開いているビューワがありません（rextexview open で開いてください）",
            pdf.display()
        )
    })?;
    s.set_read_timeout(Some(WAIT + Duration::from_secs(1)))?;
    writeln!(&mut &s, "{}", serde_json::to_string(call)?)?;
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line)?;
    let v: Value = serde_json::from_str(&line).context("ビューワの返事を読めません")?;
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

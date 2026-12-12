//! Kitty graphics protocol の APC 文字列を作る（純粋関数）。端末への書き込みは term.rs。
//! 画像 ID はページ番号（1 始まり）。1 画像に配置は 1 つ（p=1）なので、配置し直すと同じ配置が置き換わる。
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::layout::Place;

fn apc(keys: &str, payload: &str) -> String {
    if payload.is_empty() {
        format!("\x1b_G{keys}\x1b\\")
    } else {
        format!("\x1b_G{keys};{payload}\x1b\\")
    }
}

/// ページ（0 始まり）の画像 ID
pub fn id(page: usize) -> u32 {
    page as u32 + 1
}

/// PNG ファイルのパスを渡す（t=f）。端末（Rex ではそのホストの Rex サーバー）がファイルを読む。
/// 転送も配置も q=1（エラーのときだけ応答させる）。
pub fn transmit_file(id: u32, path: &Path) -> String {
    apc(
        &format!("a=t,f=100,t=f,i={id},q=1"),
        &B64.encode(path.as_os_str().as_bytes()),
    )
}

/// PNG を base64 で直送する（t=d）。4096 文字ごとに分け、2 つ目以降は m と q だけを付ける。
pub fn transmit_direct(id: u32, png: &[u8]) -> String {
    let enc = B64.encode(png);
    let chunks: Vec<&str> = enc
        .as_bytes()
        .chunks(4096)
        .map(|c| std::str::from_utf8(c).expect("base64 は ASCII"))
        .collect();
    let mut s = String::with_capacity(enc.len() + chunks.len() * 24);
    for (k, c) in chunks.iter().enumerate() {
        let m = u8::from(k + 1 < chunks.len());
        if k == 0 {
            s += &apc(&format!("a=t,f=100,t=d,i={id},q=1,m={m}"), c);
        } else {
            s += &apc(&format!("q=1,m={m}"), c);
        }
    }
    s
}

/// カーソルを行・列へ移してから配置する。C=1 でカーソルを動かさない。
pub fn place(p: &Place) -> String {
    format!(
        "\x1b[{};{}H{}",
        p.row + 1,
        p.col + 1,
        apc(
            &format!(
                "a=p,i={},p=1,x={},y={},w={},h={},X={},Y={},C=1,q=1",
                id(p.page),
                p.sx,
                p.sy,
                p.sw,
                p.sh,
                p.ox,
                p.oy
            ),
            ""
        )
    )
}

/// 配置だけ消す（画像のデータは残る）
pub fn unplace(id: u32) -> String {
    apc(&format!("a=d,d=i,i={id},p=1,q=2"), "")
}

/// 画面上の配置をすべて消す（画像のデータは残る）
pub fn unplace_all() -> String {
    apc("a=d,d=a,q=2", "")
}

/// 画像のデータごと消す
pub fn delete(id: u32) -> String {
    apc(&format!("a=d,d=I,i={id},q=2"), "")
}

/// 端末の応答（ESC _ と ESC \ の間）`Gi=ID[,p=..];メッセージ` を (ID, メッセージ) にする
pub fn reply(body: &str) -> Option<(u32, &str)> {
    let (keys, msg) = body.strip_prefix('G')?.split_once(';')?;
    let id = keys
        .split(',')
        .find_map(|kv| kv.strip_prefix("i=")?.parse().ok())?;
    Some((id, msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transmit_file_sends_base64_path() {
        assert_eq!(
            transmit_file(3, Path::new("/tmp/rextexview-1/3.png")),
            format!(
                "\x1b_Ga=t,f=100,t=f,i=3,q=1;{}\x1b\\",
                B64.encode("/tmp/rextexview-1/3.png")
            )
        );
    }

    #[test]
    fn transmit_direct_splits_into_chunks() {
        // 4000 バイト → base64 で 5336 文字 → 4096 + 1240 の 2 つ
        let s = transmit_direct(1, &[0u8; 4000]);
        assert_eq!(s.matches("\x1b_G").count(), 2);
        assert!(s.starts_with("\x1b_Ga=t,f=100,t=d,i=1,q=1,m=1;AAAA"));
        assert!(s.contains("\x1b\\\x1b_Gq=1,m=0;AAAA"));
        assert!(s.ends_with("\x1b\\"));
        let one = transmit_direct(2, b"png");
        assert_eq!(one, "\x1b_Ga=t,f=100,t=d,i=2,q=1,m=0;cG5n\x1b\\");
    }

    #[test]
    fn place_moves_cursor_then_places_with_source_rect() {
        let p = Place {
            page: 4,
            row: 2,
            col: 85,
            ox: 5,
            oy: 7,
            sx: 0,
            sy: 1000,
            sw: 2000,
            sh: 415,
        };
        assert_eq!(
            place(&p),
            "\x1b[3;86H\x1b_Ga=p,i=5,p=1,x=0,y=1000,w=2000,h=415,X=5,Y=7,C=1,q=1\x1b\\"
        );
    }

    #[test]
    fn deletes() {
        assert_eq!(unplace(4), "\x1b_Ga=d,d=i,i=4,p=1,q=2\x1b\\");
        assert_eq!(unplace_all(), "\x1b_Ga=d,d=a,q=2\x1b\\");
        assert_eq!(delete(4), "\x1b_Ga=d,d=I,i=4,q=2\x1b\\");
    }

    #[test]
    fn parses_replies() {
        assert_eq!(
            reply("Gi=5,p=1;ENOENT: image not found"),
            Some((5, "ENOENT: image not found"))
        );
        assert_eq!(reply("Gi=31;OK"), Some((31, "OK")));
        assert_eq!(reply("Ga=q;OK"), None);
        assert_eq!(reply("X"), None);
    }
}

//! Builds the APC strings of the Kitty graphics protocol (pure functions). Writing to the terminal is in term.rs.
//! Arguments are page numbers (0-based) and the image ID is the page number + 1. Each image has one placement (p=1), so placing it again replaces that placement.
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::layout::Place;

fn apc(body: &str) -> String {
    format!("\x1b_G{body}\x1b\\")
}

/// Image ID of a page (0-based)
fn id(page: usize) -> u32 {
    page as u32 + 1
}

/// Sends the path of a PNG file (t=f). The terminal (in Rex, the Rex server on that host) reads the file.
/// Both transmit and place use q=1 (reply only on errors).
pub fn transmit_file(page: usize, path: &Path) -> String {
    let path = B64.encode(path.as_os_str().as_bytes());
    apc(&format!("a=t,f=100,t=f,i={},q=1;{path}", id(page)))
}

/// Sends the PNG directly as base64 (t=d), in chunks of 4096 characters; chunks after the first carry only m and q.
pub fn transmit_direct(page: usize, png: &[u8]) -> String {
    let enc = B64.encode(png);
    let head = format!("a=t,f=100,t=d,i={},", id(page));
    let mut s = String::with_capacity(enc.len() + enc.len() / 4096 * 24 + 64);
    for (k, c) in enc.as_bytes().chunks(4096).enumerate() {
        let h = if k == 0 { head.as_str() } else { "" };
        let m = u8::from((k + 1) * 4096 < enc.len());
        let c = std::str::from_utf8(c).expect("base64 is ASCII");
        s += &apc(&format!("{h}q=1,m={m};{c}"));
    }
    s
}

/// Moves the cursor to the row and column, then places the image. C=1 keeps the cursor where it is.
pub fn place(p: &Place) -> String {
    let body = format!(
        "a=p,i={},p=1,x={},y={},w={},h={},X={},Y={},C=1,q=1",
        id(p.page),
        p.sx,
        p.sy,
        p.sw,
        p.sh,
        p.ox,
        p.oy
    );
    format!("\x1b[{};{}H{}", p.row + 1, p.col + 1, apc(&body))
}

/// Deletes only the placement (the image data stays)
pub fn unplace(page: usize) -> String {
    apc(&format!("a=d,d=i,i={},p=1,q=2", id(page)))
}

/// Deletes every placement on the screen (the image data stays)
pub fn unplace_all() -> String {
    apc("a=d,d=a,q=2")
}

/// Deletes the image together with its data
pub fn delete(page: usize) -> String {
    apc(&format!("a=d,d=I,i={},q=2", id(page)))
}

/// Turns a terminal reply (between ESC _ and ESC \) `Gi=ID[,p=..];message` into (page, message)
pub fn reply(body: &str) -> Option<(usize, &str)> {
    let (keys, msg) = body.strip_prefix('G')?.split_once(';')?;
    let id: u32 = keys
        .split(',')
        .find_map(|kv| kv.strip_prefix("i=")?.parse().ok())?;
    Some((id.checked_sub(1)? as usize, msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transmit_file_sends_base64_path() {
        assert_eq!(
            transmit_file(2, Path::new("/tmp/rextexview-1/2.png")),
            format!(
                "\x1b_Ga=t,f=100,t=f,i=3,q=1;{}\x1b\\",
                B64.encode("/tmp/rextexview-1/2.png")
            )
        );
    }

    #[test]
    fn transmit_direct_splits_into_chunks() {
        // 4000 bytes -> 5336 base64 characters -> two chunks, 4096 + 1240
        let s = transmit_direct(0, &[0u8; 4000]);
        assert_eq!(s.matches("\x1b_G").count(), 2);
        assert!(s.starts_with("\x1b_Ga=t,f=100,t=d,i=1,q=1,m=1;AAAA"));
        assert!(s.contains("\x1b\\\x1b_Gq=1,m=0;AAAA"));
        assert!(s.ends_with("\x1b\\"));
        let one = transmit_direct(1, b"png");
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
        assert_eq!(unplace(3), "\x1b_Ga=d,d=i,i=4,p=1,q=2\x1b\\");
        assert_eq!(unplace_all(), "\x1b_Ga=d,d=a,q=2\x1b\\");
        assert_eq!(delete(3), "\x1b_Ga=d,d=I,i=4,q=2\x1b\\");
    }

    #[test]
    fn parses_replies() {
        assert_eq!(
            reply("Gi=5,p=1;ENOENT: image not found"),
            Some((4, "ENOENT: image not found"))
        );
        assert_eq!(reply("Gi=31;OK"), Some((30, "OK")));
        assert_eq!(reply("Gi=0;OK"), None);
        assert_eq!(reply("Ga=q;OK"), None);
        assert_eq!(reply("X"), None);
    }
}

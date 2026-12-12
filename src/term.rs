//! 端末の入出力。raw モードと画素サイズの取得だけ crossterm に任せ、入力（キー、SGR マウス、フォーカスの出入り、
//! Kitty graphics の応答）は stdin のバイト列を自前で解釈する。crossterm 0.29 の SGR マウスのパーサは、
//! Rex が送る 0 始まりの画素座標で異常終了するため（NOTES.md の検証 4）。
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::kitty;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Key(char),
    /// ホイール。上が -1、下が +1
    Wheel(i32),
    /// 左ボタンを押した位置（画素、0 始まり。SGR-Pixels 1016）
    Press(u32, u32),
    /// 左ボタンを押したまま動かした位置（モード 1002）
    Drag(u32, u32),
    /// 左ボタンを離した
    Release,
    /// フォーカスを得た（true）、失った（false）
    Focus(bool),
    /// Kitty graphics の応答（ページ, メッセージ）
    Kitty(usize, String),
}

/// 端末の大きさ（セル数と画素）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u32,
    pub rows: u32,
    pub w: u32,
    pub h: u32,
}

impl Size {
    pub fn now() -> std::io::Result<Size> {
        let s = crossterm::terminal::window_size()?;
        Ok(Size {
            cols: s.columns.into(),
            rows: s.rows.into(),
            w: s.width.into(),
            h: s.height.into(),
        })
    }

    /// セルの画素サイズ (幅, 高さ)。画素を返さない端末では None
    pub fn cell(&self) -> Option<(u32, u32)> {
        (self.w > 0 && self.h > 0 && self.cols > 0 && self.rows > 0)
            .then(|| (self.w / self.cols, self.h / self.rows))
    }
}

/// 画面の文字と画像の配置を消す。`ESC[2J` は libghostty で画像のデータまで消すので使わない（NOTES.md の c0_kitty_probe）
pub const CLEAR: &str = "\x1b[H\x1b[J";

/// クリップボードにコピーする OSC 52。Rex 固有ではない（Ghostty なども受け付ける）
pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x1b\\", B64.encode(text))
}

/// 端末へ書いて flush する
pub fn write(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(s.as_bytes());
    let _ = o.flush();
}

/// 表示幅（ASCII は 1、それ以外は 2 と数える）が cols を超えないように切り、切ったあとの幅も返す
pub fn fit(s: &str, cols: usize) -> (String, usize) {
    let mut w = 0;
    let mut r = String::new();
    for c in s.chars() {
        let cw = if c.is_ascii() { 1 } else { 2 };
        if w + cw > cols {
            break;
        }
        w += cw;
        r.push(if c.is_control() { ' ' } else { c });
    }
    (r, w)
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// raw モード、代替画面、マウスとフォーカスの報告。drop とパニックで元に戻す。
pub struct Guard;

impl Guard {
    pub fn enter() -> std::io::Result<Guard> {
        crossterm::terminal::enable_raw_mode()?;
        ACTIVE.store(true, Ordering::SeqCst);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            prev(info);
        }));
        // 代替画面、カーソルを隠す、自動折り返しをやめる（最下行からはみ出して画面がずれないように）、
        // マウス（押す・離す 1000、押している間の動き 1002、SGR 1006、画素座標 1016）、フォーカスの出入り（1004）、
        // Kitty のキーボード拡張（CSI > 1 u。Rex は従来の送り方では Ctrl-i を送らないため）
        write(&format!(
            "\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1016h\x1b[?1004h\x1b[>1u{CLEAR}"
        ));
        Ok(Guard)
    }
}

fn restore() {
    if ACTIVE.swap(false, Ordering::SeqCst) {
        write(
            "\x1b[<u\x1b[?1004l\x1b[?1016l\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?7h\x1b[?25h\x1b[?1049l",
        );
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        restore();
    }
}

/// stdin を読むスレッドを起こし、解釈したイベントを wrap して送る
pub fn spawn_reader<T: Send + 'static>(tx: Sender<T>, wrap: fn(Event) -> T) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
        let mut evs = Vec::new();
        loop {
            match stdin.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return,
            }
            let used = parse(&buf, &mut evs);
            buf.drain(..used);
            if buf.len() > 65536 {
                buf.clear(); // 終わらないシーケンスは捨てる
            }
            for e in evs.drain(..) {
                if tx.send(wrap(e)).is_err() {
                    return;
                }
            }
        }
    });
}

/// buf の先頭から解釈できたものを evs に積み、消費したバイト数を返す。途中で切れたシーケンスは次の読み込みまで残す。
pub fn parse(buf: &[u8], evs: &mut Vec<Event>) -> usize {
    let mut i = 0;
    while i < buf.len() {
        let rest = &buf[i..];
        i += match (rest[0], rest.get(1)) {
            // 読み込みの末尾の ESC は Esc キー
            (0x1b, None) => {
                evs.push(Event::Key('\x1b'));
                1
            }
            (0x1b, Some(b'[')) => {
                let Some(n) = rest[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
                    return i;
                };
                csi(&String::from_utf8_lossy(&rest[2..n + 3]), evs);
                n + 3
            }
            (0x1b, Some(b'_')) => {
                let Some(n) = rest[2..].windows(2).position(|w| w == b"\x1b\\") else {
                    return i;
                };
                if let Some((page, msg)) = kitty::reply(&String::from_utf8_lossy(&rest[2..n + 2])) {
                    evs.push(Event::Kitty(page, msg.to_string()));
                }
                n + 4
            }
            // SS3（アプリケーションモードの矢印キーなど）は読み捨てる
            (0x1b, Some(b'O')) if rest.len() < 3 => return i,
            (0x1b, Some(b'O')) => 3,
            (b, _) if b < 0x80 => {
                evs.push(Event::Key(b as char));
                1
            }
            (b, _) => {
                let len = match b {
                    0xc0..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf7 => 4,
                    _ => 1,
                };
                if rest.len() < len {
                    return i;
                }
                if let Ok(s) = std::str::from_utf8(&rest[..len]) {
                    evs.extend(s.chars().map(Event::Key));
                }
                len
            }
        };
    }
    i
}

/// ESC [ の後ろ（終端文字を含む）。SGR マウスは `< ボタン ; x ; y M`（押す・動き）/ `m`（離す）で、
/// 修飾キー（4, 8, 16）を除いて 0 が左ボタン、32 が左ボタンを押したままの動き、64 / 65 がホイール。ほかのボタンは捨てる
fn csi(s: &str, evs: &mut Vec<Event>) {
    let mouse: Option<Vec<u32>> = s
        .strip_prefix('<')
        .and_then(|b| b.strip_suffix(['M', 'm']))
        .map(|b| b.split(';').filter_map(|n| n.parse().ok()).collect());
    evs.extend(match (s, mouse.as_deref()) {
        ("I", _) => Some(Event::Focus(true)),
        ("O", _) => Some(Event::Focus(false)),
        (_, Some(&[b, x, y])) => match (b & !0b11100, s.ends_with('m')) {
            (0, false) => Some(Event::Press(x, y)),
            (0, true) => Some(Event::Release),
            (32, false) => Some(Event::Drag(x, y)),
            (64, false) => Some(Event::Wheel(-1)),
            (65, false) => Some(Event::Wheel(1)),
            _ => None,
        },
        _ => s.strip_suffix('u').and_then(key_u).map(Event::Key),
    });
}

/// Kitty のキーボード拡張のキー `コード[;修飾]`（u の前）を、従来の送り方と同じ文字にする（Ctrl-i → Tab、Ctrl-[ と Esc → ESC など）。
/// 修飾なしと、Ctrl + 英字・`@ [ \ ] ^ _` だけを扱い、ほかは捨てる。修飾の Caps Lock（64）と Num Lock（128）は見ない
fn key_u(s: &str) -> Option<char> {
    let (code, mods) = s.split_once(';').unwrap_or((s, "1"));
    let code: u32 = code.split(':').next()?.parse().ok()?;
    let mods = mods
        .split(':')
        .next()?
        .parse::<u32>()
        .ok()?
        .saturating_sub(1)
        & !0b1100_0000;
    match mods {
        0 => char::from_u32(code),
        4 if matches!(code, 0x40..=0x5f | 0x61..=0x7a) => char::from_u32(code & 0x1f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(b: &[u8]) -> (Vec<Event>, usize) {
        let mut evs = Vec::new();
        let n = parse(b, &mut evs);
        (evs, n)
    }

    #[test]
    fn plain_and_control_keys() {
        let (e, n) = run(b"j\x04 G");
        assert_eq!(n, 4);
        assert_eq!(
            e,
            vec![
                Event::Key('j'),
                Event::Key('\x04'),
                Event::Key(' '),
                Event::Key('G')
            ]
        );
    }

    #[test]
    fn kitty_keyboard_keys_become_legacy_chars() {
        // Ctrl-i, Esc, Ctrl-o, Ctrl-c（Num Lock つき）, Alt-i（捨てる）, 修飾なしの j, 照会の応答（捨てる）, Ctrl-[
        let (e, n) = run(
            b"\x1b[105;5u\x1b[27u\x1b[111;5u\x1b[99;133u\x1b[105;3u\x1b[106u\x1b[?1u\x1b[91;5u",
        );
        assert_eq!(n, 56);
        assert_eq!(
            e,
            vec![
                Event::Key('\t'),
                Event::Key('\x1b'),
                Event::Key('\x0f'),
                Event::Key('\x03'),
                Event::Key('j'),
                Event::Key('\x1b')
            ]
        );
    }

    #[test]
    fn utf8_split_across_reads_waits() {
        let s = "座".as_bytes();
        assert_eq!(run(&s[..2]), (vec![], 0));
        assert_eq!(run(s), (vec![Event::Key('座')], 3));
    }

    #[test]
    fn sgr_mouse_wheel_with_zero_coordinates() {
        // Rex の SGR-Pixels は 0 始まり。座標 0 でも落ちない
        let (e, n) = run(b"\x1b[<64;0;0M\x1b[<65;436;129M\x1b[<0;10;10M\x1b[<0;10;10m");
        assert_eq!(n, 46);
        assert_eq!(
            e,
            vec![
                Event::Wheel(-1),
                Event::Wheel(1),
                Event::Press(10, 10),
                Event::Release
            ]
        );
        // Shift 付きのホイールも同じ
        assert_eq!(run(b"\x1b[<69;1;1M").0, vec![Event::Wheel(1)]);
    }

    #[test]
    fn sgr_mouse_left_press_drag_release() {
        // 左端・上端の 0 と、Ctrl 付きの押す、左ボタンのドラッグ（32）と離す（m）。
        // 右ボタン（2）、右ボタンのドラッグ（34）、右ボタンを離す、座標の欠けたものは捨てる
        let (e, _) = run(
            b"\x1b[<0;0;0M\x1b[<16;5;7M\x1b[<2;1;1M\x1b[<32;3;4M\x1b[<34;3;3M\x1b[<2;1;1m\x1b[<0;3;3m\x1b[<0;3M",
        );
        assert_eq!(
            e,
            vec![
                Event::Press(0, 0),
                Event::Press(5, 7),
                Event::Drag(3, 4),
                Event::Release
            ]
        );
    }

    #[test]
    fn osc52_copies_base64() {
        assert_eq!(osc52("和文 a"), "\x1b]52;c;5ZKM5paHIGE=\x1b\\");
    }

    #[test]
    fn focus_and_kitty_reply() {
        let (e, _) = run(b"\x1b[I\x1b[O\x1b_Gi=5,p=1;ENOENT: image not found\x1b\\q");
        assert_eq!(
            e,
            vec![
                Event::Focus(true),
                Event::Focus(false),
                Event::Kitty(4, "ENOENT: image not found".into()),
                Event::Key('q'),
            ]
        );
    }

    #[test]
    fn incomplete_sequences_are_kept() {
        assert_eq!(run(b"j\x1b[<64;1"), (vec![Event::Key('j')], 1));
        assert_eq!(run(b"\x1b_Gi=1;OK\x1b"), (vec![], 0));
        assert_eq!(run(b"\x1bO"), (vec![], 0));
    }

    #[test]
    fn escape_key() {
        // 末尾の ESC は Esc キー。ESC の後ろに普通の文字が続けば Esc とその文字
        assert_eq!(run(b"\x1b"), (vec![Event::Key('\x1b')], 1));
        assert_eq!(run(b"\x1bj").0, vec![Event::Key('\x1b'), Event::Key('j')]);
        // 矢印キー（CSI / SS3）は読み捨てる
        assert_eq!(run(b"\x1b[A\x1bOBk"), (vec![Event::Key('k')], 7));
    }

    #[test]
    fn fit_counts_wide_chars() {
        assert_eq!(fit("ab座標", 5), ("ab座".to_string(), 4));
        assert_eq!(fit("a\nb", 10), ("a b".to_string(), 3));
    }
}

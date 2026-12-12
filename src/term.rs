//! Terminal input and output. Only raw mode and the pixel size come from crossterm; input (keys, SGR mouse,
//! focus in/out, Kitty graphics replies) is parsed here from the stdin bytes, because crossterm 0.29's SGR
//! mouse parser panics on the 0-based pixel coordinates that Rex sends.
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::kitty;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Key(char),
    /// Wheel. -1 is up, +1 is down
    Wheel(i32),
    /// Left button pressed at this position (pixels, 0-based; SGR-Pixels 1016)
    Press(u32, u32),
    /// Moved to this position with the left button held (mode 1002)
    Drag(u32, u32),
    /// Left button released
    Release,
    /// Focus gained (true) or lost (false)
    Focus(bool),
    /// Kitty graphics reply (page, message)
    Kitty(usize, String),
}

/// Terminal size (in cells and pixels)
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

    /// Cell size in pixels (width, height). None on terminals that do not report pixels
    pub fn cell(&self) -> Option<(u32, u32)> {
        (self.w > 0 && self.h > 0 && self.cols > 0 && self.rows > 0)
            .then(|| (self.w / self.cols, self.h / self.rows))
    }
}

/// Clears the text and image placements on screen. `ESC[2J` is not used: libghostty also deletes the image data with it
pub const CLEAR: &str = "\x1b[H\x1b[J";

/// OSC 52 to copy to the clipboard. Not specific to Rex (Ghostty and others accept it too)
pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x1b\\", B64.encode(text))
}

/// Writes to the terminal and flushes
pub fn write(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(s.as_bytes());
    let _ = o.flush();
}

/// Cuts s so its display width (1 for ASCII, 2 for anything else) does not exceed cols, and returns the resulting width too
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

/// Raw mode, the alternate screen, and mouse and focus reporting. Restored on drop and on panic.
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
        // Alternate screen, hidden cursor, no auto-wrap (so overflowing the last row does not scroll the screen),
        // mouse (press/release 1000, motion while pressed 1002, SGR 1006, pixel coordinates 1016), focus in/out (1004),
        // Kitty keyboard protocol (CSI > 1 u, because Rex does not send Ctrl-i in the legacy encoding)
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

/// Starts the thread that reads stdin, and sends the parsed events wrapped with wrap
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
                buf.clear(); // drop a sequence that never ends
            }
            for e in evs.drain(..) {
                if tx.send(wrap(e)).is_err() {
                    return;
                }
            }
        }
    });
}

/// Pushes what can be parsed from the start of buf onto evs and returns the number of bytes consumed.
/// A sequence cut off in the middle is kept for the next read.
pub fn parse(buf: &[u8], evs: &mut Vec<Event>) -> usize {
    let mut i = 0;
    while i < buf.len() {
        let rest = &buf[i..];
        i += match (rest[0], rest.get(1)) {
            // an ESC at the end of a read is the Esc key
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
            // SS3 (arrow keys in application mode and the like) is discarded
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

/// What follows ESC [ (including the final byte). SGR mouse is `< button ; x ; y M` (press, motion) / `m` (release);
/// ignoring the modifiers (4, 8, 16), 0 is the left button, 32 is motion with the left button held, 64 / 65 are the wheel.
/// Other buttons are discarded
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

/// Turns a Kitty keyboard protocol key `code[;modifiers]` (before the u) into the same char as the legacy encoding
/// (Ctrl-i → Tab, Ctrl-[ and Esc → ESC, and so on). Only unmodified keys and Ctrl + a letter or `@ [ \ ] ^ _` are
/// handled; others are discarded. The Caps Lock (64) and Num Lock (128) modifiers are ignored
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
        // Ctrl-i, Esc, Ctrl-o, Ctrl-c (with Num Lock), Alt-i (discarded), plain j, a query reply (discarded), Ctrl-[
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
        // Rex's SGR-Pixels is 0-based. Coordinate 0 must not crash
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
        // the wheel with Shift is the same
        assert_eq!(run(b"\x1b[<69;1;1M").0, vec![Event::Wheel(1)]);
    }

    #[test]
    fn sgr_mouse_left_press_drag_release() {
        // 0 at the left and top edges, a press with Ctrl, a left-button drag (32) and release (m).
        // The right button (2), a right-button drag (34), a right-button release and a sequence missing a coordinate are discarded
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
        // a trailing ESC is the Esc key. ESC followed by a plain char is Esc and that char
        assert_eq!(run(b"\x1b"), (vec![Event::Key('\x1b')], 1));
        assert_eq!(run(b"\x1bj").0, vec![Event::Key('\x1b'), Event::Key('j')]);
        // arrow keys (CSI / SS3) are discarded
        assert_eq!(run(b"\x1b[A\x1bOBk"), (vec![Event::Key('k')], 7));
    }

    #[test]
    fn fit_counts_wide_chars() {
        assert_eq!(fit("ab座標", 5), ("ab座".to_string(), 4));
        assert_eq!(fit("a\nb", 10), ("a b".to_string(), 3));
    }
}

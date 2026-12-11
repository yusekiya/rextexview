//! Phase 0 の検証用 examples が共有する小物。使い捨てで、本体（src/）のコードではない。
//! 各 example から `#[path = "common/mod.rs"] mod common;` で読み込む。
#![allow(dead_code)]

use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

pub const BLACK: [u8; 4] = [0, 0, 0, 255];
pub const WHITE: [u8; 4] = [255, 255, 255, 255];
pub const RED: [u8; 4] = [230, 0, 0, 255];
pub const CLEAR: [u8; 4] = [0, 0, 0, 0];

// ---------------------------------------------------------------- 端末

/// 端末へ書いて flush する。
pub fn out(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(s.as_bytes());
    let _ = o.flush();
}

/// 行・列（0 始まり）に文字を書く。行の残りは消さない。
pub fn text_at(row: u32, col: u32, s: &str) {
    out(&format!("\x1b[{};{}H{s}", row + 1, col + 1));
}

/// 行を消してから書く（画像が載っていない行だけに使う）。
pub fn line_at(row: u32, s: &str) {
    out(&format!("\x1b[{};1H\x1b[2K{s}", row + 1));
}

/// 表示幅（ASCII 1、それ以外 2）が cols を超えないように切る。
pub fn fit(s: &str, cols: u32) -> String {
    let mut w = 0;
    let mut r = String::new();
    for c in s.chars() {
        w += if c.is_ascii() { 1 } else { 2 };
        if w > cols {
            break;
        }
        r.push(c);
    }
    r
}

pub fn ms(t0: Instant) -> f64 {
    t0.elapsed().as_secs_f64() * 1000.0
}

/// raw モードと代替画面。drop で元に戻す（パニック時も）。
pub struct Screen;

impl Screen {
    pub fn enter() -> anyhow::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        out("\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H");
        Ok(Screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // 画像の配置とデータを消し、マウス・フォーカス報告を止め、カーソルを戻して代替画面を出る。
        out(
            "\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?1016l\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?1004l\x1b[?25h\x1b[?1049l",
        );
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// TIOCGWINSZ（crossterm の window_size）で取れる大きさ。画素が 0 なら不明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geom {
    pub cols: u32,
    pub rows: u32,
    pub width: u32,
    pub height: u32,
}

impl Geom {
    pub fn now() -> Geom {
        match crossterm::terminal::window_size() {
            Ok(w) => Geom {
                cols: w.columns.into(),
                rows: w.rows.into(),
                width: w.width.into(),
                height: w.height.into(),
            },
            Err(_) => {
                let (c, r) = crossterm::terminal::size().unwrap_or((80, 24));
                Geom {
                    cols: c.into(),
                    rows: r.into(),
                    width: 0,
                    height: 0,
                }
            }
        }
    }

    pub fn cell(&self) -> Option<(u32, u32)> {
        (self.width > 0 && self.height > 0 && self.cols > 0 && self.rows > 0)
            .then(|| (self.width / self.cols, self.height / self.rows))
    }
}

// ---------------------------------------------------------------- 入力

/// stdin から読んだもの。ESC [ … と ESC _ … ESC \ だけを切り分け、残りは 1 バイトずつ。
#[derive(Debug, Clone)]
pub enum Ev {
    Key(u8),
    /// ESC [ の後ろ（終端文字を含む）。例: "<0;120;48M"、"I"、"6;34;16t"
    Csi(String),
    /// ESC _ と ESC \ の間（例: "Gi=31;OK"）と、それを読んだ時刻
    Apc(String, Instant),
}

/// stdin を読むスレッドを起こす。crossterm の event::read とは併用しないこと。
pub fn spawn_reader() -> Receiver<Ev> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = match stdin.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            let mut evs = Vec::new();
            let used = parse(&buf, &mut |e| evs.push(e));
            buf.drain(..used);
            for e in evs {
                if tx.send(e).is_err() {
                    return;
                }
            }
        }
    });
    rx
}

/// 消費したバイト数を返す。途中で切れたシーケンスは次の読み込みまで残す。
pub fn parse(buf: &[u8], emit: &mut dyn FnMut(Ev)) -> usize {
    let mut i = 0;
    while i < buf.len() {
        if buf[i] != 0x1b {
            emit(Ev::Key(buf[i]));
            i += 1;
            continue;
        }
        let Some(&next) = buf.get(i + 1) else {
            // 読み込みの末尾に単独の ESC: Esc キーとみなす
            emit(Ev::Key(0x1b));
            return buf.len();
        };
        match next {
            b'[' => {
                let Some(end) = buf[i + 2..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
                    return i;
                };
                let end = i + 2 + end;
                emit(Ev::Csi(
                    String::from_utf8_lossy(&buf[i + 2..=end]).into_owned(),
                ));
                i = end + 1;
            }
            b'_' => {
                let body = &buf[i + 2..];
                let Some(end) = body.windows(2).position(|w| w == b"\x1b\\") else {
                    return i;
                };
                emit(Ev::Apc(
                    String::from_utf8_lossy(&body[..end]).into_owned(),
                    Instant::now(),
                ));
                i += 2 + end + 2;
            }
            _ => {
                emit(Ev::Key(0x1b));
                i += 1;
            }
        }
    }
    i
}

/// 条件に合うイベントを待つ。合わないものは捨てる。
pub fn wait_for(
    rx: &Receiver<Ev>,
    timeout: Duration,
    mut pred: impl FnMut(&Ev) -> bool,
) -> Option<Ev> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        match rx.recv_timeout(left) {
            Ok(ev) if pred(&ev) => return Some(ev),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}

/// `CSI n t`（n = 14: 文字領域の画素、16: セルの画素、18: 文字数）を問い合わせる。
/// 応答 `CSI 4;高さ;幅 t` などから (高さ, 幅, 往復時間) を返す。
pub fn query_csi_t(rx: &Receiver<Ev>, n: u32, timeout: Duration) -> Option<(u32, u32, f64)> {
    let want = match n {
        14 => "4;",
        16 => "6;",
        18 => "8;",
        _ => return None,
    };
    let t0 = Instant::now();
    out(&format!("\x1b[{n}t"));
    let ev = wait_for(
        rx,
        timeout,
        |e| matches!(e, Ev::Csi(s) if s.starts_with(want) && s.ends_with('t')),
    )?;
    let Ev::Csi(s) = ev else { return None };
    let v: Vec<u32> = s[2..s.len() - 1]
        .split(';')
        .filter_map(|x| x.parse().ok())
        .collect();
    (v.len() == 2).then(|| (v[0], v[1], ms(t0)))
}

/// セルの画素サイズ (幅, 高さ, 取得元)。TIOCGWINSZ → CSI 16 t → 仮定値の順に試す。
pub fn cell_size(rx: &Receiver<Ev>) -> (u32, u32, &'static str) {
    if let Some((w, h)) = Geom::now().cell() {
        return (w, h, "TIOCGWINSZ");
    }
    if let Some((h, w, _)) = query_csi_t(rx, 16, Duration::from_millis(500))
        && w > 0
        && h > 0
    {
        return (w, h, "CSI 16 t");
    }
    (8, 16, "仮定値")
}

/// SGR マウス `CSI < b ; x ; y M/m`。
#[derive(Debug, Clone, Copy)]
pub struct Mouse {
    pub button: u32,
    pub x: u32,
    pub y: u32,
    pub press: bool,
}

pub fn parse_sgr_mouse(csi: &str) -> Option<Mouse> {
    let body = csi.strip_prefix('<')?;
    let (body, press) = match body.strip_suffix('M') {
        Some(b) => (b, true),
        None => (body.strip_suffix('m')?, false),
    };
    let mut it = body.split(';').map(|s| s.parse::<u32>().ok());
    Some(Mouse {
        button: it.next()??,
        x: it.next()??,
        y: it.next()??,
        press,
    })
}

// ---------------------------------------------------------------- Kitty graphics

pub fn apc(keys: &str, payload: &str) -> String {
    if payload.is_empty() {
        format!("\x1b_G{keys}\x1b\\")
    } else {
        format!("\x1b_G{keys};{payload}\x1b\\")
    }
}

/// t=d: base64 で直送。4096 文字ごとに分け、2 つ目以降は m と q だけを付ける。
pub fn transmit_direct(keys: &str, q: u8, data: &[u8]) -> String {
    let enc = B64.encode(data);
    let chunks: Vec<&[u8]> = enc.as_bytes().chunks(4096).collect();
    let mut s = String::with_capacity(enc.len() + chunks.len() * 16 + keys.len());
    for (k, c) in chunks.iter().enumerate() {
        let m = u8::from(k + 1 < chunks.len());
        let c = std::str::from_utf8(c).expect("base64 is ascii");
        if k == 0 {
            s += &apc(&format!("{keys},t=d,q={q},m={m}"), c);
        } else {
            s += &apc(&format!("q={q},m={m}"), c);
        }
    }
    s
}

/// t=f（ファイル）/ t=t（一時ファイル。端末が読んだあと削除する）。payload はパスの base64。
pub fn transmit_path(keys: &str, q: u8, medium: char, path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    apc(
        &format!("{keys},t={medium},q={q}"),
        &B64.encode(path.as_os_str().as_bytes()),
    )
}

/// 行・列（0 始まり）にカーソルを移して配置する。C=1 でカーソルを動かさない。
pub fn place_at(row: u32, col: u32, keys: &str) -> String {
    format!(
        "\x1b[{};{}H{}",
        row + 1,
        col + 1,
        apc(&format!("a=p,C=1,{keys}"), "")
    )
}

/// 配置だけ消す（画像データは残る）。
pub fn delete_placement(id: u32, pid: u32) -> String {
    apc(&format!("a=d,d=i,i={id},p={pid},q=2"), "")
}

/// 画像データごと消す。
pub fn delete_image(id: u32) -> String {
    apc(&format!("a=d,d=I,i={id},q=2"), "")
}

/// 見えている配置をすべて消す（データは残る）。
pub fn delete_all_placements() -> String {
    apc("a=d,d=a,q=2", "")
}

/// 応答 `Gi=ID[,p=..];メッセージ` を (ID, メッセージ) にする。
pub fn kitty_reply(ev: &Ev) -> Option<(u32, String)> {
    let Ev::Apc(s, _) = ev else { return None };
    let s = s.strip_prefix('G')?;
    let (keys, msg) = s.split_once(';')?;
    let id = keys
        .split(',')
        .find_map(|kv| kv.strip_prefix("i=")?.parse().ok())?;
    Some((id, msg.to_string()))
}

pub fn wait_kitty(rx: &Receiver<Ev>, id: u32, timeout: Duration) -> Option<String> {
    let ev = wait_for(rx, timeout, |e| {
        kitty_reply(e).is_some_and(|(i, _)| i == id)
    })?;
    kitty_reply(&ev).map(|(_, m)| m)
}

/// RGBA のキャンバスを f=32 で送る（a=t: 転送のみ）。
pub fn send_rgba(id: u32, c: &Canvas, q: u8) -> String {
    transmit_direct(&format!("a=t,i={id},f=32,s={},v={}", c.w, c.h), q, &c.px)
}

/// RGB（f=24）で送る。大きい画像の転送量を 3/4 にする。
pub fn send_rgb(id: u32, c: &Canvas, q: u8) -> String {
    transmit_direct(&format!("a=t,i={id},f=24,s={},v={}", c.w, c.h), q, &c.rgb())
}

// ---------------------------------------------------------------- 連続レイアウト（c1, c9）

/// 帯（ページを縦に並べたもの）の上の 1 枚。y は帯の上端からの画素。
#[derive(Debug, Clone, Copy)]
pub struct Slot {
    pub id: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// 1 回の描画での配置。row/col にカーソルを置き、X/Y で画素単位にずらし、y/h で縦を切り出す。
#[derive(Debug, Clone, Copy)]
pub struct Vis {
    pub id: u32,
    pub row: u32,
    pub col: u32,
    pub ox: u32,
    pub oy: u32,
    pub sy: u32,
    pub sh: u32,
    pub w: u32,
}

/// ビューポート（高さ view_h、左端 left）に見える部分を求める。
pub fn visible(slots: &[Slot], scroll: u32, view_h: u32, left: u32, cell: (u32, u32)) -> Vec<Vis> {
    let mut v = Vec::new();
    for s in slots {
        let top = i64::from(s.y) - i64::from(scroll);
        let bot = top + i64::from(s.h);
        if bot <= 0 || top >= i64::from(view_h) {
            continue;
        }
        let vt = top.max(0);
        let vb = bot.min(i64::from(view_h));
        v.push(Vis {
            id: s.id,
            row: vt as u32 / cell.1,
            oy: vt as u32 % cell.1,
            col: left / cell.0,
            ox: left % cell.0,
            sy: (vt - top) as u32,
            sh: (vb - vt) as u32,
            w: s.w,
        });
    }
    v
}

pub fn place_vis(v: &Vis) -> String {
    place_at(
        v.row,
        v.col,
        &format!(
            "i={},p=1,x=0,y={},w={},h={},X={},Y={},q=2",
            v.id, v.sy, v.w, v.sh, v.ox, v.oy
        ),
    )
}

// ---------------------------------------------------------------- 試験画像

pub struct Canvas {
    pub w: u32,
    pub h: u32,
    /// RGBA
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: u32, h: u32, rgba: [u8; 4]) -> Canvas {
        Canvas {
            w,
            h,
            px: rgba.repeat((w * h) as usize),
        }
    }

    pub fn set(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x < self.w && y < self.h {
            let i = ((y * self.w + x) * 4) as usize;
            self.px[i..i + 4].copy_from_slice(&rgba);
        }
    }

    pub fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, rgba: [u8; 4]) {
        for yy in y..(y + h).min(self.h) {
            for xx in x..(x + w).min(self.w) {
                self.set(xx, yy, rgba);
            }
        }
    }

    /// 1px の枠。(x, y) から w × h の矩形のいちばん外側の画素に描く。
    pub fn outline(&mut self, x: u32, y: u32, w: u32, h: u32, rgba: [u8; 4]) {
        self.fill(x, y, w, 1, rgba);
        self.fill(x, y + h - 1, w, 1, rgba);
        self.fill(x, y, 1, h, rgba);
        self.fill(x + w - 1, y, 1, h, rgba);
    }

    pub fn grid(&mut self, step: u32, rgba: [u8; 4]) {
        for y in 0..self.h {
            for x in 0..self.w {
                if x % step == 0 || y % step == 0 {
                    self.set(x, y, rgba);
                }
            }
        }
    }

    /// 3×5 のビットマップ文字（数字と p x y = - だけ）。
    pub fn text(&mut self, x: u32, y: u32, s: &str, scale: u32, rgba: [u8; 4]) {
        let mut cx = x;
        for c in s.chars() {
            if let Some(&(_, bits)) = FONT.iter().find(|(k, _)| *k == c) {
                for r in 0..5 {
                    for col in 0..3 {
                        if bits >> (14 - (r * 3 + col)) & 1 == 1 {
                            self.fill(cx + col * scale, y + r * scale, scale, scale, rgba);
                        }
                    }
                }
            }
            cx += 4 * scale;
        }
    }

    pub fn rgb(&self) -> Vec<u8> {
        self.px.chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect()
    }
}

const FONT: [(char, u16); 15] = [
    ('0', 0b111_101_101_101_111),
    ('1', 0b010_110_010_010_111),
    ('2', 0b111_001_111_100_111),
    ('3', 0b111_001_111_001_111),
    ('4', 0b101_101_111_001_001),
    ('5', 0b111_100_111_001_111),
    ('6', 0b111_100_111_101_111),
    ('7', 0b111_001_001_001_001),
    ('8', 0b111_101_111_101_111),
    ('9', 0b111_101_111_001_111),
    ('p', 0b111_101_111_100_100),
    ('x', 0b101_101_010_101_101),
    ('y', 0b101_101_111_001_111),
    ('=', 0b000_111_000_111_000),
    ('-', 0b000_000_111_000_000),
];

// ---------------------------------------------------------------- 最小の PNG（無圧縮 deflate）

/// RGBA を PNG にする。圧縮はしない（stored ブロック）。転送経路の確認用。
pub fn png_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let stride = (w * 4) as usize;
    let mut raw = Vec::with_capacity((stride + 1) * h as usize);
    for row in rgba.chunks(stride) {
        raw.push(0); // フィルタなし
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (k, b) in blocks.iter().enumerate() {
        z.push(u8::from(k + 1 == blocks.len()));
        let len = b.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(b);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8bit RGBA

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(&b"IHDR"[..], &ihdr[..]), (b"IDAT", &z), (b"IEND", &[])] {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        let crc = crc32(&png[start..]);
        png.extend_from_slice(&crc.to_be_bytes());
    }
    png
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 == 1 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

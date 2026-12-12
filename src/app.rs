//! 状態、キーマップ、メインループ。入力とファイル監視はスレッドに分け、mpsc でメインループに集める。
//! ラスタライズはメインスレッドで行う（mupdf の Document はスレッドをまたげない）。先読みは入力がないときに 1 枚ずつ。
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::config::{Config, Transfer};
use crate::doc::Doc;
use crate::layout::{Anchor, Layout, Zoom};
use crate::term::{self, Event, Size};
use crate::{kitty, rex};

/// 見えているページの前後に先読みする枚数（片側の上限。実際の枚数は graphics.budget_mb で決まる）
const AHEAD: usize = 2;
/// 拡大・縮小とリサイズのあと、再ラスタライズを待ってまとめる時間
const SETTLE: Duration = Duration::from_millis(150);
/// 何も起きないときに端末の大きさを確かめる間隔
const POLL: Duration = Duration::from_millis(100);
/// キー入力の間に、端末に消された画像を送り直す回数の上限（送り直しが止まらないときの歯止め）
const MAX_RESEND: u32 = 10;

enum Msg {
    Input(Event),
    /// PDF が書き換わった（ファイル監視のスレッドから）
    Changed,
}

/// キー操作の結果。数値プレフィックスは n に入る。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Lines(i64),
    Halves(i64),
    Screens(i64),
    Pages(i64),
    Pan(i64),
    Top,
    Bottom,
    Page(usize),
    Zoom(i32),
    FitWidth,
    FitPage,
    Dark,
    Reload,
    Back(usize),
    Forward(usize),
    Redraw,
    Quit,
}

/// 数値プレフィックスと `g` の待ち
#[derive(Default)]
pub struct Keys {
    count: Option<usize>,
    g: bool,
}

impl Keys {
    pub fn feed(&mut self, c: char) -> Option<Action> {
        if let Some(d) = c.to_digit(10)
            && !self.g
            && (d > 0 || self.count.is_some())
        {
            let n = self.count.unwrap_or(0);
            self.count = Some(n.saturating_mul(10).saturating_add(d as usize));
            return None;
        }
        let count = self.count.take();
        let n = count.unwrap_or(1) as i64;
        if std::mem::take(&mut self.g) {
            return (c == 'g').then(|| count.map_or(Action::Top, Action::Page));
        }
        Some(match c {
            'j' => Action::Lines(n),
            'k' => Action::Lines(-n),
            '\x04' => Action::Halves(n),        // Ctrl-d
            '\x15' => Action::Halves(-n),       // Ctrl-u
            '\x06' | ' ' => Action::Screens(n), // Ctrl-f
            '\x02' => Action::Screens(-n),      // Ctrl-b
            'J' => Action::Pages(n),
            'K' => Action::Pages(-n),
            'h' => Action::Pan(-n),
            'l' => Action::Pan(n),
            'g' => {
                self.g = true;
                self.count = count;
                return None;
            }
            'G' => count.map_or(Action::Bottom, Action::Page),
            '+' => Action::Zoom(n as i32),
            '-' => Action::Zoom(-n as i32),
            '=' => Action::FitWidth,
            'z' => Action::FitPage,
            'i' => Action::Dark,
            'r' => Action::Reload,
            '\x0f' => Action::Back(n as usize),  // Ctrl-o
            '\t' => Action::Forward(n as usize), // Ctrl-i
            '\x0c' => Action::Redraw,            // Ctrl-l
            'q' | '\x03' => Action::Quit,        // Ctrl-c
            _ => return None,                    // Esc など。待ちを捨てる
        })
    }

    /// ステータスに出す、入力途中のキー（例: "12g"）
    pub fn pending(&self) -> String {
        let n = self.count.map(|n| n.to_string()).unwrap_or_default();
        format!("{n}{}", if self.g { "g" } else { "" })
    }
}

/// ジャンプ履歴（`G`・`gg`・`{N}G` で記録。Phase 2・3 で検索と SyncTeX も記録する）
#[derive(Default)]
pub struct Jumps {
    list: Vec<Anchor>,
    pos: usize,
}

impl Jumps {
    pub fn record(&mut self, here: Anchor) {
        self.list.truncate(self.pos);
        self.list.push(here);
        if self.list.len() > 100 {
            self.list.remove(0);
        }
        self.pos = self.list.len();
    }

    pub fn back(&mut self, here: Anchor, n: usize) -> Option<Anchor> {
        if self.pos == 0 {
            return None;
        }
        if self.pos == self.list.len() {
            self.list.push(here); // Ctrl-i で戻ってこられるように
        }
        self.pos = self.pos.saturating_sub(n);
        Some(self.list[self.pos])
    }

    pub fn forward(&mut self, n: usize) -> Option<Anchor> {
        if self.pos + 1 >= self.list.len() {
            return None;
        }
        self.pos = (self.pos + n).min(self.list.len() - 1);
        Some(self.list[self.pos])
    }
}

/// 端末に送った画像。epoch と (w, h) がいまのものと違えば古い。(aw, ah) は実際の画素数
struct Img {
    epoch: u32,
    w: u32,
    h: u32,
    aw: u32,
    ah: u32,
}

struct App {
    cfg: Config,
    path: PathBuf,
    name: String,
    doc: Doc,
    size: Size,
    cell: (u32, u32),
    zoom: Zoom,
    layout: Layout,
    scroll: u32,
    /// 横移動（ビューの中央からのずれ, px）。ページがビューより広いときだけ動く
    pan: i64,
    dark: bool,
    /// 再読み込み・色反転・Ctrl-L で増やし、送った画像を古いものにする
    epoch: u32,
    imgs: HashMap<usize, Img>,
    placed: Vec<usize>,
    /// 先読みするページ（近い順）
    todo: Vec<usize>,
    keys: Keys,
    jumps: Jumps,
    msg: String,
    reloads: u32,
    relayout_at: Option<Instant>,
    dirty: bool,
    /// t=f のときの PNG の置き場所。None なら t=d（base64 で直送）
    dir: Option<PathBuf>,
    /// 前のキー入力から、端末に消された画像を送り直した回数
    lost: u32,
}

/// 画像を置く範囲（最下行のステータスを除く）の画素数
fn view(size: Size, cell: (u32, u32)) -> (u32, u32) {
    (size.cols * cell.0, size.rows.saturating_sub(1) * cell.1)
}

pub fn run(cfg: Config, path: &Path, page: usize) -> anyhow::Result<()> {
    let doc = Doc::open(path, false).with_context(|| path.display().to_string())?;
    let size = Size::now().context("端末の大きさを取れません")?;
    let cell = size.cell().context(
        "端末が画素サイズを返しません（Kitty graphics に対応した端末で実行してください）",
    )?;
    let file = match cfg.graphics.transfer {
        Transfer::File => true,
        Transfer::Direct => false,
        Transfer::Auto => rex::block().is_some(),
    };
    let dir = if file { Some(image_dir()?) } else { None };
    let zoom = Zoom::Width(1.0);
    let (vw, vh) = view(size, cell);
    let layout = Layout::new(&doc.sizes, vw, vh, zoom, cfg.graphics.max_width.max(100));
    let mut app = App {
        name: path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        path: path.to_path_buf(),
        dark: cfg.view.dark,
        scroll: layout.scroll_to(Anchor {
            page: page.saturating_sub(1),
            y_pt: 0.0,
        }),
        cfg,
        doc,
        size,
        cell,
        zoom,
        layout,
        pan: 0,
        epoch: 0,
        imgs: HashMap::new(),
        placed: Vec::new(),
        todo: Vec::new(),
        keys: Keys::default(),
        jumps: Jumps::default(),
        msg: String::new(),
        reloads: 0,
        relayout_at: None,
        dirty: true,
        dir,
        lost: 0,
    };
    let (tx, rx) = mpsc::channel();
    let guard = term::Guard::enter()?;
    term::spawn_reader(tx.clone(), Msg::Input);
    spawn_watcher(path.to_path_buf(), tx);
    app.main_loop(&rx);
    let bye: String = app
        .imgs
        .keys()
        .map(|&p| kitty::delete(kitty::id(p)))
        .collect();
    term::write(&bye);
    drop(guard);
    if let Some(d) = &app.dir {
        let _ = std::fs::remove_dir_all(d);
    }
    Ok(())
}

/// t=f で渡す PNG の置き場所。ほかのユーザーから読めないように 0700 で作る
fn image_dir() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let d = std::env::temp_dir().join(format!("rextexview-{}", std::process::id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&d)
        .with_context(|| format!("{} を作れません", d.display()))?;
    Ok(d)
}

/// PDF の mtime と大きさを 250 ms ごとに見る。変わったあと 2 回続けて同じになったら知らせる
/// （latexmk が書き込んでいる途中で読まないため。読んだ側でも末尾の %%EOF を確かめる）
fn spawn_watcher(path: PathBuf, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let stat = || {
            std::fs::metadata(&path)
                .ok()
                .map(|m| (m.modified().ok(), m.len()))
        };
        let (mut prev, mut seen) = (stat(), stat());
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let cur = stat();
            if cur.is_some() && cur == prev && cur != seen {
                seen = cur;
                if tx.send(Msg::Changed).is_err() {
                    return;
                }
            }
            prev = cur;
        }
    });
}

impl App {
    fn main_loop(&mut self, rx: &Receiver<Msg>) {
        loop {
            let wait = if self.dirty || !self.todo.is_empty() {
                Duration::ZERO
            } else {
                self.relayout_at.map_or(POLL, |t| {
                    t.saturating_duration_since(Instant::now()).min(POLL)
                })
            };
            let first = match rx.recv_timeout(wait) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            // 溜まった入力をまとめて処理してから 1 回だけ描く（キーリピートで描画が遅れないように）
            for m in first.into_iter().chain(rx.try_iter()) {
                if !self.handle(m) {
                    return;
                }
            }
            self.check_size();
            if self.relayout_at.is_some_and(|t| t <= Instant::now()) {
                self.relayout();
            }
            if self.dirty {
                self.draw();
            } else {
                self.prefetch();
            }
        }
    }

    /// false を返したら終了
    fn handle(&mut self, m: Msg) -> bool {
        match m {
            Msg::Changed => self.reload(),
            Msg::Input(Event::Key(c)) => {
                self.lost = 0;
                self.msg.clear();
                match self.keys.feed(c) {
                    Some(Action::Quit) => return false,
                    Some(a) => self.act(a),
                    None => {}
                }
                self.dirty = true;
            }
            Msg::Input(Event::Wheel(d)) => {
                self.lost = 0;
                self.scroll_by(i64::from(d) * i64::from(self.cell.1));
                self.dirty = true;
            }
            // フォーカスが戻ったら配置し直す。端末が画像を消していれば ENOENT が返り、送り直す
            Msg::Input(Event::Focus(gained)) => self.dirty |= gained,
            Msg::Input(Event::Kitty(id, msg)) => self.on_reply(id, &msg),
        }
        true
    }

    fn act(&mut self, a: Action) {
        let lines = i64::from(self.cfg.view.scroll_lines.max(1));
        let vh = i64::from(self.layout.view_h);
        match a {
            Action::Lines(n) => self.scroll_by(n * lines * i64::from(self.cell.1)),
            Action::Halves(n) => self.scroll_by(n * vh / 2),
            Action::Screens(n) => self.scroll_by(n * vh),
            Action::Pages(n) => {
                for _ in 0..n.unsigned_abs().min(self.doc.sizes.len() as u64) {
                    let top = if n > 0 {
                        self.layout.next_top(self.scroll)
                    } else {
                        self.layout.prev_top(self.scroll)
                    };
                    let Some(top) = top else { break };
                    self.scroll = top.min(self.layout.max_scroll());
                }
            }
            Action::Pan(n) => {
                let m = self.layout.max_pan();
                self.pan = (self.pan + n * lines * i64::from(self.cell.0)).clamp(-m, m);
            }
            Action::Top => self.jump(0),
            Action::Page(p) => self.jump(p.saturating_sub(1)),
            Action::Bottom => {
                self.jumps.record(self.anchor());
                self.scroll = self.layout.max_scroll();
            }
            Action::Zoom(d) => {
                let f = match self.zoom {
                    Zoom::Width(f) => f,
                    Zoom::Page => self.layout.fit_page,
                };
                let g = (f + 0.1 * d as f32).clamp(0.1, self.layout.max_zoom);
                if d > 0 && g <= f {
                    let w = self.cfg.graphics.max_width;
                    self.msg = format!("これ以上拡大できません（graphics.max_width = {w} px）");
                }
                self.set_zoom(Zoom::Width(g));
            }
            Action::FitWidth => self.set_zoom(Zoom::Width(1.0)),
            Action::FitPage => self.set_zoom(Zoom::Page),
            Action::Dark => {
                self.dark = !self.dark;
                self.epoch += 1;
            }
            Action::Reload => self.reload(),
            Action::Back(n) => {
                if let Some(a) = self.jumps.back(self.anchor(), n) {
                    self.scroll = self.layout.scroll_to(a);
                }
            }
            Action::Forward(n) => {
                if let Some(a) = self.jumps.forward(n) {
                    self.scroll = self.layout.scroll_to(a);
                }
            }
            Action::Redraw => {
                self.epoch += 1;
                self.clear();
            }
            Action::Quit => {}
        }
    }

    fn scroll_by(&mut self, d: i64) {
        let s = i64::from(self.scroll) + d;
        self.scroll = s.clamp(0, i64::from(self.layout.max_scroll())) as u32;
    }

    fn anchor(&self) -> Anchor {
        self.layout.anchor(self.scroll)
    }

    /// ページの先頭へ移り、移る前の位置をジャンプ履歴に残す
    fn jump(&mut self, page: usize) {
        self.jumps.record(self.anchor());
        self.scroll = self.layout.scroll_to(Anchor { page, y_pt: 0.0 });
    }

    /// 拡大・縮小は少し待ってから、まとめて 1 回ラスタライズし直す
    fn set_zoom(&mut self, z: Zoom) {
        self.zoom = z;
        self.relayout_at = Some(Instant::now() + SETTLE);
    }

    /// 文字と画像の配置を消す。`ESC[2J` は画像のデータまで消すので使わない（NOTES.md の c0_kitty_probe）
    fn clear(&mut self) {
        term::write(&format!("{}\x1b[H\x1b[J", kitty::unplace_all()));
        self.placed.clear();
        self.dirty = true;
    }

    fn check_size(&mut self) {
        let Ok(s) = Size::now() else { return };
        if s == self.size {
            return;
        }
        self.size = s;
        if let Some(c) = s.cell() {
            self.cell = c;
        }
        // rex split の直後は仮の大きさから実際の大きさに変わる。落ち着くまで待ってから描き直す
        self.clear();
        self.todo.clear();
        self.relayout_at = Some(Instant::now() + SETTLE);
    }

    /// いまの大きさとズームでレイアウトし直す。ビューの上端（ページとページ内の位置）と、横の中央に見えている点を保つ
    fn relayout(&mut self) {
        let (a, old) = (self.anchor(), self.layout.scale);
        let (vw, vh) = view(self.size, self.cell);
        let max_w = self.cfg.graphics.max_width.max(100);
        self.layout = Layout::new(&self.doc.sizes, vw, vh, self.zoom, max_w);
        self.scroll = self.layout.scroll_to(a);
        let m = self.layout.max_pan();
        self.pan = ((self.pan as f32 * self.layout.scale / old) as i64).clamp(-m, m);
        self.relayout_at = None;
        self.dirty = true;
    }

    fn reload(&mut self) {
        match Doc::open(&self.path, true) {
            Ok(doc) => {
                self.doc = doc;
                self.epoch += 1;
                self.reloads += 1;
                self.relayout();
                self.msg = format!("再読み込み（{} 回目）", self.reloads);
            }
            Err(e) => self.msg = format!("再読み込みできません: {e:#}"),
        }
        self.dirty = true;
    }

    fn fresh(&self, p: usize) -> bool {
        match (self.imgs.get(&p), self.layout.pages.get(p)) {
            (Some(i), Some(b)) => i.epoch == self.epoch && (i.w, i.h) == (b.w, b.h),
            _ => false,
        }
    }

    fn draw(&mut self) {
        self.dirty = false;
        let mut out = String::new();
        // リサイズの直後（レイアウトがまだ前の大きさのもの）は画像を置かず、ステータスだけ描く
        let (vw, vh) = view(self.size, self.cell);
        if (self.layout.view_w, self.layout.view_h) == (vw, vh) {
            self.draw_pages(&mut out);
        }
        out += &self.status();
        term::write(&out);
    }

    fn draw_pages(&mut self, out: &mut String) {
        let vis = self.layout.visible(self.scroll, self.pan, self.cell);
        let shown: Vec<usize> = vis.iter().map(|v| v.page).collect();
        let budget = u64::from(self.cfg.graphics.budget_mb) * 1_000_000;
        let keep = self.layout.keep(&shown, budget, AHEAD);
        // 端末に置く量を上限以下に保つ: 範囲外の画像と、見えていない古い画像を消す（古いものは先読みで送り直す）
        let drop: Vec<usize> = self
            .imgs
            .keys()
            .copied()
            .filter(|p| !keep.contains(p) || (!shown.contains(p) && !self.fresh(*p)))
            .collect();
        for p in drop {
            self.imgs.remove(&p);
            *out += &kitty::delete(kitty::id(p));
        }
        for p in self.placed.iter().filter(|p| !shown.contains(p)) {
            *out += &kitty::unplace(kitty::id(*p));
        }
        // 見えているページで、まだ送っていないものと古いものを送ってから配置する（同じ ID は置き換わる）
        for &p in &shown {
            if !self.fresh(p) {
                match self.transmit(p) {
                    Ok(s) => *out += &s,
                    Err(e) => self.msg = format!("p.{} を描けません: {e:#}", p + 1),
                }
            }
        }
        for v in &vis {
            let Some(img) = self.imgs.get(&v.page) else {
                continue;
            };
            let mut v = *v;
            v.sw = v.sw.min(img.aw.saturating_sub(v.sx));
            v.sh = v.sh.min(img.ah.saturating_sub(v.sy));
            if v.sw > 0 && v.sh > 0 {
                *out += &kitty::place(&v);
            }
        }
        self.placed = shown;
        self.todo = keep.into_iter().filter(|p| !self.fresh(*p)).collect();
    }

    /// 入力がないときに、先読みを 1 枚だけ送る
    fn prefetch(&mut self) {
        while !self.todo.is_empty() {
            let p = self.todo.remove(0);
            if self.fresh(p) {
                continue;
            }
            match self.transmit(p) {
                Ok(s) => term::write(&s),
                Err(e) => {
                    self.msg = format!("p.{} を描けません: {e:#}", p + 1);
                    self.dirty = true;
                }
            }
            return;
        }
    }

    /// ラスタライズして、転送する APC を返す
    fn transmit(&mut self, p: usize) -> anyhow::Result<String> {
        let png = self.doc.render(p, self.layout.scale, self.dark)?;
        let id = kitty::id(p);
        let s = match &self.dir {
            Some(d) => {
                // 書きかけのファイルを端末に読ませないよう、別名で書いてから置き換える
                let (tmp, path) = (d.join(format!("{id}.tmp")), d.join(format!("{id}.png")));
                std::fs::write(&tmp, &png.data)?;
                std::fs::rename(&tmp, &path)?;
                kitty::transmit_file(id, &path)
            }
            None => kitty::transmit_direct(id, &png.data),
        };
        let b = self.layout.pages[p];
        let img = Img {
            epoch: self.epoch,
            w: b.w,
            h: b.h,
            aw: png.w,
            ah: png.h,
        };
        self.imgs.insert(p, img);
        Ok(s)
    }

    fn on_reply(&mut self, id: u32, msg: &str) {
        if msg == "OK" {
            return;
        }
        if !msg.starts_with("ENOENT") {
            // 描き直すと同じエラーが返り続けることがあるので、ステータスだけ書き直す
            self.msg = format!("画像 {id}: {msg}");
            term::write(&self.status());
            return;
        }
        // 端末に消されていた（Rex の画像の保存量の上限など）。次の描画で送り直す
        if self.imgs.remove(&(id as usize).wrapping_sub(1)).is_some() {
            self.lost += 1;
            if self.lost <= MAX_RESEND {
                self.dirty = true;
            } else {
                self.msg = "端末に画像を消され続けています（graphics.budget_mb か max_width を下げてください）".into();
                term::write(&self.status());
            }
        }
    }

    fn status(&self) -> String {
        let cur = self.layout.page_at(self.scroll + self.layout.view_h / 2) + 1;
        let zoom = match self.zoom {
            Zoom::Page => "全体".to_string(),
            Zoom::Width(f) if (f - 1.0).abs() < 0.001 => "幅合わせ".to_string(),
            Zoom::Width(f) => format!("{:.0}%", f * 100.0),
        };
        let dark = if self.dark { "  反転" } else { "" };
        let n = self.doc.sizes.len();
        let left = format!(" {}  p.{cur}/{n}  {zoom}{dark}  {}", self.name, self.msg);
        // 最下行の右端には書かない（幅を読み違えても画面がずれないように）
        let cols = (self.size.cols as usize).saturating_sub(1);
        let (right, rw) = term::fit(&self.keys.pending(), cols);
        let (left, lw) = term::fit(&left, cols.saturating_sub(rw + 1));
        let pad = " ".repeat(cols.saturating_sub(lw + rw));
        format!("\x1b[{};1H\x1b[2K{left}{pad}{right}", self.size.rows.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(s: &str) -> Vec<Action> {
        let mut k = Keys::default();
        s.chars().filter_map(|c| k.feed(c)).collect()
    }

    #[test]
    fn keymap_with_counts() {
        assert_eq!(
            feed("j5k\x04\x15 \x06\x02"),
            vec![
                Action::Lines(1),
                Action::Lines(-5),
                Action::Halves(1),
                Action::Halves(-1),
                Action::Screens(1),
                Action::Screens(1),
                Action::Screens(-1),
            ]
        );
        assert_eq!(feed("3J2K"), vec![Action::Pages(3), Action::Pages(-2)]);
        assert_eq!(feed("10j"), vec![Action::Lines(10)]);
        assert_eq!(
            feed("+3-=zirq"),
            vec![
                Action::Zoom(1),
                Action::Zoom(-3),
                Action::FitWidth,
                Action::FitPage,
                Action::Dark,
                Action::Reload,
                Action::Quit,
            ]
        );
        assert_eq!(
            feed("\x0f2\t\x0c\x03"),
            vec![
                Action::Back(1),
                Action::Forward(2),
                Action::Redraw,
                Action::Quit,
            ]
        );
    }

    #[test]
    fn g_prefix_and_goto_page() {
        assert_eq!(
            feed("ggG12G7gg"),
            vec![
                Action::Top,
                Action::Bottom,
                Action::Page(12),
                Action::Page(7)
            ]
        );
        // g のあとに別のキーなら何もせず、待ちを捨てる
        assert_eq!(feed("gjj"), vec![Action::Lines(1)]);
        // 0 だけでは数値プレフィックスにならない。Esc で数値を捨てる
        assert_eq!(feed("0j"), vec![Action::Lines(1)]);
        assert_eq!(feed("5\x1bj"), vec![Action::Lines(1)]);
    }

    #[test]
    fn pending_shows_count_and_g() {
        let mut k = Keys::default();
        k.feed('1');
        k.feed('2');
        k.feed('g');
        assert_eq!(k.pending(), "12g");
        assert_eq!(k.feed('g'), Some(Action::Page(12)));
        assert_eq!(k.pending(), "");
    }

    fn at(page: usize) -> Anchor {
        Anchor { page, y_pt: 0.0 }
    }

    #[test]
    fn jumps_go_back_and_forward() {
        let mut j = Jumps::default();
        assert_eq!(j.back(at(0), 1), None);
        j.record(at(1)); // 1 から G で 9 へ
        j.record(at(9)); // 9 から 5G で 5 へ
        assert_eq!(j.back(at(5), 1), Some(at(9)));
        assert_eq!(j.back(at(9), 1), Some(at(1)));
        assert_eq!(j.back(at(1), 1), None);
        assert_eq!(j.forward(1), Some(at(9)));
        assert_eq!(j.forward(1), Some(at(5)));
        assert_eq!(j.forward(1), None);
        // 戻った位置から新しく飛ぶと、先の履歴は捨てる
        j.back(at(5), 2);
        j.record(at(1));
        assert_eq!(j.forward(1), None);
        assert_eq!(j.back(at(3), 1), Some(at(1)));
    }
}

//! State, key map and main loop. Input, file watching and the socket run on their own threads and feed the
//! main loop through mpsc. Rasterizing happens on the main thread (a mupdf Document cannot cross threads).
//! Prefetching renders one page at a time while there is no input.
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use anyhow::Context;
use serde_json::{Value, json};

use crate::config::{Config, Transfer};
use crate::doc::{self, Doc, Hit, Mark, Rect};
use crate::ipc::{self, Call};
use crate::layout::{self, Anchor, Layout, Zoom};
use crate::rex::{self, Job, Rex};
use crate::term::{self, Event, Size};
use crate::{OpenArgs, kitty, synctex};

/// Pages to prefetch before and after the visible ones (upper bound per side; graphics.budget_mb sets the
/// actual number)
const AHEAD: usize = 2;
/// After zooming or resizing, wait this long and rasterize once for the whole burst
const SETTLE: Duration = Duration::from_millis(150);
/// How often to check the terminal size when nothing happens
const POLL: Duration = Duration::from_millis(100);
/// Most resends of images the terminal deleted between two key presses (stops an endless resend loop)
const MAX_RESEND: u32 = 10;
/// PNGs written for t=f that are kept. They are not deleted at once, so the terminal can finish reading
/// them; the oldest goes first
const FILES: usize = 16;
/// How long the forward search dot stays
const FLASH: Duration = Duration::from_secs(2);
/// Longest time between the two presses of a double-click
const DOUBLE: Duration = Duration::from_millis(500);

enum Msg {
    Input(Event),
    /// The PDF was rewritten (from the file watcher thread)
    Changed,
    /// A socket API request (from the socket thread). The result is sent back
    Call(Call, ipc::Reply),
    /// A failure to show on the status line (from the thread that waits for child processes)
    Note(String),
}

/// The result of a key press. A count prefix goes into n.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Lines(i64),
    Halves(i64),
    Screens(i64),
    Pages(i64),
    Pan(i64),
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
    /// Start typing a search query (true is backward, `?`)
    Prompt(bool),
    /// To the n-th next match (previous if negative)
    Next(i64),
    /// Hide the search highlights (Esc; `n` / `N` show them again)
    Unmark,
    /// Inverse search (`gs` / Enter)
    Inverse,
    /// Copy the selected text and clear the selection
    Yank,
    Quit,
}

/// The pending count prefix and `g`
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
            return match c {
                'g' => Some(Action::Page(count.unwrap_or(1))),
                's' => Some(Action::Inverse),
                _ => None,
            };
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
            '/' => Action::Prompt(false),
            '?' => Action::Prompt(true),
            'n' => Action::Next(n),
            'N' => Action::Next(-n),
            '\x0f' => Action::Back(n as usize),  // Ctrl-o
            '\t' => Action::Forward(n as usize), // Ctrl-i
            '\x0c' => Action::Redraw,            // Ctrl-l
            '\r' => Action::Inverse,
            'y' => Action::Yank,
            'q' | '\x03' => Action::Quit, // Ctrl-c
            '\x1b' if count.is_none() => Action::Unmark,
            _ => return None, // Esc in the middle of a key, etc.: drop what is pending
        })
    }

    /// The keys typed so far, for the status line (e.g. "12g")
    pub fn pending(&self) -> String {
        let n = self.count.map(|n| n.to_string()).unwrap_or_default();
        format!("{n}{}", if self.g { "g" } else { "" })
    }
}

/// Double-click detection. Remembers the time and position of the last left-button press
#[derive(Default)]
pub struct Clicks(Option<(Instant, u32, u32)>);

impl Clicks {
    /// A press at (x, y) at time t. It is a double-click if it comes within DOUBLE of the last press and
    /// within near pixels both ways (a third press starts counting again)
    pub fn press(&mut self, t: Instant, x: u32, y: u32, near: u32) -> bool {
        let double = self.0.is_some_and(|(t0, x0, y0)| {
            t.duration_since(t0) <= DOUBLE && x.abs_diff(x0) <= near && y.abs_diff(y0) <= near
        });
        self.0 = (!double).then_some((t, x, y));
        double
    }
}

/// Jump history (recorded by `G`, `gg`, `{N}G`, search and forward search)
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
            self.list.push(here); // so that Ctrl-i can come back here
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

/// The index of the match a search moves to, and whether it wrapped around an end. `tops` are the tops of
/// the matches (y in the strip, in document order). Counts n matches ahead (back if negative) from the
/// current match `cur`, or from the view top `from` if there is none. Without cur, the first match forward
/// is the first one below from, and the first one backward is the last one above. None if nothing matched
pub fn next_hit(tops: &[u32], cur: Option<usize>, from: u32, n: i64) -> Option<(usize, bool)> {
    let len = tops.len() as i64;
    let t = n + match cur {
        Some(c) => c as i64,
        None if n > 0 => tops.iter().position(|&y| y >= from).unwrap_or(tops.len()) as i64 - 1,
        None => tops.iter().rposition(|&y| y < from).map_or(0, |i| i + 1) as i64,
    };
    (len > 0).then(|| (t.rem_euclid(len) as usize, !(0..len).contains(&t)))
}

/// Search state. hits are in document order; cur is the index of the current match
#[derive(Default)]
struct Search {
    query: String,
    back: bool,
    hits: Vec<Hit>,
    cur: Option<usize>,
    /// Highlights hidden with Esc (the next n / N shows them again)
    hidden: bool,
}

/// A text selection: the text of the page where the drag started, the press point (pt), and
/// (rect, text) for each selected output line. Dropped if released with nothing selected
struct Sel {
    page: usize,
    text: doc::Text,
    from: (f32, f32),
    lines: Vec<(Rect, String)>,
    /// The button is held (moves after release do not reselect)
    held: bool,
}

/// An image sent to the terminal. It is stale if its epoch differs from the current one, or if the marks
/// drawn on it differ from what should be drawn now (App::marks). Only pages whose highlights changed go
/// stale, and the entry stays, so the terminal's images can be tracked. (w, h) is the PNG size in pixels
struct Img {
    epoch: u32,
    marks: Vec<(Rect, Mark)>,
    w: u32,
    h: u32,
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
    /// Horizontal pan (offset from the view center, px). Moves only when the page is wider than the view
    pan: i64,
    dark: bool,
    /// Bumped by reload, zoom changes, dark mode and Ctrl-L to make sent images stale
    epoch: u32,
    imgs: HashMap<usize, Img>,
    placed: Vec<usize>,
    /// Pages to prefetch (nearest first)
    todo: VecDeque<usize>,
    keys: Keys,
    jumps: Jumps,
    search: Search,
    /// The dot shown by forward search (page, square the dot is drawn in, time to remove it)
    sync: Option<(usize, Rect, Instant)>,
    clicks: Clicks,
    sel: Option<Sel>,
    /// Directory holding .synctex.gz (`open --synctex-dir`)
    synctex_dir: Option<PathBuf>,
    /// Some while a search query is being typed (backward, typed text)
    prompt: Option<(bool, String)>,
    /// The message on the status line. Err is a failure (reported to Rex with state=error)
    msg: Result<String, String>,
    reloads: u32,
    relayout_at: Option<Instant>,
    dirty: bool,
    /// Rewrite only the status line (do not place the images again)
    status_dirty: bool,
    /// Where PNGs go for t=f. None means t=d (sent inline as base64)
    dir: Option<PathBuf>,
    /// Pages whose PNG was written for t=f (oldest first, up to FILES)
    files: VecDeque<usize>,
    /// Images deleted by the terminal and resent since the last key press
    lost: u32,
    /// Given to the threads that wait for child processes
    tx: Sender<Msg>,
    /// Some when running inside Rex
    rex: Option<Rex>,
    /// The block that gets focus back after an inverse search (`--origin-block`, or the block that sent
    /// the latest forward search)
    origin: Option<String>,
}

/// Size in pixels of the area for images (everything but the status line at the bottom)
fn view(size: Size, cell: (u32, u32)) -> (u32, u32) {
    (size.cols * cell.0, size.rows.saturating_sub(1) * cell.1)
}

pub fn run(cfg: Config, o: OpenArgs) -> anyhow::Result<()> {
    let path = o.pdf.as_path();
    // Created before any thread starts, because it removes OSC7577_TOKEN from the environment
    let rex = Rex::new(path, o.synctex_dir.as_deref());
    let doc = Doc::open(path, false).with_context(|| path.display().to_string())?;
    let size = Size::now().context("cannot get the terminal size")?;
    let cell = size.cell().context(
        "the terminal does not report its size in pixels (run in a terminal with Kitty graphics)",
    )?;
    let file = match cfg.graphics.transfer {
        Transfer::File => true,
        Transfer::Direct => false,
        Transfer::Auto => rex.is_some(),
    };
    let zoom = Zoom::Width(1.0);
    let (vw, vh) = view(size, cell);
    let layout = Layout::new(&doc.sizes, vw, vh, zoom, cfg.graphics.max_width);
    let (tx, rx) = mpsc::channel();
    // Without a socket (say, a viewer for the same PDF is running) this still works as a viewer
    let server = ipc::serve(path, tx.clone(), Msg::Call);
    // When two forward calls in a row ran rex split twice, hand the forward search to the viewer started
    // first and exit (this block closes). Wait up to 1 s for that viewer to go from taking the lock to
    // creating its socket. If that cannot be confirmed (the directory fails the check, etc.), assume it is
    // not running
    if let (Err(_), Some(tex), Some(line)) = (&server, o.forward_tex.clone(), o.forward_line)
        && ipc::running(path, 20).unwrap_or(false)
    {
        let origin_block = o.origin_block;
        let call = ipc::Call::ForwardSearch {
            tex,
            line,
            col: 0,
            origin_block,
        };
        _ = ipc::request(path, &call); // failures show on the other viewer's status line
        return Ok(());
    }
    // The image directory is created only now, so that it is not left behind when handing off and exiting
    let dir = if file { Some(image_dir()?) } else { None };
    let msg = match &server {
        Ok(_) => Ok(String::new()),
        Err(e) => Err(format!("cannot accept forward search: {e:#}")),
    };
    let mut app = App {
        name: path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        path: path.to_path_buf(),
        dark: cfg.view.dark,
        scroll: layout.scroll_to(Anchor {
            page: o.page.saturating_sub(1),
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
        todo: VecDeque::new(),
        keys: Keys::default(),
        jumps: Jumps::default(),
        search: Search::default(),
        sync: None,
        clicks: Clicks::default(),
        sel: None,
        synctex_dir: o.synctex_dir,
        prompt: None,
        msg,
        reloads: 0,
        relayout_at: None,
        dirty: true,
        status_dirty: false,
        dir,
        files: VecDeque::new(),
        lost: 0,
        tx: tx.clone(),
        rex,
        origin: o.origin_block,
    };
    // Wait for it to finish (about 20 ms), so that even if q is pressed at once, this label cannot arrive
    // after the switch back to shell on exit
    if let Some(r) = &app.rex {
        let (what, mut c) = r.label_pdf(path);
        if let Err(e) = wait(what, &mut c) {
            app.msg = Err(e);
        }
    }
    // When forward started this viewer with rex split, do the forward search right after startup
    if let (Some(tex), Some(line)) = (&o.forward_tex, o.forward_line)
        && let Err(e) = app.forward(tex, line, 0)
    {
        app.msg = Err(format!("{e:#}"));
    }
    let guard = term::Guard::enter()?;
    term::spawn_reader(tx.clone(), Msg::Input);
    spawn_watcher(path.to_path_buf(), tx);
    app.main_loop(&rx);
    // Only reached when quitting with q (not when the terminal is lost), so the Rex record can be cleared
    let imgs = app.imgs.keys().map(|&p| kitty::delete(p));
    let bye: String = imgs.chain(app.rex.as_ref().map(Rex::bye)).collect();
    term::write(&bye);
    drop(guard);
    // Set the block label from tex:<PDF> back to shell. Do not wait (return to the shell at once even if
    // rex does not answer)
    if let Some(r) = &app.rex {
        let (_, mut c) = r.label_shell();
        let quiet = || Stdio::null();
        let _ = c.stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn();
    }
    if let Some(d) = &app.dir {
        let _ = std::fs::remove_dir_all(d);
    }
    Ok(())
}

/// The directory `rextexview-<uid>/<pid>` for PNGs passed with t=f. Created 0700 so other users cannot
/// read it
fn image_dir() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let base = ipc::private_dir()?;
    ipc::sweep(&base);
    let d = base.join(std::process::id().to_string());
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&d)
        .with_context(|| format!("cannot create {}", d.display()))?;
    Ok(d)
}

/// Run child processes (the inverse search command and `rex`) in order on another thread. The name in
/// (name, command) is used in messages. On failure (nonzero exit) stop there and report stderr; if one
/// does not finish in 10 s, kill it (`nvim --headless` does not exit when its command fails). Both are
/// reported on the status line. Standard output is not connected, so it cannot mess up the screen
fn spawn(cmds: Vec<Job>, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        for (what, mut c) in cmds {
            if let Err(e) = wait(what, &mut c) {
                let _ = tx.send(Msg::Note(e));
                return;
            }
        }
    });
}

/// Run a child process and wait for it to finish. Failures become a message (used by spawn and by the
/// rex split of forward)
pub fn wait(what: &str, c: &mut Command) -> Result<(), String> {
    let mut child = (c.stdin(Stdio::null()).stdout(Stdio::null()))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {what}: {e}"))?;
    for _ in 0..1000 {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => return Ok(()),
            Ok(Some(st)) => {
                let out = child.wait_with_output().map(|o| o.stderr);
                let err = String::from_utf8_lossy(&out.unwrap_or_default()).into_owned();
                return Err(format!("{what} failed ({st}): {}", err.trim()));
            }
            // Short sleeps, so the next rex block focus runs right after the inverse search command ends
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("cannot wait for {what}: {e}")),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(format!("stopped {what}: it did not finish in 10 s"))
}

/// Check the PDF's mtime and size every 250 ms. Report a change once it reads the same twice in a row
/// (so the PDF is not read while latexmk is still writing it; the reader also checks the trailing %%EOF)
fn spawn_watcher(path: PathBuf, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let stat = || doc::stamp(&path);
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
            let wait = if self.dirty || self.status_dirty || !self.todo.is_empty() {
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
            // Handle all queued input, then draw once (so key repeat does not make drawing fall behind)
            for m in first.into_iter().chain(rx.try_iter()) {
                if !self.handle(m) {
                    return;
                }
            }
            self.check_size();
            self.report();
            if self.sync.as_ref().is_some_and(|s| s.2 <= Instant::now()) {
                self.sync = None;
                self.dirty = true;
            }
            match self.relayout_at {
                Some(t) if t <= Instant::now() => self.relayout(),
                // Until things settle, do not prefetch at the old size and zoom
                Some(_) => self.todo.clear(),
                None => {}
            }
            if self.dirty {
                self.draw();
            } else {
                if std::mem::take(&mut self.status_dirty) {
                    term::write(&self.status());
                }
                self.prefetch();
            }
        }
    }

    /// Returns false to quit
    fn handle(&mut self, m: Msg) -> bool {
        match m {
            // If a forward search already reloaded it, do not read the same content again
            Msg::Changed if doc::stamp(&self.path) == self.doc.stamp => {}
            Msg::Changed => _ = self.reload(),
            Msg::Call(c, reply) => {
                let r = (self.call(c).map_err(|e| format!("{e:#}")))
                    .inspect_err(|e| self.msg = Err(e.clone()));
                let _ = reply.send(r);
                self.dirty = true;
            }
            Msg::Note(s) => {
                self.msg = Err(s);
                self.status_dirty = true;
            }
            // A single click clears the selection and reads the text of the pressed page, ready for a drag.
            // A double-click does an inverse search
            Msg::Input(Event::Press(x, y)) => {
                self.lost = 0;
                self.dirty |= self.sel.take().is_some_and(|s| !s.lines.is_empty());
                let at = self.layout.point(self.scroll, self.pan, x, y);
                if self.clicks.press(Instant::now(), x, y, self.cell.0) {
                    self.inverse(at);
                } else if let Some((page, x, y)) = at {
                    let text = self.doc.text(page).inspect_err(|e| {
                        self.msg = Err(format!("cannot read the text of p.{}: {e:#}", page + 1));
                        self.status_dirty = true;
                    });
                    self.sel = text.ok().map(|text| Sel {
                        page,
                        text,
                        from: (x, y),
                        lines: Vec::new(),
                        held: true,
                    });
                }
            }
            // Select only within the page where the drag started; outside it, stop at its edge
            Msg::Input(Event::Drag(x, y)) => {
                if let Some(s) = self.sel.as_mut().filter(|s| s.held) {
                    let to = self.layout.clamp(s.page, self.scroll, self.pan, x, y);
                    let lines = s.text.select(s.from, to);
                    self.dirty |= lines != s.lines;
                    s.lines = lines;
                }
            }
            Msg::Input(Event::Release) => {
                self.sel = self.sel.take().filter(|s| !s.lines.is_empty());
                self.sel.iter_mut().for_each(|s| s.held = false);
            }
            Msg::Input(Event::Key(c)) => {
                self.lost = 0;
                if self.prompt.is_some() {
                    self.edit(c);
                    return true;
                }
                self.msg = Ok(String::new());
                match self.keys.feed(c) {
                    Some(Action::Quit) => return false,
                    Some(Action::Prompt(back)) => {
                        self.prompt = Some((back, String::new()));
                        self.status_dirty = true;
                    }
                    // With no highlights or selection to hide, only the status line changes, as for an
                    // Esc that drops pending keys
                    Some(Action::Unmark)
                        if (self.search.hidden || self.search.hits.is_empty())
                            && self.sel.is_none() =>
                    {
                        self.status_dirty = true
                    }
                    Some(a) => {
                        self.act(a);
                        self.dirty = true;
                    }
                    // Pending keys only show on the status line
                    None => self.status_dirty = true,
                }
            }
            Msg::Input(Event::Wheel(d)) => {
                self.lost = 0;
                self.scroll_by(i64::from(d) * i64::from(self.cell.1));
                self.dirty = true;
            }
            // Place the images again when focus returns. If the terminal deleted them, ENOENT comes back
            // and they are resent
            Msg::Input(Event::Focus(gained)) => self.dirty |= gained,
            Msg::Input(Event::Kitty(page, msg)) => self.on_reply(page, &msg),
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
            Action::Pages(n) => self.scroll = self.layout.page_top(self.scroll, n),
            Action::Pan(n) => {
                let m = self.layout.max_pan();
                self.pan = (self.pan + n * lines * i64::from(self.cell.0)).clamp(-m, m);
            }
            Action::Page(p) => {
                let page = p.saturating_sub(1);
                self.jump(self.layout.scroll_to(Anchor { page, y_pt: 0.0 }));
            }
            Action::Bottom => self.jump(self.layout.max_scroll()),
            Action::Zoom(d) => {
                let f = self.zoom_f();
                let g = (f + 0.1 * d as f32).clamp(0.1, self.layout.max_zoom);
                if d > 0 && g <= f {
                    let w = self.cfg.graphics.max_width;
                    let s = format!("cannot zoom in further (graphics.max_width = {w} px)");
                    self.msg = Ok(s);
                }
                self.set_zoom(Zoom::Width(g));
            }
            Action::FitWidth => self.set_zoom(Zoom::Width(1.0)),
            Action::FitPage => self.set_zoom(Zoom::Page),
            Action::Dark => {
                self.dark = !self.dark;
                self.epoch += 1;
            }
            Action::Reload => _ = self.reload(),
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
            Action::Next(n) => self.next(n),
            Action::Unmark => (self.search.hidden, self.sel) = (true, None),
            Action::Yank => match self
                .sel
                .take()
                .map(|s| doc::join(s.lines.iter().map(|l| &*l.1)))
            {
                Some(c) if !c.is_empty() => {
                    term::write(&term::osc52(&c));
                    self.msg = Ok(format!("copied {} characters", c.chars().count()));
                }
                // Nothing selected (also when only white space was selected)
                _ => self.msg = Ok("nothing selected".into()),
            },
            Action::Inverse => {
                // At the shown search match if it is visible, otherwise at the center of the view
                let s = &self.search;
                let hit = s.cur.map(|i| &s.hits[i]);
                let at = match hit.filter(|h| !s.hidden && self.shown(h)) {
                    Some(h) => {
                        let r = h.rects[0];
                        Some((h.page, (r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0))
                    }
                    None => {
                        let (w, h) = (self.layout.view_w, self.layout.view_h);
                        self.layout.point(self.scroll, self.pan, w / 2, h / 2)
                    }
                };
                self.inverse(at);
            }
            Action::Prompt(_) | Action::Quit => {}
        }
    }

    /// Typing a search query. Rewrites only the status line; Enter searches. Esc, Ctrl-c and Backspace on
    /// an empty query cancel
    fn edit(&mut self, c: char) {
        let Some((back, q)) = &mut self.prompt else {
            return;
        };
        match c {
            '\r' | '\n' => {
                let (back, q) = (*back, std::mem::take(q));
                self.prompt = None;
                self.find(q, back);
                self.dirty = true;
            }
            '\x1b' | '\x03' => self.prompt = None,
            '\x7f' | '\x08' => {
                if q.pop().is_none() {
                    self.prompt = None;
                }
            }
            '\x15' => q.clear(), // Ctrl-u
            c if !c.is_control() => q.push(c),
            _ => {}
        }
        self.status_dirty = true;
    }

    /// Search all pages and move to the first match below the view top (with back, the last match above
    /// it). An empty q reuses the previous query
    fn find(&mut self, mut q: String, back: bool) {
        if q.is_empty() {
            q = std::mem::take(&mut self.search.query);
        }
        if q.is_empty() {
            return;
        }
        self.search = Search {
            hits: self.doc.search(&q),
            query: q,
            back,
            ..Search::default()
        };
        self.next(1);
    }

    /// Move n matches ahead (back if negative) and record it in the jump history. Counts from the current
    /// match if it is visible, otherwise from the view top. Does not scroll if the match is already visible
    fn next(&mut self, n: i64) {
        let s = &self.search;
        let cur = s.cur.filter(|&i| self.shown(&s.hits[i]));
        let tops: Vec<u32> = s
            .hits
            .iter()
            .map(|h| self.layout.span(h.page, &h.rects[0]).0)
            .collect();
        let n = if s.back { -n } else { n };
        let Some((i, wrapped)) = next_hit(&tops, cur, self.scroll, n) else {
            if !s.query.is_empty() {
                self.msg = Ok(format!("not found: {}", s.query));
            }
            return;
        };
        let (page, r) = (s.hits[i].page, s.hits[i].rects[0]);
        self.search.cur = Some(i);
        self.search.hidden = false;
        self.reveal(page, &r);
        if wrapped {
            self.msg = Ok(if n < 0 {
                "wrapped from top to bottom"
            } else {
                "wrapped from bottom to top"
            }
            .into());
        }
    }

    /// Whether any part of the match (its first rect) is visible in the view
    fn shown(&self, h: &Hit) -> bool {
        let (top, bot) = self.layout.span(h.page, &h.rects[0]);
        top < self.scroll + self.layout.view_h && bot > self.scroll
    }

    /// Scroll so that rect r on page page is visible (Layout::reveal), and record a jump if it scrolled
    fn reveal(&mut self, page: usize, r: &Rect) {
        let (scroll, pan) = self.layout.reveal(self.scroll, self.pan, page, r);
        if scroll != self.scroll {
            self.jump(scroll);
        }
        self.pan = pan;
    }

    /// Highlights to draw on page p: search matches light, the current match dark, the text selection,
    /// and the forward search dot
    fn marks(&self, p: usize) -> Vec<(Rect, Mark)> {
        let s = &self.search;
        let i0 = s.hits.partition_point(|h| h.page < p);
        let i1 = s.hits.partition_point(|h| h.page <= p);
        let tint = |i| if s.cur == Some(i) { doc::CUR } else { doc::HIT };
        let sel = self.sel.iter().filter(|s| s.page == p);
        let sync = self.sync.iter().filter(|f| f.0 == p);
        (i0..i1)
            .filter(|_| !s.hidden) // not drawn while hidden with Esc
            .flat_map(|i| s.hits[i].rects.iter().map(move |&r| (r, tint(i))))
            .chain(sel.flat_map(|s| s.lines.iter().map(|l| (l.0, doc::SEL))))
            .chain(sync.map(|f| (f.1, Mark::Dot)))
            .collect()
    }

    /// Forward search: show a dot at line line of the .tex for FLASH, and scroll to it if it is not visible
    fn forward(&mut self, tex: &str, line: u32, col: u32) -> anyhow::Result<Value> {
        // Right after a compile, read the new PDF without waiting for the file watcher to settle
        // (SyncTeX already returns positions in the new PDF)
        if doc::stamp(&self.path) != self.doc.stamp {
            _ = self.reload();
        }
        let all = synctex::view(tex, line, col, &self.path, self.synctex_dir.as_deref())?;
        let sizes = &self.doc.sizes;
        let (page, rects, x) = synctex::pick(&all, |p| sizes.get(p).map_or(0.0, |s| s.1))
            .filter(|(p, ..)| *p < sizes.len())
            .with_context(|| format!("no SyncTeX result for {tex}:{line}"))?;
        let m = self.doc.synctex_matrix(page);
        let dot = layout::from_synctex(layout::dot(rects[0], x), &m);
        let boxes: Vec<[f32; 4]> = rects
            .into_iter()
            .map(|r| layout::from_synctex(r, &m))
            .map(|r| [r.x0, r.y0, r.x1, r.y1])
            .collect();
        self.reveal(page, &dot);
        self.sync = Some((page, dot, Instant::now() + FLASH));
        let point = [(dot.x0 + dot.x1) / 2.0, (dot.y0 + dot.y1) / 2.0];
        Ok(json!({ "page": page + 1, "point": point, "rects": boxes }))
    }

    /// Inverse search: have inverse.command open the .tex line at (page, x, y) (pt) in the editor, then
    /// give focus back to the origin block. None is outside any page
    fn inverse(&mut self, at: Option<(usize, f32, f32)>) {
        self.status_dirty = true;
        let Some((page, x, y)) = at else {
            self.msg = Ok("outside the page".into());
            return;
        };
        let (x, y) = layout::to_synctex(x, y, &self.doc.synctex_matrix(page));
        match synctex::edit(page, x, y, &self.path, self.synctex_dir.as_deref()) {
            Ok((file, line)) => {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                self.msg = Ok(format!("inverse: {name}:{line}"));
                // Pass the .tex path and line as positional parameters $1 and $2 (the shell does not
                // parse the path; see Inverse::script)
                let mut sh = Command::new("sh");
                sh.args(["-c", &self.cfg.inverse.script(), "rextexview"]);
                sh.arg(&file).arg(line.to_string());
                let mut cmds = vec![("inverse.command", sh)];
                if let (Some(_), Some(o)) = (&self.rex, &self.origin) {
                    cmds.push(rex::focus(o));
                }
                spawn(cmds, self.tx.clone());
            }
            Err(e) => self.msg = Err(format!("inverse: {e:#}")),
        }
    }

    /// Carry out a socket API request
    fn call(&mut self, c: Call) -> anyhow::Result<Value> {
        let n = self.doc.sizes.len();
        Ok(match c {
            Call::Info {} => {
                let dir = self.synctex_dir.as_deref();
                json!({
                    "pdf": std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone()).to_string_lossy(),
                    "page": self.page() + 1,
                    "pages": n,
                    "zoom": self.zoom_f(),
                    "dark": self.dark,
                    "block_id": self.rex.as_ref().map(|r| &r.block),
                    "origin_block": self.origin,
                    "synctex": synctex::available(&self.path, dir),
                })
            }
            Call::GotoPage { page } => {
                self.act(Action::Page(page));
                json!({ "page": page.clamp(1, n) })
            }
            Call::ForwardSearch {
                tex,
                line,
                col,
                origin_block,
            } => {
                // Clear the previous message, as a key press does (no old failure left after a
                // successful forward)
                self.msg = Ok(String::new());
                // The sender's block gets focus back after an inverse search (the newer one wins over
                // --origin-block)
                self.origin = origin_block.or(self.origin.take());
                let v = self.forward(&tex, line, col)?;
                // When started with rex split, split decides the focus (the forward right after startup
                // does not come through here)
                if let Some(r) = self.rex.as_ref().filter(|_| self.cfg.forward.focus_viewer) {
                    spawn(vec![rex::focus(&r.block)], self.tx.clone());
                }
                v
            }
            Call::Search { query, backward } => {
                self.find(query, backward);
                let s = &self.search;
                let cur = s.cur.map(|i| (i + 1, s.hits[i].page + 1));
                json!({ "matches": s.hits.len(), "current": cur.map(|c| c.0), "page": cur.map(|c| c.1) })
            }
            Call::Reload {} => {
                self.reload()?;
                json!({})
            }
        })
    }

    /// Tell Rex the state (OSC 7501) and the command that reopens the viewer after a restart (OSC 7577).
    /// Rex::report decides whether to send
    fn report(&mut self) {
        let Some(_) = &self.rex else { return };
        let page = self.page() + 1;
        let e = self
            .msg
            .as_ref()
            .err()
            .map_or(String::new(), |e| format!(": {e}"));
        let msg = format!("{} p.{page}/{}{e}", self.name, self.doc.sizes.len());
        let err = self.msg.is_err();
        if let Some(s) = self.rex.as_mut().and_then(|r| r.report(&msg, err, page)) {
            term::write(&s);
        }
    }

    /// The current page (the page at the vertical center of the view, 0-based)
    fn page(&self) -> usize {
        self.layout.page_at(self.scroll + self.layout.view_h / 2)
    }

    /// Zoom factor, with fit width as 1
    fn zoom_f(&self) -> f32 {
        match self.zoom {
            Zoom::Width(f) => f,
            Zoom::Page => self.layout.fit_page,
        }
    }

    fn scroll_by(&mut self, d: i64) {
        let s = i64::from(self.scroll) + d;
        self.scroll = s.clamp(0, i64::from(self.layout.max_scroll())) as u32;
    }

    fn anchor(&self) -> Anchor {
        self.layout.anchor(self.scroll)
    }

    /// Scroll to to, recording the position before the move in the jump history
    fn jump(&mut self, to: u32) {
        self.jumps.record(self.anchor());
        self.scroll = to;
    }

    /// Zooming waits a little, then rasterizes again once for the whole burst
    fn set_zoom(&mut self, z: Zoom) {
        self.zoom = z;
        self.relayout_at = Some(Instant::now() + SETTLE);
    }

    /// Clear the text and the image placements (the image data stays)
    fn clear(&mut self) {
        term::write(&format!("{}{}", kitty::unplace_all(), term::CLEAR));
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
        // Right after rex split the size changes from a provisional one to the real one. Wait for it to
        // settle before drawing again
        self.clear();
        self.relayout_at = Some(Instant::now() + SETTLE);
    }

    /// Lay out again for the current size and zoom. Keeps the view top (page and position in it) and the
    /// point shown at the horizontal center
    fn relayout(&mut self) {
        let (a, old) = (self.anchor(), self.layout.scale);
        let (vw, vh) = view(self.size, self.cell);
        let max_w = self.cfg.graphics.max_width;
        self.layout = Layout::new(&self.doc.sizes, vw, vh, self.zoom, max_w);
        self.scroll = self.layout.scroll_to(a);
        let m = self.layout.max_pan();
        self.pan = ((self.pan as f32 * self.layout.scale / old) as i64).clamp(-m, m);
        if self.layout.scale != old {
            self.epoch += 1;
        }
        // A wider block lowers the zoom limit. Clamp so that the status line and the next +/- start from
        // the actual zoom
        if let Zoom::Width(f) = &mut self.zoom {
            *f = f.min(self.layout.max_zoom);
        }
        self.relayout_at = None;
        self.dirty = true;
    }

    fn reload(&mut self) -> anyhow::Result<()> {
        self.dirty = true;
        let doc = Doc::open(&self.path, true)
            .context("cannot reload")
            .inspect_err(|e| self.msg = Err(format!("{e:#}")))?;
        self.doc = doc;
        self.epoch += 1;
        self.sel = None; // the text moves
        // The matches move, so search again. The current match is lost
        if !self.search.query.is_empty() {
            self.search.hits = self.doc.search(&self.search.query);
            self.search.cur = None;
        }
        self.reloads += 1;
        self.relayout();
        self.msg = Ok(format!("reloaded (#{})", self.reloads));
        Ok(())
    }

    fn fresh(&self, p: usize) -> bool {
        matches!(self.imgs.get(&p), Some(i) if i.epoch == self.epoch && i.marks == self.marks(p))
    }

    fn draw(&mut self) {
        self.dirty = false;
        self.status_dirty = false;
        let mut out = String::new();
        // Right after a resize (the layout is still for the old size) place no images, only the status line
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
        // Keep what the terminal holds under the budget: delete images out of range and stale images that
        // are not visible (stale ones are resent by prefetching)
        let drop: Vec<usize> = self
            .imgs
            .keys()
            .copied()
            .filter(|p| !keep.contains(p) || (!shown.contains(p) && !self.fresh(*p)))
            .collect();
        for p in drop {
            self.imgs.remove(&p);
            *out += &kitty::delete(p);
        }
        for &p in self.placed.iter().filter(|p| !shown.contains(p)) {
            *out += &kitty::unplace(p);
        }
        // Send visible pages that are unsent or stale, then place them (the same ID replaces the old image)
        for &p in &shown {
            if !self.fresh(p) {
                match self.transmit(p) {
                    Ok(s) => *out += &s,
                    Err(e) => self.msg = Err(format!("cannot draw p.{}: {e:#}", p + 1)),
                }
            }
        }
        for mut v in vis {
            let Some(img) = self.imgs.get(&v.page) else {
                continue;
            };
            v.sw = v.sw.min(img.w.saturating_sub(v.sx));
            v.sh = v.sh.min(img.h.saturating_sub(v.sy));
            if v.sw > 0 && v.sh > 0 {
                *out += &kitty::place(&v);
            }
        }
        self.placed = shown;
        self.todo = keep.into_iter().filter(|p| !self.fresh(*p)).collect();
    }

    /// While there is no input, send one prefetched page
    fn prefetch(&mut self) {
        let Some(p) = self.todo.pop_front() else {
            return;
        };
        match self.transmit(p) {
            Ok(s) => term::write(&s),
            // A full redraw would prefetch the same page again and keep failing, so rewrite only the
            // status line
            Err(e) => {
                self.msg = Err(format!("cannot draw p.{}: {e:#}", p + 1));
                self.status_dirty = true;
            }
        }
    }

    /// Rasterize and return the APC that transmits the image
    fn transmit(&mut self, p: usize) -> anyhow::Result<String> {
        let marks = self.marks(p);
        let png = self.doc.render(p, self.layout.scale, self.dark, &marks)?;
        let s = match &self.dir {
            Some(d) => {
                // Write under another name and rename, so the terminal never reads a half-written file
                let (tmp, path) = (d.join(format!("{p}.tmp")), d.join(format!("{p}.png")));
                std::fs::write(&tmp, &png.data)?;
                std::fs::rename(&tmp, &path)?;
                self.files.retain(|&q| q != p);
                self.files.push_back(p);
                if self.files.len() > FILES
                    && let Some(old) = self.files.pop_front()
                {
                    let _ = std::fs::remove_file(d.join(format!("{old}.png")));
                }
                kitty::transmit_file(p, &path)
            }
            None => kitty::transmit_direct(p, &png.data),
        };
        let img = Img {
            epoch: self.epoch,
            marks,
            w: png.w,
            h: png.h,
        };
        self.imgs.insert(p, img);
        Ok(s)
    }

    fn on_reply(&mut self, page: usize, msg: &str) {
        if msg == "OK" {
            return;
        }
        if !msg.starts_with("ENOENT") {
            // A full redraw may keep getting the same error back, so rewrite only the status line
            self.msg = Err(format!("image of p.{}: {msg}", page + 1));
            self.status_dirty = true;
            return;
        }
        // The terminal deleted it (Rex's limit on stored images, etc.). Resend on the next draw
        if self.imgs.remove(&page).is_some() {
            self.lost += 1;
            if self.lost <= MAX_RESEND {
                self.dirty = true;
            } else {
                self.msg = Err(
                    "the terminal keeps deleting images (lower graphics.budget_mb or graphics.max_width)"
                        .into(),
                );
                self.status_dirty = true;
            }
        }
    }

    fn status(&self) -> String {
        let row = self.size.rows.max(1);
        // Never write the last column of the bottom row (so a misjudged width cannot scroll the screen)
        let cols = (self.size.cols as usize).saturating_sub(1);
        let slash = |back: bool| if back { '?' } else { '/' };
        if let Some((back, q)) = &self.prompt {
            // While typing, show only the query, with the cursor after it
            let (s, _) = term::fit(&format!("{}{q}", slash(*back)), cols);
            return format!("\x1b[{row};1H\x1b[2K{s}\x1b[?25h");
        }
        let cur = self.page() + 1;
        let zoom = match self.zoom {
            Zoom::Page => "fit page".to_string(),
            Zoom::Width(f) if (f - 1.0).abs() < 0.001 => "fit width".to_string(),
            Zoom::Width(f) => format!("{:.0}%", f * 100.0),
        };
        let dark = if self.dark { "  dark" } else { "" };
        let s = &self.search;
        let found = if s.hits.is_empty() || s.hidden {
            String::new()
        } else {
            let i = s.cur.map_or("-".to_string(), |i| (i + 1).to_string());
            format!("  {}{} {i}/{}", slash(s.back), s.query, s.hits.len())
        };
        let n = self.doc.sizes.len();
        let (Ok(msg) | Err(msg)) = &self.msg;
        let left = format!(" {}  p.{cur}/{n}  {zoom}{dark}{found}  {msg}", self.name);
        let (right, rw) = term::fit(&self.keys.pending(), cols);
        let (left, lw) = term::fit(&left, cols.saturating_sub(rw + 1));
        let pad = " ".repeat(cols.saturating_sub(lw + rw));
        format!("\x1b[?25l\x1b[{row};1H\x1b[2K{left}{pad}{right}")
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
            feed("+3-=ziryq"),
            vec![
                Action::Zoom(1),
                Action::Zoom(-3),
                Action::FitWidth,
                Action::FitPage,
                Action::Dark,
                Action::Reload,
                Action::Yank,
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
    fn search_keys() {
        assert_eq!(
            feed("/?n3nN2N"),
            vec![
                Action::Prompt(false),
                Action::Prompt(true),
                Action::Next(1),
                Action::Next(3),
                Action::Next(-1),
                Action::Next(-2),
            ]
        );
    }

    #[test]
    fn next_hit_starts_from_view_top_and_wraps() {
        // Tops of the matches (document order; two-column layouts can go back up)
        let tops = [100, 500, 300, 900];
        // Without a current match: the first below the top 400 (500) / the last above it (300)
        assert_eq!(next_hit(&tops, None, 400, 1), Some((1, false)));
        assert_eq!(next_hit(&tops, None, 400, -1), Some((2, false)));
        // A match exactly at the top counts as forward
        assert_eq!(next_hit(&tops, None, 500, 1), Some((1, false)));
        // With a count
        assert_eq!(next_hit(&tops, None, 400, 3), Some((3, false)));
        assert_eq!(next_hit(&tops, None, 400, -2), Some((1, false)));
        // Wrap when there is nothing below / above
        assert_eq!(next_hit(&tops, None, 950, 1), Some((0, true)));
        assert_eq!(next_hit(&tops, None, 50, -1), Some((3, true)));
        // From the current match, to the neighboring index; wrap at the ends
        assert_eq!(next_hit(&tops, Some(1), 0, 1), Some((2, false)));
        assert_eq!(next_hit(&tops, Some(3), 0, 1), Some((0, true)));
        assert_eq!(next_hit(&tops, Some(0), 0, -1), Some((3, true)));
        assert_eq!(next_hit(&tops, Some(2), 0, 6), Some((0, true)));
        // A single match comes back to itself; no matches gives None
        assert_eq!(next_hit(&[10], Some(0), 0, 1), Some((0, true)));
        assert_eq!(next_hit(&[], None, 0, 1), None);
    }

    #[test]
    fn g_prefix_and_goto_page() {
        assert_eq!(
            feed("ggG12G7gg"),
            vec![
                Action::Page(1),
                Action::Bottom,
                Action::Page(12),
                Action::Page(7)
            ]
        );
        // Another key after g does nothing and drops the pending g
        assert_eq!(feed("gjj"), vec![Action::Lines(1)]);
        // A lone 0 is not a count prefix. Esc drops the count
        assert_eq!(feed("0j"), vec![Action::Lines(1)]);
        assert_eq!(feed("5\x1bj"), vec![Action::Lines(1)]);
        assert_eq!(feed("g\x1bj"), vec![Action::Lines(1)]);
        // With nothing pending, Esc hides the search highlights
        assert_eq!(feed("\x1bj"), vec![Action::Unmark, Action::Lines(1)]);
        // gs and Enter are inverse search (the count prefix is dropped)
        assert_eq!(feed("gs\r3gs"), vec![Action::Inverse; 3]);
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

    #[test]
    fn double_click_needs_two_near_presses_in_time() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut c = Clicks::default();
        // Two presses within 0.5 s and within 16 px both ways are a double-click; a third starts over
        assert!(!c.press(t, 100, 100, 16));
        assert!(c.press(ms(400), 116, 84, 16));
        assert!(!c.press(ms(500), 100, 100, 16));
        assert!(c.press(ms(1000), 100, 100, 16));
        // A gap over 0.5 s, or a press too far away, counts as a new first press
        assert!(!c.press(ms(2000), 100, 100, 16));
        assert!(!c.press(ms(2501), 100, 100, 16));
        assert!(!c.press(ms(2600), 117, 100, 16));
        assert!(c.press(ms(2700), 117, 110, 16));
    }

    fn at(page: usize) -> Anchor {
        Anchor { page, y_pt: 0.0 }
    }

    #[test]
    fn jumps_go_back_and_forward() {
        let mut j = Jumps::default();
        assert_eq!(j.back(at(0), 1), None);
        j.record(at(1)); // G from 1 to 9
        j.record(at(9)); // 5G from 9 to 5
        assert_eq!(j.back(at(5), 1), Some(at(9)));
        assert_eq!(j.back(at(9), 1), Some(at(1)));
        assert_eq!(j.back(at(1), 1), None);
        assert_eq!(j.forward(1), Some(at(9)));
        assert_eq!(j.forward(1), Some(at(5)));
        assert_eq!(j.forward(1), None);
        // A new jump after going back drops the history ahead
        j.back(at(5), 2);
        j.record(at(1));
        assert_eq!(j.forward(1), None);
        assert_eq!(j.back(at(3), 1), Some(at(1)));
    }
}

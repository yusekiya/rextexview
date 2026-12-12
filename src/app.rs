//! 状態、キーマップ、メインループ。入力・ファイル監視・ソケットはスレッドに分け、mpsc でメインループに集める。
//! ラスタライズはメインスレッドで行う（mupdf の Document はスレッドをまたげない）。先読みは入力がないときに 1 枚ずつ。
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

/// 見えているページの前後に先読みする枚数（片側の上限。実際の枚数は graphics.budget_mb で決まる）
const AHEAD: usize = 2;
/// 拡大・縮小とリサイズのあと、再ラスタライズを待ってまとめる時間
const SETTLE: Duration = Duration::from_millis(150);
/// 何も起きないときに端末の大きさを確かめる間隔
const POLL: Duration = Duration::from_millis(100);
/// キー入力の間に、端末に消された画像を送り直す回数の上限（送り直しが止まらないときの歯止め）
const MAX_RESEND: u32 = 10;
/// t=f で書いた PNG を残しておく枚数。端末が読み終える前に消さないよう、すぐには消さずに古いものから消す
const FILES: usize = 16;
/// 順方向 SyncTeX の強調を出しておく時間
const FLASH: Duration = Duration::from_secs(2);
/// ダブルクリックの 2 回の押す間の上限
const DOUBLE: Duration = Duration::from_millis(500);

enum Msg {
    Input(Event),
    /// PDF が書き換わった（ファイル監視のスレッドから）
    Changed,
    /// ソケット API の要求（ソケットのスレッドから）。結果を送り返す
    Call(Call, ipc::Reply),
    /// ステータスに出す失敗の知らせ（子プロセスを待つスレッドから）
    Note(String),
}

/// キー操作の結果。数値プレフィックスは n に入る。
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
    /// 検索語の入力を始める（true は後方 `?`）
    Prompt(bool),
    /// n 個先（負なら前）の一致へ
    Next(i64),
    /// 検索の強調を隠す（Esc。`n` / `N` でまた出す）
    Unmark,
    /// 逆方向 SyncTeX（`gs` / Enter）
    Inverse,
    /// 選択した文章をコピーして、選択を消す
    Yank,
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
            _ => return None, // 入力途中の Esc など。待ちを捨てる
        })
    }

    /// ステータスに出す、入力途中のキー（例: "12g"）
    pub fn pending(&self) -> String {
        let n = self.count.map(|n| n.to_string()).unwrap_or_default();
        format!("{n}{}", if self.g { "g" } else { "" })
    }
}

/// ダブルクリックの判定。前に左ボタンを押した時刻と位置を覚える
#[derive(Default)]
pub struct Clicks(Option<(Instant, u32, u32)>);

impl Clicks {
    /// 時刻 t に (x, y) で押した。前に押してから DOUBLE 以内で、縦横とも near 画素以内ならダブルクリック（3 回目は 1 回目から数え直す）
    pub fn press(&mut self, t: Instant, x: u32, y: u32, near: u32) -> bool {
        let double = self.0.is_some_and(|(t0, x0, y0)| {
            t.duration_since(t0) <= DOUBLE && x.abs_diff(x0) <= near && y.abs_diff(y0) <= near
        });
        self.0 = (!double).then_some((t, x, y));
        double
    }
}

/// ジャンプ履歴（`G`・`gg`・`{N}G`・検索・順方向 SyncTeX で記録）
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

/// 検索で移る先の一致の番号と、端で折り返したか。`tops` は各一致の上端（帯の y、文書の順）。
/// いまの一致 `cur` があればそこから、なければビューの上端 `from` から数えて、n 個先（負なら前）。
/// cur がないとき、前方の 1 個目は from より下の最初、後方の 1 個目は上の最後。一致がなければ None
pub fn next_hit(tops: &[u32], cur: Option<usize>, from: u32, n: i64) -> Option<(usize, bool)> {
    let len = tops.len() as i64;
    let t = n + match cur {
        Some(c) => c as i64,
        None if n > 0 => tops.iter().position(|&y| y >= from).unwrap_or(tops.len()) as i64 - 1,
        None => tops.iter().rposition(|&y| y < from).map_or(0, |i| i + 1) as i64,
    };
    (len > 0).then(|| (t.rem_euclid(len) as usize, !(0..len).contains(&t)))
}

/// 検索の状態。hits は文書の順で、cur はいまの一致の番号
#[derive(Default)]
struct Search {
    query: String,
    back: bool,
    hits: Vec<Hit>,
    cur: Option<usize>,
    /// Esc で強調を隠している（次の n / N でまた出す）
    hidden: bool,
}

/// 文章の選択。ドラッグを始めたページの文字と押した点（pt）、選んだ出力行ごとの (矩形, 文字)。何も選ばずに離したら捨てる
struct Sel {
    page: usize,
    text: doc::Text,
    from: (f32, f32),
    lines: Vec<(Rect, String)>,
    /// ボタンを押している（離したあとの動きでは選び直さない）
    held: bool,
}

/// 端末に送った画像。epoch がいまのものと違うか、描いた強調 marks がいま描くべきもの（App::marks）と違えば古い。
/// 強調が変わったページだけが古くなり、エントリは残るので、端末の画像を追える。(w, h) は PNG の画素数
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
    /// 横移動（ビューの中央からのずれ, px）。ページがビューより広いときだけ動く
    pan: i64,
    dark: bool,
    /// 再読み込み・倍率の変更・色反転・Ctrl-L で増やし、送った画像を古いものにする
    epoch: u32,
    imgs: HashMap<usize, Img>,
    placed: Vec<usize>,
    /// 先読みするページ（近い順）
    todo: VecDeque<usize>,
    keys: Keys,
    jumps: Jumps,
    search: Search,
    /// 順方向 SyncTeX で出している丸 (ページ, 丸を描く正方形, 消す時刻)
    sync: Option<(usize, Rect, Instant)>,
    clicks: Clicks,
    sel: Option<Sel>,
    /// .synctex.gz のあるディレクトリ（`open --synctex-dir`）
    synctex_dir: Option<PathBuf>,
    /// 検索語の入力中なら Some（後方か, 打った文字）
    prompt: Option<(bool, String)>,
    /// ステータスに出す知らせ。Err は失敗（Rex には state=error で知らせる）
    msg: Result<String, String>,
    reloads: u32,
    relayout_at: Option<Instant>,
    dirty: bool,
    /// ステータスの行だけを書き直す（画像は配置し直さない）
    status_dirty: bool,
    /// t=f のときの PNG の置き場所。None なら t=d（base64 で直送）
    dir: Option<PathBuf>,
    /// t=f で PNG を書いたページ（古い順、FILES 枚まで）
    files: VecDeque<usize>,
    /// 前のキー入力から、端末に消された画像を送り直した回数
    lost: u32,
    /// 子プロセスを待つスレッドに渡す
    tx: Sender<Msg>,
    /// Rex の中で動いていれば Some
    rex: Option<Rex>,
    /// 逆方向のあとでフォーカスを戻すブロック（`--origin-block` か、直前に forward を送ってきたブロック）
    origin: Option<String>,
}

/// 画像を置く範囲（最下行のステータスを除く）の画素数
fn view(size: Size, cell: (u32, u32)) -> (u32, u32) {
    (size.cols * cell.0, size.rows.saturating_sub(1) * cell.1)
}

pub fn run(cfg: Config, o: OpenArgs) -> anyhow::Result<()> {
    let path = o.pdf.as_path();
    // OSC7577_TOKEN を環境から消すので、スレッドを起こす前に作る
    let rex = Rex::new(path, o.synctex_dir.as_deref());
    let doc = Doc::open(path, false).with_context(|| path.display().to_string())?;
    let size = Size::now().context("端末の大きさを取れません")?;
    let cell = size.cell().context(
        "端末が画素サイズを返しません（Kitty graphics に対応した端末で実行してください）",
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
    // ソケットを作れなくても（同じ PDF のビューワが動いているなど）、ビューワとしては動く
    let server = ipc::serve(path, tx.clone(), Msg::Call);
    // forward が続いて rex split が 2 回走ったときは、先に起動したビューワに順方向を頼んで終わる（このブロックは閉じる）。
    // 先のビューワがロックを取ってからソケットを作るまでを、1 秒まで待つ。確かめられなければ（置き場所が check を通らないなど）動いていないとみなす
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
        _ = ipc::request(path, &call); // 失敗は先のビューワのステータスに出る
        return Ok(());
    }
    // 画像の置き場所は、先のビューワに頼んで終わるときに残らないよう、そのあとで作る
    let dir = if file { Some(image_dir()?) } else { None };
    let msg = match &server {
        Ok(_) => Ok(String::new()),
        Err(e) => Err(format!("順方向検索を受けられません: {e:#}")),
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
    // 終わるのを待つ（すぐ q を押されても、終了時の shell への付け替えより後に着かないように。約 20 ms）
    if let Some(r) = &app.rex {
        let (what, mut c) = r.label_pdf(path);
        if let Err(e) = wait(what, &mut c) {
            app.msg = Err(e);
        }
    }
    // forward が rex split で起動したときは、起動した直後に順方向をする
    if let (Some(tex), Some(line)) = (&o.forward_tex, o.forward_line)
        && let Err(e) = app.forward(tex, line, 0)
    {
        app.msg = Err(format!("{e:#}"));
    }
    let guard = term::Guard::enter()?;
    term::spawn_reader(tx.clone(), Msg::Input);
    spawn_watcher(path.to_path_buf(), tx);
    app.main_loop(&rx);
    // ここに来るのは q で終わるときだけ（端末を失ったときは来ない）なので、Rex の記録を消してよい
    let imgs = app.imgs.keys().map(|&p| kitty::delete(p));
    let bye: String = imgs.chain(app.rex.as_ref().map(Rex::bye)).collect();
    term::write(&bye);
    drop(guard);
    // ブロックのラベルを tex:<PDF> から shell に戻す。待たない（rex が応えなくても、すぐシェルに戻る）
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

/// t=f で渡す PNG の置き場所 `rextexview-<uid>/<pid>`。ほかのユーザーから読めないように 0700 で作る
fn image_dir() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let base = ipc::private_dir()?;
    ipc::sweep(&base);
    let d = base.join(std::process::id().to_string());
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&d)
        .with_context(|| format!("{} を作れません", d.display()))?;
    Ok(d)
}

/// 子プロセス（逆方向のコマンドと `rex`）を別のスレッドで順に実行する。(名前, コマンド) の名前は知らせの文に使う。
/// 失敗（0 以外の終了）したらそこで止めて stderr を、10 秒で終わらなければ止めて（`nvim --headless` はコマンドが失敗すると終わらない）、
/// ステータスで知らせる。画面を崩さないよう、標準出力はつながない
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

/// 子プロセスを実行して終わるのを待つ。失敗は知らせる文にする（spawn と、forward の rex split）
pub fn wait(what: &str, c: &mut Command) -> Result<(), String> {
    let mut child = (c.stdin(Stdio::null()).stdout(Stdio::null()))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{what}を実行できません: {e}"))?;
    for _ in 0..1000 {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => return Ok(()),
            Ok(Some(st)) => {
                let out = child.wait_with_output().map(|o| o.stderr);
                let err = String::from_utf8_lossy(&out.unwrap_or_default()).into_owned();
                return Err(format!("{what}が失敗しました（{st}）: {}", err.trim()));
            }
            // 逆方向のコマンドが終わったら、すぐ次の rex block focus に移れるように短く待つ
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("{what}を待てません: {e}")),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(format!("{what}が 10 秒で終わらないので止めました"))
}

/// PDF の mtime と大きさを 250 ms ごとに見る。変わったあと 2 回続けて同じになったら知らせる
/// （latexmk が書き込んでいる途中で読まないため。読んだ側でも末尾の %%EOF を確かめる）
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
            // 溜まった入力をまとめて処理してから 1 回だけ描く（キーリピートで描画が遅れないように）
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
                // 落ち着くまでは、前の大きさと倍率で先読みしない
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

    /// false を返したら終了
    fn handle(&mut self, m: Msg) -> bool {
        match m {
            // 順方向の前に読み直していれば、同じ内容をもう一度読まない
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
            // 1 回のクリックは選択を消し、ドラッグに備えて押したページの文字を読む。ダブルクリックは逆方向
            Msg::Input(Event::Press(x, y)) => {
                self.lost = 0;
                self.dirty |= self.sel.take().is_some_and(|s| !s.lines.is_empty());
                let at = self.layout.point(self.scroll, self.pan, x, y);
                if self.clicks.press(Instant::now(), x, y, self.cell.0) {
                    self.inverse(at);
                } else if let Some((page, x, y)) = at {
                    let text = self.doc.text(page).inspect_err(|e| {
                        self.msg = Err(format!("p.{} の文字を読めません: {e:#}", page + 1));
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
            // 選ぶのはドラッグを始めたページの中だけ。ページの外ではその端で止める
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
                    // 隠す強調も選択もなければ、入力途中のキーを捨てた Esc と同じくステータスだけ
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
                    // 入力途中のキーはステータスに出すだけ
                    None => self.status_dirty = true,
                }
            }
            Msg::Input(Event::Wheel(d)) => {
                self.lost = 0;
                self.scroll_by(i64::from(d) * i64::from(self.cell.1));
                self.dirty = true;
            }
            // フォーカスが戻ったら配置し直す。端末が画像を消していれば ENOENT が返り、送り直す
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
                    let s = format!("これ以上拡大できません（graphics.max_width = {w} px）");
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
                    self.msg = Ok(format!("コピーしました（{} 文字）", c.chars().count()));
                }
                // 選んでいない（空白だけを選んだときも）
                _ => self.msg = Ok("選択していません".into()),
            },
            Action::Inverse => {
                // 出している検索の一致が見えていればその位置、なければビューの中央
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

    /// 検索語の入力。ステータスだけを書き直し、Enter で検索する。Esc・Ctrl-c と、空での Backspace で中止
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

    /// 全ページを検索し、ビューの上端から最初の一致（back なら上の最後の一致）へ移る。q が空なら前の検索語を使う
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

    /// n 個先（負なら前）の一致へ移り、ジャンプ履歴に残す。いまの一致が見えていればその次から、
    /// 見えていなければビューの上端から数える。一致が見えていればスクロールしない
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
                self.msg = Ok(format!("見つかりません: {}", s.query));
            }
            return;
        };
        let (page, r) = (s.hits[i].page, s.hits[i].rects[0]);
        self.search.cur = Some(i);
        self.search.hidden = false;
        self.reveal(page, &r);
        if wrapped {
            self.msg = Ok(if n < 0 {
                "先頭から末尾へ折り返しました"
            } else {
                "末尾から先頭へ折り返しました"
            }
            .into());
        }
    }

    /// 一致（の 1 つ目の矩形）が少しでもビューに見えているか
    fn shown(&self, h: &Hit) -> bool {
        let (top, bot) = self.layout.span(h.page, &h.rects[0]);
        top < self.scroll + self.layout.view_h && bot > self.scroll
    }

    /// ページ page の矩形 r が見えるようにスクロールし（Layout::reveal）、スクロールしたらジャンプ履歴に残す
    fn reveal(&mut self, page: usize, r: &Rect) {
        let (scroll, pan) = self.layout.reveal(self.scroll, self.pan, page, r);
        if scroll != self.scroll {
            self.jump(scroll);
        }
        self.pan = pan;
    }

    /// ページ p に描く強調。検索の一致を淡く、いまの一致を濃く。文章の選択。順方向 SyncTeX の丸
    fn marks(&self, p: usize) -> Vec<(Rect, Mark)> {
        let s = &self.search;
        let i0 = s.hits.partition_point(|h| h.page < p);
        let i1 = s.hits.partition_point(|h| h.page <= p);
        let tint = |i| if s.cur == Some(i) { doc::CUR } else { doc::HIT };
        let sel = self.sel.iter().filter(|s| s.page == p);
        let sync = self.sync.iter().filter(|f| f.0 == p);
        (i0..i1)
            .filter(|_| !s.hidden) // Esc で隠しているときは描かない
            .flat_map(|i| s.hits[i].rects.iter().map(move |&r| (r, tint(i))))
            .chain(sel.flat_map(|s| s.lines.iter().map(|l| (l.0, doc::SEL))))
            .chain(sync.map(|f| (f.1, Mark::Dot)))
            .collect()
    }

    /// 順方向 SyncTeX: .tex の line 行の位置に FLASH の間だけ丸を出し、見えていなければスクロールする
    fn forward(&mut self, tex: &str, line: u32, col: u32) -> anyhow::Result<Value> {
        // コンパイルの直後は、ファイルの監視が落ち着くのを待たずに新しい PDF を読む（SyncTeX はもう新しい PDF の位置を返す）
        if doc::stamp(&self.path) != self.doc.stamp {
            _ = self.reload();
        }
        let all = synctex::view(tex, line, col, &self.path, self.synctex_dir.as_deref())?;
        let sizes = &self.doc.sizes;
        let (page, rects, x) = synctex::pick(&all, |p| sizes.get(p).map_or(0.0, |s| s.1))
            .filter(|(p, ..)| *p < sizes.len())
            .with_context(|| format!("SyncTeX の結果がありません: {tex}:{line}"))?;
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

    /// 逆方向 SyncTeX: (ページ, x, y)（pt）にある .tex の行を、inverse.command でエディタに開かせ、
    /// 起動元のブロックへフォーカスを戻す。None はページの外
    fn inverse(&mut self, at: Option<(usize, f32, f32)>) {
        self.status_dirty = true;
        let Some((page, x, y)) = at else {
            self.msg = Ok("ページの外です".into());
            return;
        };
        let (x, y) = layout::to_synctex(x, y, &self.doc.synctex_matrix(page));
        match synctex::edit(page, x, y, &self.path, self.synctex_dir.as_deref()) {
            Ok((file, line)) => {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                self.msg = Ok(format!("逆方向: {name}:{line}"));
                // .tex のパスと行は位置パラメータ $1 と $2 で渡す（パスをシェルに解釈させない。Inverse::script）
                let mut sh = Command::new("sh");
                sh.args(["-c", &self.cfg.inverse.script(), "rextexview"]);
                sh.arg(&file).arg(line.to_string());
                let mut cmds = vec![("逆方向のコマンド", sh)];
                if let (Some(_), Some(o)) = (&self.rex, &self.origin) {
                    cmds.push(rex::focus(o));
                }
                spawn(cmds, self.tx.clone());
            }
            Err(e) => self.msg = Err(format!("逆方向: {e:#}")),
        }
    }

    /// ソケット API の要求を実行する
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
                // キー入力と同じく前の知らせを消す（成功した forward のあとに前の失敗を残さない）
                self.msg = Ok(String::new());
                // 送り手のブロックを、逆方向のあとでフォーカスを戻す先にする（--origin-block より新しいほうを使う）
                self.origin = origin_block.or(self.origin.take());
                let v = self.forward(&tex, line, col)?;
                // rex split で起動したときは、split がフォーカスを決めている（起動直後の forward はここを通らない）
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

    /// Rex に状態（OSC 7501）と、再起動で開き直すコマンド（OSC 7577）を知らせる。送るかどうかは Rex::report が決める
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

    /// 現在ページ（ビューの縦の中央を含むページ、0 始まり）
    fn page(&self) -> usize {
        self.layout.page_at(self.scroll + self.layout.view_h / 2)
    }

    /// 幅合わせを 1 とした倍率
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

    /// スクロール位置 to へ移り、移る前の位置をジャンプ履歴に残す
    fn jump(&mut self, to: u32) {
        self.jumps.record(self.anchor());
        self.scroll = to;
    }

    /// 拡大・縮小は少し待ってから、まとめて 1 回ラスタライズし直す
    fn set_zoom(&mut self, z: Zoom) {
        self.zoom = z;
        self.relayout_at = Some(Instant::now() + SETTLE);
    }

    /// 文字と画像の配置を消す（画像のデータは残す）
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
        // rex split の直後は仮の大きさから実際の大きさに変わる。落ち着くまで待ってから描き直す
        self.clear();
        self.relayout_at = Some(Instant::now() + SETTLE);
    }

    /// いまの大きさとズームでレイアウトし直す。ビューの上端（ページとページ内の位置）と、横の中央に見えている点を保つ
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
        // ブロックが広がると拡大の上限が下がる。ステータスと次の +/- が、実際の倍率から始まるように
        if let Zoom::Width(f) = &mut self.zoom {
            *f = f.min(self.layout.max_zoom);
        }
        self.relayout_at = None;
        self.dirty = true;
    }

    fn reload(&mut self) -> anyhow::Result<()> {
        self.dirty = true;
        let doc = Doc::open(&self.path, true)
            .context("再読み込みできません")
            .inspect_err(|e| self.msg = Err(format!("{e:#}")))?;
        self.doc = doc;
        self.epoch += 1;
        self.sel = None; // 文字の位置が変わる
        // 一致の位置が変わるので検索し直す。いまの一致は分からなくなる
        if !self.search.query.is_empty() {
            self.search.hits = self.doc.search(&self.search.query);
            self.search.cur = None;
        }
        self.reloads += 1;
        self.relayout();
        self.msg = Ok(format!("再読み込み（{} 回目）", self.reloads));
        Ok(())
    }

    fn fresh(&self, p: usize) -> bool {
        matches!(self.imgs.get(&p), Some(i) if i.epoch == self.epoch && i.marks == self.marks(p))
    }

    fn draw(&mut self) {
        self.dirty = false;
        self.status_dirty = false;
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
            *out += &kitty::delete(p);
        }
        for &p in self.placed.iter().filter(|p| !shown.contains(p)) {
            *out += &kitty::unplace(p);
        }
        // 見えているページで、まだ送っていないものと古いものを送ってから配置する（同じ ID は置き換わる）
        for &p in &shown {
            if !self.fresh(p) {
                match self.transmit(p) {
                    Ok(s) => *out += &s,
                    Err(e) => self.msg = Err(format!("p.{} を描けません: {e:#}", p + 1)),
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

    /// 入力がないときに、先読みを 1 枚だけ送る
    fn prefetch(&mut self) {
        let Some(p) = self.todo.pop_front() else {
            return;
        };
        match self.transmit(p) {
            Ok(s) => term::write(&s),
            // 描き直すと同じページをまた先読みして失敗し続けるので、ステータスだけ書き直す
            Err(e) => {
                self.msg = Err(format!("p.{} を描けません: {e:#}", p + 1));
                self.status_dirty = true;
            }
        }
    }

    /// ラスタライズして、転送する APC を返す
    fn transmit(&mut self, p: usize) -> anyhow::Result<String> {
        let marks = self.marks(p);
        let png = self.doc.render(p, self.layout.scale, self.dark, &marks)?;
        let s = match &self.dir {
            Some(d) => {
                // 書きかけのファイルを端末に読ませないよう、別名で書いてから置き換える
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
            // 描き直すと同じエラーが返り続けることがあるので、ステータスだけ書き直す
            self.msg = Err(format!("p.{} の画像: {msg}", page + 1));
            self.status_dirty = true;
            return;
        }
        // 端末に消されていた（Rex の画像の保存量の上限など）。次の描画で送り直す
        if self.imgs.remove(&page).is_some() {
            self.lost += 1;
            if self.lost <= MAX_RESEND {
                self.dirty = true;
            } else {
                self.msg = Err("端末に画像を消され続けています（graphics.budget_mb か max_width を下げてください）".into());
                self.status_dirty = true;
            }
        }
    }

    fn status(&self) -> String {
        let row = self.size.rows.max(1);
        // 最下行の右端には書かない（幅を読み違えても画面がずれないように）
        let cols = (self.size.cols as usize).saturating_sub(1);
        let slash = |back: bool| if back { '?' } else { '/' };
        if let Some((back, q)) = &self.prompt {
            // 入力中は検索語だけを出し、その後ろにカーソルを見せる
            let (s, _) = term::fit(&format!("{}{q}", slash(*back)), cols);
            return format!("\x1b[{row};1H\x1b[2K{s}\x1b[?25h");
        }
        let cur = self.page() + 1;
        let zoom = match self.zoom {
            Zoom::Page => "全体".to_string(),
            Zoom::Width(f) if (f - 1.0).abs() < 0.001 => "幅合わせ".to_string(),
            Zoom::Width(f) => format!("{:.0}%", f * 100.0),
        };
        let dark = if self.dark { "  反転" } else { "" };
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
        // 一致の上端（文書の順。2 段組では上へ戻ることがある）
        let tops = [100, 500, 300, 900];
        // いまの一致がなければ、上端 400 より下の最初（500）/ 上の最後（300）
        assert_eq!(next_hit(&tops, None, 400, 1), Some((1, false)));
        assert_eq!(next_hit(&tops, None, 400, -1), Some((2, false)));
        // 上端ちょうどは前方に入れる
        assert_eq!(next_hit(&tops, None, 500, 1), Some((1, false)));
        // 回数つき
        assert_eq!(next_hit(&tops, None, 400, 3), Some((3, false)));
        assert_eq!(next_hit(&tops, None, 400, -2), Some((1, false)));
        // 下にも上にもなければ折り返す
        assert_eq!(next_hit(&tops, None, 950, 1), Some((0, true)));
        assert_eq!(next_hit(&tops, None, 50, -1), Some((3, true)));
        // いまの一致からは前後の番号へ。端で折り返す
        assert_eq!(next_hit(&tops, Some(1), 0, 1), Some((2, false)));
        assert_eq!(next_hit(&tops, Some(3), 0, 1), Some((0, true)));
        assert_eq!(next_hit(&tops, Some(0), 0, -1), Some((3, true)));
        assert_eq!(next_hit(&tops, Some(2), 0, 6), Some((0, true)));
        // 1 つだけなら自分に戻る。一致がなければ None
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
        // g のあとに別のキーなら何もせず、待ちを捨てる
        assert_eq!(feed("gjj"), vec![Action::Lines(1)]);
        // 0 だけでは数値プレフィックスにならない。Esc で数値を捨てる
        assert_eq!(feed("0j"), vec![Action::Lines(1)]);
        assert_eq!(feed("5\x1bj"), vec![Action::Lines(1)]);
        assert_eq!(feed("g\x1bj"), vec![Action::Lines(1)]);
        // 入力途中でなければ、Esc は検索の強調を隠す
        assert_eq!(feed("\x1bj"), vec![Action::Unmark, Action::Lines(1)]);
        // gs と Enter は逆方向 SyncTeX（数値プレフィックスは捨てる）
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
        // 0.5 秒以内に、縦横とも 16 px 以内で 2 回押すとダブルクリック。3 回目は数え直す
        assert!(!c.press(t, 100, 100, 16));
        assert!(c.press(ms(400), 116, 84, 16));
        assert!(!c.press(ms(500), 100, 100, 16));
        assert!(c.press(ms(1000), 100, 100, 16));
        // 間が 0.5 秒を超える、離れている、のどちらも 1 回目として数え直す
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

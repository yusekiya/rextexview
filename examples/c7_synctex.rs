//! Phase 0 検証 7: SyncTeX 座標と MuPDF 座標の対応。
//!
//! 報告モード（既定、端末に画像は出さない）: .tex の各行について
//!   1. `synctex view` で (Page, h, v, W, H) を得る
//!   2. MuPDF でその矩形 [h, v-H, h+W, v] にある文字を取り出し、ソースの行と比べる
//!      （CropBox があれば、MediaBox との差で補正した版も並べる）
//!   3. `synctex edit` で逆に引き、同じ行に戻るかを見る（矩形内の最初の文字の中心をクリックした想定）
//!   4. .tex を絶対パスで渡しても同じ結果になるかを見る（VimTeX は絶対パスを渡すため）
//!
//! 表示モード（--show）: ページを描き、矩形を黄色で強調する。j/k で行を移り、クリックで逆方向検索する。
//!
//! 実行例:
//!   sh tests/fixtures/build.sh
//!   cargo run --features mupdf --example c7_synctex -- tests/fixtures/ja.pdf --tex tests/fixtures/ja-body.tex
//!   cargo run --features mupdf --example c7_synctex -- tests/fixtures/revtex.pdf --show
#[path = "common/mod.rs"]
mod common;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, bail};
use mupdf::pdf::PdfDocument;
use mupdf::{Colorspace, ImageFormat, Matrix, Rect, TextPage, TextPageFlags};

use common::*;

#[derive(Debug, Clone, Copy, Default)]
struct View {
    page: i32,
    x: f32,
    y: f32,
    h: f32,
    v: f32,
    w: f32,
    hh: f32,
}

fn synctex_view(line: usize, tex: &str, pdf: &str) -> Vec<View> {
    let out = Command::new("synctex")
        .args(["view", "-i", &format!("{line}:0:{tex}"), "-o", pdf])
        .output();
    let Ok(out) = out else { return Vec::new() };
    let mut res = Vec::new();
    let mut cur: Option<View> = None;
    for l in String::from_utf8_lossy(&out.stdout).lines() {
        let Some((k, val)) = l.split_once(':') else {
            continue;
        };
        if k == "Output" {
            res.extend(cur.take());
            cur = Some(View::default());
            continue;
        }
        let Some(c) = cur.as_mut() else { continue };
        let f = val.trim().parse::<f32>().unwrap_or(0.0);
        match k {
            "Page" => c.page = f as i32,
            "x" => c.x = f,
            "y" => c.y = f,
            "h" => c.h = f,
            "v" => c.v = f,
            "W" => c.w = f,
            "H" => c.hh = f,
            _ => {}
        }
    }
    res.extend(cur);
    res
}

/// 最初の結果と同じページの矩形を、上から順に（重複を除いて）並べる。
/// `synctex view` は 1 行に複数の矩形を返すことがあり、その順番は上から順とは限らない。
fn page_boxes(all: &[View]) -> Vec<View> {
    let Some(first) = all.first() else {
        return Vec::new();
    };
    let mut v: Vec<View> = all
        .iter()
        .filter(|r| r.page == first.page)
        .copied()
        .collect();
    v.sort_by(|a, b| a.v.total_cmp(&b.v).then(a.h.total_cmp(&b.h)));
    v.dedup_by(|a, b| a.v == b.v && a.h == b.h && a.w == b.w && a.hh == b.hh);
    v
}

/// 提案する選び方（検証 7 の 2 回目で決めた案）。
/// TeX はページを出力した時点で読んでいた行の番号を、そのページの箱（本文全体、柱、ページ番号、表題）に付ける。
/// そのため、ある行の結果に前のページの箱が混ざり、しかも先頭に来ることがある。
/// 1. 幅か高さが 0 の結果と、ページの高さの半分より高い結果（ページ全体の箱）を除く。
/// 2. 残りのうち最後のページを選ぶ（混ざる箱は、内容のあるページより前のページにある）。
/// 3. そのページの矩形を上から順に並べる（重複は除く）。残りがなければ page_boxes に戻る。
fn pick_boxes(all: &[View], page_h: impl Fn(i32) -> f32) -> Vec<View> {
    let kept: Vec<View> = all
        .iter()
        .filter(|r| r.w > 0.0 && r.hh > 0.0 && r.hh <= page_h(r.page) / 2.0)
        .copied()
        .collect();
    let Some(last) = kept.iter().map(|r| r.page).max() else {
        return page_boxes(all);
    };
    let on_page: Vec<View> = kept.into_iter().filter(|r| r.page == last).collect();
    page_boxes(&on_page)
}

#[derive(Clone, Copy, PartialEq)]
enum Pick {
    Proposed,
    FirstPage,
    First,
}

impl Pick {
    fn next(self) -> Pick {
        match self {
            Pick::Proposed => Pick::FirstPage,
            Pick::FirstPage => Pick::First,
            Pick::First => Pick::Proposed,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Pick::Proposed => "提案（0 幅・ページ大を除き最後のページ）",
            Pick::FirstPage => "最初の結果と同じページの全部",
            Pick::First => "最初の結果だけ",
        }
    }

    fn boxes(self, all: &[View], pages: &[PageInfo]) -> Vec<View> {
        match self {
            Pick::Proposed => pick_boxes(all, |p| {
                pages
                    .get((p - 1) as usize)
                    .map_or(f32::MAX, |i| i.media[3] - i.media[1])
            }),
            Pick::FirstPage => page_boxes(all),
            Pick::First => all.first().copied().into_iter().collect(),
        }
    }
}

/// SyncTeX の矩形 [h, v-H, h+W, v] を (dx, dy) だけずらした MuPDF の Rect。
fn rect_of(v: &View, dx: f32, dy: f32) -> Rect {
    Rect {
        x0: v.h - dx,
        y0: v.v - v.hh - dy,
        x1: v.h + v.w - dx,
        y1: v.v - dy,
    }
}

fn synctex_edit(page: i32, x: f32, y: f32, pdf: &str) -> Option<(String, usize)> {
    let out = Command::new("synctex")
        .args(["edit", "-o", &format!("{page}:{x}:{y}:{pdf}")])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).into_owned();
    let input = s
        .lines()
        .find_map(|l| l.strip_prefix("Input:"))?
        .to_string();
    let line = s
        .lines()
        .find_map(|l| l.strip_prefix("Line:"))?
        .trim()
        .parse()
        .ok()?;
    Some((input, line))
}

/// ページの MuPDF 境界と、SyncTeX 座標から MuPDF 座標を引くための補正量 (dx, dy)。
struct PageInfo {
    bounds: Rect,
    media: [f32; 4],
    crop: Option<[f32; 4]>,
}

impl PageInfo {
    fn offset(&self) -> (f32, f32) {
        match self.crop {
            Some(c) => (c[0] - self.media[0], self.media[3] - c[3]),
            None => (0.0, 0.0),
        }
    }
}

fn pdf_box(doc: &PdfDocument, page: i32, key: &str) -> Option<[f32; 4]> {
    let obj = doc.find_page(page).ok()?.get_dict_inheritable(key).ok()??;
    let mut b = [0.0; 4];
    for (i, v) in b.iter_mut().enumerate() {
        *v = obj.get_array(i as i32).ok()??.as_float().ok()?;
    }
    Some(b)
}

fn text_in(tp: &TextPage, r: Rect) -> (String, Option<(f32, f32)>) {
    let mut s = String::new();
    let mut first = None;
    for b in tp.blocks() {
        for l in b.lines() {
            for c in l.chars() {
                let q = c.quad();
                let (cx, cy) = ((q.ul.x + q.lr.x) / 2.0, (q.ul.y + q.lr.y) / 2.0);
                if cx >= r.x0 && cx <= r.x1 && cy >= r.y0 && cy <= r.y1 {
                    if let Some(ch) = c.char() {
                        s.push(ch);
                    }
                    first.get_or_insert((cx, cy));
                }
            }
        }
    }
    (s, first)
}

/// 空白を除いた最長共通部分文字列の長さ。抽出文字列とソース行の一致の目安。
fn common_len(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().filter(|c| !c.is_whitespace()).collect();
    let b: Vec<char> = b.chars().filter(|c| !c.is_whitespace()).collect();
    let mut best = 0;
    let mut prev = vec![0usize; b.len() + 1];
    for ca in &a {
        let mut cur = vec![0usize; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            if ca == cb {
                cur[j + 1] = prev[j] + 1;
                best = best.max(cur[j + 1]);
            }
        }
        prev = cur;
    }
    best
}

fn matches(extracted: &str, source: &str) -> bool {
    let n = extracted.chars().filter(|c| !c.is_whitespace()).count();
    n > 0 && common_len(extracted, source) >= n.min(8)
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pdf = args
        .first()
        .context("使い方: c7_synctex <PDF> [--tex TEX] [--lines A-B] [--show] [--mouse-base 0|1]")?
        .clone();
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let tex = opt("--tex").unwrap_or_else(|| {
        Path::new(&pdf)
            .with_extension("tex")
            .to_string_lossy()
            .into_owned()
    });
    let src = std::fs::read_to_string(&tex).with_context(|| format!("{tex} を読めない"))?;
    let src_lines: Vec<&str> = src.lines().collect();
    let (from, to) = match opt("--lines") {
        Some(r) => {
            let (a, b) = r.split_once('-').context("--lines は A-B")?;
            (a.parse()?, b.parse()?)
        }
        None => (1, src_lines.len()),
    };
    let tex_abs = std::fs::canonicalize(&tex)?.to_string_lossy().into_owned();

    let doc = PdfDocument::open(pdf.as_str())?;
    let n = doc.page_count()?;
    let mut pages = Vec::new();
    for p in 0..n {
        let media = pdf_box(&doc, p, "MediaBox").unwrap_or_default();
        let crop = pdf_box(&doc, p, "CropBox").filter(|c| *c != media);
        pages.push(PageInfo {
            bounds: doc.load_page(p)?.bounds()?,
            media,
            crop,
        });
    }

    // 各行の forward 結果（すべての結果を持つ。先頭が synctex view の最初の結果）
    let mut items: Vec<(usize, Vec<View>)> = Vec::new();
    for line in from..=to.min(src_lines.len()) {
        let r = synctex_view(line, &tex, &pdf);
        if !r.is_empty() {
            items.push((line, r));
        }
    }
    if items.is_empty() {
        bail!(
            "synctex view が 1 件も結果を返しませんでした（{tex} と {pdf} の対応、.synctex.gz の有無を確認）"
        );
    }

    if args.iter().any(|a| a == "--show") {
        let base = opt("--mouse-base")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0); // Rex の SGR-Pixels は 0 始まり（検証 4）
        return show(&doc, &pdf, &src_lines, &pages, &items, base);
    }
    report(&doc, &pdf, &tex, &tex_abs, &src_lines, &pages, &items)
}

fn report(
    doc: &PdfDocument,
    pdf: &str,
    tex: &str,
    tex_abs: &str,
    src_lines: &[&str],
    pages: &[PageInfo],
    items: &[(usize, Vec<View>)],
) -> anyhow::Result<()> {
    println!("PDF: {pdf}  TeX: {tex}");
    for (i, p) in pages.iter().enumerate() {
        println!(
            "  p{}: MuPDF bounds {}  MediaBox {:?}  CropBox {:?}  補正 (dx,dy)={:?}",
            i + 1,
            p.bounds,
            p.media,
            p.crop,
            p.offset()
        );
    }
    let any_crop = pages.iter().any(|p| p.crop.is_some());
    println!(
        "\n{:>4} {:>2} {:>2} {:>2} {:>7} {:>7} {:>6} {:>5} | {:>6} {:>6} {:>3} | {:>4}{} {:>4} | 抽出した文字（最初の矩形 [h, v-H, h+W, v]）",
        "行",
        "件",
        "頁内",
        "p",
        "h",
        "v",
        "W",
        "H",
        "逆(点)",
        "逆(字)",
        "abs",
        "一致",
        if any_crop { " 補正後" } else { "" },
        "全部"
    );

    let (mut ok_fwd, mut ok_fwd_c, mut ok_pt, mut ok_ch, mut ok_abs) = (0, 0, 0, 0, 0);
    let (mut ok_all, mut multi, mut first_not_top) = (0, 0, 0);
    let (mut ok_prop, mut page_moved) = (0, 0);
    let mut cache: Vec<Option<TextPage>> = (0..pages.len()).map(|_| None).collect();
    for (line, all) in items {
        let (v, count) = (&all[0], all.len());
        let pi = (v.page - 1) as usize;
        let Some(info) = pages.get(pi) else { continue };
        if cache[pi].is_none() {
            cache[pi] = Some(
                doc.load_page(v.page - 1)?
                    .to_text_page(TextPageFlags::empty())?,
            );
        }
        let tp = cache[pi].as_ref().expect("cached");
        let source = src_lines.get(line - 1).copied().unwrap_or("");
        let raw = Rect {
            x0: v.h,
            y0: v.v - v.hh,
            x1: v.h + v.w,
            y1: v.v,
        };
        let (txt, first) = text_in(tp, raw);
        let m = matches(&txt, source);
        ok_fwd += usize::from(m);
        let (dx, dy) = info.offset();
        let (txt_c, first_c, m_c) = if info.crop.is_some() {
            let r = Rect {
                x0: raw.x0 - dx,
                y0: raw.y0 - dy,
                x1: raw.x1 - dx,
                y1: raw.y1 - dy,
            };
            let (t, f) = text_in(tp, r);
            let m = matches(&t, source);
            (t, f, m)
        } else {
            (txt.clone(), first, m)
        };
        ok_fwd_c += usize::from(m_c);

        // 同じページの矩形をすべて使った場合（上から順に文字をつなげて比べる）
        let boxes = page_boxes(all);
        let (bx, by) = if info.crop.is_some() {
            (dx, dy)
        } else {
            (0.0, 0.0)
        };
        let all_txt: String = boxes
            .iter()
            .map(|b| text_in(tp, rect_of(b, bx, by)).0)
            .collect();
        let m_all = matches(&all_txt, source);
        ok_all += usize::from(m_all);
        multi += usize::from(boxes.len() > 1);
        // 提案する選び方（ページが変わることがある）
        let prop = Pick::Proposed.boxes(all, pages);
        let pp = prop.first().map_or(v.page, |b| b.page);
        page_moved += usize::from(pp != v.page);
        let m_prop = if pp == v.page {
            let txt: String = prop
                .iter()
                .map(|b| text_in(tp, rect_of(b, bx, by)).0)
                .collect();
            matches(&txt, source)
        } else {
            let pinfo = &pages[(pp - 1) as usize];
            let (qx, qy) = if pinfo.crop.is_some() {
                pinfo.offset()
            } else {
                (0.0, 0.0)
            };
            let tp2 = doc
                .load_page(pp - 1)?
                .to_text_page(TextPageFlags::empty())?;
            let txt: String = prop
                .iter()
                .map(|b| text_in(&tp2, rect_of(b, qx, qy)).0)
                .collect();
            matches(&txt, source)
        };
        ok_prop += usize::from(m_prop);
        first_not_top += usize::from(boxes.len() > 1 && (boxes[0].v != v.v || boxes[0].h != v.h));

        // 逆方向 1: view が返した点 (x, y) から
        let back_pt = synctex_edit(v.page, v.x, v.y, pdf).map(|(_, l)| l);
        ok_pt += usize::from(back_pt == Some(*line));
        // 逆方向 2: 矩形内の最初の文字の中心（MuPDF 座標）を SyncTeX 座標に戻して
        let back_ch = first_c
            .and_then(|(cx, cy)| synctex_edit(v.page, cx + dx, cy + dy, pdf))
            .map(|(_, l)| l);
        ok_ch += usize::from(back_ch == Some(*line));
        // 絶対パスで渡しても同じか
        let abs_same = synctex_view(*line, tex_abs, pdf)
            .first()
            .is_some_and(|a| a.page == v.page && a.h == v.h && a.v == v.v);
        ok_abs += usize::from(abs_same);

        let show = |l: Option<usize>| l.map_or("-".to_string(), |l| l.to_string());
        let shown = if any_crop && info.crop.is_some() {
            &txt_c
        } else {
            &txt
        };
        println!(
            "{line:>4} {count:>2} {:>4} {:>2} {:>7.2} {:>7.2} {:>6.1} {:>5.1} | {:>6} {:>6} {:>3} | {:>4}{} {:>4} | {}",
            boxes.len(),
            v.page,
            v.h,
            v.v,
            v.w,
            v.hh,
            show(back_pt),
            show(back_ch),
            if abs_same { "同" } else { "違" },
            if m { "○" } else { "×" },
            if any_crop {
                format!(" {:>6}", if m_c { "○" } else { "×" })
            } else {
                String::new()
            },
            if m_all { "○" } else { "×" },
            fit(shown.trim(), 50)
        );
    }
    let n = items.len();
    println!("\n結果のあった行: {n}");
    println!(
        "順方向: 矩形内の文字がソース行と一致 {ok_fwd}/{n}{}",
        if any_crop {
            format!("（CropBox 補正後 {ok_fwd_c}/{n}）")
        } else {
            String::new()
        }
    );
    println!(
        "順方向（最初の結果と同じページの矩形をすべて使う）: 一致 {ok_all}/{n}{}",
        if any_crop {
            "（CropBox 補正後）"
        } else {
            ""
        }
    );
    println!(
        "  矩形が 2 件以上ある行 {multi}/{n}、そのうち最初の結果が一番上の矩形でない行 {first_not_top}"
    );
    println!(
        "順方向（提案: 幅か高さが 0 の結果とページ大の結果を除き、最後のページの矩形をすべて使う）: 一致 {ok_prop}/{n}、最初の結果とページが変わった行 {page_moved}"
    );
    println!(
        "逆方向: view の点から元の行に戻る {ok_pt}/{n}、矩形内の最初の文字から戻る {ok_ch}/{n}"
    );
    println!(".tex を絶対パスで渡しても同じ結果: {ok_abs}/{n}");
    println!(
        "（和文の段落ではソースの複数行が 1 出力行に流れ込むので、一致しない行が出ること自体は想定内）"
    );
    Ok(())
}

fn show(
    doc: &PdfDocument,
    pdf: &str,
    src_lines: &[&str],
    pages: &[PageInfo],
    items: &[(usize, Vec<View>)],
    base: u32,
) -> anyhow::Result<()> {
    let screen = Screen::enter()?;
    let rx = spawn_reader();
    let (cw, ch, _) = cell_size(&rx);
    out("\x1b[?1000h\x1b[?1006h\x1b[?1016h");
    let (mut idx, mut correct, mut msg) = (0usize, true, String::new());
    let mut pick = Pick::Proposed; // a で切り替える
    let mut cur = (
        1.0f32,
        Rect {
            x0: 0.0,
            y0: 0.0,
            x1: 0.0,
            y1: 0.0,
        },
        0i32,
    );
    let mut redraw = true;
    loop {
        let g = Geom::now();
        let (line, all) = (&items[idx].0, &items[idx].1);
        let line = *line;
        let boxes = pick.boxes(all, pages);
        // 表示するページと十字は、選んだ矩形の先頭（なければ最初の結果）に合わせる
        let v = boxes.first().copied().unwrap_or(all[0]);
        if redraw {
            let info = &pages[(v.page - 1) as usize];
            let page = doc.load_page(v.page - 1)?;
            let b = page.bounds()?;
            let (vw, vh) = (g.cols * cw, g.rows.saturating_sub(2) * ch);
            let scale = (vw as f32 / (b.x1 - b.x0)).min(vh as f32 / (b.y1 - b.y0));
            let mut pix = page.to_pixmap(
                &Matrix::new_scale(scale, scale),
                &Colorspace::device_rgb(),
                false,
                true,
            )?;
            let (dx, dy) = if correct { info.offset() } else { (0.0, 0.0) };
            let to_px = |x: f32, y: f32| {
                (
                    ((x - dx - b.x0) * scale) as i64,
                    ((y - dy - b.y0) * scale) as i64,
                )
            };
            let rects: Vec<(i64, i64, i64, i64)> = boxes
                .iter()
                .map(|r| {
                    let (x0, y0) = to_px(r.h, r.v - r.hh);
                    let (x1, y1) = to_px(r.h + r.w, r.v);
                    (x0, y0, x1, y1)
                })
                .collect();
            let (px, py) = to_px(v.x, v.y);
            mark(&mut pix, &rects, px, py);
            let mut png = Vec::new();
            pix.write_to(&mut png, ImageFormat::PNG)?;
            out(&format!("\x1b[H\x1b[J{}", delete_image(1)));
            out(&transmit_direct("a=T,i=1,f=100,C=1", 2, &png));
            cur = (scale, b, v.page);
            if msg.is_empty() {
                msg = format!(
                    "ソース {line}: {}",
                    src_lines.get(line - 1).unwrap_or(&"").trim()
                );
            }
            redraw = false;
        }
        line_at(
            g.rows - 2,
            &fit(
                &format!(
                    "行 {line}  p{} h={:.1} v={:.1} W={:.1} H={:.1}  矩形 {}（{}件中、a: {}）  CropBox 補正={}  j/k: 次/前の行  c: 補正切替  クリック: 逆方向  q: 終了",
                    v.page,
                    v.h,
                    v.v,
                    v.w,
                    v.hh,
                    boxes.len(),
                    all.len(),
                    pick.name(),
                    if correct { "あり" } else { "なし" }
                ),
                g.cols,
            ),
        );
        line_at(g.rows - 1, &fit(&msg, g.cols));

        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Ev::Key(b'q' | 3)) => break, // 3 = Ctrl-C
            Ok(Ev::Key(b'j')) => {
                idx = (idx + 1).min(items.len() - 1);
                msg.clear();
                redraw = true;
            }
            Ok(Ev::Key(b'k')) => {
                idx = idx.saturating_sub(1);
                msg.clear();
                redraw = true;
            }
            Ok(Ev::Key(b'c')) => {
                correct = !correct;
                redraw = true;
            }
            Ok(Ev::Key(b'a')) => {
                pick = pick.next();
                redraw = true;
            }
            Ok(Ev::Csi(s)) => {
                if let Some(m) = parse_sgr_mouse(&s)
                    && m.press
                    && m.button == 0
                {
                    let (scale, b, page) = cur;
                    let info = &pages[(page - 1) as usize];
                    let (dx, dy) = if correct { info.offset() } else { (0.0, 0.0) };
                    let x = m.x.saturating_sub(base) as f32 / scale + b.x0 + dx;
                    let y = m.y.saturating_sub(base) as f32 / scale + b.y0 + dy;
                    msg = match synctex_edit(page, x, y, pdf) {
                        Some((input, l)) => {
                            let text = std::fs::read_to_string(&input)
                                .ok()
                                .and_then(|s| s.lines().nth(l - 1).map(str::to_string))
                                .unwrap_or_default();
                            format!("クリック ({x:.1},{y:.1})bp → {input}:{l}  {}", text.trim())
                        }
                        None => format!("クリック ({x:.1},{y:.1})bp → synctex edit の結果なし"),
                    };
                }
            }
            _ => {}
        }
    }
    drop(screen);
    Ok(())
}

/// 矩形を黄色く塗って赤枠を付け、(px, py) に青い十字を描く。
fn mark(pix: &mut mupdf::Pixmap, rects: &[(i64, i64, i64, i64)], px: i64, py: i64) {
    let (w, h, n, stride) = (
        pix.width() as i64,
        pix.height() as i64,
        pix.n() as usize,
        pix.stride() as usize,
    );
    let s = pix.samples_mut();
    let mut put = |x: i64, y: i64, f: &dyn Fn(&mut [u8])| {
        if x >= 0 && y >= 0 && x < w && y < h {
            let i = y as usize * stride + x as usize * n;
            f(&mut s[i..i + 3]);
        }
    };
    for &(x0, y0, x1, y1) in rects {
        for y in y0..=y1 {
            for x in x0..=x1 {
                if x == x0 || x == x1 || y == y0 || y == y1 {
                    put(x, y, &|p| p.copy_from_slice(&[230, 0, 0]));
                } else {
                    put(x, y, &|p| {
                        p[0] = ((p[0] as u16 + 255) / 2) as u8;
                        p[1] = ((p[1] as u16 + 230) / 2) as u8;
                        p[2] /= 2;
                    });
                }
            }
        }
    }
    for d in -6..=6 {
        put(px + d, py, &|p| p.copy_from_slice(&[0, 60, 230]));
        put(px, py + d, &|p| p.copy_from_slice(&[0, 60, 230]));
    }
}

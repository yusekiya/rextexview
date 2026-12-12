//! MuPDF: 文書を開く、ページの大きさ、PNG へのラスタライズ（強調矩形、順方向の丸、色反転）、テキスト検索、文章の選択、
//! SyncTeX の座標の行列。
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, bail};
use mupdf::pdf::PdfDocument;
use mupdf::text_page::SearchHitResponse;
use mupdf::{Colorspace, IRect, ImageFormat, Matrix, Pixmap, Point, Quad, TextPageFlags};

use crate::layout;

pub use mupdf::Rect;

/// 矩形（pt）に描く強調。
/// Tint はその色を画素に掛ける（乗算）ので、白地はこの色に、黒い文字は黒のままになる。ダークモードでは反転して、補色の地に白い文字になる。
/// Dot は矩形に内接する半透明の赤い丸（順方向 SyncTeX）。色の反転のあとに描くので、ダークモードでも赤
#[derive(Clone, Copy, PartialEq)]
pub enum Mark {
    Tint([u8; 3]),
    Dot,
}
/// 検索の一致（淡い黄。反転すると紺）、いまの一致（濃い橙。反転すると青）
pub const HIT: Mark = Mark::Tint([255, 240, 120]);
pub const CUR: Mark = Mark::Tint([255, 140, 0]);
/// 文章の選択（淡い青。反転すると茶色）
pub const SEL: Mark = Mark::Tint([170, 210, 255]);
/// 丸の色と不透明度
const DOT_RGB: [u8; 3] = [255, 0, 0];
const DOT_ALPHA: f32 = 0.5;

pub struct Doc {
    doc: PdfDocument,
    /// 各ページの大きさ（pt）。MuPDF のページ境界（CropBox。回転も反映される）
    pub sizes: Vec<(f32, f32)>,
    /// 読み込んだときのファイルの更新時刻と大きさ
    pub stamp: Stamp,
}

/// ファイルの更新時刻と大きさ。書き換わったかを見るのに使う
pub type Stamp = Option<(Option<SystemTime>, u64)>;

pub fn stamp(path: &Path) -> Stamp {
    std::fs::metadata(path)
        .ok()
        .map(|m| (m.modified().ok(), m.len()))
}

/// ラスタライズした 1 ページ
pub struct Png {
    pub data: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// 検索の 1 つの一致。矩形は pt（ページの左上原点）で 1 つ以上。行をまたぐと複数になる
pub struct Hit {
    pub page: usize,
    pub rects: Vec<Rect>,
}

impl Doc {
    /// PDF をメモリに読んでから開く。開いたあとで latexmk が同じファイルを書き換えても、表示中の文書は壊れない。
    /// `strict` なら、末尾の `%%EOF` がない PDF（書き込みの途中）を開かない。
    pub fn open(path: &Path, strict: bool) -> anyhow::Result<Doc> {
        let stamp = stamp(path);
        let bytes = std::fs::read(path).context("読めません")?;
        if strict
            && !bytes[bytes.len().saturating_sub(1024)..]
                .windows(5)
                .any(|w| w == b"%%EOF")
        {
            bail!("PDF の書き込みが終わっていません");
        }
        let doc = PdfDocument::from_bytes(&bytes).context("開けません")?;
        let n = doc.page_count()?;
        if n == 0 {
            bail!("ページがありません");
        }
        let mut sizes = Vec::with_capacity(n as usize);
        for p in 0..n {
            let b = doc.load_page(p)?.bounds()?;
            sizes.push((b.x1 - b.x0, b.y1 - b.y0));
        }
        Ok(Doc { doc, sizes, stamp })
    }

    /// 倍率 `scale`（px / pt）でラスタライズし、PNG にする。`marks` の矩形（pt）を強調し、`dark` なら色を反転する
    pub fn render(
        &self,
        page: usize,
        scale: f32,
        dark: bool,
        marks: &[(Rect, Mark)],
    ) -> anyhow::Result<Png> {
        let m = Matrix::new_scale(scale, scale);
        let mut pix = self.doc.load_page(page as i32)?.to_pixmap(
            &m,
            &Colorspace::device_rgb(),
            false,
            true,
        )?;
        for &(r, k) in marks {
            if let Mark::Tint(c) = k {
                tint(&mut pix, r, &m, c);
            }
        }
        if dark {
            pix.invert()?;
        }
        for &(r, _) in marks.iter().filter(|k| k.1 == Mark::Dot) {
            dot(&mut pix, r, &m);
        }
        let mut data = Vec::new();
        pix.write_to(&mut data, ImageFormat::PNG)?;
        Ok(Png {
            data,
            w: pix.width(),
            h: pix.height(),
        })
    }

    /// 全ページを検索し、一致を文書の順（ページ順、ページの中は MuPDF の順）に返す。大文字と小文字は区別しない。
    /// 行末のハイフンで分けられた語も一致させる（DEHYPHENATE）。読めないページは飛ばす
    pub fn search(&self, query: &str) -> Vec<Hit> {
        let mut hits = Vec::new();
        for page in 0..self.sizes.len() {
            let text = self.doc.load_page(page as i32);
            let Ok(text) = text.and_then(|pg| pg.to_text_page(TextPageFlags::DEHYPHENATE)) else {
                continue;
            };
            let _ = text.search_cb(query, &mut hits, |v: &mut Vec<Hit>, quads| {
                if !quads.is_empty() {
                    let rects = quads.iter().map(|q| Rect::from(q.clone())).collect();
                    v.push(Hit { page, rects });
                }
                SearchHitResponse::ContinueSearch
            });
        }
        hits
    }

    /// 選択に使う、ページの文字
    pub fn text(&self, page: usize) -> anyhow::Result<Text> {
        let pg = self.doc.load_page(page as i32)?;
        let mut lines = Vec::new();
        for block in pg.to_text_page(TextPageFlags::empty())?.blocks() {
            for line in block.lines() {
                let chars = line
                    .chars()
                    .filter_map(|c| Some((c.quad(), c.size(), c.char()?)));
                lines.push(chars.collect::<Vec<_>>());
            }
        }
        lines.retain(|l| !l.is_empty());
        Ok(Text(lines))
    }

    /// SyncTeX の座標から MuPDF のページ座標への行列（layout::synctex_matrix）。ページを読めなければ、ずれなしとみなす
    pub fn synctex_matrix(&self, page: usize) -> Matrix {
        let m = || -> Result<_, mupdf::Error> {
            let pg = self.doc.load_pdf_page(page as i32)?;
            Ok(layout::synctex_matrix(pg.media_box()?, pg.ctm()?))
        };
        m().unwrap_or(Matrix::IDENTITY)
    }
}

/// 1 文字: MuPDF の四隅（ll・lr が底辺の左右、ul・ur が上辺の左右。pt）、大きさ（pt）、文字
type Ch = (Quad, f32, char);

/// 1 ページの文字。MuPDF の行（出力行）ごとに、読む順に並ぶ（ドラッグの間は読み直さない）。
/// 選び方は MuPDF の fz_highlight_selection と同じ（stext-search.c）。mupdf 0.8 の highlight_selection は、
/// 共有参照で受けた矩形の配列に書き込む（Rust では未定義動作）ので使わない
pub struct Text(Vec<Vec<Ch>>);

impl Text {
    /// 点 a から b（pt）までの文字を読む順に選ぶ。出力行ごとに (選んだ文字を囲む矩形, 文字)
    pub fn select(&self, a: (f32, f32), b: (f32, f32)) -> Vec<(Rect, String)> {
        let (i, j) = (self.closest(a.into()), self.closest(b.into()));
        let (i, j, mut n) = (i.min(j), i.max(j), 0);
        let mut out = Vec::new();
        for l in &self.0 {
            let s = &l[i.clamp(n, n + l.len()) - n..j.clamp(n, n + l.len()) - n];
            n += l.len();
            let Some(first) = s.first() else { continue };
            let r = Rect::from(first.0.clone());
            let r = s.iter().fold(r, |r, c| r.union(&Rect::from(c.0.clone())));
            out.push((r, s.iter().map(|c| c.2).collect()));
        }
        out
    }

    /// 点 q にいちばん近い文字の境目（ページの文字の通し番号。MuPDF の find_closest_in_page と find_closest_in_line）。
    /// 行は、行の帯（縦の中央から大きさの半分まで）に q が入るものを、行の端からの横の距離で選ぶ（行の中なら 0）。
    /// どの帯にも入らなければ、行の線分からの距離で選ぶ（同じなら後ろの行）。MuPDF は帯の外を縦の距離だけで比べるので、
    /// 2 段組で左の段の行の間を通ると、同じ高さの右の段の行へ飛ぶ。それを避けるため横の距離も足した
    fn closest(&self, q: Point) -> usize {
        let (mut best, mut at, mut n) = ((true, f32::MAX), None, 0);
        for l in &self.0 {
            let (d, h, p1, p2) = frame(l);
            let v = along(Point::new(-d.y, d.x), p1, q).abs();
            let (h1, h2) = (along(d, p1, q), along(d, p2, q));
            let gap = if (h1 > 0.0) != (h2 > 0.0) {
                0.0
            } else {
                h1.abs().min(h2.abs())
            };
            let dist = (v > h, if v > h { v.hypot(gap) } else { gap });
            if dist <= best {
                (best, at) = (dist, Some((l, n)));
            }
            n += l.len();
        }
        let Some((l, n)) = at else { return 0 };
        // 行の上なら行の頭、下なら行の終わり。行の中なら、いちばん近い文字の左端か右端（同じなら前）
        let (d, h, p1, _) = frame(l);
        match along(Point::new(-d.y, d.x), p1, q) {
            v if v < -h => n,
            v if v > h => n + l.len(),
            _ => (l.iter().enumerate())
                .flat_map(|(i, c)| [(c.0.ll, n + i), (c.0.lr, n + i + 1)])
                .map(|(p, i)| (along(d, p, q).abs(), i))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map_or(n, |m| m.1),
        }
    }
}

/// 行の向き（底辺の向きの単位ベクトル。幅のある最初の文字から）、いちばん大きい文字の大きさの半分、行の頭と終わりの縦の中点
fn frame(l: &[Ch]) -> (Point, f32, Point, Point) {
    let mut d = l.iter().map(|c| (c.0.lr - c.0.ll).unit());
    let d = d
        .find(|d| d.x != 0.0 || d.y != 0.0)
        .unwrap_or(Point::new(1.0, 0.0));
    let h = l.iter().map(|c| c.1).fold(0.0, f32::max) / 2.0;
    let (f, e) = (&l[0].0, &l[l.len() - 1].0);
    let mid = |a: Point, b: Point| Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
    (d, h, mid(f.ll, f.ul), mid(e.lr, e.ur))
}

/// o から q までを、向き d に測った長さ（符号つき）
fn along(d: Point, o: Point, q: Point) -> f32 {
    d.x * (q.x - o.x) + d.y * (q.y - o.y)
}

/// 選んだ行をつなぐ。和文で終わる行と `-` で終わる行（`two-column` を壊さない）はそのまま、ほかの行は空白でつなぐ。
/// 行の前後の空白は除き、空の行は飛ばす
pub fn join<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for l in lines.into_iter().map(str::trim).filter(|l| !l.is_empty()) {
        if out.ends_with(|c: char| !wide(c) && c != '-') {
            out.push(' ');
        }
        out += l;
    }
    out
}

/// 和文の文字: CJK の部首・記号と句読点・かな・漢字（U+2E80〜U+9FFF）、互換漢字（U+F900〜U+FAFF）、
/// 全角・半角形（U+FF00〜U+FFEF。全角の括弧や英数字、半角カナ）、拡張漢字（U+20000〜U+3FFFF）
fn wide(c: char) -> bool {
    matches!(c, '\u{2E80}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF00}'..='\u{FFEF}' | '\u{20000}'..='\u{3FFFF}')
}

/// 矩形 q（画素）にかかる画素ごとに、f(画素の中心の x, y, 画素の色) を呼ぶ
fn paint(pix: &mut Pixmap, q: Rect, mut f: impl FnMut(f32, f32, &mut [u8])) {
    let b = IRect::from(q).intersect(&pix.rect());
    let (n, stride) = (usize::from(pix.n()), pix.stride() as usize);
    let (ox, oy) = pix.origin();
    let s = pix.samples_mut();
    for y in b.y0..b.y1 {
        for x in b.x0..b.x1 {
            let i = (y - oy) as usize * stride + (x - ox) as usize * n;
            f(x as f32 + 0.5, y as f32 + 0.5, &mut s[i..i + n]);
        }
    }
}

/// 矩形 r（pt。ラスタライズと同じ行列 m で写す）の画素に色を掛ける
fn tint(pix: &mut Pixmap, r: Rect, m: &Matrix, rgb: [u8; 3]) {
    paint(pix, r.transform(m), |_, _, px| {
        for (c, k) in px.iter_mut().zip(rgb) {
            *c = (u16::from(*c) * u16::from(k) / 255) as u8;
        }
    });
}

/// 矩形 r に内接する丸を、半透明の赤で描く。縁は 1 画素ぶんぼかす
fn dot(pix: &mut Pixmap, r: Rect, m: &Matrix) {
    let q = r.transform(m);
    let (cx, cy) = ((q.x0 + q.x1) / 2.0, (q.y0 + q.y1) / 2.0);
    let rad = q.width().min(q.height()) / 2.0;
    paint(pix, q, |x, y, px| {
        let a = DOT_ALPHA * (rad + 0.5 - (x - cx).hypot(y - cy)).clamp(0.0, 1.0);
        for (c, k) in px.iter_mut().zip(DOT_RGB) {
            *c = (f32::from(*c) * (1.0 - a) + f32::from(k) * a) as u8;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 横書きの行: 左上 (x, y) から、幅 5・高さ 10（大きさ 10）の文字を並べる
    fn line(x: f32, y: f32, s: &str) -> Vec<Ch> {
        let at = |i: usize| x + 5.0 * i as f32;
        let ch = |(i, c)| {
            (
                Quad::from(Rect::new(at(i), y, at(i) + 5.0, y + 10.0)),
                10.0,
                c,
            )
        };
        s.chars().enumerate().map(ch).collect()
    }

    fn texts(t: &Text, a: (f32, f32), b: (f32, f32)) -> Vec<String> {
        t.select(a, b).into_iter().map(|l| l.1).collect()
    }

    #[test]
    fn select_in_reading_order() {
        // 左の段に 2 行、右の段に 1 行（読む順は左の段のあとに右の段）
        let t = Text(vec![
            line(0.0, 0.0, "abc"),
            line(0.0, 20.0, "de"),
            line(100.0, 0.0, "xyz"),
        ]);
        // a の左寄りから e の右寄りまで。逆向きでも同じ。矩形は選んだ文字を囲む
        assert_eq!(texts(&t, (1.0, 5.0), (9.0, 25.0)), ["abc", "de"]);
        assert_eq!(texts(&t, (9.0, 25.0), (1.0, 5.0)), ["abc", "de"]);
        assert_eq!(
            t.select((6.0, 5.0), (14.0, 5.0))[0].0,
            Rect::new(5.0, 0.0, 15.0, 10.0)
        );
        // 文字の中ほどより右は、その文字の後ろの境目
        assert_eq!(texts(&t, (4.0, 5.0), (14.0, 5.0)), ["bc"]);
        // 左の段の下の行から右の段の上の行へ: 左の段の残りと、右の段の頭
        assert_eq!(texts(&t, (6.0, 25.0), (104.0, 5.0)), ["e", "x"]);
        // 段の間（行を延ばした帯の中）は端の近い行の終わり
        assert_eq!(texts(&t, (1.0, 5.0), (50.0, 5.0)), ["abc"]);
        // 帯の外は、行の線分に近い行。左の段の行の間なら、同じ高さの右の段の行（後ろ）へ飛ばない
        assert_eq!(texts(&t, (1.0, 5.0), (6.0, 14.5)), ["abc"]);
        assert_eq!(texts(&t, (1.0, 5.0), (1.0, 90.0)), ["abc", "de"]);
        assert_eq!(texts(&t, (1.0, 5.0), (104.0, 90.0)), ["abc", "de", "xyz"]);
        // 同じ境目なら何も選ばない。文字のないページも
        assert!(t.select((1.0, 5.0), (2.0, 5.0)).is_empty());
        assert!(Text(vec![]).select((1.0, 5.0), (9.0, 25.0)).is_empty());
    }

    #[test]
    fn select_follows_line_direction() {
        // 下へ進む行（/Rotate 90 のページの横書き）: 底辺は x = 10、上辺は x = 20
        let p = Point::new;
        let ch = |y: f32, c| {
            let q = Quad::new(p(20.0, y), p(20.0, y + 5.0), p(10.0, y), p(10.0, y + 5.0));
            (q, 10.0, c)
        };
        let t = Text(vec![vec![ch(0.0, 'a'), ch(5.0, 'b'), ch(10.0, 'c')]]);
        assert_eq!(texts(&t, (15.0, 1.0), (15.0, 14.0)), ["abc"]);
        assert_eq!(texts(&t, (15.0, 6.0), (15.0, 14.0)), ["bc"]);
    }

    #[test]
    fn join_lines_by_script() {
        // 英文の行は空白でつなぐ。行の前後の空白は除き、空の行は飛ばす
        assert_eq!(
            join(["Pack my box ", "", " with five"]),
            "Pack my box with five"
        );
        // 和文（句読点、全角の括弧、かな、漢字）で終わる行はそのまま
        assert_eq!(
            join([
                "和文の段落では、",
                "ソースの改行は",
                "（出力では）",
                "空白にならない"
            ]),
            "和文の段落では、ソースの改行は（出力では）空白にならない"
        );
        // 行末の - はそのままつなぐ（two-column を壊さない。sen-tence の - も残る）
        assert_eq!(join(["a two-", "column page"]), "a two-column page");
        // 英文で終わる行は、次が和文でも空白でつなぐ
        assert_eq!(
            join(["日本語と English", "が混ざった行。The quick", "brown"]),
            "日本語と English が混ざった行。The quick brown"
        );
        assert_eq!(join([]), "");
    }
}

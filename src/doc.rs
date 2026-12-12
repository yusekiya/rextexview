//! MuPDF: opening documents, page sizes, rasterizing to PNG (highlight rects, the forward search dot,
//! color inversion), text search, text selection, and the matrix for SyncTeX coordinates.
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, bail};
use mupdf::pdf::PdfDocument;
use mupdf::text_page::SearchHitResponse;
use mupdf::{Colorspace, IRect, ImageFormat, Matrix, Pixmap, Point, Quad, TextPageFlags};

use crate::layout;

pub use mupdf::Rect;

/// Highlight drawn on a rect (pt).
/// Tint multiplies the pixels by its color, so a white background takes this color and black text stays black.
/// In dark mode the inversion turns it into white text on the complementary color.
/// Dot is a translucent red dot inscribed in the rect (forward search). It is drawn after the inversion, so it stays red in dark mode
#[derive(Clone, Copy, PartialEq)]
pub enum Mark {
    Tint([u8; 3]),
    Dot,
}
/// Search matches (pale yellow; navy when inverted) and the current match (deep orange; blue when inverted)
pub const HIT: Mark = Mark::Tint([255, 240, 120]);
pub const CUR: Mark = Mark::Tint([255, 140, 0]);
/// Text selection (pale blue; brown when inverted)
pub const SEL: Mark = Mark::Tint([170, 210, 255]);
/// Color and opacity of the dot
const DOT_RGB: [u8; 3] = [255, 0, 0];
const DOT_ALPHA: f32 = 0.5;

pub struct Doc {
    doc: PdfDocument,
    /// Size of each page (pt): MuPDF's page bounds (the CropBox, with rotation applied)
    pub sizes: Vec<(f32, f32)>,
    /// Modification time and size of the file when it was read
    pub stamp: Stamp,
}

/// Modification time and size of a file, used to tell whether it was rewritten
pub type Stamp = Option<(Option<SystemTime>, u64)>;

pub fn stamp(path: &Path) -> Stamp {
    std::fs::metadata(path)
        .ok()
        .map(|m| (m.modified().ok(), m.len()))
}

/// One rasterized page
pub struct Png {
    pub data: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// One search match: one or more rects in pt (origin at the page's top left); a match across lines has several
pub struct Hit {
    pub page: usize,
    pub rects: Vec<Rect>,
}

impl Doc {
    /// Reads the PDF into memory before opening it, so the document on screen survives latexmk rewriting the file later.
    /// With `strict`, a PDF without a trailing `%%EOF` (still being written) is not opened.
    pub fn open(path: &Path, strict: bool) -> anyhow::Result<Doc> {
        let stamp = stamp(path);
        let bytes = std::fs::read(path).context("cannot read")?;
        if strict
            && !bytes[bytes.len().saturating_sub(1024)..]
                .windows(5)
                .any(|w| w == b"%%EOF")
        {
            bail!("the PDF is still being written");
        }
        let doc = PdfDocument::from_bytes(&bytes).context("cannot open")?;
        let n = doc.page_count()?;
        if n == 0 {
            bail!("no pages");
        }
        let mut sizes = Vec::with_capacity(n as usize);
        for p in 0..n {
            let b = doc.load_page(p)?.bounds()?;
            sizes.push((b.x1 - b.x0, b.y1 - b.y0));
        }
        Ok(Doc { doc, sizes, stamp })
    }

    /// Rasterizes at `scale` (px / pt) into a PNG, highlighting the rects of `marks` (pt) and inverting colors if `dark`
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

    /// Searches every page and returns the matches in document order (by page, then MuPDF's order within a page).
    /// Case-insensitive. Words split by a hyphen at a line end also match (DEHYPHENATE). Unreadable pages are skipped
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

    /// The characters of a page, for selection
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

    /// Matrix from SyncTeX coordinates to MuPDF page coordinates (layout::synctex_matrix). If the page cannot be read, assumes no offset
    pub fn synctex_matrix(&self, page: usize) -> Matrix {
        let m = || -> Result<_, mupdf::Error> {
            let pg = self.doc.load_pdf_page(page as i32)?;
            Ok(layout::synctex_matrix(pg.media_box()?, pg.ctm()?))
        };
        m().unwrap_or(Matrix::IDENTITY)
    }
}

/// One character: MuPDF's quad (ll and lr are the left and right of the bottom edge, ul and ur of the top edge; pt),
/// its size (pt), and the character
type Ch = (Quad, f32, char);

/// The characters of one page, grouped by MuPDF line (output line) in reading order (not reread during a drag).
/// Selection works like MuPDF's fz_highlight_selection (stext-search.c). mupdf 0.8's highlight_selection is not used
/// because it writes into a rect array received through a shared reference (undefined behavior in Rust)
pub struct Text(Vec<Vec<Ch>>);

impl Text {
    /// Selects the characters from point a to b (pt) in reading order. Per output line: (rect around the selected characters, text)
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

    /// The character boundary closest to point q (an index over the page's characters; MuPDF's find_closest_in_page and
    /// find_closest_in_line). Among lines whose band (half the size above and below the vertical center) contains q, the
    /// line is chosen by horizontal distance from its ends (0 inside the line). If q is in no band, the line is chosen by
    /// distance from its segment (the later line on a tie). MuPDF compares only the vertical distance outside the bands,
    /// so in two columns, passing between lines of the left column jumps to the right column's line at the same height.
    /// The horizontal distance is added to avoid that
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
        // Above the line: its start; below: its end. Inside: the nearest left or right edge of a character (the earlier on a tie)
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

/// Direction of the line (unit vector along the bottom edge, from the first character with a width), half the largest
/// character size, and the vertical midpoints of the line's start and end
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

/// Signed length from o to q, measured along direction d
fn along(d: Point, o: Point, q: Point) -> f32 {
    d.x * (q.x - o.x) + d.y * (q.y - o.y)
}

/// Joins selected lines. Lines ending in Japanese text or in `-` (so `two-column` stays intact) are joined directly,
/// other lines with a space. Leading and trailing spaces are trimmed and empty lines skipped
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

/// CJK characters: CJK radicals, symbols and punctuation, kana and kanji (U+2E80 to U+9FFF), compatibility ideographs
/// (U+F900 to U+FAFF), halfwidth and fullwidth forms (U+FF00 to U+FFEF: fullwidth brackets and alphanumerics,
/// halfwidth kana), and extension ideographs (U+20000 to U+3FFFF)
fn wide(c: char) -> bool {
    matches!(c, '\u{2E80}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF00}'..='\u{FFEF}' | '\u{20000}'..='\u{3FFFF}')
}

/// Calls f(x and y of the pixel center, pixel color) for each pixel that rect q (pixels) covers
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

/// Multiplies the pixels of rect r (pt, mapped by m, the rasterization matrix) by a color
fn tint(pix: &mut Pixmap, r: Rect, m: &Matrix, rgb: [u8; 3]) {
    paint(pix, r.transform(m), |_, _, px| {
        for (c, k) in px.iter_mut().zip(rgb) {
            *c = (u16::from(*c) * u16::from(k) / 255) as u8;
        }
    });
}

/// Draws a translucent red dot inscribed in rect r, with an edge blurred over one pixel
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

    /// A horizontal line: characters 5 wide and 10 high (size 10), starting at top left (x, y)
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
        // Two lines in the left column, one in the right (reading order: left column, then right)
        let t = Text(vec![
            line(0.0, 0.0, "abc"),
            line(0.0, 20.0, "de"),
            line(100.0, 0.0, "xyz"),
        ]);
        // From the left part of a to the right part of e, same in reverse. The rect encloses the selected characters
        assert_eq!(texts(&t, (1.0, 5.0), (9.0, 25.0)), ["abc", "de"]);
        assert_eq!(texts(&t, (9.0, 25.0), (1.0, 5.0)), ["abc", "de"]);
        assert_eq!(
            t.select((6.0, 5.0), (14.0, 5.0))[0].0,
            Rect::new(5.0, 0.0, 15.0, 10.0)
        );
        // Right of a character's middle means the boundary after it
        assert_eq!(texts(&t, (4.0, 5.0), (14.0, 5.0)), ["bc"]);
        // From the lower left line to the upper right line: the rest of the left column and the start of the right
        assert_eq!(texts(&t, (6.0, 25.0), (104.0, 5.0)), ["e", "x"]);
        // Between columns (inside the extended band of a line): the end of the line with the nearer end
        assert_eq!(texts(&t, (1.0, 5.0), (50.0, 5.0)), ["abc"]);
        // Outside the bands, the line nearest by segment. Between left column lines, no jump to the right column (later) line at the same height
        assert_eq!(texts(&t, (1.0, 5.0), (6.0, 14.5)), ["abc"]);
        assert_eq!(texts(&t, (1.0, 5.0), (1.0, 90.0)), ["abc", "de"]);
        assert_eq!(texts(&t, (1.0, 5.0), (104.0, 90.0)), ["abc", "de", "xyz"]);
        // The same boundary selects nothing; so does a page without characters
        assert!(t.select((1.0, 5.0), (2.0, 5.0)).is_empty());
        assert!(Text(vec![]).select((1.0, 5.0), (9.0, 25.0)).is_empty());
    }

    #[test]
    fn select_follows_line_direction() {
        // A line running downward (horizontal text on a /Rotate 90 page): bottom edge at x = 10, top edge at x = 20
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
        // English lines are joined with a space; surrounding spaces are trimmed and empty lines skipped
        assert_eq!(
            join(["Pack my box ", "", " with five"]),
            "Pack my box with five"
        );
        // Lines ending in Japanese (punctuation, fullwidth brackets, kana, kanji) are joined directly
        assert_eq!(
            join([
                "和文の段落では、",
                "ソースの改行は",
                "（出力では）",
                "空白にならない"
            ]),
            "和文の段落では、ソースの改行は（出力では）空白にならない"
        );
        // A trailing - is joined directly (keeps two-column intact; the - of sen-tence stays too)
        assert_eq!(join(["a two-", "column page"]), "a two-column page");
        // A line ending in English is joined with a space even if the next one is Japanese
        assert_eq!(
            join(["日本語と English", "が混ざった行。The quick", "brown"]),
            "日本語と English が混ざった行。The quick brown"
        );
        assert_eq!(join([]), "");
    }
}

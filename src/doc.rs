//! MuPDF: 文書を開く、ページの大きさ、PNG へのラスタライズ（強調矩形、順方向の丸、色反転）、テキスト検索、SyncTeX の座標の行列。
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, bail};
use mupdf::pdf::PdfDocument;
use mupdf::text_page::SearchHitResponse;
use mupdf::{Colorspace, IRect, ImageFormat, Matrix, Pixmap, TextPageFlags};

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

    /// SyncTeX の座標から MuPDF のページ座標への行列（layout::synctex_matrix）。ページを読めなければ、ずれなしとみなす
    pub fn synctex_matrix(&self, page: usize) -> Matrix {
        let m = || -> Result<_, mupdf::Error> {
            let pg = self.doc.load_pdf_page(page as i32)?;
            Ok(layout::synctex_matrix(pg.media_box()?, pg.ctm()?))
        };
        m().unwrap_or(Matrix::IDENTITY)
    }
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

//! MuPDF: 文書を開く、ページの大きさ、PNG へのラスタライズ（強調矩形と色反転）、テキスト検索。
use std::path::Path;

use anyhow::{Context, bail};
use mupdf::text_page::SearchHitResponse;
use mupdf::{Colorspace, Document, IRect, ImageFormat, Matrix, Pixmap, TextPageFlags};

pub use mupdf::Rect;

/// 淡い強調（検索の一致）と濃い強調（いまの一致）の色。地の色に掛ける（乗算）ので、白地はこの色に、黒い文字は黒のままになる。
/// ダークモードでは反転して、補色（紺と青）の地に白い文字になる
const WEAK: [u8; 3] = [255, 240, 120];
const STRONG: [u8; 3] = [255, 140, 0];

pub struct Doc {
    doc: Document,
    /// 各ページの大きさ（pt）。MuPDF のページ境界（CropBox。回転も反映される）
    pub sizes: Vec<(f32, f32)>,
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
        let bytes = std::fs::read(path).context("読めません")?;
        if strict
            && !bytes[bytes.len().saturating_sub(1024)..]
                .windows(5)
                .any(|w| w == b"%%EOF")
        {
            bail!("PDF の書き込みが終わっていません");
        }
        let doc = Document::from_bytes(&bytes, "pdf").context("開けません")?;
        let n = doc.page_count()?;
        if n == 0 {
            bail!("ページがありません");
        }
        let mut sizes = Vec::with_capacity(n as usize);
        for p in 0..n {
            let b = doc.load_page(p)?.bounds()?;
            sizes.push((b.x1 - b.x0, b.y1 - b.y0));
        }
        Ok(Doc { doc, sizes })
    }

    /// 倍率 `scale`（px / pt）でラスタライズし、PNG にする。`marks` の矩形（pt）を強調し（true は濃い色）、
    /// `dark` なら色を反転する。
    pub fn render(
        &self,
        page: usize,
        scale: f32,
        dark: bool,
        marks: &[(Rect, bool)],
    ) -> anyhow::Result<Png> {
        let m = Matrix::new_scale(scale, scale);
        let mut pix = self.doc.load_page(page as i32)?.to_pixmap(
            &m,
            &Colorspace::device_rgb(),
            false,
            true,
        )?;
        for &(r, strong) in marks {
            tint(&mut pix, r, &m, if strong { STRONG } else { WEAK });
        }
        if dark {
            pix.invert()?;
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
}

/// 矩形 r（pt）にかかる画素（ラスタライズと同じ行列 m で写す）に色を掛ける
fn tint(pix: &mut Pixmap, r: Rect, m: &Matrix, rgb: [u8; 3]) {
    let b = IRect::from(r.transform(m)).intersect(&pix.rect());
    if b.is_empty() {
        return;
    }
    let (n, stride) = (usize::from(pix.n()), pix.stride() as usize);
    let (ox, oy) = pix.origin();
    let (x0, x1) = ((b.x0 - ox) as usize * n, (b.x1 - ox) as usize * n);
    let s = pix.samples_mut();
    for y in (b.y0 - oy) as usize..(b.y1 - oy) as usize {
        for px in s[y * stride + x0..y * stride + x1].chunks_exact_mut(n) {
            for (c, k) in px.iter_mut().zip(rgb) {
                *c = (u16::from(*c) * u16::from(k) / 255) as u8;
            }
        }
    }
}

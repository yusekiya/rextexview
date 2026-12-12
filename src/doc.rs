//! MuPDF: 文書を開く、ページの大きさ、PNG へのラスタライズ（強調矩形と色反転）、テキスト検索、SyncTeX の座標の行列。
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, bail};
use mupdf::pdf::PdfDocument;
use mupdf::text_page::SearchHitResponse;
use mupdf::{Colorspace, IRect, ImageFormat, Matrix, Pixmap, TextPageFlags};

use crate::layout;

pub use mupdf::Rect;

/// 強調の色。地の色に掛ける（乗算）ので、白地はこの色に、黒い文字は黒のままになる。ダークモードでは反転して、補色の地に白い文字になる
pub type Tint = [u8; 3];
/// 検索の一致（淡い黄。反転すると紺）、いまの一致（濃い橙。反転すると青）、順方向 SyncTeX の行（淡い青。反転すると茶）
pub const HIT: Tint = [255, 240, 120];
pub const CUR: Tint = [255, 140, 0];
pub const SYNC: Tint = [180, 215, 255];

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

    /// 倍率 `scale`（px / pt）でラスタライズし、PNG にする。`marks` の矩形（pt）を強調し（true は濃い色）、
    /// `dark` なら色を反転する。
    pub fn render(
        &self,
        page: usize,
        scale: f32,
        dark: bool,
        marks: &[(Rect, Tint)],
    ) -> anyhow::Result<Png> {
        let m = Matrix::new_scale(scale, scale);
        let mut pix = self.doc.load_page(page as i32)?.to_pixmap(
            &m,
            &Colorspace::device_rgb(),
            false,
            true,
        )?;
        for &(r, c) in marks {
            tint(&mut pix, r, &m, c);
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

    /// SyncTeX の座標から MuPDF のページ座標への行列（layout::synctex_matrix）。ページを読めなければ、ずれなしとみなす
    pub fn synctex_matrix(&self, page: usize) -> Matrix {
        let m = || -> Result<_, mupdf::Error> {
            let pg = self.doc.load_pdf_page(page as i32)?;
            Ok(layout::synctex_matrix(pg.media_box()?, pg.ctm()?))
        };
        m().unwrap_or(Matrix::IDENTITY)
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

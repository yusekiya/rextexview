//! MuPDF: 文書を開く、ページの大きさ、PNG へのラスタライズと色反転。
//! 検索と強調は Phase 2 で足す。
use std::path::Path;

use anyhow::{Context, bail};
use mupdf::{Colorspace, Document, ImageFormat, Matrix};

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

    /// 倍率 `scale`（px / pt）でラスタライズし、PNG にする。`dark` なら色を反転する。
    pub fn render(&self, page: usize, scale: f32, dark: bool) -> anyhow::Result<Png> {
        let mut pix = self.doc.load_page(page as i32)?.to_pixmap(
            &Matrix::new_scale(scale, scale),
            &Colorspace::device_rgb(),
            false,
            true,
        )?;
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
}

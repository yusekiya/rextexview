//! Phase 0 検証 8: `mupdf` クレートがビルドでき、PDF を開いてラスタライズ・PNG 化・検索できるか。
//! 端末への描画はしない。macOS と Linux の両方で `cargo run` が通ることを確かめる。
//!
//! 実行: cargo run --features mupdf --example c8_mupdf -- [PDF] [検索語...]
//!   既定の PDF は tests/fixtures/ja.pdf（先に sh tests/fixtures/build.sh）
use std::time::Instant;

use mupdf::{Colorspace, Document, ImageFormat, Matrix, TextPageFlags};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pdf = args.first().map_or("tests/fixtures/ja.pdf", String::as_str);
    let words: Vec<&str> = if args.len() > 1 {
        args[1..].iter().map(String::as_str).collect()
    } else {
        vec!["SyncTeX", "synctex", "座標", "日本語", "吾輩"]
    };
    println!("OS: {} / {}", std::env::consts::OS, std::env::consts::ARCH);

    let t = Instant::now();
    let doc = Document::open(pdf)?;
    let n = doc.page_count()?;
    println!("開く: {pdf}  {n} ページ  {:.1} ms", ms(t));

    for p in 0..n {
        let page = doc.load_page(p)?;
        println!("  p{}: bounds {}", p + 1, page.bounds()?);
    }

    let page = doc.load_page(0)?;
    for scale in [1.0f32, 2.0, 3.0] {
        let t = Instant::now();
        let pix = page.to_pixmap(
            &Matrix::new_scale(scale, scale),
            &Colorspace::device_rgb(),
            false,
            true,
        )?;
        let raster = ms(t);
        let t = Instant::now();
        let mut png = Vec::new();
        pix.write_to(&mut png, ImageFormat::PNG)?;
        println!(
            "  p1 x{scale}: {}x{} px  ラスタライズ {raster:.1} ms  PNG {:.1} ms  {} KB",
            pix.width(),
            pix.height(),
            ms(t),
            png.len() / 1024
        );
        if scale == 2.0 {
            let out = std::env::temp_dir().join("rextexview-c8.png");
            std::fs::write(&out, &png)?;
            println!("  → {} に保存（開いて文字化けがないか見る）", out.display());
        }
    }

    let text = page.to_text_page(TextPageFlags::empty())?.to_text()?;
    let head: String = text.chars().filter(|c| !c.is_control()).take(80).collect();
    println!("p1 のテキスト（先頭 80 字）: {head}");

    for w in words {
        let mut hits = Vec::new();
        for p in 0..n {
            let k = doc.load_page(p)?.search(w, 100)?.len();
            if k > 0 {
                hits.push(format!("p{}:{k}", p + 1));
            }
        }
        println!(
            "検索 {w:?}: {}",
            if hits.is_empty() {
                "なし".to_string()
            } else {
                hits.join(" ")
            }
        );
    }
    Ok(())
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

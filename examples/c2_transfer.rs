//! Phase 0 検証 2: 画像の転送方式。t=d（base64 直送）、t=f（ファイルのパス）、t=t（一時ファイル）を
//! RGBA（f=32）と PNG（f=100）で送り、表示されるかと端末の応答（OK / エラー）、応答までの時間を見る。
//! ローカルの Rex と、リモート（Linux の Rex サーバー）上のブロックの両方で実行する。
//!
//! 実行: cargo run --example c2_transfer
#[path = "common/mod.rs"]
mod common;

use std::time::{Duration, Instant};

use common::*;

enum Medium {
    Direct,
    File,
    Temp,
}

fn main() -> anyhow::Result<()> {
    let dir = std::env::temp_dir().join(format!("rextexview-c2-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;

    let screen = Screen::enter()?;
    let rx = spawn_reader();
    let (cw, ch, src) = cell_size(&rx);
    let g = Geom::now();
    let mut results: Vec<String> = Vec::new();

    let env = format!(
        "TERM_PROGRAM={}  REX_BLOCK={}",
        std::env::var("TERM_PROGRAM").unwrap_or_default(),
        if std::env::var_os("REX_BLOCK").is_some() {
            "あり"
        } else {
            "なし"
        }
    );
    line_at(
        0,
        &fit(
            &format!("c2 転送方式  セル {cw}x{ch}px（{src}）  {env}"),
            g.cols,
        ),
    );
    results.push(env);

    // 対応の確認（1x1 の RGB を送るだけ。表示はしない）
    let t0 = Instant::now();
    out(&apc("a=q,i=31,s=1,v=1,f=24,t=d", "AAAA"));
    let r = wait_kitty(&rx, 31, Duration::from_secs(2));
    let l = format!(
        "0. a=q（対応の問い合わせ）                     応答: {}  {:.0} ms",
        r.as_deref().unwrap_or("応答なし（2 秒）"),
        ms(t0)
    );
    line_at(1, &fit(&l, g.cols));
    results.push(l);

    let cases: [(&str, u32, Medium, [u8; 4]); 5] = [
        (
            "t=d f=32  RGBA を base64 で直送",
            32,
            Medium::Direct,
            [40, 90, 200, 255],
        ),
        (
            "t=d f=100 PNG を base64 で直送",
            100,
            Medium::Direct,
            [30, 150, 60, 255],
        ),
        (
            "t=f f=100 PNG ファイルのパスを渡す",
            100,
            Medium::File,
            [220, 120, 20, 255],
        ),
        (
            "t=f f=32  RGBA ファイルのパスを渡す",
            32,
            Medium::File,
            [140, 60, 170, 255],
        ),
        (
            "t=t f=100 一時ファイル（端末が読後に削除）",
            100,
            Medium::Temp,
            [20, 140, 150, 255],
        ),
    ];
    for (k, (name, fmt, medium, color)) in cases.iter().enumerate() {
        let k = k as u32;
        let id = 10 + k;
        let row = 3 + 3 * k;
        let mut img = Canvas::new(240, 2 * ch, *color);
        img.grid(10, [230, 230, 230, 255]);
        img.text(6, 4, &format!("{}", k + 1), 3, WHITE);
        let data = if *fmt == 32 {
            img.px.clone()
        } else {
            png_rgba(img.w, img.h, &img.px)
        };
        let size = if *fmt == 32 {
            format!(",s={},v={}", img.w, img.h)
        } else {
            String::new()
        };
        let keys = format!("a=T,i={id},f={fmt}{size},C=1");
        let file = match medium {
            Medium::Temp => dir.join(format!("tty-graphics-protocol-c2-{k}.bin")),
            _ => dir.join(format!("c2-{k}.bin")),
        };
        let cmd = match medium {
            Medium::Direct => transmit_direct(&keys, 0, &data),
            Medium::File => {
                std::fs::write(&file, &data)?;
                transmit_path(&keys, 0, 'f', &file)
            }
            Medium::Temp => {
                std::fs::write(&file, &data)?;
                transmit_path(&keys, 0, 't', &file)
            }
        };
        line_at(row, &format!("{}. {name}", k + 1));
        out(&format!("\x1b[{};3H", row + 2)); // 画像は次の行の 3 列目から
        let t0 = Instant::now();
        out(&cmd);
        let r = wait_kitty(&rx, id, Duration::from_secs(3));
        let mut l = format!(
            "{}. {name:<36} 応答: {}  {:.0} ms  {} バイト",
            k + 1,
            r.as_deref().unwrap_or("応答なし（3 秒）"),
            ms(t0),
            data.len()
        );
        if matches!(medium, Medium::Temp) {
            l += if file.exists() {
                "  ファイルは残った"
            } else {
                "  ファイルは削除された"
            };
        }
        line_at(row, &fit(&l, g.cols));
        results.push(l);
    }

    let r = 3 + 3 * cases.len() as u32;
    for (i, l) in [
        "成功: 番号 1〜5 の色付きの帯がすべて見え、応答がすべて OK（t=t は「削除された」が仕様どおり）",
        "リモートでは特に 3（t=f の PNG）が見えるかが重要。本体はこれを既定にする予定",
        "q: 終了（結果は終了後に標準出力にも出します）",
    ]
    .iter()
    .enumerate()
    {
        line_at(r + i as u32, &fit(l, g.cols));
    }
    let _ = wait_for(&rx, Duration::from_secs(3600), |e| {
        matches!(e, Ev::Key(b'q' | 3))
    });

    drop(screen);
    let _ = std::fs::remove_dir_all(&dir);
    for l in &results {
        println!("c2: {l}");
    }
    Ok(())
}

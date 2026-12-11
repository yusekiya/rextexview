//! Phase 0 検証 3: 画素サイズ。crossterm の window_size()（TIOCGWINSZ）が 0 以外の画素幅を返すか、
//! CSI 14 t / 16 t / 18 t の応答と一致するか、ブロックのリサイズで更新されるかを見る。
//! 報告された画素幅ちょうどの「定規」画像を置き、セルと文字の位置が揃うかも確かめる。
//!
//! 実行: cargo run --example c3_pixel_size
#[path = "common/mod.rs"]
mod common;

use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use common::*;

fn main() -> anyhow::Result<()> {
    let screen = Screen::enter()?;
    let rx = spawn_reader();
    let mut g = Geom::now();
    let mut log: Vec<String> = vec![format!("開始時 window_size(): {g:?}")];
    let mut full = true;
    let mut q = queries(&rx);

    loop {
        if full {
            draw(&g, &q, &log);
            full = false;
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Ev::Key(b'q' | 3)) => break, // 3 = Ctrl-C
            Ok(Ev::Key(b'r')) => {
                q = queries(&rx);
                log.push(format!("再問い合わせ: {}", q.join(" / ")));
                full = true;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {
                let now = Geom::now();
                if now != g {
                    log.push(format!(
                        "変化: {}x{} セル {}x{}px → {}x{} セル {}x{}px",
                        g.cols,
                        g.rows,
                        g.width,
                        g.height,
                        now.cols,
                        now.rows,
                        now.width,
                        now.height
                    ));
                    g = now;
                    q = queries(&rx);
                    full = true;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    drop(screen);
    for l in &log {
        println!("c3: {l}");
    }
    println!("c3: 最後の問い合わせ結果: {}", q.join(" / "));
    Ok(())
}

fn queries(rx: &std::sync::mpsc::Receiver<Ev>) -> Vec<String> {
    let t = Duration::from_millis(1000);
    let f = |n: u32, what: &str| match query_csi_t(rx, n, t) {
        Some((a, b, ms)) => format!("CSI {n} t: {what} {b}x{a}（{ms:.0} ms）"),
        None => format!("CSI {n} t: 応答なし"),
    };
    vec![
        f(14, "文字領域 幅x高さ px"),
        f(16, "セル 幅x高さ px"),
        f(18, "列x行"),
    ]
}

fn draw(g: &Geom, q: &[String], log: &[String]) {
    // ESC[2J は画像のデータまで消すので ESC[H ESC[J で消す（ここでは直後に転送し直すので、どちらでも動く）
    out(&format!("\x1b[H\x1b[J{}", delete_all_placements()));
    let cell = g.cell();
    let (cw, ch) = cell.unwrap_or((0, 0));
    let lines = [
        "c3 画素サイズ  r: 問い合わせ直し  q: 終了".to_string(),
        format!(
            "window_size(): {}x{} セル、{}x{} px → セル {cw}x{ch} px{}",
            g.cols,
            g.rows,
            g.width,
            g.height,
            if cell.is_none() {
                "（画素が 0 なので不明）"
            } else {
                ""
            }
        ),
        q.first().cloned().unwrap_or_default(),
        q.get(1).cloned().unwrap_or_default(),
        q.get(2).cloned().unwrap_or_default(),
    ];
    for (i, l) in lines.iter().enumerate() {
        text_at(i as u32, 0, &fit(l, g.cols));
    }

    // 横の定規: 幅 = cols × セル幅 の画像。1 セルごとに濃淡を交互に、10 セルごとに赤。
    let ruler_row = 6;
    if let Some((cw, ch)) = cell {
        let mut c = Canvas::new(g.cols * cw, ch, WHITE);
        for i in 0..g.cols {
            let color = if i % 10 == 0 {
                RED
            } else if i % 2 == 0 {
                [70, 70, 70, 255]
            } else {
                [190, 190, 190, 255]
            };
            c.fill(i * cw, 0, cw, ch, color);
        }
        // 縦の定規: 1 セル幅、ruler_row+3 行目から下へ 1 行ごとに交互
        let vrows = g.rows.saturating_sub(ruler_row + 4);
        let mut v = Canvas::new(cw, vrows.max(1) * ch, WHITE);
        for i in 0..vrows {
            let color = if i % 2 == 0 {
                [70, 70, 70, 255]
            } else {
                [190, 190, 190, 255]
            };
            v.fill(0, i * ch, cw, ch, color);
        }
        out(&send_rgba(1, &c, 2));
        out(&send_rgba(2, &v, 2));
        out(&place_at(ruler_row, 0, "i=1,p=1,q=2"));
        if vrows > 0 {
            out(&place_at(ruler_row + 3, 0, "i=2,p=1,q=2"));
        }
    } else {
        text_at(
            ruler_row,
            0,
            "（セルの画素サイズが不明なので定規は出せません）",
        );
    }
    let digits: String = (0..g.cols)
        .map(|i| char::from(b'0' + (i % 10) as u8))
        .collect();
    text_at(ruler_row + 1, 0, &digits);

    let top = ruler_row + 3;
    let guide = [
        "成功: 上の定規の濃淡 1 区切りが数字 1 文字と揃い、赤（10 列ごと）が 0 の真上に来て、",
        "      定規の右端がブロックの右端と一致する。左端の縦の定規も 1 行ごとに文字の行と揃う。",
        "失敗の例: 定規が半分の長さ → 画素が論理座標（Retina の 1/2）で報告されている。",
        "ブロックの境界をドラッグしてリサイズし、下の記録に「変化」が出るかも見る。",
        "--- 記録 ---",
    ];
    let lines = guide
        .iter()
        .map(|s| s.to_string())
        .chain(log.iter().rev().take(8).cloned());
    for (r, l) in (top..g.rows.saturating_sub(1)).zip(lines) {
        text_at(r, 2, &fit(&l, g.cols.saturating_sub(2)));
    }
}

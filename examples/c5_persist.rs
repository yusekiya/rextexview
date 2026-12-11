//! Phase 0 検証 5: 再接続・ブロック移動のあとに画像が残るか。
//! 画像を 1 枚置いたまま待ち、フォーカスの出入り（モード 1004）、サイズ変化、時計の飛び（スリープ）を記録する。
//! 自動では描き直さない。消えていたらキーで復旧方法を試す:
//!   p: 配置だけやり直す（画像データが端末に残っていれば戻る）
//!   t: 転送からやり直す
//!   x: ESC[2J で画面を消し、文字だけ描き直す（画像が ED 2 で消えるかを見る）
//!   c: 画像データが端末に残っているかを問い合わせる（フォーカス取得時は自動）
//!
//! 実行: cargo run --example c5_persist
#[path = "common/mod.rs"]
mod common;

use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant, SystemTime};

use common::*;

fn main() -> anyhow::Result<()> {
    let log_path = std::env::temp_dir().join("rextexview-c5.log");
    let screen = Screen::enter()?;
    let rx = spawn_reader();
    let (cw, ch, src) = cell_size(&rx);
    out("\x1b[?1004h");

    let mut img = Canvas::new(400, 240, [250, 245, 225, 255]);
    img.grid(20, [215, 210, 190, 255]);
    img.outline(0, 0, 400, 240, RED);
    img.text(140, 90, "5555", 8, [60, 60, 60, 255]);
    let img_rows = 240u32.div_ceil(ch);

    let mut log: Vec<String> = Vec::new();
    let mut g = Geom::now();
    let stamp = |s: &str| {
        let t = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs() % 86400)
            .unwrap_or(0);
        format!("{:02}:{:02}:{:02} UTC {s}", t / 3600, t / 60 % 60, t % 60)
    };

    out(&send_rgba(1, &img, 1));
    out(&place_at(2, 2, "i=1,p=1,q=2"));
    log.push(stamp(&format!(
        "開始: セル {cw}x{ch}px（{src}）、画面 {}x{}",
        g.cols, g.rows
    )));
    redraw_text(&g, img_rows, &log);

    let mut last_tick = Instant::now();
    loop {
        let mut note: Option<String> = None;
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Ev::Key(b'q' | 3)) => break, // 3 = Ctrl-C
            Ok(Ev::Key(b'p')) => {
                out(&place_at(2, 2, "i=1,p=1,q=1"));
                note = Some("p: 配置だけやり直した".into());
            }
            Ok(Ev::Key(b't')) => {
                out(&send_rgba(1, &img, 1));
                out(&place_at(2, 2, "i=1,p=1,q=1"));
                note = Some("t: 転送からやり直した".into());
            }
            Ok(Ev::Key(b'x')) => {
                out("\x1b[2J");
                note = Some("x: ESC[2J で画面を消した（画像には触れていない）".into());
            }
            Ok(Ev::Key(b'c')) => note = Some(probe(&rx)),
            Ok(Ev::Csi(s)) if s == "I" => note = Some(format!("フォーカス取得 → {}", probe(&rx))),
            Ok(Ev::Csi(s)) if s == "O" => note = Some("フォーカス喪失".into()),
            Ok(ev) => {
                if let Some((id, msg)) = kitty_reply(&ev) {
                    note = Some(format!("端末の応答 i={id}: {msg}"));
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        // 250 ms 間隔のはずが大きく空いた = スリープなどで止まっていた
        let before = log.len();
        let gap = last_tick.elapsed();
        last_tick = Instant::now();
        if gap > Duration::from_secs(3) {
            log.push(stamp(&format!(
                "時計の飛び {:.0} 秒（スリープ復帰など）",
                gap.as_secs_f64()
            )));
        }
        let now = Geom::now();
        if now != g {
            log.push(stamp(&format!(
                "サイズ変化 {}x{} {}x{}px → {}x{} {}x{}px（自動では描き直さない）",
                g.cols, g.rows, g.width, g.height, now.cols, now.rows, now.width, now.height
            )));
            g = now;
        }
        if let Some(n) = note {
            log.push(stamp(&n));
        }
        if log.len() == before {
            continue;
        }
        if log.len() > 200 {
            log.drain(..100);
        }
        redraw_text(&g, img_rows, &log);
        let _ = std::fs::write(&log_path, log.join("\n") + "\n");
    }

    drop(screen);
    for l in &log {
        println!("c5: {l}");
    }
    println!("c5: 記録は {} にもあります", log_path.display());
    Ok(())
}

/// 1x1 セルの仮配置で画像データの有無を確かめ、すぐ消す。
fn probe(rx: &std::sync::mpsc::Receiver<Ev>) -> String {
    let g = Geom::now();
    let t0 = Instant::now();
    out(&place_at(g.rows - 1, g.cols - 1, "i=1,p=99,c=1,r=1,q=0"));
    let r = wait_kitty(rx, 1, Duration::from_secs(2));
    out(&delete_placement(1, 99));
    match r {
        Some(m) if m == "OK" => format!("問い合わせ: 画像データあり（{:.0} ms）", ms(t0)),
        Some(m) => format!("問い合わせ: {m}（データなし。t で再転送が必要）"),
        None => "問い合わせ: 応答なし（2 秒）".into(),
    }
}

fn redraw_text(g: &Geom, img_rows: u32, log: &[String]) {
    line_at(
        0,
        &fit(
            "c5 画像の持続  p: 配置し直す  t: 再転送  x: ESC[2J  c: 問い合わせ  q: 終了",
            g.cols,
        ),
    );
    let top = 2 + img_rows + 1;
    let guide = [
        "成功: タブ切り替え・ブロック移動・アプリ再起動・スリープ復帰のあとも、上の画像（5555）がキーを押さずに見えている",
        "消えていたら p → だめなら t の順に押し、どちらで戻ったかを記録する",
    ];
    for (i, l) in guide.iter().enumerate() {
        line_at(top + i as u32, &fit(l, g.cols));
    }
    let avail = g.rows.saturating_sub(top + 3) as usize;
    let start = log.len().saturating_sub(avail);
    for (i, l) in log[start..].iter().enumerate() {
        line_at(top + 3 + i as u32, &fit(l, g.cols));
    }
}

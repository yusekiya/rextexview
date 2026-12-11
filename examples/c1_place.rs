//! Phase 0 検証 1: Kitty graphics の配置コマンドのソース矩形（x,y,w,h）と画素オフセット（X,Y）。
//!
//! 静止画面: X / Y の段差と、ソース矩形の切り出しを見せる。
//! スクロール画面（s）: 2 枚の疑似ページを 8px の隙間で縦に並べ、1px 単位でスクロールする。
//! 本体の連続スクロールと同じ方法（切り出し + Y オフセット + 配置の置き換え）で描く。
//!
//! 実行: cargo run --example c1_place
#[path = "common/mod.rs"]
mod common;

use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use common::*;

const GAP: u32 = 8;

#[derive(PartialEq)]
enum Scene {
    Static,
    Scroll,
}

fn main() -> anyhow::Result<()> {
    let screen = Screen::enter()?;
    let rx = spawn_reader();
    let (cw, ch, src) = cell_size(&rx);
    let mut g = Geom::now();

    // 静止画面の画像: 1 = 縦棒（X 段差）、2 = 横棒（Y 段差）、3 = 切り出し対象
    out(&send_rgba(1, &Canvas::new(2, ch, RED), 1));
    out(&send_rgba(2, &Canvas::new(cw * 2, 2, RED), 1));
    out(&send_rgba(3, &crop_target(), 1));

    // スクロール画面の疑似ページ: 11, 12
    let view_w = if g.width > 0 { g.width } else { g.cols * cw };
    let pw = view_w.saturating_sub(4 * cw).clamp(200, 900);
    let ph = pw * 1414 / 1000;
    out(&send_rgb(
        11,
        &fake_page(pw, ph, 1, [200, 220, 255, 255]),
        1,
    ));
    out(&send_rgb(
        12,
        &fake_page(pw, ph, 2, [200, 240, 200, 255]),
        1,
    ));
    let slots = [
        Slot {
            id: 11,
            y: 0,
            w: pw,
            h: ph,
        },
        Slot {
            id: 12,
            y: ph + GAP,
            w: pw,
            h: ph,
        },
    ];

    let mut scene = Scene::Static;
    let mut scroll = 0u32;
    let mut errors: Vec<String> = Vec::new();
    let mut full = true; // 画面を消して描き直すか

    loop {
        let vh = g.rows.saturating_sub(1) * ch;
        let max_scroll = (2 * ph + GAP).saturating_sub(vh);
        scroll = scroll.min(max_scroll);
        if full {
            // ESC[2J は画像のデータまで消す（libghostty で実測。NOTES.md）ので、ESC[H ESC[J で消す。
            out(&format!("\x1b[H\x1b[J{}", delete_all_placements()));
        }
        match scene {
            Scene::Static => {
                if full {
                    draw_static(cw, ch, src, &g, &errors);
                }
            }
            Scene::Scroll => {
                let left = view_w.saturating_sub(pw) / 2;
                let vis = visible(&slots, scroll, vh, left, (cw, ch));
                let mut s = String::new();
                for slot in &slots {
                    if !vis.iter().any(|v| v.id == slot.id) {
                        s += &delete_placement(slot.id, 1);
                    }
                }
                let mut desc = String::new();
                for v in &vis {
                    s += &place_vis(v);
                    desc += &format!(
                        " [p{}: 行{} Y={} y={} h={}]",
                        v.id - 10,
                        v.row,
                        v.oy,
                        v.sy,
                        v.sh
                    );
                }
                out(&s);
                let err = errors
                    .last()
                    .map(|e| format!(" 端末のエラー: {e}"))
                    .unwrap_or_default();
                line_at(
                    g.rows - 1,
                    &fit(
                        &format!(
                            "scroll={scroll}/{max_scroll}px{desc}  j/k:1px J/K:{ch}px d/u:半画面 g/G a:静止画 q:終了{err}"
                        ),
                        g.cols,
                    ),
                );
            }
        }
        full = false;

        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Ev::Key(b'q' | 3)) => break, // 3 = Ctrl-C
            Ok(Ev::Key(k)) => {
                let half = vh / 2;
                match k {
                    b's' => {
                        scene = Scene::Scroll;
                        full = true;
                    }
                    b'a' => {
                        scene = Scene::Static;
                        full = true;
                    }
                    b'j' => scroll += 1,
                    b'k' => scroll = scroll.saturating_sub(1),
                    b'J' => scroll += ch,
                    b'K' => scroll = scroll.saturating_sub(ch),
                    b'd' => scroll += half,
                    b'u' => scroll = scroll.saturating_sub(half),
                    b'g' => scroll = 0,
                    b'G' => scroll = max_scroll,
                    0x0c => full = true, // Ctrl-L
                    _ => {}
                }
            }
            Ok(ev) => {
                if let Some((id, msg)) = kitty_reply(&ev) {
                    errors.push(format!("i={id} {msg}"));
                    full = true;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                let now = Geom::now();
                if now != g {
                    g = now;
                    full = true;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    drop(screen);
    println!("c1: セル {cw}x{ch}px（{src}）、疑似ページ {pw}x{ph}px");
    for e in &errors {
        println!("c1: 端末からのエラー応答: {e}");
    }
    Ok(())
}

fn draw_static(cw: u32, ch: u32, src: &str, g: &Geom, errors: &[String]) {
    text_at(
        0,
        0,
        &fit(
            &format!(
                "c1 ソース矩形と画素オフセット  セル {cw}x{ch}px（{src}）  画面 {}x{} セル",
                g.cols, g.rows
            ),
            g.cols,
        ),
    );
    // X 段差: 8 行。k 行目は X = k*(cw-1)/7
    text_at(1, 2, &format!("X 段差（X=0〜{}）", cw - 1));
    let mut s = String::new();
    for k in 0..8 {
        s += &place_at(
            2 + k,
            2,
            &format!("i=1,p={},X={},q=2", k + 1, k * (cw - 1) / 7),
        );
    }
    // Y 段差: 8 列。k 列目は Y = k*(ch-1)/7
    text_at(11, 2, &format!("Y 段差（Y=0〜{}）", ch - 1));
    for k in 0..8 {
        s += &place_at(
            12,
            2 + 3 * k,
            &format!("i=2,p={},Y={},q=2", k + 1, k * (ch - 1) / 7),
        );
    }
    // 切り出し: 左に全体、右に x=40 y=30 w=200 h=120 を X=3 Y=2 で
    let c0 = 30;
    let c1 = c0 + 300u32.div_ceil(cw) + 2;
    text_at(1, c0, "全体 300x200");
    text_at(1, c1, "x=40 y=30 w=200 h=120 X=3 Y=2");
    s += &place_at(2, c0, "i=3,p=1,q=2");
    s += &place_at(2, c1, "i=3,p=2,x=40,y=30,w=200,h=120,X=3,Y=2,q=2");
    out(&s);

    let need_cols = c1 + 200u32.div_ceil(cw) + 2;
    let top = (2 + 200u32.div_ceil(ch) + 1).max(14);
    let lines = [
        "成功: ① 左上の赤い縦棒が 1 行ごとに少しずつ右へずれ、斜めの線に見える".to_string(),
        "      ② その下の赤い横棒（2 セル幅を 3 列おき。間の 1 セルの隙間は正常）が右へ行くごとに少しずつ下がり、階段に見える".to_string(),
        "      ③ 右の切り出しは四辺すべてに赤い 1px の線があり、その外側の黒が見えない".to_string(),
        "失敗の例: 棒が一直線に揃う → X / Y が無視されている。黒い帯が見える・赤線が欠ける → 矩形が 1px ずれている".to_string(),
        format!("画面が狭いと右の画像が切れます（必要な幅の目安: {need_cols} 列）"),
        "s: スクロール試験へ  Ctrl-L: 再描画  q: 終了".to_string(),
    ];
    for (r, l) in (top..g.rows.saturating_sub(1)).zip(lines.iter().chain(errors.iter())) {
        text_at(r, 0, &fit(l, g.cols));
    }
}

/// 300x200 の黒地。(40,30) から 200x120 の領域を明るくし、その一番外側の画素を赤くする。
fn crop_target() -> Canvas {
    let mut c = Canvas::new(300, 200, BLACK);
    c.fill(40, 30, 200, 120, [235, 235, 235, 255]);
    for y in 30..150 {
        for x in 40..240 {
            if x % 10 == 0 || y % 10 == 0 {
                c.set(x, y, [170, 170, 170, 255]);
            }
        }
    }
    c.outline(40, 30, 200, 120, RED);
    c
}

/// 疑似ページ。白地に 20px 方眼、100px ごとに y 座標の数字、四辺に赤い 1px 枠。
fn fake_page(w: u32, h: u32, n: u32, tint: [u8; 4]) -> Canvas {
    let mut c = Canvas::new(w, h, WHITE);
    c.grid(20, [228, 228, 228, 255]);
    for y in (0..h).step_by(100) {
        c.fill(0, y, w, 1, [150, 150, 150, 255]);
        c.text(4, y + 4, &format!("y={y}"), 2, [90, 90, 90, 255]);
    }
    c.fill(1, 1, w - 2, 40, tint);
    c.text(w / 2 - 20, 6, &format!("p{n}"), 5, BLACK);
    c.outline(0, 0, w, h, RED);
    c
}

//! Phase 0 検証 4: マウス座標。SGR（1006）と SGR-Pixels（1016）で画素座標が届くか、
//! crossterm の SGR パーサがその値を column / row にそのまま入れて返すかを見る。
//! クリックした位置に赤い十字（Kitty 画像）を置くので、ポインタの先と十字の中心が合うかで判定する。
//!
//! 実行:
//!   cargo run --example c4_mouse                 # 自前のパーサ、1016 あり
//!   cargo run --example c4_mouse -- --crossterm  # crossterm の event::read、1016 あり
//!   cargo run --example c4_mouse -- --cells      # 1016 なし（セル座標）。比較用
#[path = "common/mod.rs"]
mod common;

use std::time::Duration;

use common::*;

struct State {
    cw: u32,
    ch: u32,
    pixels: bool,
    base: u32,
    seq: u32,
    min: (u32, u32),
    counts: [u32; 4], // 押す、離す、ドラッグ、ホイール
    last_raw: String,
    last: String,
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let use_crossterm = args.iter().any(|a| a == "--crossterm");
    let pixels = !args.iter().any(|a| a == "--cells");

    let screen = Screen::enter()?;
    let rx = (!use_crossterm).then(spawn_reader);
    let (cw, ch, src) = match &rx {
        Some(rx) => cell_size(rx),
        None => Geom::now()
            .cell()
            .map_or((8, 16, "仮定値"), |(w, h)| (w, h, "TIOCGWINSZ")),
    };
    out("\x1b[?1000h\x1b[?1002h\x1b[?1006h");
    if pixels {
        out("\x1b[?1016h");
    }
    // 十字: 21x21、透明地に赤の縦横線、中心 1px は白
    let mut m = Canvas::new(21, 21, CLEAR);
    m.fill(0, 10, 21, 1, RED);
    m.fill(10, 0, 1, 21, RED);
    m.set(10, 10, WHITE);
    out(&send_rgba(1, &m, 2));

    let mut st = State {
        cw,
        ch,
        pixels,
        // Rex の SGR-Pixels は 0 始まり（検証 4 で x=0 を観測）。crossterm は受け取った値から 1 を引いて返す。
        base: 0,
        seq: 0,
        min: (u32::MAX, u32::MAX),
        counts: [0; 4],
        last_raw: String::new(),
        last: String::new(),
    };
    let mode = format!(
        "{}、{}",
        if pixels {
            "SGR-Pixels 1016"
        } else {
            "SGR セル 1006"
        },
        if use_crossterm {
            "crossterm の event::read"
        } else {
            "自前のパーサ"
        }
    );
    draw(&st, &mode, src);

    loop {
        if let Some(rx) = &rx {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Ev::Key(b'q' | 3)) => break, // 3 = Ctrl-C
                Ok(Ev::Key(b'b')) => st.base = 1 - st.base,
                Ok(Ev::Key(b'c')) => out(&delete_all_placements()),
                Ok(Ev::Csi(s)) => {
                    if let Some(mo) = parse_sgr_mouse(&s) {
                        st.last_raw = format!("ESC[{s}");
                        on_mouse(&mut st, mo.button, mo.press, mo.x, mo.y);
                    }
                }
                Ok(_) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            }
        } else {
            use crossterm::event::{
                Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind, poll, read,
            };
            if !poll(Duration::from_millis(200))? {
                continue;
            }
            match read()? {
                Event::Key(k)
                    if k.code == KeyCode::Char('q')
                        || (k.code == KeyCode::Char('c')
                            && k.modifiers.contains(KeyModifiers::CONTROL)) =>
                {
                    break;
                }
                Event::Key(k) if k.code == KeyCode::Char('c') => out(&delete_all_placements()),
                Event::Mouse(me) => {
                    st.last_raw = format!(
                        "crossterm: {:?} column={} row={}",
                        me.kind, me.column, me.row
                    );
                    let btn = |b: MouseButton| match b {
                        MouseButton::Left => 0,
                        MouseButton::Middle => 1,
                        MouseButton::Right => 2,
                    };
                    let (b, press) = match me.kind {
                        MouseEventKind::Down(b) => (btn(b), true),
                        MouseEventKind::Up(b) => (btn(b), false),
                        MouseEventKind::Drag(b) => (btn(b) + 32, true),
                        MouseEventKind::ScrollUp => (64, true),
                        MouseEventKind::ScrollDown => (65, true),
                        _ => (35, true),
                    };
                    on_mouse(&mut st, b, press, me.column.into(), me.row.into());
                }
                other => st.last_raw = format!("crossterm: その他 {other:?}"),
            }
        }
        draw(&st, &mode, src);
    }

    drop(screen);
    println!("c4: {mode}、セル {cw}x{ch}px（{src}）");
    println!("c4: 最後の入力: {} / {}", st.last_raw, st.last);
    println!(
        "c4: 最小値 x={} y={}  押す={} 離す={} ドラッグ={} ホイール={}",
        st.min.0, st.min.1, st.counts[0], st.counts[1], st.counts[2], st.counts[3]
    );
    Ok(())
}

fn on_mouse(st: &mut State, button: u32, press: bool, x: u32, y: u32) {
    let kind = if button >= 64 {
        3
    } else if button & 32 != 0 {
        2
    } else if press {
        0
    } else {
        1
    };
    st.counts[kind] += 1;
    st.min = (st.min.0.min(x), st.min.1.min(y));
    // 十字の中心にする画素（0 始まり）
    let (px, py) = if st.pixels {
        (x.saturating_sub(st.base), y.saturating_sub(st.base))
    } else {
        let (c, r) = (x.saturating_sub(st.base), y.saturating_sub(st.base));
        (c * st.cw + st.cw / 2, r * st.ch + st.ch / 2)
    };
    st.last = format!(
        "ボタン={button} {} x={x} y={y} → 中心 ({px},{py})px、セル換算 列{} 行{}",
        ["押す", "離す", "ドラッグ", "ホイール"][kind],
        px / st.cw,
        py / st.ch
    );
    if kind == 0 || kind == 2 {
        let (tx, ty) = (px.saturating_sub(10), py.saturating_sub(10));
        st.seq = st.seq % 50 + 1;
        out(&place_at(
            ty / st.ch,
            tx / st.cw,
            &format!("i=1,p={},X={},Y={},q=2", st.seq, tx % st.cw, ty % st.ch),
        ));
    }
}

fn draw(st: &State, mode: &str, src: &str) {
    let cols = Geom::now().cols;
    let lines = [
        format!("c4 マウス座標（{mode}）セル {}x{}px（{src}）", st.cw, st.ch),
        format!(
            "クリック・ドラッグで赤い十字を置く。b: 原点を {} 始まりとして描き直す  c: 十字を消す  q: 終了",
            1 - st.base
        ),
        format!("生の入力: {}", st.last_raw),
        format!("解釈（原点 {} 始まり）: {}", st.base, st.last),
        format!(
            "最小値: x={} y={}（ブロック左上の角をクリックして、0 と 1 のどちらが出るかを見る）",
            st.min.0, st.min.1
        ),
        format!(
            "受信数: 押す={} 離す={} ドラッグ={} ホイール={}",
            st.counts[0], st.counts[1], st.counts[2], st.counts[3]
        ),
        "成功: 十字の中心がポインタの先端に重なる（画素モード）。生の入力の x,y がセル数より明らかに大きい".to_string(),
    ];
    for (i, l) in lines.iter().enumerate() {
        line_at(i as u32, &fit(l, cols));
    }
}

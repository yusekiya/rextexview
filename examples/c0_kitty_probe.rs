//! Phase 0 補助: Kitty graphics の基本動作の切り分け。
//! c1 で画像が 1 枚も出なかったため、転送と表示の組み合わせを 1 つずつ試し、端末の応答（APC）をすべて表示する。
//! まず主画面で試し、`a` を押すと代替画面（ESC[?1049h。c1〜c9 はこちらで描く）で同じものを試す。
//! `e` を押すと、転送した画像のデータが画面の消去（ESC[2J など）で消えるかを、その画面で試す。
//!
//! 実行: cargo run --example c0_kitty_probe
#[path = "common/mod.rs"]
mod common;

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use common::*;

const W: u32 = 32;
const H: u32 = 24;
const IMG_COL: u32 = 72;

/// raw モードだけを入れる（代替画面には入らない）。drop で画像を消して元に戻す。
struct Raw;

impl Drop for Raw {
    fn drop(&mut self) {
        out("\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?1049l\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?25h");
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

struct Case {
    label: &'static str,
    /// 応答の数の見込み（q=0 の命令の数）
    expect: usize,
}

const CASES: [Case; 12] = [
    Case {
        label: "a=T f=32 t=d、1 チャンク・m なし",
        expect: 1,
    },
    Case {
        label: "a=T f=32 t=d、m=0 付き（c1〜c9 の書き方）",
        expect: 1,
    },
    Case {
        label: "a=T f=24 t=d（RGB）",
        expect: 1,
    },
    Case {
        label: "a=T f=100 t=d（PNG、2 チャンク）",
        expect: 1,
    },
    Case {
        label: "a=T f=100 t=f（PNG ファイル）",
        expect: 1,
    },
    Case {
        label: "a=t → a=p（C なし）",
        expect: 2,
    },
    Case {
        label: "a=t → a=p C=1",
        expect: 2,
    },
    Case {
        label: "a=t → a=p C=1 X=7 Y=5",
        expect: 2,
    },
    Case {
        label: "a=t → a=p C=1 x=8 y=4 w=16 h=12（切り出し）",
        expect: 2,
    },
    Case {
        label: "a=t → a=p C=1 p=3（配置 ID）",
        expect: 2,
    },
    Case {
        label: "a=t → a=p C=1 c=4 r=1（セルに合わせて拡大）",
        expect: 2,
    },
    Case {
        label: "a=t q=1 → a=p q=2（c1 と同じ。応答なしが正常）",
        expect: 0,
    },
];

fn main() -> anyhow::Result<()> {
    crossterm::terminal::enable_raw_mode()?;
    let raw = Raw;
    let rx = spawn_reader();
    let (cw, ch, src) = cell_size(&rx);
    let csi16 = query_csi_t(&rx, 16, Duration::from_millis(500))
        .map(|(h, w, _)| format!("{w}x{h}px"))
        .unwrap_or_else(|| "応答なし".into());
    let dir = std::env::temp_dir().join(format!("rextexview-c0-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;

    out("\x1b[?25l\x1b[2J\x1b[H");
    let head = format!(
        "c0 Kitty graphics の切り分け  セル {cw}x{ch}px（{src}）、CSI 16 t: {csi16}  TERM_PROGRAM={}  REX_BLOCK={}",
        std::env::var("TERM_PROGRAM").unwrap_or_default(),
        if std::env::var_os("REX_BLOCK").is_some() {
            "あり"
        } else {
            "なし"
        }
    );
    let main_res = run(&rx, &dir, "主画面", 100, &head);
    let keys = "a: 代替画面で試す  e: 消去の試験  q: 終了";
    line_at(
        3 + CASES.len() as u32,
        &format!(
            "成功: 右の列（{} 列目）に番号付きの色の四角が並ぶ。8 は少し右下にずれ、9 は一部だけ、11 は横長。 {keys}",
            IMG_COL + 1
        ),
    );

    let mut alt_res = Vec::new();
    let mut erase_res: Vec<(&str, Vec<String>)> = Vec::new();
    let mut screen = "主画面";
    while let Some(Ev::Key(k)) = wait_for(&rx, Duration::from_secs(3600), |e| {
        matches!(e, Ev::Key(b'a' | b'e' | b'q' | 3))
    }) {
        match k {
            b'a' if screen == "主画面" => {
                screen = "代替画面";
                out("\x1b[?1049h\x1b[2J\x1b[H");
                alt_res = run(&rx, &dir, screen, 200, &head);
                line_at(
                    3 + CASES.len() as u32,
                    "成功の見え方は主画面と同じ。 e: 消去の試験  q: 終了",
                );
            }
            b'e' => {
                let base = if screen == "主画面" { 300 } else { 400 };
                erase_res.push((screen, erase_tests(&rx, screen, base, &head)));
            }
            b'q' | 3 => break,
            _ => {}
        }
    }

    drop(raw);
    let _ = std::fs::remove_dir_all(&dir);
    println!("{head}");
    for (name, res) in [("主画面", &main_res), ("代替画面", &alt_res)] {
        for (k, r) in res.iter().enumerate() {
            println!("c0: {name} {:>2}. {}  応答: {r}", k + 1, CASES[k].label);
        }
    }
    for (name, res) in &erase_res {
        for (k, r) in res.iter().enumerate() {
            println!("c0: {name} 消去 {}. {}  {r}", k + 1, ERASES[k]);
        }
    }
    Ok(())
}

/// 12 通りを順に試し、各行に応答を書く。戻り値は各行の応答の文字列。
fn run(rx: &Receiver<Ev>, dir: &std::path::Path, name: &str, base: u32, head: &str) -> Vec<String> {
    line_at(0, &fit(head, Geom::now().cols));
    line_at(
        1,
        &format!(
            "--- {name}: 各行の右（{}列目）に画像が出るはず ---",
            IMG_COL + 1
        ),
    );
    let mut results = Vec::new();
    for (k, case) in CASES.iter().enumerate() {
        let k = k as u32;
        let id = base + k + 1;
        let row = 2 + k;
        let img = tile(k + 1);
        let rgba = &img.px;
        let at = format!("\x1b[{};{}H", row + 1, IMG_COL + 1);
        let place = |keys: &str| format!("{at}{}", apc(&format!("a=p,i={id},q=0,{keys}"), ""));
        let raw_t = |q: u8| transmit_direct(&format!("a=t,i={id},f=32,s={W},v={H}"), q, rgba);
        let cmd = match k + 1 {
            1 => format!(
                "{at}{}",
                apc(
                    &format!("a=T,i={id},f=32,s={W},v={H},q=0"),
                    &B64.encode(rgba)
                )
            ),
            2 => format!(
                "{at}{}",
                transmit_direct(&format!("a=T,i={id},f=32,s={W},v={H}"), 0, rgba)
            ),
            3 => format!(
                "{at}{}",
                transmit_direct(&format!("a=T,i={id},f=24,s={W},v={H}"), 0, &img.rgb())
            ),
            4 => format!(
                "{at}{}",
                transmit_direct(&format!("a=T,i={id},f=100"), 0, &png_rgba(W, H, rgba))
            ),
            5 => {
                let path = dir.join(format!("c0-{id}.png"));
                let _ = std::fs::write(&path, png_rgba(W, H, rgba));
                format!(
                    "{at}{}",
                    transmit_path(&format!("a=T,i={id},f=100"), 0, 'f', &path)
                )
            }
            6 => raw_t(0) + &place(""),
            7 => raw_t(0) + &place("C=1"),
            8 => raw_t(0) + &place("C=1,X=7,Y=5"),
            9 => raw_t(0) + &place("C=1,x=8,y=4,w=16,h=12"),
            10 => raw_t(0) + &place("C=1,p=3"),
            11 => raw_t(0) + &place("C=1,c=4,r=1"),
            _ => raw_t(1) + &format!("{at}{}", apc(&format!("a=p,i={id},C=1,q=2"), "")),
        };
        let t0 = Instant::now();
        out(&cmd);
        let replies = collect(rx, case.expect, Duration::from_millis(1500));
        let r = if replies.is_empty() {
            format!("なし（{:.0} ms 待った）", ms(t0))
        } else {
            format!("{}  {:.0} ms", replies.join(" "), ms(t0))
        };
        line_at(
            row,
            &fit(&format!("{:>2}. {}  → {r}", k + 1, case.label), IMG_COL - 1),
        );
        results.push(r);
    }
    results
}

/// 消去の試験。各行で、転送 → 配置 → 消去 → 同じ画像をもう一度配置、の応答を見る。
const ERASES: [&str; 7] = [
    "ESC[2J（画面全体）",
    "ESC[H ESC[J（先頭から下）",
    "ESC[3J（スクロールバック）",
    "ESC[2K（画像のある行）",
    "ESC[?1049h ESC[?1049l（または逆）の往復",
    "a=d,d=a（配置だけ削除）",
    "a=d,d=I（この画像のデータも削除。ENOENT が正常）",
];

/// 消去のあとで配置し直した応答が OK ならデータが残っている、ENOENT ならデータが消えた。
fn erase_tests(rx: &Receiver<Ev>, screen: &str, base: u32, head: &str) -> Vec<String> {
    let col = IMG_COL.min(Geom::now().cols.saturating_sub(10));
    let mut results: Vec<String> = Vec::new();
    let draw = |results: &[String]| {
        line_at(0, &fit(head, Geom::now().cols));
        line_at(
            1,
            &format!(
                "--- {screen}: 消去の試験（転送 / 配置 / 消去のあとの再配置。再配置が ENOENT ならデータが消えた）---"
            ),
        );
        for (k, r) in results.iter().enumerate() {
            line_at(
                2 + k as u32,
                &fit(&format!("{}. {}  → {r}", k + 1, ERASES[k]), col - 1),
            );
        }
    };
    for (k, _) in ERASES.iter().enumerate() {
        let k = k as u32;
        let id = base + k + 1;
        let row = 2 + k;
        let img = tile(k + 1);
        let at = format!("\x1b[{};{}H", row + 1, col + 1);
        out(&transmit_direct(
            &format!("a=t,i={id},f=32,s={W},v={H}"),
            0,
            &img.px,
        ));
        let t = collect(rx, 1, Duration::from_millis(1000));
        out(&format!(
            "{at}{}",
            apc(&format!("a=p,i={id},p=1,C=1,q=0"), "")
        ));
        let p = collect(rx, 1, Duration::from_millis(1000));
        let erase = match k + 1 {
            1 => "\x1b[2J".to_string(),
            2 => "\x1b[H\x1b[J".to_string(),
            3 => "\x1b[3J".to_string(),
            4 => format!("\x1b[{};1H\x1b[2K", row + 1),
            5 if screen == "主画面" => "\x1b[?1049h\x1b[?1049l".to_string(),
            5 => "\x1b[?1049l\x1b[?1049h".to_string(),
            6 => apc("a=d,d=a,q=2", ""),
            _ => apc(&format!("a=d,d=I,i={id},q=2"), ""),
        };
        out(&erase);
        out(&format!(
            "{at}{}",
            apc(&format!("a=p,i={id},p=2,C=1,X=4,Y=4,q=0"), "")
        ));
        let r = collect(rx, 1, Duration::from_millis(1000));
        let s = |v: Vec<String>| {
            if v.is_empty() {
                "なし".to_string()
            } else {
                v.join(" ")
            }
        };
        // 判定に使う再配置の応答を先に置く（画面幅で切れても残るように）
        results.push(format!("再配置 {}（転送 {}、配置 {}）", s(r), s(t), s(p)));
        draw(&results);
    }
    line_at(
        3 + ERASES.len() as u32,
        "画像は見えなくても構わない（応答で判定する）。 e: もう一度  q: 終了",
    );
    results
}

/// APC の応答を n 個（n = 0 なら timeout まで）集める。
fn collect(rx: &Receiver<Ev>, n: usize, timeout: Duration) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    let mut v = Vec::new();
    while n == 0 || v.len() < n {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match rx.recv_timeout(left) {
            Ok(Ev::Apc(s, _)) => v.push(format!("[{s}]")),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    v
}

/// 32x24 の色付きの四角に番号を描く。
fn tile(n: u32) -> Canvas {
    let colors = [
        [220, 50, 50, 255],
        [230, 140, 30, 255],
        [200, 190, 30, 255],
        [60, 170, 60, 255],
        [40, 160, 160, 255],
        [50, 110, 220, 255],
        [130, 80, 210, 255],
        [200, 70, 170, 255],
    ];
    let mut c = Canvas::new(W, H, colors[(n as usize - 1) % colors.len()]);
    c.outline(0, 0, W, H, WHITE);
    c.text(4, 7, &n.to_string(), 2, WHITE);
    c
}

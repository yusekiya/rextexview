//! Phase 0 検証 9: リモート（Linux の Rex サーバー経由）での応答性。
//! 実際の PDF を幅合わせでラスタライズし、本体と同じ方法（1 ページ 1 回の転送、ソース矩形 + Y オフセットの配置）で
//! 連続スクロールする。ページごとにラスタライズ・PNG 化・送信・端末の応答（OK）までの時間を測り、終了時に集計を出す。
//!
//! キー: j/k 3 行  d/u 半画面  f/b/Space 1 画面  J/K 前後のページ  g/G 先頭/末尾
//!       a 末尾まで自動スクロール（1 行ずつ 60 Hz）して、直後の往復時間を測る  q 終了
//!
//! 実行: cargo run --release --features mupdf --example c9_remote_scroll -- <PDF> [--transfer f|d] [--prefetch N] [--max-width PX] [--storage]
//!   --transfer の既定: REX_BLOCK があれば f（ファイル渡し）、なければ d（base64 直送）
//!   --budget MB: 端末に置いておく画像の量の上限（RGBA に展開した大きさ。既定 100）。Rex は約 113〜135 MB を超えると古い画像を消す
//!   --storage: スクロールはせず、全ページを 1 枚ずつ転送し、そのたびに送った画像が端末に残っているかを問い合わせる
//!              （端末の画像の保存量の上限を調べる）
#[path = "common/mod.rs"]
mod common;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::Context;
use mupdf::{Colorspace, Document, ImageFormat, Matrix};

use common::*;

const GAP: u32 = 8;
const PROBE_ID: u32 = 999_999;

struct Stat {
    page: u32,
    raster: f64,
    png: f64,
    bytes: usize,
    send: f64,
    t0: Instant,
    ack: Option<f64>,
    reply: String,
}

struct Bench {
    stats: Vec<Stat>,
    pending: HashMap<u32, usize>,
    keys: Vec<u8>,
    acked: usize,
    /// 配置（q=1）に ENOENT が返った画像。端末に消されたので送り直す
    lost: Vec<u32>,
}

impl Bench {
    /// 1 件の入力を処理する。応答は Stat に記録し、キーは keys に溜める。until の応答なら往復時間を返す。
    fn handle(&mut self, ev: Ev, until: Option<(u32, Instant)>) -> Option<f64> {
        match &ev {
            Ev::Key(k) => self.keys.push(*k),
            Ev::Apc(_, at) => {
                let (id, msg) = kitty_reply(&ev)?;
                if let Some((want, t0)) = until
                    && id == want
                {
                    return Some(at.duration_since(t0).as_secs_f64() * 1000.0);
                }
                if msg.starts_with("ENOENT") && !self.pending.contains_key(&id) {
                    self.lost.push(id);
                    return None;
                }
                if let Some(i) = self.pending.remove(&id) {
                    let s = &mut self.stats[i];
                    s.ack = Some(at.duration_since(s.t0).as_secs_f64() * 1000.0);
                    s.reply = msg;
                    self.acked += 1;
                }
            }
            Ev::Csi(_) => {}
        }
        None
    }

    /// 溜まっている入力を処理する。until があれば、その応答が来るまで最長 timeout 待つ。
    fn pump(
        &mut self,
        rx: &Receiver<Ev>,
        until: Option<(u32, Instant)>,
        timeout: Duration,
    ) -> Option<f64> {
        let deadline = Instant::now() + timeout;
        loop {
            let ev = if until.is_some() {
                rx.recv_timeout(deadline.checked_duration_since(Instant::now())?)
                    .ok()?
            } else {
                rx.try_recv().ok()?
            };
            if let Some(r) = self.handle(ev, until) {
                return Some(r);
            }
        }
    }

    fn rtt(&mut self, rx: &Receiver<Ev>) -> Option<f64> {
        let t0 = Instant::now();
        out(&apc(&format!("a=q,i={PROBE_ID},s=1,v=1,f=24,t=d"), "AAAA"));
        self.pump(rx, Some((PROBE_ID, t0)), Duration::from_secs(10))
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pdf = args
        .first()
        .context("使い方: c9_remote_scroll <PDF> [--transfer f|d] [--prefetch N] [--max-width PX]")?
        .clone();
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let default_t = if std::env::var_os("REX_BLOCK").is_some() {
        "f"
    } else {
        "d"
    };
    let transfer = opt("--transfer").unwrap_or_else(|| default_t.into());
    let prefetch: usize = opt("--prefetch").and_then(|s| s.parse().ok()).unwrap_or(2);
    let max_w: u32 = opt("--max-width")
        .and_then(|s| s.parse().ok())
        .unwrap_or(2000);
    let budget_mb: u64 = opt("--budget").and_then(|s| s.parse().ok()).unwrap_or(100);

    let doc = Document::open(pdf.as_str())?;
    let n = doc.page_count()? as usize;
    let mut dims = Vec::with_capacity(n);
    for p in 0..n {
        let b = doc.load_page(p as i32)?.bounds()?;
        dims.push((b.x1 - b.x0, b.y1 - b.y0));
    }
    let dir = std::env::temp_dir().join(format!("rextexview-c9-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;

    let screen = Screen::enter()?;
    let rx = spawn_reader();
    let (cw, ch, src) = cell_size(&rx);
    let g = Geom::now();
    let view_w = if g.width > 0 { g.width } else { g.cols * cw };
    let vh = g.rows.saturating_sub(1) * ch;
    let target_w = view_w.saturating_sub(2 * cw).clamp(100, max_w);
    let left = view_w.saturating_sub(target_w) / 2;
    let mut slots = Vec::with_capacity(n);
    let mut scales = Vec::with_capacity(n);
    let mut y = 0;
    for (i, (w, h)) in dims.iter().enumerate() {
        let s = target_w as f32 / w;
        let ph = (h * s).round() as u32;
        slots.push(Slot {
            id: i as u32 + 1,
            y,
            w: target_w,
            h: ph,
        });
        scales.push(s);
        y += ph + GAP;
    }
    let total = y.saturating_sub(GAP);

    let mut bench = Bench {
        stats: Vec::new(),
        pending: HashMap::new(),
        keys: Vec::new(),
        acked: 0,
        lost: Vec::new(),
    };
    let rtt0 = bench.rtt(&rx);
    if args.iter().any(|a| a == "--storage") {
        let lines = storage_test(&rx, &doc, &slots, &scales, &transfer, &dir, &g)?;
        drop(screen);
        let _ = std::fs::remove_dir_all(&dir);
        println!("c9: {pdf}  {n} ページ  転送 t={transfer}  ページ {target_w}px 幅");
        for l in lines {
            println!("c9: {l}");
        }
        return Ok(());
    }
    let max_scroll = total.saturating_sub(vh);
    // 端末に置く量の上限から先読みの枚数を決める（見えているのは最大 2 枚として、前後に同じ枚数ずつ）
    let page_bytes = slots
        .iter()
        .map(|s| u64::from(s.w) * u64::from(s.h) * 4)
        .max()
        .unwrap_or(1);
    let max_pages = (budget_mb * 1_000_000 / page_bytes).max(2) as usize;
    let prefetch = prefetch.min((max_pages - 2) / 2);
    let mut resent = 0usize;
    let mut resident: HashSet<u32> = HashSet::new();
    let mut placed: Vec<u32> = Vec::new();
    let mut scroll = 0u32;
    let mut extra = String::new();
    let mut auto: Option<(Instant, u32)> = None;
    let (mut need_place, mut need_status) = (true, true);

    loop {
        scroll = scroll.min(max_scroll);
        let cur = slots
            .iter()
            .rposition(|sl| sl.y <= scroll + vh / 2)
            .unwrap_or(0);
        if need_place {
            let vis = visible(&slots, scroll, vh, left, (cw, ch));
            let first = vis.first().map_or(0, |v| v.id as usize - 1);
            let last = vis.last().map_or(0, |v| v.id as usize - 1);
            // 見えているページ、次に先読み（後ろ優先）の順で転送する
            let mut want: Vec<usize> = (first..=last).collect();
            for d in 1..=prefetch {
                if last + d < n {
                    want.push(last + d);
                }
                if first >= d {
                    want.push(first - d);
                }
            }
            for p in want {
                let id = p as u32 + 1;
                if resident.insert(id) {
                    let st = send_page(&doc, p, scales[p], &transfer, &dir)?;
                    bench.pending.insert(id, bench.stats.len());
                    bench.stats.push(st);
                }
            }
            // 先読みの範囲の外の画像を消す（端末に置く量を上限以下に保つ）
            let (lo, hi) = (first.saturating_sub(prefetch), last + prefetch);
            resident.retain(|id| {
                let keep = (lo..=hi).contains(&(*id as usize - 1));
                if !keep {
                    out(&delete_image(*id));
                }
                keep
            });
            // 配置（前回あって今回ないものは配置を消す）。1 回の write にまとめる
            let mut s = String::new();
            for id in &placed {
                if !vis.iter().any(|v| v.id == *id) {
                    s += &delete_placement(*id, 1);
                }
            }
            for v in &vis {
                // q=1: エラーのときだけ応答させる。ENOENT（端末に消された）なら送り直す
                s += &place_vis(v).replace(",q=2", ",q=1");
            }
            out(&s);
            placed = vis.iter().map(|v| v.id).collect();
            need_place = false;
            need_status = true;
        }
        if need_status {
            let latest = bench.stats.last().map(|st| {
                format!(
                    "直近 p{}: ラスタ {:.0}ms PNG {:.0}ms {}KB 送信 {:.0}ms 応答 {}",
                    st.page,
                    st.raster,
                    st.png,
                    st.bytes / 1024,
                    st.send,
                    st.ack.map_or("待ち".into(), |a| format!("{a:.0}ms"))
                )
            });
            line_at(
                g.rows - 1,
                &fit(
                    &format!(
                        "p{}/{n} {scroll}px | t={transfer} 先読み{prefetch} | {} | 往復 {} | {extra}",
                        cur + 1,
                        latest.unwrap_or_default(),
                        rtt0.map_or("?".into(), |r| format!("{r:.0}ms"))
                    ),
                    g.cols,
                ),
            );
            need_status = false;
        }

        if let Some((t0, steps)) = auto {
            if scroll >= max_scroll {
                auto = None;
                let el = ms(t0);
                let r = bench.rtt(&rx);
                extra = format!(
                    "自動 {steps} 段 {el:.0}ms、直後の往復 {}",
                    r.map_or("応答なし".into(), |r| format!("{r:.0}ms"))
                );
                need_status = true;
            } else {
                scroll += ch;
                auto = Some((t0, steps + 1));
                need_place = true;
                std::thread::sleep(Duration::from_millis(16));
                bench.pump(&rx, None, Duration::ZERO);
                for id in std::mem::take(&mut bench.lost) {
                    if resident.remove(&id) {
                        resent += 1;
                    }
                }
                if bench.keys.iter().any(|k| matches!(k, b'q' | 3)) {
                    break;
                }
            }
            continue;
        }

        let acked = bench.acked;
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ev) => {
                bench.handle(ev, None);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        bench.pump(&rx, None, Duration::ZERO);
        need_status |= bench.acked != acked;
        for id in std::mem::take(&mut bench.lost) {
            if resident.remove(&id) {
                resent += 1;
                need_place = true;
            }
        }
        let keys = std::mem::take(&mut bench.keys);
        need_place |= !keys.is_empty();
        let page_top = |i: usize| slots.get(i).map_or(max_scroll, |s| s.y);
        if keys.iter().any(|k| matches!(k, b'q' | 3)) {
            break;
        }
        for k in keys {
            match k {
                b'j' => scroll += 3 * ch,
                b'k' => scroll = scroll.saturating_sub(3 * ch),
                b'd' => scroll += vh / 2,
                b'u' => scroll = scroll.saturating_sub(vh / 2),
                b'f' | b' ' => scroll += vh,
                b'b' => scroll = scroll.saturating_sub(vh),
                b'J' => scroll = page_top(cur + 1),
                b'K' => scroll = page_top(cur.saturating_sub(1)),
                b'g' => scroll = 0,
                b'G' => scroll = max_scroll,
                b'a' => auto = Some((Instant::now(), 0)),
                _ => {}
            }
        }
    }

    bench.pump(&rx, None, Duration::ZERO);
    drop(screen);
    let _ = std::fs::remove_dir_all(&dir);
    println!(
        "c9: {pdf}  {n} ページ  転送 t={transfer}  先読み {prefetch}（上限 {budget_mb} MB、1 ページ {} MB）  セル {cw}x{ch}px（{src}）  ページ幅 {target_w}px",
        page_bytes / 1_000_000
    );
    println!("c9: 端末に消されていた画像を送り直した回数: {resent}");
    println!(
        "c9: 開始時の往復（a=q）: {}",
        rtt0.map_or("応答なし".into(), |r| format!("{r:.1} ms"))
    );
    println!(
        "c9: {:>4} {:>9} {:>8} {:>8} {:>9} {:>9}  応答",
        "page", "ラスタms", "PNGms", "KB", "送信ms", "応答ms"
    );
    for s in &bench.stats {
        println!(
            "c9: {:>4} {:>9.1} {:>8.1} {:>8} {:>9.1} {:>9}  {}",
            s.page,
            s.raster,
            s.png,
            s.bytes / 1024,
            s.send,
            s.ack.map_or("-".into(), |a| format!("{a:.1}")),
            s.reply
        );
    }
    let k = bench.stats.len().max(1) as f64;
    let acks: Vec<f64> = bench.stats.iter().filter_map(|s| s.ack).collect();
    println!(
        "c9: 平均 ラスタ {:.1} ms、PNG {:.1} ms、{:.0} KB、送信 {:.1} ms、応答 {:.1} ms（最大 {:.1} ms、応答 {}/{}）",
        bench.stats.iter().map(|s| s.raster).sum::<f64>() / k,
        bench.stats.iter().map(|s| s.png).sum::<f64>() / k,
        bench.stats.iter().map(|s| s.bytes).sum::<usize>() as f64 / k / 1024.0,
        bench.stats.iter().map(|s| s.send).sum::<f64>() / k,
        acks.iter().sum::<f64>() / acks.len().max(1) as f64,
        acks.iter().cloned().fold(0.0, f64::max),
        acks.len(),
        bench.stats.len()
    );
    if !extra.is_empty() {
        println!("c9: {extra}");
    }
    Ok(())
}

/// 全ページを順に転送し、1 枚ごとに、それまでに送った画像が残っているかを a=p（q=0）で問い合わせる。
/// 端末の中の画像は RGBA に展開されるので、量は 幅 x 高さ x 4 バイトで数える。
fn storage_test(
    rx: &Receiver<Ev>,
    doc: &Document,
    slots: &[Slot],
    scales: &[f32],
    transfer: &str,
    dir: &std::path::Path,
    g: &Geom,
) -> anyhow::Result<Vec<String>> {
    let mut lines = Vec::new();
    let mut total = 0u64;
    let mut gone_seen: HashSet<u32> = HashSet::new();
    let (row, col) = (g.rows.saturating_sub(1), g.cols.saturating_sub(1));
    for (p, slot) in slots.iter().enumerate() {
        let st = send_page(doc, p, scales[p], transfer, dir)?;
        let reply = wait_kitty(rx, st.page, Duration::from_secs(10)).unwrap_or("応答なし".into());
        total += u64::from(slot.w) * u64::from(slot.h) * 4;
        // それまでに送った画像が残っているか
        let mut gone = Vec::new();
        for id in 1..=st.page {
            out(&place_at(row, col, &format!("i={id},p=2,c=1,r=1,q=0")));
            let r = wait_kitty(rx, id, Duration::from_secs(2)).unwrap_or("応答なし".into());
            out(&delete_placement(id, 2));
            if r != "OK" {
                gone.push(id);
            }
        }
        let newly: Vec<u32> = gone
            .iter()
            .copied()
            .filter(|id| gone_seen.insert(*id))
            .collect();
        let l = format!(
            "p{:>2} 送信 {reply}  展開後の累計 {:>5} MB  残っている {:>2}/{:>2}{}",
            st.page,
            total / 1_000_000,
            st.page as usize - gone.len(),
            st.page,
            if newly.is_empty() {
                String::new()
            } else {
                format!("  新たに消えた: {newly:?}")
            }
        );
        line_at(p as u32 % row.max(1), &fit(&l, g.cols));
        lines.push(l);
    }
    Ok(lines)
}

fn send_page(
    doc: &Document,
    p: usize,
    scale: f32,
    transfer: &str,
    dir: &std::path::Path,
) -> anyhow::Result<Stat> {
    let id = p as u32 + 1;
    let t = Instant::now();
    let page = doc.load_page(p as i32)?;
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
    let png_ms = ms(t);
    let keys = format!("a=t,i={id},f=100");
    let t0 = Instant::now();
    if transfer == "f" {
        let path = dir.join(format!("p{id}.png"));
        std::fs::write(&path, &png)?;
        out(&transmit_path(&keys, 0, 'f', &path));
    } else {
        out(&transmit_direct(&keys, 0, &png));
    }
    Ok(Stat {
        page: id,
        raster,
        png: png_ms,
        bytes: png.len(),
        send: ms(t0),
        t0,
        ack: None,
        reply: String::new(),
    })
}

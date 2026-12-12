//! 連続レイアウト: 全ページを縦に並べた 1 本の帯と、ビューポート・ページの座標の相互変換、
//! SyncTeX と MuPDF の座標の変換（CropBox の補正）。純粋関数だけを置く。
//! 座標は画素（px）。帯の y はいちばん上のページの上端を 0 とする。

use mupdf::{Matrix, Rect};

/// ページの間の余白（px）
pub const GAP: u32 = 8;

/// ズーム。`Width(f)` は幅合わせの f 倍、`Page` はページ全体合わせ。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Zoom {
    Width(f32),
    Page,
}

/// 帯の上の 1 ページ。y は上端。w と h はラスタライズする大きさで、MuPDF の pixmap と同じ丸めにする。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageBox {
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// ページ番号（0 始まり）とページ内の y（pt）。拡大やリロードの前後で同じ場所を指すのに使う。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    pub page: usize,
    pub y_pt: f32,
}

/// 1 枚の配置。行・列（0 始まり）にカーソルを置き、画素オフセット (ox, oy) でずらし、
/// 画像の (sx, sy) から sw × sh を切り出して表示する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub page: usize,
    pub row: u32,
    pub col: u32,
    pub ox: u32,
    pub oy: u32,
    pub sx: u32,
    pub sy: u32,
    pub sw: u32,
    pub sh: u32,
}

pub struct Layout {
    pub pages: Vec<PageBox>,
    /// 倍率（px / pt）
    pub scale: f32,
    /// 幅合わせを 1 としたときの、ページ全体合わせの倍率と、拡大の上限（ページ幅が max_width になる倍率）
    pub fit_page: f32,
    pub max_zoom: f32,
    pub view_w: u32,
    pub view_h: u32,
    /// いちばん広いページの幅と、帯の高さ
    pub content_w: u32,
    pub total_h: u32,
}

impl Layout {
    /// `sizes` は各ページの大きさ（pt）。どのページにも同じ倍率を使い、いちばん大きいページで合わせる。
    /// 幅合わせの基準は min(view_w, max_width)。ビューが max_width より広ければ、ページは中央に置く（配置で拡大はしない）。
    /// max_width は 100 px 未満なら 100 px にする。
    pub fn new(
        sizes: &[(f32, f32)],
        view_w: u32,
        view_h: u32,
        zoom: Zoom,
        max_width: u32,
    ) -> Layout {
        let (mw, mh) = sizes
            .iter()
            .fold((1.0f32, 1.0f32), |(a, b), &(w, h)| (a.max(w), b.max(h)));
        let max_width = max_width.max(100);
        let fit_w = view_w.clamp(1, max_width) as f32;
        let fit_page = (view_h.max(1) as f32 / mh / (fit_w / mw)).min(1.0);
        let max_zoom = max_width as f32 / fit_w;
        let f = match zoom {
            Zoom::Width(f) => f.min(max_zoom),
            Zoom::Page => fit_page,
        };
        let scale = fit_w / mw * f;
        // MuPDF は pixmap の大きさを ceil(x * scale - 0.001) にする（fz_round_rect）
        let px = |v: f32| ((v * scale - 0.001).ceil() as u32).max(1);
        let mut y = 0;
        let mut pages = Vec::with_capacity(sizes.len());
        for &(w, h) in sizes {
            pages.push(PageBox {
                y,
                w: px(w),
                h: px(h),
            });
            y += px(h) + GAP;
        }
        Layout {
            content_w: pages.iter().map(|p| p.w).max().unwrap_or(1),
            total_h: y.saturating_sub(GAP),
            pages,
            scale,
            fit_page,
            max_zoom,
            view_w,
            view_h,
        }
    }

    pub fn max_scroll(&self) -> u32 {
        self.total_h.saturating_sub(self.view_h)
    }

    /// 横移動（ビューの中央からのずれ）の範囲 ±max_pan。帯がビューより狭ければ 0
    pub fn max_pan(&self) -> i64 {
        i64::from(self.content_w.saturating_sub(self.view_w) / 2)
    }

    /// 帯の y を含むページ。ページの間の余白なら上のページ。
    pub fn page_at(&self, y: u32) -> usize {
        self.pages.partition_point(|p| p.y <= y).saturating_sub(1)
    }

    pub fn anchor(&self, scroll: u32) -> Anchor {
        let page = self.page_at(scroll);
        Anchor {
            page,
            y_pt: scroll.saturating_sub(self.pages[page].y) as f32 / self.scale,
        }
    }

    /// anchor がビューの上端に来るスクロール量
    pub fn scroll_to(&self, a: Anchor) -> u32 {
        let p = self.pages[a.page.min(self.pages.len() - 1)];
        let y = p.y as f32 + a.y_pt * self.scale;
        (y.round().max(0.0) as u32).min(self.max_scroll())
    }

    /// scroll から n ページ先（負なら前）のページの上端。数えはじめは、先なら scroll より下にある最初のページ、
    /// 前なら scroll より上にある最後のページ。その向きにページがなければ scroll のまま。
    pub fn page_top(&self, scroll: u32, n: i64) -> u32 {
        let (k, len) = (n.unsigned_abs() as usize, self.pages.len());
        let i = match n.signum() {
            1 => {
                let first = self.pages.partition_point(|p| p.y <= scroll);
                (first < len).then(|| (first + k - 1).min(len - 1))
            }
            -1 => {
                let above = self.pages.partition_point(|p| p.y < scroll);
                (above > 0).then(|| above.saturating_sub(k))
            }
            _ => None,
        };
        i.map_or(scroll, |i| self.pages[i].y.min(self.max_scroll()))
    }

    /// 幅 w のページの左端（ビューの x）。ページはビューの中央に置き、pan だけ左へずらす
    fn left(&self, w: u32, pan: i64) -> i64 {
        (i64::from(self.view_w) - i64::from(w)) / 2 - pan
    }

    /// ビューに見える部分の配置。ページはビューの中央に置き、pan だけ左へずらす（ビューより広いページは両端が切れる）。
    /// `cell` はセルの画素サイズ (幅, 高さ)。
    pub fn visible(&self, scroll: u32, pan: i64, cell: (u32, u32)) -> Vec<Place> {
        let (vw, vh) = (i64::from(self.view_w), i64::from(self.view_h));
        let mut v = Vec::new();
        for (i, p) in self.pages.iter().enumerate() {
            let top = i64::from(p.y) - i64::from(scroll);
            let bot = top + i64::from(p.h);
            if bot <= 0 || top >= vh {
                continue;
            }
            let left = self.left(p.w, pan);
            let (sx, dx) = (0.max(-left), left.max(0));
            let sw = (i64::from(p.w) - sx).min(vw - dx);
            if sw <= 0 {
                continue;
            }
            let dy = top.max(0);
            v.push(Place {
                page: i,
                row: (dy as u32) / cell.1,
                oy: (dy as u32) % cell.1,
                col: (dx as u32) / cell.0,
                ox: (dx as u32) % cell.0,
                sx: sx as u32,
                sy: (dy - top) as u32,
                sw: sw as u32,
                sh: (bot.min(vh) - dy) as u32,
            });
        }
        v
    }

    /// ビューの画素 (x, y) にあるページと、ページの中の位置（pt、ページの左上原点）。ページの外（余白、ステータスの行）なら None
    pub fn point(&self, scroll: u32, pan: i64, x: u32, y: u32) -> Option<(usize, f32, f32)> {
        let by = scroll + y;
        let page = self.page_at(by);
        let p = self.pages[page];
        let px = i64::from(x) - self.left(p.w, pan);
        (y < self.view_h && by < p.y + p.h && (0..i64::from(p.w)).contains(&px))
            .then(|| (page, px as f32 / self.scale, (by - p.y) as f32 / self.scale))
    }

    /// ビューの画素 (x, y) を、ページ page の中の位置（pt）にする。ページの外なら、そのページの端で止める（選択のドラッグ）
    pub fn clamp(&self, page: usize, scroll: u32, pan: i64, x: u32, y: u32) -> (f32, f32) {
        let p = self.pages[page];
        let px = (i64::from(x) - self.left(p.w, pan)).clamp(0, i64::from(p.w));
        let py = (i64::from(scroll) + i64::from(y) - i64::from(p.y)).clamp(0, i64::from(p.h));
        (px as f32 / self.scale, py as f32 / self.scale)
    }

    /// ページ page の矩形 r（pt）の、帯の上の縦の範囲 (上端, 下端)
    pub fn span(&self, page: usize, r: &Rect) -> (u32, u32) {
        let y = self.pages[page].y as f32;
        let px = |v: f32| (y + v * self.scale) as u32; // 負なら 0
        (px(r.y0), px(r.y1))
    }

    /// ページ page の矩形 r（pt）が見えるようにした (scroll, pan)。縦は、全部見えていれば動かさず、
    /// そうでなければ上端をビューの上から 1/3 に置く。横は、はみ出していれば矩形の中央をビューの中央に寄せる。
    pub fn reveal(&self, scroll: u32, pan: i64, page: usize, r: &Rect) -> (u32, i64) {
        let (top, bot) = self.span(page, r);
        let scroll = if top >= scroll && bot <= scroll + self.view_h {
            scroll
        } else {
            top.saturating_sub(self.view_h / 3).min(self.max_scroll())
        };
        let w = self.pages[page].w;
        let x = |v: f32| self.left(w, pan) + (v * self.scale) as i64;
        let pan = if x(r.x0) >= 0 && x(r.x1) <= i64::from(self.view_w) {
            pan
        } else {
            let m = self.max_pan();
            ((((r.x0 + r.x1) / 2.0 * self.scale) as i64) - i64::from(w / 2)).clamp(-m, m)
        };
        (scroll, pan)
    }

    /// 端末に置いておくページ。見えているページと、その前後を近い順に（同じ距離なら後ろを先に）、
    /// RGBA に展開した大きさの合計が budget（バイト）を超えない範囲で、片側 ahead 枚まで。
    /// 見えているページは上限を超えても入れる。
    pub fn keep(&self, shown: &[usize], budget: u64, ahead: usize) -> Vec<usize> {
        let bytes = |i: usize| u64::from(self.pages[i].w) * u64::from(self.pages[i].h) * 4;
        let mut keep = shown.to_vec();
        let (Some(&first), Some(&last)) = (shown.first(), shown.last()) else {
            return keep;
        };
        let mut total: u64 = keep.iter().map(|&i| bytes(i)).sum();
        for d in 1..=ahead {
            for i in [Some(last + d), first.checked_sub(d)].into_iter().flatten() {
                if i < self.pages.len() && total + bytes(i) <= budget {
                    total += bytes(i);
                    keep.push(i);
                }
            }
        }
        keep
    }
}

/// SyncTeX の座標（bp、用紙 MediaBox の左上原点、y は下向き）から MuPDF のページ座標への行列（CropBox の補正）。
/// PDF の座標（y は上向き）に直してから、MuPDF のページの変換行列 ctm（CropBox の左上原点。/Rotate を含む）で写す。
/// 回転のないページでは (CropBox.x0 − MediaBox.x0, MediaBox.y1 − CropBox.y1) を引くのと同じ
pub fn synctex_matrix(media: Rect, ctm: Matrix) -> Matrix {
    let mut m = Matrix::new(1.0, 0.0, 0.0, -1.0, media.x0, media.y1);
    m.concat(ctm);
    m
}

/// SyncTeX の矩形を MuPDF のページ座標へ写す（回転したページでは、写した矩形を囲む矩形）
pub fn from_synctex(r: Rect, m: &Matrix) -> Rect {
    r.transform(m)
}

/// from_synctex の逆。MuPDF のページ座標の点を SyncTeX の座標に戻す（逆方向検索）
pub fn to_synctex(x: f32, y: f32, m: &Matrix) -> (f32, f32) {
    m.invert().map_or((x, y), |i| i.transform_xy(x, y))
}

/// 順方向の丸を描く正方形（座標は line と同じ）。中心は行の箱 line の、横が x、縦が中央。
/// 直径は箱の高さの 1.5 倍（大きな箱で丸が大きくなりすぎないよう、高さは 6〜20 に収める）
pub fn dot(line: Rect, x: f32) -> Rect {
    let (y, r) = (
        (line.y0 + line.y1) / 2.0,
        0.75 * line.height().clamp(6.0, 20.0),
    );
    Rect::new(x - r, y - r, x + r, y + r)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A4: (f32, f32) = (595.28, 841.89);

    #[test]
    fn point_finds_page_and_position() {
        // 1000 px 幅に A4 を幅合わせ（scale = 1000 / 595.28）。2 ページ目の上端の 100 px 上から見る
        let l = Layout::new(&[A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let top = l.pages[1].y - 100;
        let (p, x, y) = l.point(top, 0, 500, 150).unwrap();
        assert_eq!(p, 1);
        assert!((x - 500.0 / l.scale).abs() < 0.01 && (y - 50.0 / l.scale).abs() < 0.01);
        // 1 ページ目の下端
        assert_eq!(l.point(top, 0, 0, 0).map(|p| p.0), Some(0));
        // ページの間の余白と、ステータスの行
        assert_eq!(l.point(top, 0, 500, 96), None);
        assert_eq!(l.point(top, 0, 500, 800), None);
        // 中央に置いた狭いページの左右の外
        let w = Layout::new(&[A4], 3000, 800, Zoom::Width(1.0), 2000);
        assert_eq!(w.point(0, 0, 499, 10), None);
        assert_eq!(w.point(0, 0, 500, 10).map(|p| p.0), Some(0));
        assert_eq!(w.point(0, 0, 2500, 10), None);
        // 拡大して右へ寄せたビュー（pan 250）では、ビューの左端がページの 500 px
        let z = Layout::new(&[A4], 1000, 800, Zoom::Width(1.5), 2000);
        let (_, x, _) = z.point(0, 250, 0, 0).unwrap();
        assert!((x - 500.0 / z.scale).abs() < 0.01);
    }

    #[test]
    fn clamp_stops_at_the_page_edge() {
        // 1000 px 幅に A4 を幅合わせ。2 ページ目の上端の 100 px 上から見る
        let l = Layout::new(&[A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let top = l.pages[1].y - 100;
        let (x, y) = l.clamp(1, top, 0, 500, 150);
        assert!((x - 500.0 / l.scale).abs() < 0.01 && (y - 50.0 / l.scale).abs() < 0.01);
        // 2 ページ目から上（1 ページ目）へ出たら上端、1 ページ目から下へ出たら下端で止まる
        assert_eq!(l.clamp(1, top, 0, 500, 10).1, 0.0);
        assert_eq!(
            l.clamp(0, top, 0, 500, 700).1,
            l.pages[0].h as f32 / l.scale
        );
        // 中央に置いた狭いページの左右の外は、左端・右端
        let w = Layout::new(&[A4], 3000, 800, Zoom::Width(1.0), 2000);
        assert_eq!(w.clamp(0, 0, 0, 10, 10).0, 0.0);
        assert_eq!(w.clamp(0, 0, 0, 2990, 10).0, w.pages[0].w as f32 / w.scale);
    }

    #[test]
    fn dot_sits_on_the_line_at_x() {
        let line = Rect::new(70.0, 318.0, 520.0, 328.0);
        // x = 100、縦の中央 323 に、直径 10 × 1.5 = 15
        assert_eq!(dot(line, 100.0), Rect::new(92.5, 315.5, 107.5, 330.5));
        // 大きな箱でも直径は 20 × 1.5 = 30 まで
        let big = Rect::new(70.0, 0.0, 520.0, 700.0);
        assert_eq!(dot(big, 100.0), Rect::new(85.0, 335.0, 115.0, 365.0));
    }

    #[test]
    fn synctex_matrix_handles_cropbox_and_rotation() {
        let near = |a: Rect, b: Rect| {
            [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1]
                .iter()
                .all(|d| d.abs() < 0.01)
        };
        let close =
            |(a, b): (f32, f32), (c, d): (f32, f32)| (a - c).abs() < 0.01 && (b - d).abs() < 0.01;
        // CropBox が四辺 72 bp 内側（tests/fixtures/cropbox.pdf）。MuPDF の ctm は (x, y) → (x − 72, 769.89 − y)
        let a4 = Rect::new(0.0, 0.0, 595.28, 841.89);
        let m = synctex_matrix(a4, Matrix::new(1.0, 0.0, 0.0, -1.0, -72.0, 769.89));
        let r = from_synctex(Rect::new(144.0, 200.0, 595.0, 210.0), &m);
        assert!(near(r, Rect::new(72.0, 128.0, 523.0, 138.0)));
        assert!(close(to_synctex(72.0, 128.0, &m), (144.0, 200.0)));
        // CropBox がなければずれない（ctm は (x, y) → (x, 841.89 − y)）
        let m = synctex_matrix(a4, Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 841.89));
        assert!(close(to_synctex(1.0, 2.0, &m), (1.0, 2.0)));
        // 時計回りに 90 度回して表示するページ（MediaBox 612 × 792。ctm は (x, y) → (y, x)）。
        // SyncTeX の (100, 40)〜(110, 50) は PDF の (100, 752)〜(110, 742)、MuPDF の (742, 100)〜(752, 110)
        let m = synctex_matrix(
            Rect::new(0.0, 0.0, 612.0, 792.0),
            Matrix::new(0.0, 1.0, 1.0, 0.0, 0.0, 0.0),
        );
        let r = from_synctex(Rect::new(100.0, 40.0, 110.0, 50.0), &m);
        assert!(near(r, Rect::new(742.0, 100.0, 752.0, 110.0)));
        assert!(close(to_synctex(747.0, 105.0, &m), (105.0, 45.0)));
    }

    #[test]
    fn fit_width_stacks_pages_with_gap() {
        let l = Layout::new(&[A4, A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        assert_eq!(
            l.pages[0],
            PageBox {
                y: 0,
                w: 1000,
                h: 1415
            }
        );
        assert_eq!(l.pages[1].y, 1415 + GAP);
        assert_eq!(l.total_h, 3 * 1415 + 2 * GAP);
        assert_eq!(l.max_scroll(), l.total_h - 800);
        assert_eq!(l.max_pan(), 0);
    }

    #[test]
    fn page_size_matches_mupdf_rounding() {
        let l = Layout::new(&[A4], 4560, 1280, Zoom::Width(1.0), 2000);
        let s = 2000.0 / 595.28f32;
        assert_eq!(l.pages[0].w, (595.28f32 * s - 0.001).ceil() as u32);
        assert_eq!(l.pages[0].h, (841.89f32 * s - 0.001).ceil() as u32);
    }

    #[test]
    fn wide_view_centers_page_at_max_width() {
        let l = Layout::new(&[A4], 4560, 1280, Zoom::Width(1.0), 2000);
        assert_eq!(l.pages[0].w, 2000);
        assert_eq!(l.max_zoom, 1.0);
        let v = l.visible(0, 0, (15, 32));
        // 左端 (4560 - 2000) / 2 = 1280 px = 85 セル + 5 px
        assert_eq!((v[0].col, v[0].ox, v[0].sx, v[0].sw), (85, 5, 0, 2000));
        // 拡大しても max_width を超えない
        let z = Layout::new(&[A4], 4560, 1280, Zoom::Width(1.5), 2000);
        assert_eq!(z.pages[0].w, 2000);
    }

    #[test]
    fn visible_cuts_source_rect_and_pixel_offsets() {
        let l = Layout::new(&[A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let v = l.visible(1000, 0, (10, 16));
        assert_eq!(v.len(), 2);
        // 1 ページ目: 下の 415 px が上端から見える
        assert_eq!(
            v[0],
            Place {
                page: 0,
                row: 0,
                col: 0,
                ox: 0,
                oy: 0,
                sx: 0,
                sy: 1000,
                sw: 1000,
                sh: 415
            }
        );
        // 2 ページ目: 帯の 1423 = ビューの 423 px（26 行 + 7 px）から、ビューの下端まで
        assert_eq!(
            v[1],
            Place {
                page: 1,
                row: 26,
                col: 0,
                ox: 0,
                oy: 7,
                sx: 0,
                sy: 0,
                sw: 1000,
                sh: 377
            }
        );
        // 余白だけが見える位置では何も置かない
        let gap = Layout::new(&[A4, A4], 1000, 4, Zoom::Width(1.0), 2000);
        assert!(gap.visible(1416, 0, (10, 16)).is_empty());
    }

    #[test]
    fn zoomed_wider_than_view_pans() {
        let l = Layout::new(&[A4], 1000, 800, Zoom::Width(1.5), 2000);
        assert_eq!(l.pages[0].w, 1500);
        assert_eq!(l.max_pan(), 250);
        // 中央: 両端が 250 px ずつ切れる
        let v = l.visible(0, 0, (10, 16));
        assert_eq!((v[0].col, v[0].ox, v[0].sx, v[0].sw), (0, 0, 250, 1000));
        // 右端まで / 左端まで
        assert_eq!(l.visible(0, 250, (10, 16))[0].sx, 500);
        assert_eq!(l.visible(0, -250, (10, 16))[0].sx, 0);
    }

    #[test]
    fn fit_page_fits_height() {
        let l = Layout::new(&[A4, A4], 1000, 800, Zoom::Page, 2000);
        assert!(l.pages[0].h <= 800 && l.pages[0].h >= 799);
        assert!(l.fit_page < 1.0);
        // 横長のビューでも幅合わせより大きくしない
        let wide = Layout::new(&[A4], 200, 4000, Zoom::Page, 2000);
        assert_eq!(wide.fit_page, 1.0);
    }

    #[test]
    fn anchor_survives_zoom() {
        let a = Layout::new(&[A4, A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let at = a.anchor(a.pages[1].y + 300);
        assert_eq!(at.page, 1);
        let b = Layout::new(&[A4, A4, A4], 1000, 800, Zoom::Width(0.5), 2000);
        let s = b.scroll_to(at);
        assert_eq!(s, b.pages[1].y + 150);
        // ページ数が減ったら、最後のページの同じ位置へ。帯の外には出ない
        let c = Layout::new(&[A4], 1000, 800, Zoom::Width(1.0), 2000);
        assert_eq!(c.scroll_to(at), 300);
        let d = Layout::new(&[A4], 1000, 1400, Zoom::Width(1.0), 2000);
        assert_eq!(d.scroll_to(at), d.max_scroll());
    }

    #[test]
    fn page_at_and_page_tops() {
        let l = Layout::new(&[A4, A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let y1 = l.pages[1].y;
        assert_eq!(l.page_at(0), 0);
        assert_eq!(l.page_at(y1 - 1), 0); // 余白は上のページ
        assert_eq!(l.page_at(y1), 1);
        let y2 = l.pages[2].y;
        assert_eq!(l.page_top(0, 1), y1);
        assert_eq!(l.page_top(0, 2), y2);
        assert_eq!(l.page_top(0, 5), y2); // 最後のページで止まる
        assert_eq!(l.page_top(y1, 1), y2);
        assert_eq!(l.page_top(y2 + 10, 1), y2 + 10); // 下にページがない
        assert_eq!(l.page_top(y1 + 10, -1), y1);
        assert_eq!(l.page_top(y1, -1), 0);
        assert_eq!(l.page_top(y2 + 10, -2), y1);
        assert_eq!(l.page_top(y1 + 10, -5), 0);
        assert_eq!(l.page_top(0, -1), 0);
        // ページの上端が max_scroll より下なら max_scroll
        let t = Layout::new(&[A4, A4, A4], 1000, 2000, Zoom::Width(1.0), 2000);
        assert_eq!(t.page_top(0, 2), t.max_scroll());
    }

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect { x0, y0, x1, y1 }
    }

    #[test]
    fn reveal_scrolls_only_when_hidden() {
        // 1000 px 幅に A4 を幅合わせ: scale = 1000 / 595.28
        let l = Layout::new(&[A4, A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let s = l.scale;
        let r = rect(100.0, 200.0, 150.0, 210.0);
        let (top, bot) = l.span(1, &r);
        assert_eq!(top, (l.pages[1].y as f32 + 200.0 * s) as u32);
        assert_eq!(bot, (l.pages[1].y as f32 + 210.0 * s) as u32);
        // 全部見えていれば動かさない
        assert_eq!(l.reveal(top - 10, 0, 1, &r), (top - 10, 0));
        assert_eq!(l.reveal(bot - 800, 0, 1, &r), (bot - 800, 0));
        // 見えていなければ、上端をビューの上から 1/3 に
        assert_eq!(l.reveal(0, 0, 1, &r), (top - 800 / 3, 0));
        assert_eq!(l.reveal(bot - 801, 0, 1, &r), (top - 800 / 3, 0));
        // 帯の端では止まる
        assert_eq!(l.reveal(5000, 0, 0, &rect(0.0, 0.0, 10.0, 10.0)), (0, 0));
        let last = rect(0.0, 830.0, 10.0, 840.0);
        assert_eq!(l.reveal(0, 0, 2, &last).0, l.max_scroll());
    }

    #[test]
    fn reveal_pans_to_hidden_rect() {
        // 1500 px 幅のページを 1000 px のビューで見る（±250 px 動かせる）
        let l = Layout::new(&[A4], 1000, 800, Zoom::Width(1.5), 2000);
        let s = l.scale;
        // 中央にあれば動かさない
        let mid = rect(280.0, 10.0, 300.0, 20.0);
        assert_eq!(l.reveal(0, 0, 0, &mid), (0, 0));
        // 右端の矩形は、中央に寄せようとして上限で止まる
        let right = rect(560.0, 10.0, 580.0, 20.0);
        assert_eq!(l.reveal(0, 0, 0, &right), (0, 250));
        // 左端まで寄せたビュー（ページの 0〜1000 px）から少しはみ出す矩形は、その中央がビューの中央に来る
        let r = rect(380.0, 10.0, 400.0, 20.0);
        let want = (390.0 * s) as i64 - 750;
        assert_eq!(l.reveal(0, -250, 0, &r), (0, want));
        assert!(want > 0 && want < 250);
    }

    #[test]
    fn keep_fills_budget_nearest_first() {
        let l = Layout::new(&[A4; 10], 1000, 800, Zoom::Width(1.0), 2000);
        let page = 1000 * 1415 * 4u64; // 5.66 MB
        // 見えている 4〜5 と、後ろ・前の順に片側 2 枚まで
        assert_eq!(l.keep(&[4, 5], page * 10, 2), vec![4, 5, 6, 3, 7, 2]);
        // 上限が 3 枚分なら 1 枚だけ先読み（後ろを先に）
        assert_eq!(l.keep(&[4, 5], page * 3, 2), vec![4, 5, 6]);
        // 見えているページは上限を超えても入れる。端では片側だけ
        assert_eq!(l.keep(&[0], 0, 2), vec![0]);
        assert_eq!(l.keep(&[9], page * 10, 2), vec![9, 8, 7]);
    }
}

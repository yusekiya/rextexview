//! Continuous layout: one strip with every page stacked vertically, conversions between viewport and page
//! coordinates, and between SyncTeX and MuPDF coordinates (CropBox correction). Pure functions only.
//! Coordinates are pixels (px). The strip's y is 0 at the top edge of the first page.

use mupdf::{Matrix, Rect};

/// Gap between pages (px)
pub const GAP: u32 = 8;

/// Zoom. `Width(f)` is f times fit width, `Page` fits the whole page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Zoom {
    Width(f32),
    Page,
}

/// One page on the strip. y is its top edge. w and h are the rasterized size, rounded the same way as MuPDF's pixmap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageBox {
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Page number (0-based) and y within the page (pt). Keeps pointing at the same place across zoom and reload.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    pub page: usize,
    pub y_pt: f32,
}

/// One placement. Puts the cursor at the row and column (0-based), shifts by the pixel offset (ox, oy),
/// and shows the sw × sh region of the image starting at (sx, sy).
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
    /// Scale (px / pt)
    pub scale: f32,
    /// Relative to fit width = 1: the zoom that fits the whole page, and the zoom limit (where the page width reaches max_width)
    pub fit_page: f32,
    pub max_zoom: f32,
    pub view_w: u32,
    pub view_h: u32,
    /// Width of the widest page, and height of the strip
    pub content_w: u32,
    pub total_h: u32,
}

impl Layout {
    /// `sizes` is the size of each page (pt). Every page uses the same scale, fitted to the largest page.
    /// Fit width targets min(view_w, max_width). If the view is wider than max_width, pages are centered (placement never scales up).
    /// A max_width below 100 px is raised to 100 px.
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
        // MuPDF sizes the pixmap as ceil(x * scale - 0.001) (fz_round_rect)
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

    /// Range ±max_pan of horizontal movement (offset from the view's center). 0 if the strip is narrower than the view
    pub fn max_pan(&self) -> i64 {
        i64::from(self.content_w.saturating_sub(self.view_w) / 2)
    }

    /// Page containing strip y. In the gap between pages, the page above.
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

    /// Scroll offset that puts the anchor at the top edge of the view
    pub fn scroll_to(&self, a: Anchor) -> u32 {
        let p = self.pages[a.page.min(self.pages.len() - 1)];
        let y = p.y as f32 + a.y_pt * self.scale;
        (y.round().max(0.0) as u32).min(self.max_scroll())
    }

    /// Top edge of the page n pages after scroll (before it if negative). Counting starts, going forward, at the first
    /// page below scroll, and going back, at the last page above scroll. With no page in that direction, scroll is kept.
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

    /// Left edge (view x) of a page of width w. The page is centered in the view and shifted left by pan
    fn left(&self, w: u32, pan: i64) -> i64 {
        (i64::from(self.view_w) - i64::from(w)) / 2 - pan
    }

    /// Placements of the parts visible in the view. Pages are centered in the view and shifted left by pan (pages wider than the view are cut at both sides).
    /// `cell` is the cell size in pixels (width, height).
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

    /// Page at view pixel (x, y) and the position within it (pt, origin at the page's top left). None outside a page (gap, status line)
    pub fn point(&self, scroll: u32, pan: i64, x: u32, y: u32) -> Option<(usize, f32, f32)> {
        let by = scroll + y;
        let page = self.page_at(by);
        let p = self.pages[page];
        let px = i64::from(x) - self.left(p.w, pan);
        (y < self.view_h && by < p.y + p.h && (0..i64::from(p.w)).contains(&px))
            .then(|| (page, px as f32 / self.scale, (by - p.y) as f32 / self.scale))
    }

    /// Converts view pixel (x, y) into a position (pt) within page `page`. Outside the page, stops at its edge (selection drag)
    pub fn clamp(&self, page: usize, scroll: u32, pan: i64, x: u32, y: u32) -> (f32, f32) {
        let p = self.pages[page];
        let px = (i64::from(x) - self.left(p.w, pan)).clamp(0, i64::from(p.w));
        let py = (i64::from(scroll) + i64::from(y) - i64::from(p.y)).clamp(0, i64::from(p.h));
        (px as f32 / self.scale, py as f32 / self.scale)
    }

    /// Vertical range (top, bottom) on the strip of rect r (pt) on page `page`
    pub fn span(&self, page: usize, r: &Rect) -> (u32, u32) {
        let y = self.pages[page].y as f32;
        let px = |v: f32| (y + v * self.scale) as u32; // 0 if negative
        (px(r.y0), px(r.y1))
    }

    /// (scroll, pan) that makes rect r (pt) on page `page` visible. Vertically, nothing moves if it is fully visible;
    /// otherwise its top goes 1/3 down from the top of the view. Horizontally, if it sticks out, its center moves to the view's center.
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

    /// Pages to keep in the terminal: the visible pages, plus the pages around them nearest first (at equal distance, the
    /// later one first), up to `ahead` on each side, while the total size as RGBA stays within budget (bytes).
    /// Visible pages are kept even past the budget.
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

/// Matrix from SyncTeX coordinates (bp, origin at the top left of the MediaBox, y pointing down) to MuPDF page coordinates (CropBox correction).
/// Converts to PDF coordinates (y pointing up), then maps with MuPDF's page transform ctm (origin at the CropBox's top left, /Rotate included).
/// On an unrotated page this is the same as subtracting (CropBox.x0 − MediaBox.x0, MediaBox.y1 − CropBox.y1)
pub fn synctex_matrix(media: Rect, ctm: Matrix) -> Matrix {
    let mut m = Matrix::new(1.0, 0.0, 0.0, -1.0, media.x0, media.y1);
    m.concat(ctm);
    m
}

/// Maps a SyncTeX rectangle to MuPDF page coordinates (on a rotated page, the bounding box of the mapped rectangle)
pub fn from_synctex(r: Rect, m: &Matrix) -> Rect {
    r.transform(m)
}

/// Inverse of from_synctex. Maps a point in MuPDF page coordinates back to SyncTeX coordinates (inverse search)
pub fn to_synctex(x: f32, y: f32, m: &Matrix) -> (f32, f32) {
    m.invert().map_or((x, y), |i| i.transform_xy(x, y))
}

/// Square in which the forward search dot is drawn (same coordinates as line). Its center is at x horizontally and at the vertical middle of the line box.
/// The diameter is 1.5 times the box height (the height is clamped to 6–20 so that large boxes do not make the dot too big)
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
        // A4 fitted to a width of 1000 px (scale = 1000 / 595.28). View from 100 px above the top of page 2
        let l = Layout::new(&[A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let top = l.pages[1].y - 100;
        let (p, x, y) = l.point(top, 0, 500, 150).unwrap();
        assert_eq!(p, 1);
        assert!((x - 500.0 / l.scale).abs() < 0.01 && (y - 50.0 / l.scale).abs() < 0.01);
        // Bottom edge of page 1
        assert_eq!(l.point(top, 0, 0, 0).map(|p| p.0), Some(0));
        // The gap between pages, and the status line
        assert_eq!(l.point(top, 0, 500, 96), None);
        assert_eq!(l.point(top, 0, 500, 800), None);
        // Left and right of a narrow centered page
        let w = Layout::new(&[A4], 3000, 800, Zoom::Width(1.0), 2000);
        assert_eq!(w.point(0, 0, 499, 10), None);
        assert_eq!(w.point(0, 0, 500, 10).map(|p| p.0), Some(0));
        assert_eq!(w.point(0, 0, 2500, 10), None);
        // Zoomed in and panned right (pan 250), the left edge of the view is at 500 px on the page
        let z = Layout::new(&[A4], 1000, 800, Zoom::Width(1.5), 2000);
        let (_, x, _) = z.point(0, 250, 0, 0).unwrap();
        assert!((x - 500.0 / z.scale).abs() < 0.01);
    }

    #[test]
    fn clamp_stops_at_the_page_edge() {
        // A4 fitted to a width of 1000 px. View from 100 px above the top of page 2
        let l = Layout::new(&[A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let top = l.pages[1].y - 100;
        let (x, y) = l.clamp(1, top, 0, 500, 150);
        assert!((x - 500.0 / l.scale).abs() < 0.01 && (y - 50.0 / l.scale).abs() < 0.01);
        // Leaving page 2 upward (into page 1) stops at its top; leaving page 1 downward stops at its bottom
        assert_eq!(l.clamp(1, top, 0, 500, 10).1, 0.0);
        assert_eq!(
            l.clamp(0, top, 0, 500, 700).1,
            l.pages[0].h as f32 / l.scale
        );
        // Left and right of a narrow centered page stop at its left and right edges
        let w = Layout::new(&[A4], 3000, 800, Zoom::Width(1.0), 2000);
        assert_eq!(w.clamp(0, 0, 0, 10, 10).0, 0.0);
        assert_eq!(w.clamp(0, 0, 0, 2990, 10).0, w.pages[0].w as f32 / w.scale);
    }

    #[test]
    fn dot_sits_on_the_line_at_x() {
        let line = Rect::new(70.0, 318.0, 520.0, 328.0);
        // At x = 100 and the vertical middle 323, diameter 10 × 1.5 = 15
        assert_eq!(dot(line, 100.0), Rect::new(92.5, 315.5, 107.5, 330.5));
        // Even for a large box, the diameter is at most 20 × 1.5 = 30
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
        // CropBox 72 bp inside on all four sides (tests/fixtures/cropbox.pdf). MuPDF's ctm is (x, y) → (x − 72, 769.89 − y)
        let a4 = Rect::new(0.0, 0.0, 595.28, 841.89);
        let m = synctex_matrix(a4, Matrix::new(1.0, 0.0, 0.0, -1.0, -72.0, 769.89));
        let r = from_synctex(Rect::new(144.0, 200.0, 595.0, 210.0), &m);
        assert!(near(r, Rect::new(72.0, 128.0, 523.0, 138.0)));
        assert!(close(to_synctex(72.0, 128.0, &m), (144.0, 200.0)));
        // Without a CropBox there is no offset (ctm is (x, y) → (x, 841.89 − y))
        let m = synctex_matrix(a4, Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 841.89));
        assert!(close(to_synctex(1.0, 2.0, &m), (1.0, 2.0)));
        // A page shown rotated 90 degrees clockwise (MediaBox 612 × 792, ctm is (x, y) → (y, x)).
        // SyncTeX (100, 40)–(110, 50) is PDF (100, 752)–(110, 742) and MuPDF (742, 100)–(752, 110)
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
        // Left edge (4560 - 2000) / 2 = 1280 px = 85 cells + 5 px
        assert_eq!((v[0].col, v[0].ox, v[0].sx, v[0].sw), (85, 5, 0, 2000));
        // Zooming in does not exceed max_width
        let z = Layout::new(&[A4], 4560, 1280, Zoom::Width(1.5), 2000);
        assert_eq!(z.pages[0].w, 2000);
    }

    #[test]
    fn visible_cuts_source_rect_and_pixel_offsets() {
        let l = Layout::new(&[A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let v = l.visible(1000, 0, (10, 16));
        assert_eq!(v.len(), 2);
        // Page 1: its bottom 415 px are visible from the top edge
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
        // Page 2: from strip 1423 = view 423 px (26 rows + 7 px) to the bottom of the view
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
        // Nothing is placed where only the gap is visible
        let gap = Layout::new(&[A4, A4], 1000, 4, Zoom::Width(1.0), 2000);
        assert!(gap.visible(1416, 0, (10, 16)).is_empty());
    }

    #[test]
    fn zoomed_wider_than_view_pans() {
        let l = Layout::new(&[A4], 1000, 800, Zoom::Width(1.5), 2000);
        assert_eq!(l.pages[0].w, 1500);
        assert_eq!(l.max_pan(), 250);
        // Centered: 250 px cut on each side
        let v = l.visible(0, 0, (10, 16));
        assert_eq!((v[0].col, v[0].ox, v[0].sx, v[0].sw), (0, 0, 250, 1000));
        // Panned fully right / fully left
        assert_eq!(l.visible(0, 250, (10, 16))[0].sx, 500);
        assert_eq!(l.visible(0, -250, (10, 16))[0].sx, 0);
    }

    #[test]
    fn fit_page_fits_height() {
        let l = Layout::new(&[A4, A4], 1000, 800, Zoom::Page, 2000);
        assert!(l.pages[0].h <= 800 && l.pages[0].h >= 799);
        assert!(l.fit_page < 1.0);
        // Even in a tall, narrow view, it never exceeds fit width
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
        // With fewer pages, go to the same position on the last page, never past the strip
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
        assert_eq!(l.page_at(y1 - 1), 0); // the gap belongs to the page above
        assert_eq!(l.page_at(y1), 1);
        let y2 = l.pages[2].y;
        assert_eq!(l.page_top(0, 1), y1);
        assert_eq!(l.page_top(0, 2), y2);
        assert_eq!(l.page_top(0, 5), y2); // stops at the last page
        assert_eq!(l.page_top(y1, 1), y2);
        assert_eq!(l.page_top(y2 + 10, 1), y2 + 10); // no page below
        assert_eq!(l.page_top(y1 + 10, -1), y1);
        assert_eq!(l.page_top(y1, -1), 0);
        assert_eq!(l.page_top(y2 + 10, -2), y1);
        assert_eq!(l.page_top(y1 + 10, -5), 0);
        assert_eq!(l.page_top(0, -1), 0);
        // If the page top is below max_scroll, max_scroll
        let t = Layout::new(&[A4, A4, A4], 1000, 2000, Zoom::Width(1.0), 2000);
        assert_eq!(t.page_top(0, 2), t.max_scroll());
    }

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect { x0, y0, x1, y1 }
    }

    #[test]
    fn reveal_scrolls_only_when_hidden() {
        // A4 fitted to a width of 1000 px: scale = 1000 / 595.28
        let l = Layout::new(&[A4, A4, A4], 1000, 800, Zoom::Width(1.0), 2000);
        let s = l.scale;
        let r = rect(100.0, 200.0, 150.0, 210.0);
        let (top, bot) = l.span(1, &r);
        assert_eq!(top, (l.pages[1].y as f32 + 200.0 * s) as u32);
        assert_eq!(bot, (l.pages[1].y as f32 + 210.0 * s) as u32);
        // Nothing moves if it is fully visible
        assert_eq!(l.reveal(top - 10, 0, 1, &r), (top - 10, 0));
        assert_eq!(l.reveal(bot - 800, 0, 1, &r), (bot - 800, 0));
        // If not, its top goes 1/3 down from the top of the view
        assert_eq!(l.reveal(0, 0, 1, &r), (top - 800 / 3, 0));
        assert_eq!(l.reveal(bot - 801, 0, 1, &r), (top - 800 / 3, 0));
        // Stops at the ends of the strip
        assert_eq!(l.reveal(5000, 0, 0, &rect(0.0, 0.0, 10.0, 10.0)), (0, 0));
        let last = rect(0.0, 830.0, 10.0, 840.0);
        assert_eq!(l.reveal(0, 0, 2, &last).0, l.max_scroll());
    }

    #[test]
    fn reveal_pans_to_hidden_rect() {
        // A 1500 px wide page in a 1000 px view (pans by ±250 px)
        let l = Layout::new(&[A4], 1000, 800, Zoom::Width(1.5), 2000);
        let s = l.scale;
        // Nothing moves if it is in the middle
        let mid = rect(280.0, 10.0, 300.0, 20.0);
        assert_eq!(l.reveal(0, 0, 0, &mid), (0, 0));
        // A rectangle at the right edge is moved toward the center and stops at the limit
        let right = rect(560.0, 10.0, 580.0, 20.0);
        assert_eq!(l.reveal(0, 0, 0, &right), (0, 250));
        // A rectangle slightly outside a view panned fully left (page 0–1000 px) gets its center at the view's center
        let r = rect(380.0, 10.0, 400.0, 20.0);
        let want = (390.0 * s) as i64 - 750;
        assert_eq!(l.reveal(0, -250, 0, &r), (0, want));
        assert!(want > 0 && want < 250);
    }

    #[test]
    fn keep_fills_budget_nearest_first() {
        let l = Layout::new(&[A4; 10], 1000, 800, Zoom::Width(1.0), 2000);
        let page = 1000 * 1415 * 4u64; // 5.66 MB
        // Visible 4–5, then after and before in turn, up to 2 on each side
        assert_eq!(l.keep(&[4, 5], page * 10, 2), vec![4, 5, 6, 3, 7, 2]);
        // With a budget of 3 pages, only one page is prefetched (the later one first)
        assert_eq!(l.keep(&[4, 5], page * 3, 2), vec![4, 5, 6]);
        // Visible pages are kept even past the budget. At the ends, only one side
        assert_eq!(l.keep(&[0], 0, 2), vec![0]);
        assert_eq!(l.keep(&[9], page * 10, 2), vec![9, 8, 7]);
    }
}

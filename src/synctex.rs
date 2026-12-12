//! Runs `synctex view` / `synctex edit` as child processes and parses their output (the SyncTeX file
//! is not read here). Coordinates stay as SyncTeX gives them (bp, origin at the top left of the
//! MediaBox); layout.rs converts them to MuPDF page coordinates.
//! Page numbers are passed 0-based like in the other modules (SyncTeX counts from 1).
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;

use crate::doc::Rect;

/// `dir` is the directory of the .synctex.gz (`-d`; None when it is next to the PDF)
fn run(mut c: Command, dir: Option<&Path>) -> anyhow::Result<String> {
    if let Some(d) = dir {
        c.arg("-d").arg(d);
    }
    let out = c.output().context("cannot run synctex")?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether the PDF's SyncTeX file (`<name>.synctex.gz`) is in the PDF's directory or in dir
pub fn available(pdf: &Path, dir: Option<&Path>) -> bool {
    let name = Path::new(pdf.file_stem().unwrap_or_default()).with_extension("synctex.gz");
    [pdf.parent(), dir]
        .into_iter()
        .flatten()
        .any(|d| d.join(&name).exists())
}

/// Forward search: the results for line `line` (column `col`) of the .tex, as (page, rect, x) in output order (parse_view)
pub fn view(
    tex: &str,
    line: u32,
    col: u32,
    pdf: &Path,
    dir: Option<&Path>,
) -> anyhow::Result<Vec<(usize, Rect, f32)>> {
    let mut c = Command::new("synctex");
    c.args(["view", "-i", &format!("{line}:{col}:{tex}"), "-o"])
        .arg(pdf);
    Ok(parse_view(&run(c, dir)?))
}

/// Inverse search: the .tex file and line at (x, y) (SyncTeX coordinates) on page `page`
pub fn edit(
    page: usize,
    x: f32,
    y: f32,
    pdf: &Path,
    dir: Option<&Path>,
) -> anyhow::Result<(PathBuf, u32)> {
    let mut c = Command::new("synctex");
    c.args([
        "edit",
        "-o",
        &format!("{}:{x}:{y}:{}", page + 1, pdf.display()),
    ]);
    parse_edit(&run(c, dir)?).context("no SyncTeX result")
}

/// Turns each result of `synctex view` into (Page − 1, box of the output line [h, v − H, h + W, v], x). v is the baseline,
/// x is the first recorded position of the source line within that output line. The fields of a result come in the order
/// Page x y h v W H, so H closes a result
pub fn parse_view(out: &str) -> Vec<(usize, Rect, f32)> {
    let mut res = Vec::new();
    let (mut page, mut x, mut h, mut v, mut w) = (0, 0.0, 0.0, 0.0, 0.0);
    for (k, val) in out.lines().filter_map(|l| l.split_once(':')) {
        let f = val.trim().parse::<f32>().unwrap_or(0.0);
        match k {
            "Page" => page = (f as usize).saturating_sub(1),
            "x" => x = f,
            "h" => h = f,
            "v" => v = f,
            "W" => w = f,
            "H" => res.push((page, Rect::new(h, v - f, h + w, v), x)),
            _ => {}
        }
    }
    res
}

/// Input and Line from the output of `synctex edit`. The `/./` that appears in Input is removed
pub fn parse_edit(out: &str) -> Option<(PathBuf, u32)> {
    let get = |k: &str| out.lines().find_map(|l| l.strip_prefix(k));
    let file = Path::new(get("Input:")?).components().collect();
    Some((file, get("Line:")?.trim().parse().ok()?))
}

/// Picks among forward search results (docs/synctex.md). Drops results with zero width or height, and results taller than
/// half the page height page_h(page) (boxes such as the whole body of the previous page, which show up for lines at a page
/// break), then uses the results on the last page among the rest. If none remain, uses the results on the page of the first
/// result. None if there are no results.
/// Returns (page, rects from top to bottom without duplicates, x of the top rect). x is the smallest x inside the top rect
/// among the results with that rect (where the source line starts in that output line); the rect's left edge if there is none
pub fn pick(
    all: &[(usize, Rect, f32)],
    page_h: impl Fn(usize) -> f32,
) -> Option<(usize, Vec<Rect>, f32)> {
    let ok = |&(p, r, _): &(usize, Rect, f32)| !r.is_empty() && r.height() <= page_h(p) / 2.0;
    let best = all.iter().filter(|b| ok(b)).map(|b| b.0).max();
    let page = best.or(all.first().map(|b| b.0))?;
    let mut rs: Vec<Rect> = all
        .iter()
        .filter(|b| b.0 == page && (best.is_none() || ok(b)))
        .map(|b| b.1)
        .collect();
    rs.sort_by(|a, b| a.y1.total_cmp(&b.y1).then(a.x0.total_cmp(&b.x0)));
    rs.dedup();
    let top = rs[0];
    let x = (all
        .iter()
        .filter(|b| b.0 == page && b.1 == top)
        .map(|b| b.2))
    .filter(|x| (top.x0..=top.x1).contains(x))
    .min_by(f32::total_cmp);
    Some((page, rs, x.unwrap_or(top.x0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Line 14 of ja-body.tex in tests/fixtures/ja.pdf (a source line spanning two output lines; the last one comes first)
    const VIEW: &str = "This is SyncTeX command line utility, version 1.5
SyncTeX result begin
Output:ja.pdf
Page:1
x:95.703262
y:343.054443
h:71.936951
v:344.991608
W:451.401703
H:10.043984
before:
offset:-1
middle:
after:
Output:ja.pdf
Page:1
x:470.995880
y:327.114227
h:71.936951
v:328.219696
W:451.401703
H:9.212264
before:
offset:-1
middle:
after:
SyncTeX result end
";

    #[test]
    fn parse_view_reads_every_result() {
        let r = parse_view(VIEW);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].0, 0); // Page:1
        let b = r[0].1;
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
        assert!(near(r[0].2, 95.703) && near(r[1].2, 470.996));
        assert!(near(b.x0, 71.937) && near(b.y1, 344.992));
        assert!(near(b.x1, 71.937 + 451.402) && near(b.y0, 344.992 - 10.044));
        assert!(parse_view("SyncTeX result begin\nSyncTeX result end\n").is_empty());
    }

    fn r(y0: f32, y1: f32) -> Rect {
        Rect::new(70.0, y0, 520.0, y1)
    }

    /// A result with x = 100
    fn b(page: usize, y0: f32, y1: f32) -> (usize, Rect, f32) {
        (page, r(y0, y1), 100.0)
    }

    #[test]
    fn pick_sorts_and_dedups_lines_of_the_last_page() {
        let h = |_| 800.0;
        let rects = |all: &[(usize, Rect, f32)]| pick(all, h).map(|(p, rs, _)| (p, rs));
        // Returned as line 2, line 1, line 2 (duplicate), the result is line 1 then line 2 from the top
        let all = [b(2, 330.0, 345.0), b(2, 318.0, 328.0), b(2, 330.0, 345.0)];
        assert_eq!(
            rects(&all),
            Some((2, vec![r(318.0, 328.0), r(330.0, 345.0)]))
        );
        // Boxes of the previous page (zero-width page number, a large box of the whole body) come first, yet the later page wins
        let mixed = [
            (1, Rect::new(300.0, 760.0, 300.0, 775.0), 300.0),
            b(1, 80.0, 700.0),
            b(2, 100.0, 110.0),
        ];
        assert_eq!(rects(&mixed), Some((2, vec![r(100.0, 110.0)])));
        // If none remain, the rects on the page of the first result
        let none = [
            b(3, 0.0, 700.0),
            (3, Rect::new(10.0, 10.0, 10.0, 20.0), 10.0),
        ];
        assert_eq!(rects(&none).map(|p| p.0), Some(3));
        assert_eq!(pick(&[], h), None);
    }

    #[test]
    fn pick_returns_x_of_the_top_line() {
        let x = |all: &[(usize, Rect, f32)]| pick(all, |_| 800.0).map(|p| p.2);
        // Even if the lower line comes first, x of the top line (318 to 328)
        let all = [(2, r(330.0, 345.0), 200.0), (2, r(318.0, 328.0), 100.0)];
        assert_eq!(x(&all), Some(100.0));
        // The same line with different x values gives the leftmost inside the line; x outside the line (600) is not used
        let dup = [
            b(2, 318.0, 328.0),
            (2, r(318.0, 328.0), 90.0),
            (2, r(318.0, 328.0), 600.0),
        ];
        assert_eq!(x(&dup), Some(90.0));
        // With no x inside the line, the line's left edge (70)
        assert_eq!(x(&[(2, r(318.0, 328.0), 600.0)]), Some(70.0));
    }

    #[test]
    fn parse_edit_normalizes_input() {
        let out = "SyncTeX result begin\nOutput:revtex.pdf\nInput:/a/b/./revtex.tex\nLine:21\nColumn:-1\nOffset:0\nContext:\nSyncTeX result end\n";
        assert_eq!(
            parse_edit(out),
            Some((PathBuf::from("/a/b/revtex.tex"), 21))
        );
        assert_eq!(
            parse_edit("SyncTeX result begin\nSyncTeX result end\n"),
            None
        );
    }
}

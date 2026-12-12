//! `synctex view` / `synctex edit` を子プロセスで呼び、出力をパースする（SyncTeX のファイルは読まない）。
//! 座標は SyncTeX のまま（bp、用紙 MediaBox の左上原点）。MuPDF のページ座標との変換は layout.rs。
//! ページ番号は、ほかのモジュールと同じ 0 始まりにして渡す（SyncTeX は 1 始まり）。
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;

use crate::doc::Rect;

/// `dir` は .synctex.gz のあるディレクトリ（`-d`。PDF と同じ場所なら None）
fn run(mut c: Command, dir: Option<&Path>) -> anyhow::Result<String> {
    if let Some(d) = dir {
        c.arg("-d").arg(d);
    }
    let out = c.output().context("synctex を実行できません")?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// PDF の SyncTeX のファイル（`<名前>.synctex.gz`）が、PDF と同じディレクトリか dir にあるか
pub fn available(pdf: &Path, dir: Option<&Path>) -> bool {
    let name = Path::new(pdf.file_stem().unwrap_or_default()).with_extension("synctex.gz");
    [pdf.parent(), dir]
        .into_iter()
        .flatten()
        .any(|d| d.join(&name).exists())
}

/// 順方向: .tex の line 行（col 列）の結果を、出力の順に (ページ, 矩形) で返す
pub fn view(
    tex: &str,
    line: u32,
    col: u32,
    pdf: &Path,
    dir: Option<&Path>,
) -> anyhow::Result<Vec<(usize, Rect)>> {
    let mut c = Command::new("synctex");
    c.args(["view", "-i", &format!("{line}:{col}:{tex}"), "-o"])
        .arg(pdf);
    Ok(parse_view(&run(c, dir)?))
}

/// 逆方向: ページ page の (x, y)（SyncTeX の座標）にある .tex のファイルと行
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
    parse_edit(&run(c, dir)?).context("SyncTeX の結果がありません")
}

/// `synctex view` の出力の各結果を (Page − 1, [h, v − H, h + W, v]) にする。v はベースライン。
/// 結果の欄は Page x y h v W H の順に並ぶので、H で 1 つの結果を閉じる
pub fn parse_view(out: &str) -> Vec<(usize, Rect)> {
    let mut res = Vec::new();
    let (mut page, mut h, mut v, mut w) = (0, 0.0, 0.0, 0.0);
    for (k, val) in out.lines().filter_map(|l| l.split_once(':')) {
        let f = val.trim().parse::<f32>().unwrap_or(0.0);
        match k {
            "Page" => page = (f as usize).saturating_sub(1),
            "h" => h = f,
            "v" => v = f,
            "W" => w = f,
            "H" => res.push((page, Rect::new(h, v - f, h + w, v))),
            _ => {}
        }
    }
    res
}

/// `synctex edit` の出力の Input と Line。Input に入る `/./` は除く
pub fn parse_edit(out: &str) -> Option<(PathBuf, u32)> {
    let get = |k: &str| out.lines().find_map(|l| l.strip_prefix(k));
    let file = Path::new(get("Input:")?).components().collect();
    Some((file, get("Line:")?.trim().parse().ok()?))
}

/// 強調する矩形を選ぶ（NOTES.md の検証 7）。幅か高さが 0 の結果と、高さがそのページの高さ page_h(ページ) の半分を
/// 超える結果（ページの境目の行に混ざる、前のページの本文全体などの箱）を除き、残りのうち最後のページの矩形を、
/// 上から順に重複を除いて返す。残りがなければ最初の結果のページの矩形を返す。結果がなければ None
pub fn pick(all: &[(usize, Rect)], page_h: impl Fn(usize) -> f32) -> Option<(usize, Vec<Rect>)> {
    let ok = |&(p, r): &(usize, Rect)| !r.is_empty() && r.height() <= page_h(p) / 2.0;
    let best = all.iter().filter(|b| ok(b)).map(|b| b.0).max();
    let page = best.or(all.first().map(|b| b.0))?;
    let mut rs: Vec<Rect> = all
        .iter()
        .filter(|b| b.0 == page && (best.is_none() || ok(b)))
        .map(|b| b.1)
        .collect();
    rs.sort_by(|a, b| a.y1.total_cmp(&b.y1).then(a.x0.total_cmp(&b.x0)));
    rs.dedup();
    Some((page, rs))
}

#[cfg(test)]
mod tests {
    use super::*;

    // tests/fixtures/ja.pdf の ja-body.tex 14 行目（2 行にまたがるソース行。終わりの行が先に返る）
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
        assert!(near(b.x0, 71.937) && near(b.y1, 344.992));
        assert!(near(b.x1, 71.937 + 451.402) && near(b.y0, 344.992 - 10.044));
        assert!(parse_view("SyncTeX result begin\nSyncTeX result end\n").is_empty());
    }

    fn r(y0: f32, y1: f32) -> Rect {
        Rect::new(70.0, y0, 520.0, y1)
    }

    #[test]
    fn pick_sorts_and_dedups_lines_of_the_last_page() {
        let h = |_| 800.0;
        // 2 行目、1 行目、2 行目（重複）の順に返っても、上から 1 行目・2 行目
        let all = [
            (2, r(330.0, 345.0)),
            (2, r(318.0, 328.0)),
            (2, r(330.0, 345.0)),
        ];
        assert_eq!(
            pick(&all, h),
            Some((2, vec![r(318.0, 328.0), r(330.0, 345.0)]))
        );
        // 前のページの箱（ページ番号の 0 幅、本文全体の大きな箱）が先に混ざっても、後ろのページを選ぶ
        let mixed = [
            (1, Rect::new(300.0, 760.0, 300.0, 775.0)),
            (1, r(80.0, 700.0)),
            (2, r(100.0, 110.0)),
        ];
        assert_eq!(pick(&mixed, h), Some((2, vec![r(100.0, 110.0)])));
        // 残りがなければ、最初の結果のページの矩形
        let none = [(3, r(0.0, 700.0)), (3, Rect::new(10.0, 10.0, 10.0, 20.0))];
        assert_eq!(pick(&none, h).map(|p| p.0), Some(3));
        assert_eq!(pick(&[], h), None);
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

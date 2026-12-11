//! Phase 0 検証 6: `rex split` で新しいブロックにフォーカスを移さない指定と、ラベルでの引き方。
//! rex 1.0.1 のヘルプには `--focus=false` がある。実際にフォーカスが元のブロックに残るかを、
//! `rex window ls --json` の focused_block_id で確かめる（この確認方法は検証専用で、本体では使わない）。
//!
//! 作るブロック:
//!   A: 右に 30%、--focus=false、ラベル rtv-c6:a.pdf（本体のラベル形式 tex:main.pdf と同じくコロンと点を含む）
//!   B: 下に 30%、--focus の指定なし（既定）、ラベル rtv-c6-b
//! どちらも PATH と、rextexview / cargo / synctex / nvim が見つかるかを表示して 10 分で終わる。
//! 最後に Enter を押すと A と B を閉じる。
//!
//! 実行（Rex のブロック内で）: cargo run --example c6_split_focus
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::Value;

const PROBE: &str = "echo 'c6: 検証用のブロックです（10 分で終わります）'; echo \"PATH=$PATH\"; \
for c in rextexview cargo synctex nvim; do printf '%s: ' \"$c\"; command -v \"$c\" || echo 見つからない; done; sleep 600";

fn rex(args: &[&str]) -> (bool, String) {
    println!(
        "  $ rex {}",
        args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
    );
    match Command::new("rex").args(args).output() {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout).into_owned();
            let e = String::from_utf8_lossy(&o.stderr).into_owned();
            if !o.status.success() {
                println!("    → 失敗 ({}): {}", o.status, e.trim());
            }
            (o.status.success(), s)
        }
        Err(e) => {
            println!("    → 起動できない: {e}");
            (false, String::new())
        }
    }
}

fn quote(a: &str) -> String {
    if a.chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_=:./".contains(c))
    {
        a.to_string()
    } else {
        format!("'{}'", a.replace('\'', "'\\''"))
    }
}

fn focused(window: &str) -> Option<String> {
    let out = Command::new("rex")
        .args(["window", "ls", "--json"])
        .output()
        .ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    v["windows"]
        .as_array()?
        .iter()
        .find(|w| w["window_id"] == window)?["focused_block_id"]
        .as_str()
        .map(str::to_string)
}

/// `rex split --json` の出力から、新しいブロックの ID（`block_ids[0]`）を取る。
/// 出力の形: {"anchor_id": "block:…", "block_ids": ["block:…"], "split_ids": ["split:…"], "revision": N}
/// anchor_id は分割の基準にしたブロック（自分）なので使わない。
fn new_block_id(out: &str) -> Option<String> {
    let v: Value = serde_json::from_str(out).ok()?;
    v["block_ids"][0].as_str().map(str::to_string)
}

fn check(results: &mut Vec<String>, name: &str, window: &str, want: &str, want_name: &str) {
    sleep(Duration::from_millis(1500));
    let f = focused(window).unwrap_or_else(|| "（取得できない）".into());
    let r = if f == want {
        format!("{name}: 成功（フォーカスは {want_name}）")
    } else {
        format!("{name}: 想定と違う（フォーカスは {f}、期待は {want_name} = {want}）")
    };
    println!("    → {r}");
    results.push(r);
}

fn main() -> anyhow::Result<()> {
    let me = std::env::var("REX_BLOCK")
        .context("REX_BLOCK がありません。Rex のブロック内で実行してください")?;
    let (ok, who) = rex(&["whoami", "--json"]);
    if !ok {
        bail!("rex whoami が失敗しました");
    }
    let who: Value = serde_json::from_str(&who)?;
    let window = who["window_id"]
        .as_str()
        .context("whoami に window_id がない")?
        .to_string();
    println!(
        "このブロック: {me}\nウィンドウ: {window}\n開始時のフォーカス: {:?}\n",
        focused(&window)
    );
    let mut results = Vec::new();

    println!("A: --focus=false で右に 30% 分割する");
    let (_, out) = rex(&[
        "split",
        "-b",
        &me,
        "--focus=false",
        "--split",
        "right",
        "--ratio",
        "30",
        "--label",
        "rtv-c6:a.pdf",
        "--json",
        "--",
        "sh",
        "-c",
        PROBE,
    ]);
    println!("    出力: {}", out.trim());
    let Some(a) = new_block_id(&out) else {
        bail!("A のブロック ID が出力から取れませんでした")
    };
    check(
        &mut results,
        "A --focus=false",
        &window,
        &me,
        "元のブロック",
    );

    println!("\nB: ラベル rtv-c6:a.pdf でフォーカスを移し、元に戻す");
    rex(&["block", "focus", "rtv-c6:a.pdf"]);
    check(&mut results, "B ラベルで focus", &window, &a, "A");
    rex(&["block", "focus", &me]);
    check(
        &mut results,
        "B ID で focus（戻す）",
        &window,
        &me,
        "元のブロック",
    );

    println!("\nC: --focus を付けずに下に 30% 分割し、移ったフォーカスを rex block focus で戻す");
    let (_, out) = rex(&[
        "split", "-b", &me, "--split", "below", "--ratio", "30", "--label", "rtv-c6-b", "--json",
        "--", "sh", "-c", PROBE,
    ]);
    let Some(b) = new_block_id(&out) else {
        bail!("B のブロック ID が出力から取れませんでした")
    };
    check(&mut results, "C 既定の split", &window, &b, "B");
    rex(&["block", "focus", &me]);
    check(&mut results, "C focus で戻す", &window, &me, "元のブロック");

    println!("\nD: A のラベルを tex:renamed.pdf に変え、そのラベルで引けるか");
    rex(&["block", "rename", &a, "tex:renamed.pdf"]);
    rex(&["block", "focus", "tex:renamed.pdf"]);
    check(
        &mut results,
        "D rename 後のラベルで focus",
        &window,
        &a,
        "A",
    );
    rex(&["block", "focus", &me]);
    sleep(Duration::from_millis(500));

    println!("\n--- 結果 ---");
    for r in &results {
        println!("{r}");
    }
    println!(
        "\n右（A）と下（B）のブロックに表示された PATH と、rextexview などが見つかったかも見てください。"
    );
    println!("Enter で A と B を閉じます。");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    rex(&["block", "close", &a, &b]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::new_block_id;

    #[test]
    fn split_json() {
        // Rex 1.0.1 の `rex split --json` の実際の出力（検証 6 の 1 回目）
        let out = r#"{
  "anchor_id": "block:01a26687-527d-7e82-9bd3-9ad3109fe0e7",
  "block_ids": [
    "block:01a266d5-1aec-7985-b1c2-64d3d430a407"
  ],
  "split_ids": [
    "split:01a266d5-1afc-76e5-b1f1-2031b609d513"
  ],
  "revision": 186
}"#;
        assert_eq!(
            new_block_id(out).as_deref(),
            Some("block:01a266d5-1aec-7985-b1c2-64d3d430a407")
        );
        assert_eq!(new_block_id("Error: something"), None);
    }
}

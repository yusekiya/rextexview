//! `config.toml` の読み込みと既定値。ファイルがなければすべて既定値で動く。
use std::path::PathBuf;

use anyhow::Context;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub open: Open,
    pub forward: Forward,
    pub view: View,
    pub graphics: Graphics,
    pub inverse: Inverse,
}

/// forward でビューワを新しく起動するときの配置（`rex split` の `--split` と `--ratio`）
#[derive(Deserialize)]
#[serde(default)]
pub struct Open {
    /// right / left / above / below（確かめずに `rex split --split` に渡す）
    pub split: String,
    /// 新しいブロックが占める割合 (%)
    pub ratio: u32,
}

impl Default for Open {
    fn default() -> Self {
        Open {
            split: "right".into(),
            ratio: 50,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Forward {
    /// 順方向のあとでフォーカスをビューワへ移す（既定はエディタに残す）
    pub focus_viewer: bool,
}

#[derive(Deserialize)]
#[serde(default)]
pub struct View {
    /// 起動時にダークモード（色反転）にする
    pub dark: bool,
    /// `j` / `k` で動かす行数（セルの行）
    pub scroll_lines: u32,
}

impl Default for View {
    fn default() -> Self {
        View {
            dark: false,
            scroll_lines: 3,
        }
    }
}

/// 画像の渡し方。auto は Rex のブロックならファイル（t=f）、それ以外は base64 の直送（t=d）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transfer {
    Auto,
    File,
    Direct,
}

#[derive(Deserialize)]
#[serde(default)]
pub struct Graphics {
    pub transfer: Transfer,
    /// ラスタライズするページ幅の上限（px）
    pub max_width: u32,
    /// 端末に置く画像の量の上限（RGBA に展開した大きさ, MB）
    pub budget_mb: u32,
}

impl Default for Graphics {
    fn default() -> Self {
        Graphics {
            transfer: Transfer::Auto,
            max_width: 2000,
            budget_mb: 100,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub struct Inverse {
    /// 逆方向 SyncTeX で `sh -c` に渡すコマンド。`{file}` は .tex のパス、`{line}` は行（Inverse::script）
    pub command: String,
}

impl Inverse {
    /// `sh -c` に渡すスクリプト。`{file}` と `{line}` を位置パラメータ `$1` と `$2` にする（値は引数で渡し、パスをシェルに解釈させない）。
    /// そのため、シングルクオートの中には書けない。既定値のようにダブルクオートの中か、`"{file}"` のように書く
    pub fn script(&self) -> String {
        self.command.replace("{file}", "$1").replace("{line}", "$2")
    }
}

impl Default for Inverse {
    fn default() -> Self {
        Inverse {
            command: "nvim --headless -c \"VimtexInverseSearch {line} '{file}'\"".into(),
        }
    }
}

/// `$XDG_CONFIG_HOME/rextexview/config.toml`（未設定なら `~/.config/rextexview/config.toml`）
fn path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    Some(base.join("rextexview").join("config.toml"))
}

pub fn load() -> anyhow::Result<Config> {
    let Some(p) = path() else {
        return Ok(Config::default());
    };
    match std::fs::read_to_string(&p) {
        Ok(s) => toml::from_str(&s).with_context(|| format!("{} を読めません", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("{} を読めません", p.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(s)
    }

    #[test]
    fn empty_file_gives_defaults() {
        let c = parse("").unwrap();
        assert!(!c.view.dark);
        assert_eq!(c.view.scroll_lines, 3);
        assert_eq!(c.graphics.transfer, Transfer::Auto);
        assert_eq!(c.graphics.max_width, 2000);
        assert_eq!(c.graphics.budget_mb, 100);
        assert_eq!((c.open.split.as_str(), c.open.ratio), ("right", 50));
        assert!(!c.forward.focus_viewer);
        assert_eq!(
            c.inverse.script(),
            r#"nvim --headless -c "VimtexInverseSearch $2 '$1'""#
        );
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let c = parse(
            "[open]\nsplit = \"left\"\n[view]\ndark = true\n[graphics]\ntransfer = \"direct\"\n",
        )
        .unwrap();
        assert_eq!((c.open.split.as_str(), c.open.ratio), ("left", 50));
        assert!(c.view.dark);
        assert_eq!(c.view.scroll_lines, 3);
        assert_eq!(c.graphics.transfer, Transfer::Direct);
        assert_eq!(c.graphics.max_width, 2000);
        let i = parse("[inverse]\ncommand = \"code -g {file}:{line}\"\n").unwrap();
        assert_eq!(i.inverse.command, "code -g {file}:{line}");
    }

    #[test]
    fn bad_value_is_an_error() {
        assert!(parse("[graphics]\ntransfer = \"ftp\"\n").is_err());
        assert!(parse("[view]\nscroll_lines = -1\n").is_err());
        assert!(parse("[forward]\nfocus_viewer = \"yes\"\n").is_err());
    }
}

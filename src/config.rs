//! Loading `config.toml` and its defaults. Without the file, everything runs on the defaults.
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

/// Where a viewer started by forward goes (`--split` and `--ratio` of `rex split`)
#[derive(Deserialize)]
#[serde(default)]
pub struct Open {
    /// right / left / above / below (passed to `rex split --split` unchecked)
    pub split: String,
    /// Share of the space taken by the new block (%)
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
    /// Move the focus to the viewer after a forward search (by default it stays in the editor)
    pub focus_viewer: bool,
}

#[derive(Deserialize)]
#[serde(default)]
pub struct View {
    /// Start in dark mode (inverted colors)
    pub dark: bool,
    /// Rows moved by `j` / `k` (cell rows)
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

/// How images are sent. auto uses a file (t=f) in a Rex block, otherwise direct base64 (t=d)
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
    /// Upper limit of the rasterized page width (px)
    pub max_width: u32,
    /// Upper limit of the images kept in the terminal (size as RGBA, MB)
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
    /// Command passed to `sh -c` for inverse search. `{file}` is the .tex path, `{line}` the line (Inverse::script)
    pub command: String,
}

impl Inverse {
    /// Script passed to `sh -c`. `{file}` and `{line}` become the positional parameters `$1` and `$2` (the values go as arguments, so the shell never interprets the path).
    /// So they cannot be written inside single quotes. Write them inside double quotes as the default does, or as `"{file}"`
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

/// `$XDG_CONFIG_HOME/rextexview/config.toml` (`~/.config/rextexview/config.toml` if it is unset)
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
        Ok(s) => toml::from_str(&s).with_context(|| format!("cannot read {}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", p.display())),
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

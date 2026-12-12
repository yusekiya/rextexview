# Configuration

The configuration file is `$XDG_CONFIG_HOME/rextexview/config.toml`, or
`~/.config/rextexview/config.toml` when `XDG_CONFIG_HOME` is not set. Every key is optional; without the
file the viewer uses the defaults below. The file has no host-specific keys, so it can be shared
between a local machine and remote hosts through dotfiles.

The defaults are defined in `src/config.rs`. Update this page when they change.

```toml
[open]            # where `forward` opens a new viewer (Rex only)
split = "right"   # right / left / above / below
ratio = 50        # share of the split taken by the viewer (%)

[forward]
focus_viewer = false   # false: keep focus in the editor after a forward search

[inverse]
command = "nvim --headless -c \"VimtexInverseSearch {line} '{file}'\""

[view]
dark = false      # start in dark mode (inverted colors)
scroll_lines = 3  # rows moved by j / k

[graphics]
transfer = "auto" # auto / file / direct
max_width = 2000  # maximum rendering width of a page (px)
budget_mb = 100   # images kept in the terminal (decompressed RGBA, MB)
```

## `[inverse]`

`command` runs through `sh -c` after an inverse search. `{file}` and `{line}` become the positional
parameters `$1` and `$2`, and the values are passed as arguments, so file names are never parsed by the
shell. As a consequence, `{file}` must not appear inside shell single quotes: write `"{file}"`. In the
default, `'{file}'` is inside the double-quoted `-c` argument, so it still expands.

The default assumes Neovim with VimTeX. VimTeX must be loaded at startup (not lazily): if
`:VimtexInverseSearch` is missing, `nvim --headless` does not exit, and the viewer kills it after
10 seconds.

## `[graphics]`

- `transfer`: `file` sends PNG files (`t=f`) and needs a terminal that can read the viewer's files (Rex,
  also on remote hosts). `direct` sends base64 data (`t=d`) and works in any terminal with Kitty
  graphics. `auto` uses `file` inside Rex and `direct` elsewhere.
- `max_width`: blocks wider than this show the page centered at this width. A lower value keeps more
  pages in the budget.
- `budget_mb`: Rex drops images silently beyond about 128 MiB, so keep this below that.

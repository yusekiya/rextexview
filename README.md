# rextexview

A PDF viewer for writing LaTeX, built to run in a terminal block of
[Rex](https://www.superlogical.com/rex/). It draws pages with the Kitty graphics protocol, uses
vim-style keys, and links the PDF to your editor with SyncTeX.

- Continuous scrolling across pages, fit-width / fit-page / zoom, and a dark mode
- Search with `/` and `?`, including Japanese text
- Automatic reload when the PDF is rebuilt, keeping your position
- SyncTeX forward search from Neovim + VimTeX, and inverse search by double-click
- Text selection with the mouse, copied to the clipboard with `y`
- Rex integration: opens next to the editor, labels its block, shows its status in the tab header, and
  comes back after a Rex restart
- Works the same on a remote Linux host running a Rex server

Outside Rex (for example in Ghostty), rextexview works as a plain viewer without the Rex integration.

## Requirements

To run:

- A terminal with the Kitty graphics protocol that reports its size in pixels. Tested in Rex and
  Ghostty.
- TeX Live (`synctex`) for forward and inverse search. Compile with `-synctex=1`.
- PDFs with embedded CJK fonts. Japanese text in PDFs without embedded fonts is not shown or searched
  correctly; use LuaLaTeX, or select an embedded family with `kanji-config-updmap` (for example
  `haranoaji`) for upLaTeX + dvipdfmx.

To build (the `mupdf` crate compiles MuPDF from source):

- Rust 1.89 or later
- A C/C++ compiler, `make` and libclang

| OS | Command |
| --- | --- |
| macOS | `xcode-select --install` |
| Debian / Ubuntu | `sudo apt install build-essential libclang-dev` |
| Fedora | `sudo dnf install gcc gcc-c++ make clang-devel` |
| Arch | `sudo pacman -S base-devel clang` |

## Install

```sh
cargo install --locked --git https://github.com/yusekiya/rextexview
```

`--locked` builds with the exact dependency versions and checksums in `Cargo.lock`; without it,
`cargo install` resolves the newest versions instead. The first build takes about a minute because it
compiles MuPDF.

**Rust from Nix on Linux:** the build script cannot load the system libclang (`libstdc++.so.6: cannot
open shared object file`). Use clang and libclang from Nix:

```sh
export LIBCLANG_PATH="$(nix build --no-link --print-out-paths nixpkgs#llvmPackages.libclang.lib)/lib"
nix shell nixpkgs#clang nixpkgs#gnumake nixpkgs#binutils -c \
  cargo install --locked --git https://github.com/yusekiya/rextexview
```

## Usage

### Open a PDF

```sh
rextexview open main.pdf             # options: --page N, --synctex-dir DIR
```

Quit with `q`.

### Neovim + VimTeX

```lua
vim.g.vimtex_view_method = 'general'
vim.g.vimtex_view_general_viewer = 'rextexview'
vim.g.vimtex_view_general_options = 'forward --line @line --tex @tex @pdf'
```

The command `:VimtexView` shows the current line in the viewer with a red dot.
Inside Rex, if no viewer has the PDF open, one opens to the right of the editor and focus stays in the editor.
Double-click a word in the viewer (or press `gs`) to jump back to the source line in Neovim.

Inverse search runs `nvim --headless -c "VimtexInverseSearch …"`, so VimTeX must be loaded at startup,
not lazily. To use another editor, change `inverse.command` (see
[configuration](docs/configuration.md#inverse)).

### Rex setup

Everything works without changes to Rex's configuration, except restoring the viewer after a Rex
restart. For that, add a trust rule to `~/.config/rex/init.lua`. For a binary installed with
`cargo install`:

```lua
rex.set("resume.trust.rextexview", {
  command = { os.getenv("HOME") .. "/.cargo/bin/rextexview", "open", rex.match.under("~"), "--page", rex.match.id },
})
```

The first element must be the absolute path of the `rextexview` you run; change it if you use another
build (for example `target/release/rextexview` in a clone). The rule accepts PDFs under your home
directory only. Then:

1. `rex config check` lists `rextexview (init.lua:…)` under resume rules, without warnings.
2. `rex config reload` loads it into the running server.
3. With a viewer open, `rex block call -b tex:<pdf file name> program_resume_records` shows
   `"trusted":true`. If it shows `"untrusted_reason":"no_rule"`, the binary path or the PDF location
   does not match.

Why the rule looks like this, and rules for other cases (`--synctex-dir`, PDFs outside your home
directory, a remote host): [Rex integration](docs/rex-integration.md#restoring-the-viewer-after-a-rex-restart).

### Keys

A count prefix works with most keys (`5j`, `12G`).

| Key | Action |
| --- | --- |
| `j` / `k`, mouse wheel | Scroll down / up |
| `h` / `l` | Scroll left / right (when zoomed in) |
| `Ctrl-d` / `Ctrl-u` | Half a screen down / up |
| `Ctrl-f` or `Space` / `Ctrl-b` | One screen down / up |
| `J` / `K` | Top of next / previous page |
| `gg` / `G` / `{N}G` | First page / last page / page N |
| `/` / `?` | Search forward / backward (`Enter` to search, `Esc` to cancel) |
| `n` / `N` | Next / previous match |
| `Esc` | Hide search highlights and the selection |
| `+` / `-` / `=` | Zoom in / zoom out / fit width |
| `z` | Fit page |
| `i` | Toggle dark mode |
| `gs` / `Enter` | Inverse search at the current match, or at the center of the view |
| Double-click | Inverse search at that point |
| Drag | Select text (within one page) |
| `y` | Copy the selection to the clipboard (OSC 52) |
| `r` | Reload |
| `Ctrl-o` / `Ctrl-i` (`Tab`) | Back / forward in the jump history |
| `Ctrl-L` | Redraw |
| `q`, `Ctrl-c` | Quit |

### Scripting

A running viewer accepts JSON requests on a Unix socket. `rextexview call` sends one and prints the
reply:

```sh
rextexview call info --pdf main.pdf
rextexview call goto_page --pdf main.pdf '{"page": 3}'
rextexview call search --pdf main.pdf '{"query": "theorem"}'
```

Methods: `info`, `goto_page`, `forward_search`, `search`, `reload`.

### Configuration

Optional, in `~/.config/rextexview/config.toml`. See [docs/configuration.md](docs/configuration.md).

## Documentation

- [Architecture](docs/architecture.md)
- [SyncTeX](docs/synctex.md)
- [Rex integration and remote hosts](docs/rex-integration.md)
- [Configuration](docs/configuration.md)
- [Testing](docs/testing.md)
- [Git conventions](docs/git_conventions.md)
- [Documentation policy](docs/documentation.md)

## License

The source code of rextexview is licensed under the [MIT License](LICENSE).

**Binaries are covered by the AGPL.** A rextexview binary statically links
[MuPDF](https://mupdf.com/) (AGPL-3.0-or-later) through the `mupdf` and `mupdf-sys` crates (AGPL-3.0).
So any binary built from this repository, including one built by `cargo install`, is a combined work
that may only be distributed under the terms of the
[GNU AGPL v3](https://www.gnu.org/licenses/agpl-3.0.html):

- Using a binary you built yourself places no extra obligations on you.
- If you distribute a binary, you must also offer its complete corresponding source code, including
  MuPDF, under the AGPL.
- If you modify rextexview and let others use it over a network, the AGPL requires you to offer them
  the source of your version.

The MIT License still applies to the rextexview source itself, so it can be reused on its own or with a
PDF library under another license. All other dependencies use permissive licenses (MIT, Apache-2.0,
BSD, ISC and similar).

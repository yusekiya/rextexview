# rextexview

A PDF viewer for writing LaTeX, built to run in a terminal block of [Rex](https://www.superlogical.com/rex/).
rextexview draws pages with the Kitty graphics protocol, uses vim-style keys, and links the PDF to your editor with SyncTeX.

https://github.com/user-attachments/assets/2aa1034c-d96f-457f-901d-d0c7cee3169d

- Continuous scrolling across pages, fit-width / fit-page / zoom
- Search with `/` and `?`
- Automatic reload when the PDF is rebuilt, keeping your position
- SyncTeX forward search from your editor, and inverse search by double-click or `gs`
- Text selection with the mouse
- Rex integration: the viewer opens next to the editor, sets a block label, shows status in the tab header, and comes back after a Rex restart
- Works the same on a remote host running a Rex server

Outside Rex (for example in Ghostty), rextexview works as a plain viewer without the Rex integration.

## Requirements

To run:

- A terminal with the Kitty graphics protocol that reports its size in pixels
- For forward and inverse search:
  - TeX Live (`synctex`)
  - PDFs compiled with `-synctex=1`
- (Only for PDFs with CJK fonts) The CJK fonts must be embedded
  (see [constraints](docs/architecture.md#constraints-and-known-limitations))

To build:

- Rust 1.89 or later
- A C/C++ compiler, `make` and libclang

| OS | Command |
| --- | --- |
| macOS | `xcode-select --install` |
| Debian / Ubuntu | `sudo apt install build-essential libclang-dev` |
| Fedora | `sudo dnf install gcc gcc-c++ make clang-devel` |
| Arch | `sudo pacman -S base-devel clang` |

## Install

Install the latest release:

```sh
cargo install --locked --git https://github.com/yusekiya/rextexview --tag v0.1.0
```

Leave out `--tag` to build the latest commit on `main` instead.
Releases and their notes are listed on [GitHub Releases](https://github.com/yusekiya/rextexview/releases).

The command with the `--locked` option builds with the exact dependency versions and checksums in `Cargo.lock`.
Without `--locked`, `cargo install` resolves the newest versions instead.

> [!NOTE]
> **Rust from Nix on Linux:** the build script cannot load the system libclang (`libstdc++.so.6: cannot open shared object file`).
> Use clang and libclang from Nix:
>
> ```sh
> export LIBCLANG_PATH="$(nix build --no-link --print-out-paths nixpkgs#llvmPackages.libclang.lib)/lib"
> nix shell nixpkgs#clang nixpkgs#gnumake nixpkgs#binutils -c \
>   cargo install --locked --git https://github.com/yusekiya/rextexview --tag v0.1.0
> ```

## Usage

### Open a PDF

```sh
rextexview open main.pdf   # options: --page N, --synctex-dir DIR
```

Quit with `q`.

### VimTeX integration

```lua
vim.g.vimtex_view_method = 'general'
vim.g.vimtex_view_general_viewer = 'rextexview'
vim.g.vimtex_view_general_options = 'forward --line @line --tex @tex @pdf'
```

- The `:VimtexView` command shows the current line in the viewer with a red dot
- Inside Rex, the viewer opens to the right of the editor if it is not already open, and focus stays in the editor

> [!NOTE]
> VimTeX needs to be loaded on startup, not lazily, in order for inverse search to work.

### Other editors

rextexview also works with other editors, including ones without SyncTeX support.

- **Forward search.** Have the editor run
  `rextexview forward --line <line> --tex <tex file> <pdf file>`, for example from a key binding, a
  task, or the external viewer setting of the editor's LaTeX plugin.
- **Inverse search.** Set `inverse.command` to a command that opens `{file}` at `{line}` in the editor
  (see [configuration](docs/configuration.md#inverse)). The command must return at once, because the viewer
  stops a command that keeps running; use the editor's "do not wait" option if it has one.

Opening the viewer automatically and returning focus after an inverse search work only when the editor runs in a Rex block.
With an editor outside Rex, such as a GUI editor, open the viewer first with `rextexview open`,
because `forward` reports an error when no viewer has the PDF open.

### Rex setup

Everything works with Rex's default configuration, except restoring the viewer after a Rex restart.
For that, add a trust rule to `~/.config/rex/init.lua`.
For a binary installed with `cargo install`:

```lua
rex.set("resume.trust.rextexview", {
  command = { os.getenv("HOME") .. "/.cargo/bin/rextexview", "open", rex.match.under("~"), "--page", rex.match.id },
})
```

The first element must be the absolute path of the `rextexview` binary; change the path if you use another build.
The rule accepts PDFs under your home directory only. See [Rex integration](docs/rex-integration.md#restoring-the-viewer-after-a-rex-restart) for details.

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

## Similar projects

Other terminal PDF viewers with SyncTeX support. rextexview is built around Rex;
outside Rex, one of these may fit better.

- [proof-term](https://github.com/kano5266/proof-term): Kitty graphics in Ghostty and kitty,
  SyncTeX both ways with VimTeX, and support for tmux and SSH.
- [pdfterm](https://github.com/DavidLapous/pdfterm): Kitty graphics in kitty, Ghostty and WezTerm,
  SyncTeX both ways with Neovim, and a helper for SSH sessions.
- [tui_pdf](https://github.com/debasish-raychawdhuri/tui_pdf): Kitty, Sixel and iTerm2 graphics with a
  halfblock fallback, for terminals without Kitty graphics; SyncTeX both ways with Neovim.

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

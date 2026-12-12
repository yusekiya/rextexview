# Testing

## Run all checks

All four commands must pass before every commit. Always pass `--locked`, so that Cargo uses exactly the
versions and checksums in `Cargo.lock`.

```sh
cargo build --locked
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --check
```

The first build compiles MuPDF from source (about 30–60 s). Build requirements are in the
[README](../README.md#requirements). If `target/` is not writable in your environment, set
`CARGO_TARGET_DIR` to another directory.

Run part of the tests:

```sh
cargo test --locked synctex::                # one module
cargo test --locked layout::tests::reveal    # tests whose path contains this string
cargo test --locked -- --nocapture           # show output of passing tests
```

## What the unit tests cover

`cargo test` checks pure functions only:

- parsing `synctex` output and choosing the forward-search box (`src/synctex.rs`)
- layout and coordinate conversions, including the SyncTeX ↔ MuPDF transform (`src/layout.rs`)
- Kitty graphics APC strings (`src/kitty.rs`)
- the OSC 7577 `mac` and other Rex message formats (`src/rex.rs`)
- the stdin key and mouse parser (`src/term.rs`) and the key map (`src/app.rs`)
- socket API dispatch and the socket-name hash (`src/ipc.rs`)
- text selection order and line joining (`src/doc.rs`)
- configuration parsing and defaults (`src/config.rs`)

Tests that need a terminal, Rex, or a running editor are not written; those parts are checked by hand
(below). Tests live in a `#[cfg(test)] mod tests` block at the end of each source file. Keep them at
the end: the size count below relies on it.

## Test fixtures

`tests/fixtures/` holds small LaTeX documents with English and Japanese text. Build the PDFs and their
SyncTeX files with:

```sh
sh tests/fixtures/build.sh
```

This needs `uplatex`, `dvipdfmx`, `pdflatex`, `lualatex` and the REVTeX class. On Debian / Ubuntu,
install `texlive-publishers` for REVTeX. The generated files are ignored by git.

| Fixture | Purpose |
| --- | --- |
| `ja.tex`, `ja-12pt.tex` | Japanese and English text with upLaTeX + dvipdfmx; the body is `\input` from `ja-body.tex` to test SyncTeX across files |
| `ja-lua.tex` | The same body with LuaLaTeX (embeds Japanese fonts by default) |
| `revtex.tex` | English two-column paper (REVTeX) |
| `cropbox.tex` | A PDF with a CropBox, for the SyncTeX coordinate correction |

`ja.pdf` needs embedded Japanese fonts. If `pdffonts tests/fixtures/ja.pdf` shows the Japanese fonts as
not embedded, select an embedded family and rebuild:

```sh
kanji-config-updmap-user haranoaji   # or, for all users: sudo kanji-config-updmap-sys haranoaji
sh tests/fixtures/build.sh
```

## Manual checks

Whether images appear in the right place, and whether clicks land on the right spot, can only be judged
by looking at the screen. Build a release binary and open a fixture in a Rex block, and also in Ghostty
for the non-Rex path:

```sh
cargo build --release --locked
target/release/rextexview open tests/fixtures/revtex.pdf
```

Checklist:

| Area | What to do | Expected |
| --- | --- | --- |
| Scrolling | `j` / `k`, `Ctrl-d` / `Ctrl-u`, `Space`, mouse wheel, `gg` / `G` | Pages move smoothly, page gaps are visible, nothing overlaps the status line |
| Zoom | `+`, `-`, `z`, `=`, resize the block | The top of the view stays on the same spot |
| Dark mode | `i` | Colors invert and return |
| Search | `/` and `?` with English and Japanese words, `n` / `N`, `Esc` | All matches are highlighted, the current one darker; search wraps around |
| Reload | Recompile with `latexmk -pvc` while the viewer is open | The content updates and the position is kept |
| Forward search | `\lv` in Neovim with VimTeX | A red dot appears on the line; focus stays in the editor |
| Inverse search | Double-click a word; `gs` | Neovim jumps to the source line; a single click does nothing |
| Selection | Drag over several lines (also across columns in `revtex.pdf`), then `y`, paste in the editor | The selected text is pasted |
| Rex | Check the block label and the tab status; restart Rex | The viewer comes back on the same page (needs the trust rule in [rex-integration.md](rex-integration.md)) |
| Remote | Repeat the above on a Linux Rex server | Same results as locally |

For a specific change, write the step-by-step procedure and what success looks like in its issue or
pull request.

## Dependency verification

Run this after any change to `Cargo.lock` (dependency updates happen only on request; see
[git_conventions.md](git_conventions.md#dependencies)):

```sh
cargo fetch --locked
python3 -I scripts/check-deps.py
```

The script exits with status 0 and ends with `問題 0 件` ("0 problems") when it finds nothing. It checks
that every package comes from crates.io with a checksum, that the checksums match the crates.io index
and are not yanked, that the cached `.crate` files and unpacked sources match `Cargo.lock`, and that no
RustSec advisory applies. It needs network access to `index.crates.io` and `github.com`.

The script cannot judge new code. For each crate that changed (`git diff Cargo.lock`), also read its
`build.rs`, proc macros, and any use of network or process APIs.

## Size budget

The Rust code (excluding tests, blank lines and `//` comment lines) should stay within 2,300 lines.
Count it with:

```sh
awk 'FNR==1{t=0} /^#\[cfg\(test\)\]/{t=1} !t && !/^[[:space:]]*$/ && !/^[[:space:]]*\/\//{n++} END{print n}' src/*.rs
```

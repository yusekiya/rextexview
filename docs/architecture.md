# Architecture

rextexview is a single Rust binary that runs as a TUI inside a terminal block of
[Rex](https://www.superlogical.com/rex/). It shows a PDF with the Kitty graphics protocol and connects
the PDF to the editor through SyncTeX.

This document explains the design decisions and the reasons for them. Exact values, algorithms and
message formats live in the source; each section names the module to read.

## Design principles

- **Delegate the heavy work.** MuPDF (the `mupdf` crate) renders and searches pages. The `synctex`
  command from TeX Live handles SyncTeX. rextexview itself only manages state, keys, image placement,
  and the wiring to Rex and the editor.
- **No TUI framework.** The screen is page images plus one status line, so the viewer writes Kitty
  graphics APC sequences and ANSI escapes directly. `crossterm` is used only for raw mode and for the
  terminal size in pixels.
- **Own input parser.** Keys, mouse and focus events are parsed from the raw stdin bytes. The SGR
  mouse parser of crossterm 0.29 fails on the 0-based pixel coordinates that Rex sends.
- **No async runtime.** Input, the socket server and the file watcher each run in a thread and send
  events to the main loop over `std::sync::mpsc`.
- **Few dependencies.** `mupdf`, `crossterm`, `clap`, `serde` / `serde_json`, `toml`, `base64`,
  `sha2` and `anyhow`. Small things (the FNV-1a hash, `getuid`, `kill`) are written in place instead
  of adding a crate. Dependencies are pinned by `Cargo.lock` (see [testing.md](testing.md#dependency-verification)).
- **No SyncTeX parser.** `synctex view` / `synctex edit` run as child processes and their output is
  parsed.
- **Rex is optional.** All Rex-specific code is in `src/rex.rs`. Without Rex the viewer still works
  (tested in Ghostty), just without the integration.
- **Only public Rex interfaces.** The viewer uses the `rex` CLI (`split`, `block focus`,
  `block rename`) and OSC 7501 / 7577, never the internal `rex api call` methods, because the Rex API
  still changes between revisions.
- **Same code locally and remotely.** A Rex server on a Linux host runs the same binary with the same
  behavior. OS-specific branches are kept to a minimum.
- **Small code base.** The target is at most 2,300 lines of Rust code, not counting tests, blank lines
  and comments. The counting command is in [testing.md](testing.md#size-budget).

## Why a TUI in a terminal block

A Rex block can only show a terminal today, and the protocol for third-party block plugins is not
public. The alternatives were weighed against that:

- **A native window over the block** (the approach of [rexweb](https://github.com/acoyfellow/rexweb)).
  PDFKit would render well, but this works only in the Mac app, not on iOS, needs the PDF copied from a
  remote host, and means maintaining a Swift app as well.
- **Rex plugin frameworks** ([LazyRex](https://github.com/lazy-rex/LazyRex),
  [Amber](https://github.com/rawnly/rex-package-manager)). They do not draw images and would not reduce
  the rendering, key handling or SyncTeX work.

Rex supports the Kitty graphics protocol (not Sixel or iTerm2 images), and relays image files from
remote hosts to the app. Drawing with Kitty graphics inside the terminal block therefore works the same
on macOS, iOS and remote hosts, and also outside Rex.

## Overview

The same layout applies on a local Mac and on a remote Linux Rex server.

```
                                         ┌──────────────────────────┐
                                         │ Rex app (macOS / iOS)    │
                                         └────────────▲─────────────┘
                   pty: Kitty graphics, OSC 7501 / 7577 │
┌─ Rex server (the machine with the .tex and PDF) ──────┼────────────────────┐
│                                                        │                    │
│  ┌─────────────────────┐  forward (socket JSON) ┌──────┴────────────┐       │
│  │ Neovim + VimTeX     │ ─────────────────────▶ │ rextexview        │       │
│  │ editor block        │ ◀───────────────────── │ viewer block (TUI)│       │
│  └─────────────────────┘ inverse (nvim --headless)└──┬───────┬────┬─┘       │
│                                                      │       │    │         │
│  ┌──────────────────────────────┐  label, focus,     │       ▼    ▼         │
│  │ rex CLI                      │ ◀─ auto start ─────┘  ┌───────┐ ┌──────┐  │
│  │ split / block focus / rename │                       │synctex│ │MuPDF │  │
│  └──────────────────────────────┘                       └───────┘ └──────┘  │
└─────────────────────────────────────────────────────────────────────────────┘
```

The viewer gives Rex only escape sequences on its pty; the Rex app draws them. The editor and the
viewer talk directly (a Unix socket one way, a shell command the other way), not through Rex.

## Modules

| File | Responsibility |
| --- | --- |
| `src/main.rs` | `clap` subcommands `open`, `forward` and `call` |
| `src/config.rs` | `config.toml` and its defaults |
| `src/doc.rs` | MuPDF: open, rasterize, highlight, invert colors, search, text selection |
| `src/layout.rs` | Continuous layout and coordinate conversions (pure functions) |
| `src/kitty.rs` | Kitty graphics APC strings (pure functions) |
| `src/term.rs` | Terminal modes and the stdin byte parser |
| `src/app.rs` | State, key map, main loop, reload, jump history, image budget |
| `src/synctex.rs` | Running `synctex` and parsing its output |
| `src/ipc.rs` | Unix socket server and client, request dispatch, runtime directory |
| `src/rex.rs` | Rex integration; does nothing outside Rex |

## Runtime model

- The main loop owns the MuPDF document and does all rendering, because the MuPDF `Document` is not
  `Send`. It wakes at least every 100 ms.
- Helper threads read stdin, serve the socket, poll the PDF for changes, and wait for child processes
  (inverse search, `rex`). Each one reports to the main loop over a channel.
- Child processes never get the terminal: stdin and stdout go to `/dev/null`, and stderr is kept for
  error messages. A child that runs longer than 10 seconds is killed.

## Rendering

- **One continuous strip.** All pages are laid out vertically with a small gap. Page sizes come from
  MuPDF before rasterizing, so the layout is known without rendering.
- **One image per page.** Each page is rasterized and sent once. The visible part is shown with the
  placement's source rectangle and pixel offsets, so scrolling only re-places images and never re-sends
  them.
- **Image budget by size, not by count.** Rex silently drops old images when the decompressed total
  grows past about 128 MiB. The viewer keeps the visible pages and their nearest neighbors within a
  budget measured in decompressed RGBA bytes (default 100 MB), deletes the rest, and prefetches while
  idle. Placements ask for error replies only; an `ENOENT` reply makes the viewer send the image again.
- **Transfer.** Inside Rex, pages go as PNG files (`t=f`); Rex reads them on the server and relays them
  to the client, which also works for remote hosts. Outside Rex they go as base64 data (`t=d`).
  File transfer accepts only PNG.
- **Width cap.** Rendering width is capped (default 2000 px) to bound memory. Wider blocks show the page
  centered instead of scaling it up.
- **Screen clearing** uses `ESC[H ESC[J`. `ESC[2J` also deletes image data in libghostty.
- **Resizes** are detected by polling the window size, not by a `SIGWINCH` handler. Right after
  `rex split` a block reports a temporary size and then changes to the real one.
- **Dark mode** inverts the rendered pixmap.

## Input

- The viewer enables the Kitty keyboard protocol's disambiguate mode (`CSI > 1 u`) and maps the
  results back to the classic codes. Without it, Rex sends nothing for Ctrl-i and Ctrl-m. Terminals
  without the protocol ignore the request.
- Mouse modes 1000, 1002, 1006 and 1016 (SGR pixel coordinates) and focus events (1004) are enabled.
  On focus-in the viewer re-places its images, in case the terminal dropped them.

## Search and selection

- Search uses MuPDF text search (case-insensitive) on all pages. Matching pages are re-rendered with
  highlight rectangles.
- Text selection follows MuPDF's `fz_highlight_selection` rules, re-implemented in Rust, because the
  `highlight_selection` binding in `mupdf` 0.8 is unsound. Selection stays inside the page where the
  drag started. The copied text goes to the clipboard through OSC 52.

## SyncTeX

See [synctex.md](synctex.md).

## Rex integration

See [rex-integration.md](rex-integration.md).

## Socket API

Each viewer listens on a Unix socket so that `rextexview forward`, `rextexview call` and other tools can
reach it.

- **Location.** `${TMPDIR:-/tmp}/rextexview-<uid>/<hash>.sock`, where `<hash>` is the 64-bit FNV-1a of
  the PDF's real path. The hash is written by hand so that it does not depend on the Rust version.
  `XDG_RUNTIME_DIR` is not used, because macOS often does not define it. The directory must be a real
  directory (not a symlink) owned by the user with mode 0700, or the viewer refuses to use it.
- **One viewer per PDF.** A `<hash>.lock` file next to the socket is locked while the viewer runs. Only
  the lock holder creates the socket. A second viewer for the same PDF hands its forward search to the
  first one and exits.
- **Image files** for `t=f` go in a per-process subdirectory `<pid>/`. On startup the viewer removes the
  subdirectories of processes that no longer exist.
- **Protocol.** One JSON object per line, in the same shape as a Rex block method, so that the same
  methods can later be exposed through a Rex block plugin:

  ```json
  {"method": "goto_page", "args": {"page": 3}}
  ```

  The reply is one JSON object per line; failures are `{"error": "..."}`. The methods are `info`,
  `goto_page`, `forward_search`, `search` and `reload`. Their arguments and results are defined in
  `src/ipc.rs`.

## Constraints and known limitations

- **Embedded CJK fonts are required.** MuPDF has no fallback CJK font in this build (adding one would
  grow the binary from about 5 MB to 19 MB). PDFs that do not embed their Japanese fonts render and
  search incorrectly. Embed them on the TeX side (LuaLaTeX, or `kanji-config-updmap` with a family such
  as `haranoaji` for upLaTeX + dvipdfmx).
- **Math in copied text breaks** (`a²` becomes `a2`, some symbols become replacement characters).
- **Search** may miss words split by ligatures or line breaks.
- **License.** The source is MIT, but binaries link MuPDF statically and fall under the AGPL (see
  the [README](../README.md#license)). Every dependency must therefore have an AGPL v3–compatible
  license.

## Future work

Not planned for v1: event subscriptions on the socket, an outline view, configurable key maps,
prebuilt release binaries, a Rex block plugin adapter, and narrowing inverse search in Japanese
paragraphs by matching the clicked text against the source.

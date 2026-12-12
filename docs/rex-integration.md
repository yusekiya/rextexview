# Rex integration

The viewer integrates with Rex only through public interfaces: the `rex` CLI and the OSC 7501 / 7577
protocols. All of it lives in `src/rex.rs`. It is enabled when `TERM_PROGRAM=rex` and `REX_BLOCK` is
not empty; otherwise the viewer runs as a plain terminal viewer.

## Features

| Feature | Mechanism | Behavior |
| --- | --- | --- |
| Auto start | `rex split` | `rextexview forward` opens a viewer next to the editor block if none is running. Placement follows `[open]` in the configuration |
| Block label | `rex block rename` | The viewer block is labeled `tex:<pdf file name>`, so `rex block focus tex:main.pdf` works. After `q` the label becomes `shell` |
| Status | OSC 7501 | Reports `<pdf> p.N/M` to the tab header and session list. Failures (reload, SyncTeX, inverse command, `rex`) are reported as `state=error` |
| Restore | OSC 7577 | Reports the command that reopens the same PDF at the current page, so Rex can restore the viewer after a restart. Needs a trust rule (below) |
| Focus return | `rex block focus` | After a successful inverse search, focus goes back to the editor block that last sent a forward search |
| Clipboard | OSC 52 | `y` copies the selection to the local clipboard, also from a remote host |

Status and resume reports are sent together, at most once per second while the page changes. On `q`
the viewer clears both. On a crash or when the block is closed it sends nothing, so Rex can still
restore it.

OSC 7577 is sent only when `OSC7577_TOKEN` is set. The viewer reads the token at startup and removes it
from its environment, so child processes do not see it.

## Restoring the viewer after a Rex restart

Rex restores a program only if a trust rule in its `init.lua` (`~/.config/rex/init.lua`) matches the
reported command. The viewer reports:

```
<absolute path of rextexview> open <absolute path of the PDF> [--synctex-dir <dir>] --page <N>
```

Example rule for a binary installed with `cargo install`:

```lua
rex.set("resume.trust.rextexview", {
  command = { os.getenv("HOME") .. "/.cargo/bin/rextexview", "open", rex.match.under("~"), "--page", rex.match.id },
})
```

- **Use the absolute path of the binary.** Rex 1.0.1 does not match a rule that names only
  `rextexview` against an absolute-path report. `~` is not expanded in that position, so build the path
  from `HOME` as above.
- **Find the exact path** by opening a viewer and running
  `rex block call -b tex:<pdf file name> program_resume_records`; copy the first element of `command`.
- **PDF location.** `rex.match.under("~")` accepts PDFs under your home directory only. Add rules for
  other places.
- **`--synctex-dir`.** A viewer opened with `--synctex-dir` needs another rule that includes that
  argument.
- **Development and installed builds.** Use two rules with different names, for example
  `resume.trust.rextexview` and `resume.trust.rextexview-dev`.

Check the rule:

1. `rex config check` lists `rextexview (init.lua:…)` under resume rules, without warnings.
2. `rex config reload` loads it into the running server.
3. `rex block call -b tex:<pdf file name> program_resume_records` shows `"trusted":true`. If it shows
   `"untrusted_reason":"no_rule"`, the binary path or the PDF location does not match.

## Remote hosts

A Rex server on a Linux host is supported with the same behavior as a local one. Connect to it from
the Rex app ("Add Remote Host…" or `rex hosts add`). Neovim, `rextexview`, `synctex`, the `.tex` files
and the PDF all live on the remote host.

- Page images are written to files on the remote host; the Rex server reads them and relays them to the
  app.
- The socket, `synctex`, `nvim --headless` and the `rex` CLI all run on the remote host.
- The remote host needs the Rex server with `rex` on `PATH` (or in `~/.local/bin`), TeX Live, and
  rextexview built there (see the [README](../README.md#install)). The trust rule must name the remote
  binary's path; `os.getenv("HOME")` lets one `init.lua` work on both machines when the paths match.
- Showing a page that is not cached yet took about 260 ms on a remote host and about 150 ms locally
  (2000 px wide pages). Scrolling within cached pages sends no image data.

A plain `ssh` session from a local Rex terminal is not a supported setup. Without `REX_BLOCK` on the
remote side, images still work (sent as base64), but labels, auto start and focus return are disabled.

## Future: Rex block plugins

Rex has an option for block plugins, but their protocol is not public. The socket API already uses the
shape of a Rex block method (`{"method", "args"}`), so a thin adapter can expose the same methods once
the protocol is published and turns out to support drawing images. If plugins cannot draw outside a
terminal, the viewer stays a terminal-block TUI.

Such a plugin needs a creator ID, which is not decided yet. Rex's built-in blocks use reverse domain
names (`com.superlogical.terminal`), the same convention as D-Bus, Flatpak and macOS bundle IDs: a
domain you control, reversed, followed by the project name in lower case with underscores instead of
hyphens. Without an own domain, Flathub's rule for GitHub projects gives
`io.github.<github user>.rextexview` (not `com.github.…`, because the project does not control
github.com).

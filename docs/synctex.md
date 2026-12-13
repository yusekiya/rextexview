# SyncTeX

rextexview does not parse `.synctex.gz` itself. It runs `synctex view` (forward) and `synctex edit`
(inverse) from TeX Live and reads a few lines of their output (`src/synctex.rs`). The viewer knows
nothing about Neovim: the editor side is VimTeX's generic viewer support, and the inverse command is a
template in the configuration.

## Forward search (.tex → PDF)

1. VimTeX runs `rextexview forward --line <line> --tex <tex> <pdf>`.
2. `forward` connects to the socket of the viewer that has `<pdf>` open (see
   [architecture.md](architecture.md#socket-api)) and sends a `forward_search` request. Inside Rex it
   also sends its own block ID, so the viewer knows where to return focus after an inverse search.
3. If no viewer is running and the command runs inside Rex, `forward` starts one with `rex split` next
   to the editor block, keeping focus in the editor. It starts the viewer by its own absolute path, not
   through `PATH`. Outside Rex it reports an error.
4. The viewer runs `synctex view` and chooses a box from the results. It ignores empty boxes and boxes
   taller than half a page (at page breaks SyncTeX also returns boxes such as the whole previous page),
   prefers the last page, and takes the topmost box there. Using only the first result would make the
   marker jump between lines.
5. A translucent red dot appears for about two seconds, at the first position SyncTeX records for the
   source line, vertically centered on the box. It scales with the page and stays red in dark mode. The view scrolls only
   if the dot is off screen; then the dot is placed in the top third.
6. If the PDF changed on disk since it was loaded, the viewer reloads it before applying the result,
   because `synctex` already describes the new PDF.

## Inverse search (PDF → .tex)

1. The position comes from a double-click (two left clicks within 0.5 s near each other), or from
   `gs` / `Enter` (the current search match if it is visible, otherwise the center of the view). A
   single click only clears the selection. Cmd+click is not possible: SGR mouse reports have no bit for
   Cmd.
2. The pixel position is converted to a page and a PDF point (`src/layout.rs`), then passed to
   `synctex edit`. The returned path is normalized (it may contain `/./`).
3. The viewer runs `inverse.command` with `sh -c`. The file and line are passed as positional
   parameters, not pasted into the script, so a path cannot inject shell code (see
   [configuration.md](configuration.md#inverse)).
4. If the command succeeds, focus returns to the origin block (Rex only). The origin block is the
   block given at startup, replaced by the sender of each later `forward_search`.

## Coordinate systems

SyncTeX uses big points measured from the top-left of the MediaBox, with `v` at the baseline. MuPDF
uses points measured from the top-left of the CropBox, and applies the page's `/Rotate`. The viewer
maps a SyncTeX point to PDF space (`MediaBox.x0 + x`, `MediaBox.y1 − y`) and then through MuPDF's page
transform; inverse search uses the inverse matrix. Without this correction, PDFs with a CropBox are off
by the crop margin.

If the `.synctex.gz` file is not next to the PDF (for example with latexmk's `-outdir` or `-auxdir`),
open the PDF with `--synctex-dir <dir>`.

## Known limitations

These follow from what SyncTeX records, and other SyncTeX viewers behave the same way.

- **Japanese paragraphs.** Clicking inside a paragraph often jumps to the paragraph's last source line.
- **Sentence starts in English.** Clicking the first word of a sentence that starts in the middle of an
  output line goes to the previous source line. SyncTeX records lines on inter-word spaces, and the
  space made by a source line break belongs to the previous line.
- **Forward marker position.** SyncTeX does not record word positions or columns, so the dot can land on
  the next word instead of the first, and in Japanese text inside the previous sentence.
- **LuaLaTeX** records SyncTeX more coarsely than pdfLaTeX and upLaTeX.

## Editor setup

See the README: [VimTeX integration](../README.md#vimtex-integration) and
[other editors](../README.md#other-editors).

#!/bin/sh
# Build the test PDFs with SyncTeX. The outputs (*.pdf, *.synctex.gz, ...) stay in this directory.
# Usage: sh tests/fixtures/build.sh
set -eu
cd "$(dirname "$0")"

for f in ja ja-12pt; do
  uplatex -synctex=1 -interaction=nonstopmode -halt-on-error "$f.tex" >/dev/null
  uplatex -synctex=1 -interaction=nonstopmode -halt-on-error "$f.tex" >/dev/null
  dvipdfmx -q "$f.dvi"
done

for f in revtex cropbox; do
  pdflatex -synctex=1 -interaction=nonstopmode -halt-on-error "$f.tex" >/dev/null
  pdflatex -synctex=1 -interaction=nonstopmode -halt-on-error "$f.tex" >/dev/null
done

# For comparison: typeset the same body with LuaLaTeX (ltjsarticle)
lualatex -synctex=1 -interaction=nonstopmode -halt-on-error ja-lua.tex >/dev/null
lualatex -synctex=1 -interaction=nonstopmode -halt-on-error ja-lua.tex >/dev/null

ls -l ./*.pdf ./*.synctex.gz

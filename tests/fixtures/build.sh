#!/bin/sh
# テスト用 PDF を SyncTeX 付きで作る。生成物（*.pdf, *.synctex.gz など）はこのディレクトリに置く。
# 使い方: sh tests/fixtures/build.sh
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

# 比較用: 同じ本文を LuaLaTeX（ltjsarticle）で組む
lualatex -synctex=1 -interaction=nonstopmode -halt-on-error ja-lua.tex >/dev/null
lualatex -synctex=1 -interaction=nonstopmode -halt-on-error ja-lua.tex >/dev/null

ls -l ./*.pdf ./*.synctex.gz

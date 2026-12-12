#!/usr/bin/env python3
"""依存のロックの確認（docs/testing.md「Dependency verification」）。

使い方: cargo fetch --locked && python3 -I scripts/check-deps.py

1. Cargo.lock の取得元がすべて crates.io で、チェックサムが付いていること
2. そのチェックサムが crates.io のインデックスに載っている値と一致し、yank されていないこと
3. ~/.cargo のキャッシュにある .crate が Cargo.lock のチェックサムと一致し、展開済みのソースが .crate の中身と同じであること
4. RustSec の勧告のうち、Cargo.lock のバージョンが修正済みでないもの

問題があれば終了コード 1。ネットワーク（index.crates.io と github.com）を使う。Python 3.8 以上の標準ライブラリと curl、git で動く。
"""
import hashlib
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
REGISTRY = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo") / "registry"
problems = []


def fail(msg):
    problems.append(msg)
    print("NG", msg)


def packages():
    """Cargo.lock の (name, version, source, checksum)。ローカルのパッケージ（このクレート）は source が None"""
    for blk in (ROOT / "Cargo.lock").read_text().split("[[package]]")[1:]:
        def get(k):
            m = re.search(r'^%s = "([^"]*)"' % k, blk, re.M)
            return m and m.group(1)
        yield get("name"), get("version"), get("source"), get("checksum")


def index_entries(name):
    """crates.io の sparse インデックスの、クレートの全バージョンの行"""
    n = name.lower()
    path = {1: "1/" + n, 2: "2/" + n, 3: "3/%s/%s" % (n[0], n)}.get(len(n), "%s/%s/%s" % (n[:2], n[2:4], n))
    url = "https://index.crates.io/" + path
    out = subprocess.run(["curl", "-sSf", "--retry", "5", "--retry-all-errors", url],
                         capture_output=True, text=True, check=True).stdout
    return [json.loads(line) for line in out.splitlines() if line]


def cached(kind, name):
    """registry/cache（.crate）か registry/src（展開済み）にあるもの。なければ None"""
    for d in sorted((REGISTRY / kind).glob("index.crates.io-*")):
        if (d / name).exists():
            return d / name
    return None


def sha256(b):
    return hashlib.sha256(b).hexdigest()


def tar_tree(crate):
    """.crate（tar.gz）の中身の {相対パス: ハッシュ}。展開はしない"""
    out = {}
    with tarfile.open(crate, "r|gz") as t:  # 順に読む（gzip を 1 回だけ展開する）
        for m in t:
            rel = m.name.split("/", 1)[1] if "/" in m.name else ""
            if m.isfile():
                out[rel] = sha256(t.extractfile(m).read())
            elif m.issym():
                out[rel] = "link:" + m.linkname
    return out


def dir_tree(d):
    """展開済みのソースの {相対パス: ハッシュ}。Cargo が置く .cargo-ok は除く"""
    out = {}
    for p in d.rglob("*"):
        rel = str(p.relative_to(d))
        if p.is_symlink():
            out[rel] = "link:" + os.readlink(p)
        elif p.is_file() and rel != ".cargo-ok":
            out[rel] = sha256(p.read_bytes())
    return out


def version(s):
    return tuple(int(x) for x in re.match(r"(\d+)(?:\.(\d+))?(?:\.(\d+))?", s.strip()).groups(default="0"))


def matches(v, req):
    """semver の要件（"^0.3.4", ">= 0.6.14, < 1.0.0" など。プレリリースは見ない）を v が満たすか"""
    for c in req.split(","):
        op, ver = re.match(r"\s*(>=|<=|>|<|=|\^|~)?\s*(\S+)", c).groups()
        w = version(ver)
        if op in (None, "^"):
            i = next((i for i, x in enumerate(w) if x), 2)
            upper = w[:i] + (w[i] + 1,) + (0,) * (2 - i)
            ok = w <= v < upper
        elif op == "~":
            ok = w <= v < (w[0], w[1] + 1, 0)
        else:
            ok = {">=": v >= w, "<=": v <= w, ">": v > w, "<": v < w, "=": v == w}[op]
        if not ok:
            return False
    return True


def advisories(pkgs):
    with tempfile.TemporaryDirectory() as tmp:
        db = Path(tmp) / "advisory-db"
        subprocess.run(["git", "clone", "-q", "--depth", "1", "https://github.com/rustsec/advisory-db.git", str(db)],
                       check=True)
        for name, ver, *_ in pkgs:
            v = version(ver)
            for md in sorted((db / "crates" / name).glob("*.md")):
                text = md.read_text()
                if re.search(r"^withdrawn\s*=", text, re.M):
                    continue
                lists = re.findall(r"^(?:patched|unaffected)\s*=\s*\[(.*?)\]", text, re.M | re.S)
                if any(matches(v, r) for x in lists for r in re.findall(r'"([^"]*)"', x)):
                    continue
                title = next((line[2:] for line in text.splitlines() if line.startswith("# ")), "")
                info = re.search(r'^informational\s*=\s*"([^"]*)"', text, re.M)
                msg = "%s %s: %s %s" % (name, ver, md.stem, title)
                if info:
                    print("注意（%s）" % info.group(1), msg)
                else:
                    fail(msg)


def main():
    pkgs = [p for p in packages() if p[2] is not None]
    for name, ver, source, checksum in pkgs:
        if source != CRATES_IO or not checksum:
            fail("%s %s: 取得元が crates.io でないか、チェックサムがない（%s）" % (name, ver, source))
    print("1. Cargo.lock: %d 個" % len(pkgs))

    with ThreadPoolExecutor(16) as pool:  # クレートごとに 1 回、並べて取る
        names = sorted({p[0] for p in pkgs})
        index = dict(zip(names, pool.map(index_entries, names)))
    for name, ver, _, checksum in pkgs:
        entry = next((e for e in index[name] if e["vers"] == ver), None)
        if entry is None or entry["cksum"] != checksum:
            fail("%s %s: crates.io のチェックサムと違う" % (name, ver))
        elif entry.get("yanked"):
            fail("%s %s: yank されている" % (name, ver))
    print("2. crates.io のインデックスと照合した")

    missing = []
    for name, ver, _, checksum in pkgs:
        crate = cached("cache", "%s-%s.crate" % (name, ver))
        if crate is None:
            missing.append("%s-%s" % (name, ver))  # ほかの OS 向けで取得されていないもの
            continue
        if sha256(crate.read_bytes()) != checksum:
            fail("%s: キャッシュの .crate が Cargo.lock と違う" % crate)
        elif (src := cached("src", "%s-%s" % (name, ver))) and tar_tree(crate) != dir_tree(src):
            fail("%s: 展開済みのソースが .crate と違う" % src)
    print("3. キャッシュと展開済みのソースを照合した（キャッシュにないもの: %s）" % (", ".join(missing) or "なし"))

    advisories(pkgs)
    print("4. RustSec の勧告と照合した")

    print("問題 %d 件" % len(problems))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())

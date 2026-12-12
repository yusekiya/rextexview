#!/usr/bin/env python3
"""Verify the dependency lock (docs/testing.md, "Dependency verification").

Usage: cargo fetch --locked && python3 -I scripts/check-deps.py

1. Every source in Cargo.lock is crates.io and has a checksum
2. Each checksum matches the one in the crates.io index, and the version is not yanked
3. Each .crate in the ~/.cargo cache matches the Cargo.lock checksum, and the extracted source matches the .crate
4. No RustSec advisory applies to a version in Cargo.lock without a patch

Exits with status 1 on any problem. Uses the network (index.crates.io and github.com). Needs only the Python 3.8+
standard library, curl and git.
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
    """(name, version, source, checksum) from Cargo.lock. Local packages (this crate) have source None"""
    for blk in (ROOT / "Cargo.lock").read_text().split("[[package]]")[1:]:
        def get(k):
            m = re.search(r'^%s = "([^"]*)"' % k, blk, re.M)
            return m and m.group(1)
        yield get("name"), get("version"), get("source"), get("checksum")


def index_entries(name):
    """The lines for every version of the crate in the crates.io sparse index"""
    n = name.lower()
    path = {1: "1/" + n, 2: "2/" + n, 3: "3/%s/%s" % (n[0], n)}.get(len(n), "%s/%s/%s" % (n[:2], n[2:4], n))
    url = "https://index.crates.io/" + path
    out = subprocess.run(["curl", "-sSf", "--retry", "5", "--retry-all-errors", url],
                         capture_output=True, text=True, check=True).stdout
    return [json.loads(line) for line in out.splitlines() if line]


def cached(kind, name):
    """The entry in registry/cache (.crate) or registry/src (extracted), or None if there is none"""
    for d in sorted((REGISTRY / kind).glob("index.crates.io-*")):
        if (d / name).exists():
            return d / name
    return None


def sha256(b):
    return hashlib.sha256(b).hexdigest()


def tar_tree(crate):
    """{relative path: hash} of the contents of a .crate (tar.gz), without extracting it"""
    out = {}
    with tarfile.open(crate, "r|gz") as t:  # stream it (decompress the gzip only once)
        for m in t:
            rel = m.name.split("/", 1)[1] if "/" in m.name else ""
            if m.isfile():
                out[rel] = sha256(t.extractfile(m).read())
            elif m.issym():
                out[rel] = "link:" + m.linkname
    return out


def dir_tree(d):
    """{relative path: hash} of the extracted source, without the .cargo-ok file that Cargo adds"""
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
    """Whether v satisfies a semver requirement such as "^0.3.4" or ">= 0.6.14, < 1.0.0" (pre-releases are ignored)"""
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
                    print("NOTE (%s)" % info.group(1), msg)
                else:
                    fail(msg)


def main():
    pkgs = [p for p in packages() if p[2] is not None]
    for name, ver, source, checksum in pkgs:
        if source != CRATES_IO or not checksum:
            fail("%s %s: source is not crates.io or has no checksum (%s)" % (name, ver, source))
    print("1. Cargo.lock: %d packages" % len(pkgs))

    with ThreadPoolExecutor(16) as pool:  # one request per crate, in parallel
        names = sorted({p[0] for p in pkgs})
        index = dict(zip(names, pool.map(index_entries, names)))
    for name, ver, _, checksum in pkgs:
        entry = next((e for e in index[name] if e["vers"] == ver), None)
        if entry is None or entry["cksum"] != checksum:
            fail("%s %s: checksum differs from crates.io" % (name, ver))
        elif entry.get("yanked"):
            fail("%s %s: yanked" % (name, ver))
    print("2. Checked against the crates.io index")

    missing = []
    for name, ver, _, checksum in pkgs:
        crate = cached("cache", "%s-%s.crate" % (name, ver))
        if crate is None:
            missing.append("%s-%s" % (name, ver))  # crates for other platforms that were not fetched
            continue
        if sha256(crate.read_bytes()) != checksum:
            fail("%s: cached .crate differs from Cargo.lock" % crate)
        elif (src := cached("src", "%s-%s" % (name, ver))) and tar_tree(crate) != dir_tree(src):
            fail("%s: extracted source differs from the .crate" % src)
    print("3. Checked the cache and the extracted sources (not cached: %s)" % (", ".join(missing) or "none"))

    advisories(pkgs)
    print("4. Checked against the RustSec advisories")

    print("%d problems" % len(problems))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())

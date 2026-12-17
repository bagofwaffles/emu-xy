#!/usr/bin/env python3
"""List every crate in Cargo.lock whose licence is outside CONTRIBUTING.md's permissive set.

Reads the licence field from the crate's Cargo.toml in the local cargo registry (so run it after
a build or `cargo fetch`). Prints nothing and exits 0 when the lock is clean; otherwise one line
per offending crate and exit 1. Crates missing from the registry are listed as unknown.
"""
import glob
import os
import re
import sys

ALLOWED = {
    "MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause", "BSD-3-Clause",
    "ISC", "Zlib", "Unlicense", "0BSD", "Unicode-3.0", "Unicode-DFS-2016", "BSL-1.0", "CC0-1.0",
}


def ok(expr):
    # "A OR B" is fine if any term is allowed; "A AND B" needs every term; a "/" is OR.
    expr = expr.replace("/", " OR ")
    return all(any(t.strip().strip("()") in ALLOWED for t in alt.split(" OR "))
               for alt in re.split(r"\s+AND\s+", expr))


def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    lock = open(os.path.join(root, "Cargo.lock")).read()
    pkgs = re.findall(r'\[\[package\]\]\nname = "([^"]+)"\nversion = "([^"]+)"\nsource = "registry', lock)
    regs = glob.glob(os.path.expanduser("~/.cargo/registry/src/*/"))
    bad = []
    for name, ver in pkgs:
        lic = None
        for r in regs:
            p = f"{r}{name}-{ver}/Cargo.toml"
            if os.path.exists(p):
                m = re.search(r'^license\s*=\s*"([^"]+)"', open(p).read(), re.M)
                lic = m.group(1) if m else "NONE"
                break
        if lic is None:
            bad.append((name, ver, "unknown: not in the local registry"))
        elif not ok(lic):
            bad.append((name, ver, lic))
    for name, ver, lic in sorted(bad):
        print(f"{name} {ver}: {lic}")
    print(f"{len(pkgs)} registry crates checked, {len(bad)} outside the permissive set", file=sys.stderr)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())

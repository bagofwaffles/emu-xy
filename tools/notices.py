#!/usr/bin/env python3
"""notices.py TARGET OUT: write the third-party notices a binary release of emu-xy ships.

Lists every crate the `cli` and `frontend` packages link into their binaries for the Rust target
TARGET (normal dependencies, followed from those two packages through `cargo metadata`; build
scripts, proc macros and dev dependencies are not linked in), with its version, licence
expression and the licence files in its source folder, then the bundled fonts' OFL texts.
Identical licence texts are printed once, with the crates that carry them. Run from anywhere;
needs the crates in the local cargo registry (after a build or `cargo fetch`).
"""
import hashlib
import json
import os
import re
import subprocess
import sys

ROOTS = ("cli", "frontend")
FILES = re.compile(r"^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)", re.I)


def main():
    if len(sys.argv) != 3:
        print(__doc__.strip().splitlines()[0], file=sys.stderr)
        return 2
    target, out = sys.argv[1], sys.argv[2]
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
        cwd=root))
    pkgs = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    workspace = set(meta["workspace_members"])
    todo = [i for i in workspace if pkgs[i]["name"] in ROOTS]
    seen = set()
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        for d in nodes[i]["deps"]:
            if any(k["kind"] is None for k in d["dep_kinds"]) and \
                    "proc-macro" not in pkgs[d["pkg"]]["targets"][0]["kind"]:
                todo.append(d["pkg"])
    crates = sorted((pkgs[i] for i in seen - workspace), key=lambda p: (p["name"], p["version"]))

    texts = {}  # hash -> (text, [crate names])
    lines = []
    for p in crates:
        d = os.path.dirname(p["manifest_path"])
        found = []
        for f in sorted(os.listdir(d)):
            path = os.path.join(d, f)
            if FILES.match(f) and os.path.isfile(path):
                t = open(path, encoding="utf-8", errors="replace").read().strip()
                h = hashlib.sha256(t.encode()).hexdigest()[:12]
                texts.setdefault(h, (t, []))[1].append(f"{p['name']} {p['version']} ({f})")
                found.append(f"{f} [{h}]")
        lic = p.get("license") or "see its licence file"
        lines.append(f"{p['name']} {p['version']}: {lic}; "
                     + (", ".join(found) if found else "no licence file in the crate: the licence "
                        "named is the standard text of that name"))

    fonts = os.path.join(root, "crates/frontend/fonts")
    with open(out, "w") as o:
        o.write("emu-xy: third-party notices\n\n")
        o.write("emu-xy is MIT licensed (LICENSE). Its binaries include the crates below, each under "
                "its own licence, and two fonts under the SIL Open Font License 1.1.\n\n")
        o.write("Crates (name, version, licence, licence files [text id below]):\n\n")
        o.write("\n".join(lines) + "\n")
        for h, (t, who) in texts.items():
            o.write(f"\n\n==== [{h}] {who[0]}" + (f" and {len(who) - 1} more" if len(who) > 1 else "")
                    + " ====\n\n" + t + "\n")
        for f in sorted(os.listdir(fonts)):
            if f.endswith("-OFL.txt"):
                o.write(f"\n\n==== font: {f[:-8]} ====\n\n")
                o.write(open(os.path.join(fonts, f), encoding="utf-8").read().strip() + "\n")
    print(f"notices.py: {len(crates)} crates, {len(texts)} licence texts -> {out}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())

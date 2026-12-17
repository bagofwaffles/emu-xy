#!/usr/bin/env python3
"""check-leaks.py PATH...: fail if a release file names the machine or the person that built it.

The release scripts run this on everything they produce (the staging folder and the archives)
before they report success (docs/release.md, "What the binaries do not contain"). It looks for,
derived on the build machine at run time and never written down in the repository:

- the home folder, the repository's absolute path, the Cargo home and the Rustup home (each also
  as resolved through symlinks), as plain substrings;
- the login name (`id -un`), as a whole word: not preceded or followed by a letter, digit, `_`,
  `-` or `.`, and matched case-sensitively, so that a short name inside an unrelated word (or a
  capitalised author name in a licence text) is not a hit, while `/NAME/`, `\\NAME\\` and
  `NAME@host` are;
- the host names (`hostname`, its first label, and on macOS `scutil --get ComputerName` and
  `LocalHostName`), case-insensitively, as substrings when 6 characters or longer and as whole
  words otherwise.

On a GitHub-hosted runner (GITHUB_ACTIONS=true and RUNNER_ENVIRONMENT=github-hosted) the login
and host names are the runner image's (the user is `runner`), not anyone's own, and `runner` is
an ordinary word: the README says "command-line runner". There the host names are not searched
and the login name only as a folder (`/NAME/`, `\\NAME\\`) or before `@` (the script says so);
the paths are searched as everywhere. A self-hosted runner, which may run under a person's
account, is checked in full.

Every file is searched as raw bytes (a superset of what `strings -a` shows: every printable run
is in there) and as UTF-16LE text at both byte alignments (Windows resources and PE strings).
A zip is searched as it is stored (names, extra fields, comments) and each member decompressed;
folders are walked, symlinks not followed. Exit status 1, with each hit and its context, if
anything is found; 0 otherwise. Paths given are scanned; nothing is changed.
"""
import os
import re
import socket
import subprocess
import sys
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def run(*cmd):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, check=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return ""


def machine():
    """(paths {path: label}, login name, host names) of the machine this runs on."""
    paths = {}
    home = os.path.expanduser("~")
    cargo = os.environ.get("CARGO_HOME") or os.path.join(home, ".cargo")
    rustup = os.environ.get("RUSTUP_HOME") or os.path.join(home, ".rustup")
    for label, p in (("home folder", home), ("repository path", ROOT), ("cargo home", cargo),
                     ("rustup home", rustup)):
        for q in {p, os.path.realpath(p)}:
            q = q.rstrip("/")
            if len(q) > 1:
                paths.setdefault(q, label)
    user = run("id", "-un") or os.environ.get("USER", "")
    hosts = {run("hostname"), socket.gethostname()}
    if sys.platform == "darwin":
        hosts |= {run("scutil", "--get", "ComputerName"), run("scutil", "--get", "LocalHostName")}
    hosts |= {h.split(".")[0] for h in hosts}
    hosts = sorted(h for h in hosts if h and h.lower() not in ("localhost", "local"))
    return paths, user, hosts


def github_hosted(env=os.environ):
    """Whether this runs on a GitHub-hosted runner, whose user and host names are the image's."""
    return env.get("GITHUB_ACTIONS") == "true" and env.get("RUNNER_ENVIRONMENT") == "github-hosted"


def needles(paths, user, hosts, names=True):
    """[(label, compiled regex over str)] for these values. names=False leaves out the bare login
    name and the host names (a GitHub-hosted runner); paths and the login name in a path stay."""
    out = []
    for p, label in paths.items():
        out.append((label, re.compile(re.escape(p))))
        # The same path as a Windows tool might write it.
        if "/" in p:
            out.append((label, re.compile(re.escape(p.replace("/", "\\")))))

    if user:
        u = re.escape(user)
        if names:
            out.append(("user name", re.compile(r"(?<![A-Za-z0-9_.\-])" + u
                                                + r"(?![A-Za-z0-9_\-]|\.[A-Za-z0-9])")))
        else:
            # Only where it would name a folder or an account; the whole-word match covers these.
            out.append(("user name", re.compile(r"[/\\]" + u + r"(?=[/\\])"
                                                + r"|(?<![A-Za-z0-9_.\-])" + u + "@")))

    for h in hosts if names else ():
        if len(h) >= 6:
            out.append(("host name", re.compile(re.escape(h), re.I)))
        else:
            out.append(("host name", re.compile(r"(?<![A-Za-z0-9_\-])" + re.escape(h)
                                                + r"(?![A-Za-z0-9_\-])", re.I)))
    return out


def views(data):
    """The bytes as text: Latin-1 (one char per byte) and UTF-16LE at both alignments."""
    yield "bytes", data.decode("latin-1")
    for off in (0, 1):
        b = data[off:]
        yield f"utf-16le+{off}", b[:len(b) // 2 * 2].decode("utf-16-le", errors="replace")


SHOWN = 20  # hits listed per file; the rest are counted


def scan(name, data, pats, hits):
    n = 0
    for view, text in views(data):
        for label, rx in pats:
            for m in rx.finditer(text):
                n += 1
                if n <= SHOWN:
                    a, b = max(0, m.start() - 40), min(len(text), m.end() + 40)
                    ctx = "".join(c if c.isprintable() else "." for c in text[a:b])
                    hits.append(f"{name}: {label} ({view}, offset {m.start()}): ...{ctx}...")
    if n > SHOWN:
        hits.append(f"{name}: and {n - SHOWN} more")
    return n


def scan_file(path, shown, pats, hits):
    with open(path, "rb") as f:
        data = f.read()
    n = scan(shown, data, pats, hits)
    if zipfile.is_zipfile(path):
        with zipfile.ZipFile(path) as z:
            for info in z.infolist():
                if not info.is_dir():
                    n += scan(f"{shown}!{info.filename}", z.read(info), pats, hits)
    return n


def main():
    if len(sys.argv) < 2:
        print(__doc__.strip().splitlines()[0], file=sys.stderr)
        return 2
    paths, user, hosts = machine()
    names = not github_hosted()
    if not names:
        print(f"check-leaks.py: GitHub-hosted runner; not searching for its login name ({user}) "
              f"or host names ({', '.join(hosts)}) as words", file=sys.stderr)
    pats = needles(paths, user, hosts, names)
    hits = []
    count = total = 0
    for top in sys.argv[1:]:
        base = os.path.dirname(os.path.abspath(top))
        if os.path.isdir(top) and not os.path.islink(top):
            files = [os.path.join(d, f) for d, _, fs in os.walk(top) for f in fs]
        else:
            files = [top]
        for p in sorted(files):
            if os.path.islink(p) or not os.path.isfile(p):
                continue
            count += 1
            total += scan_file(p, os.path.relpath(p, base), pats, hits)
    if hits:
        print(f"check-leaks.py: {total} hit(s) naming the build machine:", file=sys.stderr)
        for h in hits:
            print("  " + h, file=sys.stderr)
        return 1
    print(f"check-leaks.py: {count} files, {len(pats)} patterns, no hits", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())

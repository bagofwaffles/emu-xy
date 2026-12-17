#!/usr/bin/env python3
"""check-leaks-test.py: tests of tools/check-leaks.py's patterns, with made-up machine values
(a developer's Mac and a GitHub-hosted macOS runner) instead of this machine's. The
folders are short made-up ones (/u/NAME for a home folder); the patterns do not depend on them.

    python3 -I tools/check-leaks-test.py
"""
import importlib.util
import os
import sys
import unittest

sys.dont_write_bytecode = True  # no __pycache__ beside the tools

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("check_leaks", os.path.join(HERE, "check-leaks.py"))
cl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cl)

DEV = ({"/u/alice": "home folder", "/u/alice/src/emu-xy": "repository path"},
       "alice", ["alices-MacBook-Pro", "Alices-MBP", "ab12"])
RUNNER = ({"/u/runner": "home folder", "/u/runner/work/emu-xy/emu-xy": "repository path",
           "/u/runner/.cargo": "cargo home"},
          "runner", ["Mac-1734567890123", "Mac"])


def hits(values, text, names=True):
    pats = cl.needles(*values, names=names)
    out = []
    cl.scan("t", text.encode("utf-8"), pats, out)
    return out


def hits16(values, text, names=True):
    out = []
    cl.scan("t", text.encode("utf-16-le"), cl.needles(*values, names=names), out)
    return out


class Developer(unittest.TestCase):
    def test_paths(self):
        self.assertTrue(hits(DEV, "panicked at /u/alice/src/emu-xy/crates/x.rs:1"))
        self.assertTrue(hits(DEV, r"C:\u\alice\src"))
        self.assertTrue(hits16(DEV, "/u/alice/.cargo/registry"))

    def test_user_word(self):
        for t in ("/srv/alice/", "\\alice\\", "alice@ab12", "built by alice.", "alice"):
            self.assertTrue(hits(DEV, t), t)
        for t in ("Malice", "Alice Smith wrote this", "alice_x", "alice.rs", "alice-cooper"):
            self.assertFalse(hits(DEV, t), t)

    def test_hosts(self):
        self.assertTrue(hits(DEV, "on ALICES-MACBOOK-PRO.local"))
        self.assertTrue(hits(DEV, "host ab12 said"))
        self.assertFalse(hits(DEV, "xab12y and ab12c"))


class HostedRunner(unittest.TestCase):
    """What the gate searches for on a GitHub-hosted runner (names=False)."""

    README = ("The command-line runner is inside the app. Run it on a Mac; the runner prints "
              "its version. Test runner, runner's log.")

    def test_runner_word_is_why(self):
        # Searched as a whole word, `runner` hits the README and the like: the reason for names=False.
        self.assertTrue(hits(RUNNER, self.README, names=True))

    def test_ordinary_text(self):
        self.assertEqual(hits(RUNNER, self.README, names=False), [])
        self.assertEqual(hits(RUNNER, "Mac-1734567890123 mac MAC", names=False), [])

    def test_paths_still(self):
        for t in ("/u/runner/work/emu-xy/emu-xy/crates/x.rs",
                  "/u/runner/.cargo/registry/src/x",
                  r"C:\u\runner\work"):
            self.assertTrue(hits(RUNNER, t, names=False), t)
        self.assertTrue(hits16(RUNNER, "/u/runner/.cargo/registry", names=False))

    def test_user_in_a_path_or_account(self):
        for t in ("/srv/runner/x", r"D:\runner\cache", "runner@fv-az123"):
            self.assertTrue(hits(RUNNER, t, names=False), t)
        for t in ("test-runner@1.0", "/runners/", "runner", "runner/"):
            self.assertFalse(hits(RUNNER, t, names=False), t)


class Hosted(unittest.TestCase):
    def test_detection(self):
        self.assertTrue(cl.github_hosted({"GITHUB_ACTIONS": "true",
                                          "RUNNER_ENVIRONMENT": "github-hosted"}))
        self.assertFalse(cl.github_hosted({"GITHUB_ACTIONS": "true",
                                           "RUNNER_ENVIRONMENT": "self-hosted"}))
        self.assertFalse(cl.github_hosted({"GITHUB_ACTIONS": "true"}))
        self.assertFalse(cl.github_hosted({}))


if __name__ == "__main__":
    unittest.main()

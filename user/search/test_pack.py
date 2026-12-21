"""Check the search input independently of the program that reads it."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


class Snapshot(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def pack(self, *args, reject=False, project=False):
        flags = ["--project"] if project else []
        run = subprocess.run(
            [sys.executable, HERE / "pack.py", *flags, self.root, *args],
            capture_output=True,
            timeout=10,
        )
        if reject:
            self.assertNotEqual(run.returncode, 0)
            self.assertEqual(run.stdout, b"")
            self.assertTrue(run.stderr)
        else:
            self.assertEqual(run.returncode, 0, run.stderr)
        return run.stdout

    def test_only_selected_bytes_in_operand_order(self):
        (self.root / "src").mkdir()
        (self.root / "src/a").write_bytes(b"first\nlast")
        (self.root / "empty").touch()
        (self.root / "private").write_bytes(b"withheld")
        (self.root / "other").write_bytes(b"unrelated")
        self.assertEqual(
            self.pack("last", "src/a", "--missing", "private", "--missing", "absent", "empty"),
            b"last\0src/a\nfirst\nlast\0private\0absent\0empty\n\0\0",
        )

    def test_invalid_selection_never_publishes_a_prefix(self):
        (self.root / "a").write_bytes(b"ok")
        (self.root / "bad").write_bytes(b"first\0second")
        for args in [
            ("", "a"),
            ("one\ntwo", "a"),
            ("x",),
            ("x", "a", "--missing"),
            ("x", "a", "absent"),
            ("x", "a", "bad"),
            ("x", "a", "--missing", "a\nb"),
        ]:
            with self.subTest(args=args):
                self.pack(*args, reject=True)

    def test_names_cannot_redirect_selection(self):
        (self.root / "a").touch()
        (self.root / "dir").mkdir()
        (self.root / "link").symlink_to("a")
        (self.root / "alias").symlink_to(".")
        for name in [str(self.root / "a"), "dir/../a", "link", "alias/a", "dir"]:
            with self.subTest(name=name):
                self.pack("x", name, reject=True)

    def test_limit_includes_the_query_names_and_terminators(self):
        data = b"x" * (12288 - len(b"x\0a\ny\0b\n\0\0"))
        (self.root / "a").write_bytes(b"y")
        (self.root / "b").write_bytes(data)
        self.assertEqual(self.pack("x", "a", "b"), b"x\0a\ny\0b\n" + data + b"\0\0")
        (self.root / "b").write_bytes(data + b"x")
        self.pack("x", "a", "b", reject=True)

    def test_project_uses_the_same_selection_checks_with_a_larger_limit(self):
        data = b"x" * (32768 - len(b"x\0a\n\0\0"))
        (self.root / "a").write_bytes(data)
        self.pack("x", "a", reject=True)
        self.assertEqual(self.pack("x", "a", project=True), b"x\0a\n" + data + b"\0\0")
        (self.root / "a").write_bytes(data + b"x")
        self.pack("x", "a", project=True, reject=True)
        (self.root / "link").symlink_to("a")
        self.pack("x", "link", project=True, reject=True)

    def test_literal_in_lines_crosses_a_read(self):
        self.root = HERE.parent
        literal = b"count::bytes("
        packed = self.pack(literal, "words.rs", "fibonacci.rs", "lines.rs")
        source = (self.root / "lines.rs").read_bytes()
        self.assertTrue(packed.endswith(b"lines.rs\n" + source + b"\0\0"))
        start = len(packed) - 2 - len(source) + source.index(literal)
        self.assertNotEqual(start // 64, (start + len(literal) - 1) // 64)


if __name__ == "__main__":
    unittest.main()

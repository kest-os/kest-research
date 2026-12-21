"""Exercise the evaluator with recorded prompt results, without booting Kest."""

import io
import unittest
from pathlib import Path
from unittest.mock import patch

import compare

TRANSCRIPT = r'''kest> Child returned 0.
0 child frames remain charged.
Child output "words.rs\nlines.rs\n"
kest> Child returned 2.
0 child frames remain charged.
Child output "words.rs\n\x00grep: missing.rs: No such file or directory\nlines.rs\n"
Verified two commands in one boot. All private frames reclaimed.
'''


@patch("sys.stdout", new=io.StringIO())
class Replay(unittest.TestCase):
    def setUp(self):
        self.session = (
            compare.Choice(Path("hit"), "returned 0", b"words.rs\nlines.rs\n"),
            compare.Choice(
                Path("missing"), "returned 2",
                b"words.rs\n\0grep: missing.rs: No such file or directory\nlines.rs\n",
            ),
        )

    @patch("compare.subprocess.check_output")
    def test_second_program_cannot_succeed_with_only_the_first_hit(self, run):
        run.side_effect = [TRANSCRIPT, TRANSCRIPT.replace(r"lines.rs\n", "", 1)]
        with self.assertRaises(SystemExit) as error:
            compare.replay(["baseline", "short"], iter([self.session]))
        self.assertIn("short", str(error.exception))
        self.assertIn(r'-Child output "words.rs\nlines.rs\n"', str(error.exception))
        self.assertIn(r'+Child output "words.rs\n"', str(error.exception))
        self.assertEqual(run.call_count, 2)
        for call, program in zip(run.call_args_list, ["baseline", "short"]):
            self.assertEqual(
                call.args[0][4:],
                [
                    program, "--input", Path("hit"), "--output",
                    program, "--input", Path("missing"), "--output",
                ],
            )

    @patch("compare.subprocess.check_output")
    def test_first_program_must_match_independent_expectations(self, run):
        for before, after in [
            (r"words.rs\nlines.rs\n", r"lines.rs\nwords.rs\n"),
            (r"\x00grep:", "grep:"),
            ("returned 2", "returned 0"),
            ("0 child frames", "1 child frames"),
            ("All private frames reclaimed.", ""),
        ]:
            with self.subTest(before=before), self.assertRaises(SystemExit):
                run.return_value = TRANSCRIPT.replace(before, after, 1)
                compare.replay(["baseline"], [self.session])


if __name__ == "__main__":
    unittest.main()

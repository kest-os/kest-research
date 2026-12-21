"""Check one unmodified search command per boot against ordered Linux results."""

import os
import subprocess
import sys
import tempfile
from pathlib import Path

IMAGE = "kernel/src/arch/x86_64/image.rs"
DIRECT = "kernel/src/memory/direct.rs"
WINDOW = "kernel/src/memory/window.rs"


def project(search, path, data, output, status, reads):
    path.write_bytes(data)
    run = subprocess.check_output(
        ["cargo", "xtask", "run", "project", search, path, "--output"], text=True
    )
    print(run, end="", flush=True)
    lines = run.splitlines()
    results = [line for line in lines if line.startswith("kest: output ")]
    if (
        len(results) != 1
        or results[0].split(" hex=")[-1] != output.hex()
        or f"kest: exit value={status}" not in lines
        or not any(line.startswith(f"Verified {reads} reads from {len(data)} host bytes.")
                   for line in lines)
    ):
        sys.exit(f"unexpected project result for {path.name}")


def compare(search, root):
    for literal, names, hits, size, reads in [
        ("fn ", (IMAGE, DIRECT), (IMAGE, DIRECT), 7900, 153),
        ("ptr", (IMAGE, DIRECT), (DIRECT,), 7900, 186),
        ("ptr", (IMAGE, DIRECT, WINDOW), (DIRECT, WINDOW), 16483, 330),
    ]:
        data = subprocess.check_output(
            [sys.executable, "user/search/pack.py", "--project", ".", literal, *names]
        )
        grep = subprocess.run(
            ["grep", "-Fl", "--", literal, *names],
            env={**os.environ, "LC_ALL": "C"},
            capture_output=True,
        )
        expected = b"".join(name.encode() + b"\n" for name in hits)
        if len(data) != size or grep.returncode or grep.stderr or grep.stdout != expected:
            sys.exit(f"changed project input or Linux result for {literal!r}")
        project(search, root / str(size), data, grep.stdout, grep.returncode, reads)

    # Include the final byte of the largest grant in the EOF check.
    data = b"z\0a\nz" + b"y" * 32761 + b"\0\0"
    project(search, root / "maximum", data, b"a\n", 0, 515)

    # Each hash collision forces another exact check. Exhaust the admission
    # budget after a real match, before the second operand ends.
    data = b"10L0v0L01\0first\n10L0v0L01\0more\n" + b"080h0h080\n" * 1200 + b"\0\0"
    project(search, root / "limit", data, b"first\n", 2**32 - 6, 1024)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        compare(sys.argv[1], Path(directory))

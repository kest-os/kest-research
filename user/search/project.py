"""Check one unmodified search command per boot against ordered Linux results."""

import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

IMAGE = "kernel/src/arch/x86_64/image.rs"
DIRECT = "kernel/src/memory/direct.rs"
WINDOW = "kernel/src/memory/window.rs"


def project(search, path, data, output, status, reads):
    path.write_bytes(data)
    command = Path(search).read_bytes()
    logs = Path("target/kest/guests/run-project")
    previous = None
    for flags, tag, peak in [([], b"KPR1", 20), (["--virtio"], b"KPD1", 21)]:
        run = subprocess.check_output(
            ["cargo", "xtask", "run", "project", search, path, "--output", *flags], text=True
        )
        print(run, end="", flush=True)
        lines = run.splitlines()
        results = [line for line in lines if line.startswith("kest: output ")]
        expected = (
            f"Verified {reads} reads from {len(data)} host bytes. "
            f"Pool peak {peak} frames, final 8."
        )
        bundle = (logs / "esp/kest/bundle.bin").read_bytes()
        requests = re.findall(
            rb"kest: read id=(\d+) offset=(\d+) count=(\d+) ",
            (logs / "serial.log").read_bytes(),
        )
        if (
            len(results) != 1
            or results[0].split(" hex=")[-1] != output.hex()
            or f"kest: exit value={status}" not in lines
            or not any(line.startswith(expected) for line in lines)
            or not bundle.startswith(tag + len(data).to_bytes(4, "little") + b"KOUT" + command)
            or len(requests) != reads
            or (previous is not None and previous != (bundle[4:], requests))
        ):
            sys.exit(f"unexpected project result for {path.name} on {tag!r}")
        previous = bundle[4:], requests


def compare(search, root):
    for literal, names, hits, size, reads in [
        ("fn ", (IMAGE, DIRECT), (IMAGE, DIRECT), 7900, 153),
        ("ptr", (IMAGE, DIRECT), (DIRECT,), 7900, 186),
        ("ptr", (IMAGE, DIRECT, WINDOW), (DIRECT, WINDOW), 16505, 330),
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

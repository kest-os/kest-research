"""Check regular prompt results against Linux grep and wc."""

from __future__ import annotations

import argparse
import difflib
import os
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

RUST = ("words.rs", "fibonacci.rs", "lines.rs")
C = "search/tree/t/a.c"
COUNT = "count::bytes("
MISSING = "missing.rs"

# Keep the intended hits explicit so that changes to the sources cannot
# silently turn a match into a miss on both systems.
CASES = [
    (COUNT, RUST, ("words.rs", "lines.rs")),
    ("count::Bytes(", RUST, ()),
    (COUNT, RUST[::-1], ("lines.rs", "words.rs")),
    (COUNT, ("words.rs", MISSING, "lines.rs"), ("words.rs", "lines.rs")),
    ("tick(0)", (*RUST, C), (C,)),
    ("u32", RUST, RUST),
]


@dataclass(frozen=True)
class Choice:
    snapshot: Path | None
    stop: str
    output: bytes | None
    program: str | None = None  # Substitute the search under test by default.


def check_fixture(root, data, literal, names):
    # Both boundary cases use the last operand. Check the actual input
    # so that neither source edits nor a change in packing can hide them.
    if literal == COUNT and names == RUST:
        source = (root / "lines.rs").read_bytes()
        if source.count(COUNT.encode()) != 1 or not data.endswith(source + b"\0\0"):
            sys.exit("expected one count call in the last operand, lines.rs")
        start = data.rindex(COUNT.encode())
        if start // 64 == (start + len(COUNT) - 1) // 64:
            sys.exit("lines.rs match no longer spans two reads")
    if C in names:
        source = (root / C).read_bytes()
        last = source.rsplit(b"\n", 1)[-1]
        if source.count(literal.encode()) != 1 or literal.encode() not in last:
            sys.exit("expected the only C match on an unterminated final line")
        if not data.endswith(source + b"\0\0"):
            sys.exit("packed C source differs from the Linux copy")
    if literal == "u32" and (root / "fibonacci.rs").read_bytes().count(b"u32") < 2:
        sys.exit("expected repeated u32 hits in fibonacci.rs")


def pack(root, literal, names):
    args = []
    for name in names:
        if name == MISSING:
            args.append("--missing")
        args.append(name)
    return subprocess.check_output(
        [sys.executable, "user/search/pack.py", root, literal, *args]
    )


def query(root, snapshot, literal, names, hits):
    data = pack(root, literal, names)
    check_fixture(root, data, literal, names)
    snapshot.write_bytes(data)

    grep = subprocess.run(
        ["grep", "-Fl", "--", literal, *names],
        cwd=root,
        env={**os.environ, "LC_ALL": "C"},
        capture_output=True,
    )
    error = MISSING in names
    status = 2 if error else int(not hits)
    stdout = b"".join(name.encode() + b"\n" for name in hits)
    stderr = b"grep: missing.rs: No such file or directory\n" if error else b""
    if (grep.stdout, grep.stderr, grep.returncode) != (stdout, stderr, status):
        sys.exit(f"unexpected Linux reference result {grep!r}")
    print(f"{snapshot.name}  grep -Fl -- {literal!r} {' '.join(names)} returned {status}")
    # The sole missing operand sits between two hits.
    output = grep.stdout
    if grep.stderr:
        first, rest = output.split(b"\n", 1)
        output = first + b"\n\0" + grep.stderr + rest
    return Choice(snapshot, f"returned {status}", output)


def limits(root):
    def case(name, data, status, output):
        snapshot = root / name
        snapshot.write_bytes(data)
        return Choice(snapshot, f"returned {status}", output)

    # Overflow in a path after a diagnostic, then in the diagnostic itself.
    yield (
        case(
            "path", pack(root, COUNT, ("words.rs", MISSING, "lines.rs", "summary.rs")),
            3, b"words.rs\n\0grep: missing.rs: No such file or directory\nlines.rs\ns",
        ),
        case(
            "diagnostic", pack(root, COUNT, ("words.rs",) * 3 + (MISSING,)),
            3, b"words.rs\nwords.rs\nwords.rs\n\0grep: missing.rs: No such file or di",
        ),
    )

    # Identical visible bytes. Only the second search lost a match.
    name = "1".zfill(63)
    (root / name).write_bytes(b"x")
    line = name.encode() + b"\n"
    full = case("full", pack(root, "x", [name]), 0, line)
    yield full, case("overflow", pack(root, "x", [name, name]), 3, line)
    yield Choice(None, "returned 4294967295", b""), Choice(full.snapshot, "returned 3", None)

    # A match cannot span files. An empty file is present.
    (root / "left").write_bytes(b"a")
    (root / "right").write_bytes(b"ab")
    (root / "aab").touch()
    (root / "hit").write_bytes(b"aaab aab")
    yield (
        case("split", pack(root, "aab", ["left", "right"]), 1, b""),
        case("overlap", pack(root, "aab", ["aab", "hit"]), 0, b"hit\n"),
    )

    # Span reads with the literal, then repeat its prefix through a whole file.
    literal = "1".zfill(70)
    (root / "long").write_text("0" + literal)
    (root / "repeat").write_bytes(b"0" * 2000)
    yield (
        case("long-hit", pack(root, literal, ["long"]), 0, b"long\n"),
        case("truncated", b"x\0name\ny", 2, b""),
    )
    yield (
        case("near-miss", pack(root, literal, ["repeat"]), 1, b""),
        case("trailing", b"x\0name\ny\0\0garbage", 2, b""),
    )

    # The two strings differ by (257 - 1)^8 in base 257, so their low
    # 64 bits agree. Only an exact match should produce a path.
    (root / "other").write_bytes(b"080h0h080")
    yield (
        case("collision", pack(root, "10L0v0L01", ["other"]), 1, b""),
        case("twice", pack(root, "080h0h080", ["other", "other"]), 0, b"other\nother\n"),
    )


def sessions(root):
    user = root / "user"
    for name in (*RUST, C, "summary.rs", "echo_fault.rs", "word.rs"):
        (user / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(Path("user") / name, user / name)

    queries = [query(user, root / f"query-{i}", *case) for i, case in enumerate(CASES)]
    for i in range(0, len(queries), 2):
        yield queries[i], queries[i + 1]

    fault = subprocess.check_output(["user/build.sh", "echo_fault"], text=True).strip()
    summary = subprocess.check_output(["user/build.sh", "summary"], text=True).strip()
    marker = root / "marker"
    marker.write_bytes(b"!")
    source = root / "main.rs"
    shutil.copyfile("kernel/src/main.rs", source)
    lines, words = subprocess.check_output(
        ["wc", "-lw"],
        input=source.read_bytes(),
        env={**os.environ, "LC_ALL": "C", "POSIXLY_CORRECT": "1"},
    ).split()
    first = Choice(marker, "faulted on vector 6", b"!", fault)
    last = Choice(source, "returned 0", b"lines=" + lines + b" words=" + words, summary)
    yield first, queries[0], last

    # One extra letter costs the final newline of a repository-relative result.
    for end, size in (("word.rs", 64), ("words.rs", 65)):
        names = ("user/echo_fault.rs", "user/fibonacci.rs", "user/lines.rs", "user/" + end)
        paths = query(root, root / f"paths-{end}", "fn ", names, names)
        if len(paths.output) != size:
            sys.exit(f"expected {size} bytes of paths ending in {end}")
        if size > 64:
            paths = Choice(paths.snapshot, "returned 3", paths.output[:64])
        yield first, paths, last

    yield from limits(user)


def prompt(search, choices):
    command = ["cargo", "xtask", "run", "prompt"]
    expected = []
    for choice in choices:
        command.append(choice.program or search)
        if choice.snapshot is not None:
            command.extend(["--input", choice.snapshot])
        expected.append(f"kest> Child {choice.stop}.")
        expected.append("0 child frames remain charged.")
        if choice.output is not None:
            command.append("--output")
            escaped = choice.output.replace(b"\0", b"\\x00").replace(b"\n", b"\\n")
            expected.append(f'Child output "{escaped.decode()}"')

    keys, count = {2: ("12", "two"), 3: ("123", "three")}[len(choices)]
    expected.append(f"Verified {count} commands in one boot. All private frames reclaimed.")
    run = subprocess.check_output(command, input=keys + "\n", text=True)
    print(run, end="", flush=True)
    actual = [
        line for line in run.splitlines()
        if line.startswith(("kest> ", "Child output ", "Verified "))
        or line.endswith("child frames remain charged.")
    ]
    if actual != expected:
        diff = difflib.unified_diff(expected, actual, "expected", search, lineterm="")
        sys.exit("\n".join(diff))


def replay(programs, workload):
    # Finish packing and checking the references before running any program.
    workload = list(workload)
    for search in programs:
        for choices in workload:
            prompt(search, choices)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("programs", nargs="+", metavar="SEARCH.kex")
    parser.add_argument("--save", type=Path, help="keep inputs in a new directory")
    args = parser.parse_intermixed_args()
    if args.save:
        args.save.mkdir()
        replay(args.programs, sessions(args.save))
    else:
        with tempfile.TemporaryDirectory() as directory:
            replay(args.programs, sessions(Path(directory)))

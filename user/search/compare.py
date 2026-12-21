"""Compare the regular prompt's search command with Linux grep."""

import os
import shutil
import subprocess
import sys
import tempfile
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


def prepare(root, snapshot, literal, names, hits):
    args = []
    for name in names:
        if name == MISSING:
            args.append("--missing")
        args.append(name)
    data = subprocess.check_output(
        [sys.executable, "user/search/pack.py", root, literal, *args]
    )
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
    return grep


def compare(search, root, cases):
    command = ["cargo", "xtask", "run", "prompt"]
    expected = []
    for i, case in enumerate(cases):
        snapshot = root / f"query-{i}"
        grep = prepare(root, snapshot, *case)
        command.extend([search, "--input", snapshot, "--output"])
        # The sole missing operand sits between two hits. Preserve the
        # diagnostic's position as well as both streams' exact bytes.
        output = grep.stdout
        if grep.stderr:
            first, rest = output.split(b"\n", 1)
            output = first + b"\n\0" + grep.stderr + rest
        escaped = output.replace(b"\0", b"\\x00").replace(b"\n", b"\\n")
        expected.append(f"kest> Child returned {grep.returncode}.")
        expected.append(f'Child output "{escaped.decode()}"')

    run = subprocess.check_output(command, input="12\n", text=True)
    print(run, end="")
    actual = [
        line for line in run.splitlines() if line.startswith(("kest> ", "Child output "))
    ]
    if actual != expected:
        sys.exit(f"Linux expected {expected!r}\nKest reported {actual!r}")


def main(search):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        for name in (*RUST, C):
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(Path("user") / name, root / name)
        for i in range(0, len(CASES), 2):
            compare(search, root, CASES[i : i + 2])


if __name__ == "__main__":
    main(sys.argv[1])

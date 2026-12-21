"""Prepare one ordered text search for a prompt or project launch."""

import os
import stat
import sys
from contextlib import ExitStack

# Leave the full first page of the 16 KiB session for programs and headers.
LIMIT = 12 * 1024


def read_source(parts, room):
    # Resolve each component under the selected directory without following
    # links. Opening a pipe must not wait for a writer.
    with ExitStack() as stack:
        parent = None
        for part in parts[:-1]:
            parent = os.open(part, os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
            stack.callback(os.close, parent)

        def open_file(name, flags):
            return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)

        with open(parts[-1], "rb", opener=open_file) as source:
            if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
                raise ValueError("expected a regular file")
            data = source.read(room + 1)
            if b"\0" in data:
                raise ValueError("NUL in source text")
            return data


def pack(literal, operands, limit=LIMIT):
    if not literal or "\n" in literal:
        raise ValueError("expected a nonempty single-line literal")
    result = bytearray(os.fsencode(literal) + b"\0")
    names = iter(operands)
    for name in names:
        missing = name == "--missing"
        if missing:
            name = next(names, "")
        parts = name.split("/")
        if "\n" in name or any(part in ("", ".", "..") for part in parts):
            raise ValueError(f"invalid relative name {name!r}")
        result.extend(os.fsencode(name))
        if not missing:
            result.extend(b"\n")
            # Leave room for this terminator and the final empty record.
            room = limit - len(result) - 2
            if room >= 0:
                result.extend(read_source(parts, room))
        result.extend(b"\0")
        if len(result) >= limit:
            raise ValueError(f"search input exceeds {limit} bytes at {name!r}")
    result.extend(b"\0")
    return result


if __name__ == "__main__":
    limit = LIMIT
    if sys.argv[1:2] == ["--project"]:
        limit = 32 * 1024
        del sys.argv[1]
    if len(sys.argv) < 4:
        sys.exit("usage: pack.py [--project] ROOT LITERAL [--missing] NAME ...")
    try:
        os.chdir(sys.argv[1])
        # Publish only after every selected file fits and has been read.
        sys.stdout.buffer.write(pack(sys.argv[2], sys.argv[3:], limit))
    except (OSError, ValueError) as error:
        sys.exit(f"pack.py: {error}")

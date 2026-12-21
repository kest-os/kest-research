#!/bin/sh
set -eu

rustfmt --edition=2024 --check user/search.rs
search=$(user/build.sh search)
out=${search%/*}

check() {
    cat > "$out/expected"
    printf '12\n' | cargo xtask run prompt "$search" --input "$out/first" --output \
        "$search" --input "$out/second" --output > "$out/run"
    cat "$out/run"
    sed -n 's/^kest> //p; /^Child output /p' "$out/run" > "$out/actual"
    diff -u "$out/expected" "$out/actual"
}

# A real match spans two reads. Changing only the case removes both hits.
set -- words.rs fibonacci.rs lines.rs
python3 user/search/pack.py user 'count::bytes(' "$@" > "$out/first"
python3 user/search/pack.py user 'count::Bytes(' "$@" > "$out/second"
check <<'RESULT'
Child returned 0.
Child output "words.rs\nlines.rs\n"
Child returned 1.
Child output ""
RESULT

# A missing name must not suppress later matches. An empty file is present.
python3 user/search/pack.py user 'count::bytes(' words.rs --missing missing.rs lines.rs > "$out/first"
: > "$out/aab"
printf 'aaab aab' > "$out/hit"
python3 user/search/pack.py "$out" aab aab hit > "$out/second"
check <<'RESULT'
Child returned 2.
Child output "words.rs\n\x00grep: missing.rs: No such file or directory\nlines.rs\n"
Child returned 0.
Child output "hit\n"
RESULT

# A literal can span reads too. A truncated field cannot count as a miss.
literal=$(printf '%070d' 1)
printf '0%s' "$literal" > "$out/long"
python3 user/search/pack.py "$out" "$literal" long > "$out/first"
printf 'x\000name\ny' > "$out/second"
check <<'RESULT'
Child returned 0.
Child output "long\n"
Child returned 2.
Child output ""
RESULT

# Rechecking every long prefix can spend the whole turn on a short file.
printf '%02000d' 0 > "$out/repeat"
python3 user/search/pack.py "$out" "$literal" repeat > "$out/first"
printf 'x\000name\ny\000\000garbage' > "$out/second"
check <<'RESULT'
Child returned 1.
Child output ""
Child returned 2.
Child output ""
RESULT

# The two strings differ by (257 - 1)^8 in base 257, so their low
# 64 bits agree. Only an exact match should produce a path.
printf '%s' '080h0h080' > "$out/other"
python3 user/search/pack.py "$out" '10L0v0L01' other > "$out/first"
python3 user/search/pack.py "$out" '080h0h080' other other > "$out/second"
check <<'RESULT'
Child returned 1.
Child output ""
Child returned 0.
Child output "other\nother\n"
RESULT

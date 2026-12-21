#!/bin/sh
set -eu

# The caller supplies a boundary case on standard input.
export LC_ALL=C
name=$1
case "$name" in
    lines) mode=-l ;;
    words) mode=-w ;;
    *) exit 2 ;;
esac
counter=$(user/build.sh "$name")
out=${counter%/*}
cat > "$out/boundary"

check() {
    printf '123\n' | cargo xtask run prompt "$@" > "$out/run"
    cat "$out/run"
    sed -n 's/^kest> //p' "$out/run" > "$out/actual"
    diff -u "$out/expected" "$out/actual"
}

# Fault first with a KEX1 file containing just UD2 (0f 0b).
printf 'KEX1\002\000\000\000\017\013' > "$out/fault.kex"
rust=user/fibonacci.rs
c=user/search/tree/t/a.c
printf 'Child faulted on vector 6.\n' > "$out/expected"
printf 'Child returned %s.\n' "$(wc "$mode" < "$rust")" "$(wc "$mode" < "$c")" >> "$out/expected"
check "$out/fault.kex" "$counter" --input "$rust" "$counter" --input "$c"

if [ "$name" = words ]; then
    kernel=kernel/src/main.rs
    printf 'Child faulted on vector 6.\nChild returned %s.\nChild returned 4294967295.\n' \
        "$(wc -w < "$kernel")" > "$out/expected"
    check "$out/fault.kex" "$counter" --input "$kernel" "$counter"
fi

# GNU wc versions differ on byte 0xa0. Use only C locale separators
# for the boundary case. An empty input and a denial differ.
expected=$(POSIXLY_CORRECT=1 wc "$mode" < "$out/boundary")
: > "$out/empty"
printf 'Child returned %s.\n' "$expected" 0 4294967295 > "$out/expected"
check "$counter" --input "$out/boundary" "$counter" --input "$out/empty" "$counter"

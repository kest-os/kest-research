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
out=target/kest/$name
mkdir -p "$out"
cat > "$out/boundary"

link() {
    cc -nostdlib -static -Wl,--oformat=binary,--build-id=none,--orphan-handling=error,-T,user/kex.ld \
        -o "$out/$1.kex" "$2"
}

# KEX1 has a fixed code address and no dynamic linker.
rustc --target x86_64-unknown-none --edition=2024 \
    --crate-type=lib --emit=obj -Copt-level=z -Crelocation-model=static \
    -Cpanic=abort -Dwarnings \
    "user/$name.rs" -o "$out/$name.o"
link "$name" "$out/$name.o"
counter=$out/$name.kex

check() {
    printf '123\n' | cargo xtask run prompt "$@" > "$out/run"
    cat "$out/run"
    sed -n 's/^kest> //p' "$out/run" > "$out/actual"
    diff -u "$out/expected" "$out/actual"
}

# Fault first so both reads must run in the surviving session.
printf '.global _start\n_start: ud2\n' > "$out/fault.s"
link fault "$out/fault.s"
rust=user/fibonacci.rs
c=user/search/tree/t/a.c
printf 'Child faulted on vector 6.\n' > "$out/expected"
printf 'Child returned %s.\n' "$(wc "$mode" < "$rust")" "$(wc "$mode" < "$c")" >> "$out/expected"
check "$out/fault.kex" "$counter" --input "$rust" "$counter" --input "$c"

# GNU wc versions differ on byte 0xa0. Use only C locale separators
# for the boundary case. An empty input and a denial differ.
expected=$(POSIXLY_CORRECT=1 wc "$mode" < "$out/boundary")
: > "$out/empty"
printf 'Child returned %s.\n' "$expected" 0 4294967295 > "$out/expected"
check "$counter" --input "$out/boundary" "$counter" --input "$out/empty" "$counter"

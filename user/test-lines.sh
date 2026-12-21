#!/bin/sh
set -eu

out=target/kest/lines
mkdir -p "$out"

link() {
    cc -nostdlib -static -Wl,--oformat=binary,--build-id=none,--orphan-handling=error,-T,user/kex.ld \
        -o "$out/$1.kex" "$2"
}

# KEX1 has a fixed code address and no dynamic linker.
rustc --target x86_64-unknown-none --edition=2024 \
    --crate-type=lib --emit=obj -Copt-level=z -Crelocation-model=static \
    -Cpanic=abort -Dwarnings \
    user/lines.rs -o "$out/lines.o"
link lines "$out/lines.o"
lines=$out/lines.kex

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
printf 'Child returned %s.\n' "$(wc -l < "$rust")" "$(wc -l < "$c")" >> "$out/expected"
check "$out/fault.kex" "$lines" --input "$rust" "$lines" --input "$c"

# A full block needs another read. An empty input and a denial differ.
printf '%63s\n' '' > "$out/block"
: > "$out/empty"
printf 'Child returned %s.\n' "$(wc -l < "$out/block")" 0 4294967295 > "$out/expected"
check "$lines" --input "$out/block" "$lines" --input "$out/empty" "$lines"

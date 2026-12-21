#!/bin/sh
set -eu

out=target/kest/lines
mkdir -p "$out"

link() {
    cc -nostdlib -static -Wl,--oformat=binary,--build-id=none,--orphan-handling=error,-T,user/kex.ld \
        -o "$out/$1.kex" "$2"
}

build() {
    KEST_INPUT="$PWD/$2" rustc --target x86_64-unknown-none --edition=2024 \
        --crate-type=lib --emit=obj -Copt-level=s -Cpanic=abort -Dwarnings \
        user/lines.rs -o "$out/$1.o"
    link "$1" "$out/$1.o"
    printf 'Child returned %s.\n' "$(wc -l < "$2")" >> "$out/expected"
}

# Fault first so both counters must run in the surviving session.
printf '.global _start\n_start: ud2\n' > "$out/fault.s"
link fault "$out/fault.s"
printf 'Child faulted on vector 6.\n' > "$out/expected"
build rust user/fibonacci.rs
# Its final line has no newline.
build c user/search/tree/t/a.c

printf '123\n' | cargo xtask run prompt "$out/fault.kex" "$out/rust.kex" "$out/c.kex" > "$out/run"
cat "$out/run"
sed -n 's/^kest> //p' "$out/run" > "$out/actual"
diff -u "$out/expected" "$out/actual"

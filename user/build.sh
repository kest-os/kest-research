#!/bin/sh
set -eu

usage() {
    echo "usage: user/build.sh NAME (builds user/NAME.rs)" >&2
    exit 2
}

[ "$#" -eq 1 ] || usage
name=$1
case "$name" in
    ''|*[!a-zA-Z0-9_-]*) usage ;;
esac

out=target/kest/$name
mkdir -p "$out"

# KEX1 has a fixed code address and no dynamic linker.
rustc --target x86_64-unknown-none --edition=2024 \
    --crate-type=lib --emit=obj -Copt-level=z -Crelocation-model=static \
    -Cpanic=abort -Dwarnings \
    "user/$name.rs" -o "$out/$name.o"
cc -nostdlib -static -Wl,--oformat=binary,--build-id=none,--orphan-handling=error,-T,user/kex.ld \
    -o "$out/$name.kex" "$out/$name.o"
echo "$out/$name.kex"

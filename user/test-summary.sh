#!/bin/sh
set -eu
export LC_ALL=C POSIXLY_CORRECT=1

summary=$(user/build.sh summary)
out=${summary%/*}

expect_summary() {
    printf 'Child returned 0.\nChild output "lines=%s words=%s"\n' \
        "$(wc -l < "$1")" "$(wc -w < "$1")"
}

check() {
    printf '123\n' | cargo xtask run prompt "$@" > "$out/run"
    cat "$out/run"
    sed -n 's/^kest> //p; /^Child output /p' "$out/run" > "$out/actual"
    diff -u "$out/expected" "$out/actual"
}

rust=user/fibonacci.rs
c=user/search/tree/t/a.c
for file in "$rust" "$c" /dev/null; do
    expect_summary "$file"
done > "$out/expected"
check "$summary" --input "$rust" --output "$summary" --input "$c" --output \
    "$summary" --input /dev/null --output

# Cross a read boundary inside a word and print three-digit counts.
{
    printf '%63sone\vtwo\n' ''
    for i in 1 2 3 4 5 6 7 8 9 10; do
        printf 'a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n'
    done
} > "$out/boundary"
expect_summary "$out/boundary" > "$out/expected"
printf 'Child returned 4294967295.\nChild output ""\nChild returned 1.\n' >> "$out/expected"
check "$summary" --input "$out/boundary" --output "$summary" --output \
    "$summary" --input "$c"

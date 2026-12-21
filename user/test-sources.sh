#!/bin/bash
set -euo pipefail
export LC_ALL=C POSIXLY_CORRECT=1

out=target/kest/sources
mkdir -p "$out"
git ls-files -z -- '*.rs' > "$out/files"
test -s "$out/files"

# One UD2 command, one counter and one KIN1 header share the session.
printf 'KEX1\002\000\000\000\017\013' > "$out/fault.kex"
session=16384
header=8
fault_bytes=$(wc -c < "$out/fault.kex")
too_large="xtask: the session including inputs must fit in $session bytes"
status=0
for name in lines words; do
    counter=$(user/build.sh "$name")
    counter_bytes=$(wc -c < "$counter")
    limit=$((session - header - fault_bytes - counter_bytes))
    printf '%s input limit %d bytes\n' "$name" "$limit"
    matched=0
    excluded=0
    mismatched=0
    while IFS= read -r -d '' file; do
        # Give wc and Kest the same bytes even if the working tree changes.
        cp -- "$file" "$out/input"
        bytes=$(wc -c < "$out/input")
        if ! run=$(cargo xtask run prompt "$out/fault.kex" "$counter" --input "$out/input" <<<12 2>&1); then
            if (( bytes > limit )) && [[ $run == "$too_large" ]]; then
                printf 'excluded %s %q %d bytes\n' "$name" "$file" "$bytes"
                excluded=$((excluded + 1))
                continue
            fi
            printf 'failed %s %q\n%s\n' "$name" "$file" "$run" >&2
            exit 1
        fi
        expected=$(wc "--$name" < "$out/input")
        if (( bytes <= limit )) && [[ $run == *"kest> Child faulted on vector 6.
0 child frames remain charged.
kest> Child returned $expected.
0 child frames remain charged.
Verified two commands in one boot. All private frames reclaimed." ]]; then
            printf 'match %s %q %s\n' "$name" "$file" "$expected"
            matched=$((matched + 1))
        else
            printf 'mismatch %s %q expected %s\n%s\n' "$name" "$file" "$expected" "$run"
            mismatched=$((mismatched + 1))
            status=1
        fi
    done < "$out/files"
    printf '%s matched %d, excluded %d, mismatched %d\n' "$name" "$matched" "$excluded" "$mismatched"
    if (( matched == 0 )); then status=1; fi
done
exit "$status"

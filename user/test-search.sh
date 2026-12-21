#!/bin/sh
set -eu

rustfmt --edition=2024 --check user/search.rs user/echo_fault.rs
python3 -B user/search/test_compare.py
search=$(user/build.sh search)
python3 -B user/search/compare.py "$search" "$@"
python3 -B user/search/project.py "$search"

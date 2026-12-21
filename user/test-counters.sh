#!/bin/sh
set -eu

rustfmt --edition=2024 --check user/lines.rs user/words.rs user/summary.rs
user/test-lines.sh
user/test-words.sh
user/test-summary.sh

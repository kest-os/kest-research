#!/bin/sh
set -eu

# A newline in the last byte of a full block needs another read for EOF.
printf '%63s\n' '' | user/check-counter.sh lines 1

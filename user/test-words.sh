#!/bin/sh
set -eu

# Split the first word across reads. Exercise all six C separators
# and keep NUL and byte 0xa0 inside the last word.
printf '%63sone\ttwo\nthree\vfour\ffive\rsix seven\000eight\240nine ' '' | user/check-counter.sh words

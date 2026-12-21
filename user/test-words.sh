#!/bin/sh
set -eu

# Split the first word across reads. NUL joins seven and eight, while
# GNU wc also splits at byte 0xa0 in addition to the six C separators.
printf '%63sone\ttwo\nthree\vfour\ffive\rsix seven\000eight\240nine ' '' | user/check-counter.sh words 8

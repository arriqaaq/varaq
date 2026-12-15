#!/bin/bash
# Single-thread gets only, two or more layers binaries in an order that rotates each round: a
# finer wall-clock A/B than rotate.sh's get phase. Each run loads the tree, warms it with 1M gets
# and times OPS gets.
#   OUT=<dir> [ROUNDS=15] [OPS=2000000] scripts/get_ab.sh <label>=<layers> <label>=<layers> ...
set -u
: "${OUT:?}"
R=${ROUNDS:-15}; OPS=${OPS:-2000000}
mkdir -p "$OUT"
labels=(); bins=()
for a in "$@"; do labels+=("${a%%=*}"); bins+=("${a#*=}"); done
n=${#labels[@]}
for r in $(seq 1 "$R"); do
  for i in $(seq 0 $((n - 1))); do j=$(( (i + r) % n ))
    { echo "# load: $(cut -d' ' -f1-3 /proc/loadavg)"
      "${bins[$j]}" --mode tree --phases get --ops "$OPS" --threads 1; } > "$OUT/get_${labels[$j]}_$r.txt" 2>&1
  done
done
echo GET_AB_DONE

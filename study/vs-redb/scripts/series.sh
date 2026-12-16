#!/bin/bash
# The measured series: each engine three times, each run in its own process, in the order
# redb varaq varaq redb redb varaq, so that drift on the machine falls on both engines alike.
#   BIN=<redb_vs_varaq binary> DIR=<scratch dir> OUT=<results dir> scripts/series.sh
set -u
: "${BIN:?}" "${DIR:?}" "${OUT:?}"
here=$(dirname "$0")
mkdir -p "$OUT"
n=0
for engine in redb varaq varaq redb redb varaq; do
  n=$((n + 1))
  "$here/run_one.sh" "$engine" "$OUT/run_${n}_${engine}.txt"
done
echo SERIES_DONE > "$OUT/done"

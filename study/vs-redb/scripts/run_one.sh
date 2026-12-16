#!/bin/bash
# One run of the benchmark for one engine, in its own process, with each output line stamped
# with the seconds since start, and the process's peak resident set (VmHWM) at the end.
#   BIN=<redb_vs_varaq binary> DIR=<scratch dir> scripts/run_one.sh <engine> <output file>
set -u
: "${BIN:?}" "${DIR:?}"
engine=$1 out=$2
mkdir -p "$DIR"
rm -rf "$DIR/.benchmark"
start=$(date +%s.%N)
VS_REDB_ENGINES=$engine REDB_BENCHMARK_DIR=$DIR "$BIN" > >(while IFS= read -r line; do
  printf '%8.1f %s\n' "$(echo "$(date +%s.%N) - $start" | bc)" "$line"; done > "$out") 2>&1 &
pid=$!
hwm=0
while kill -0 "$pid" 2>/dev/null; do
  h=$(awk '/VmHWM/ {print $2}' "/proc/$pid/status" 2>/dev/null)
  [ -n "$h" ] && hwm=$h
  sleep 1
done
wait "$pid"; rc=$?
sleep 1
echo "exit $rc, peak RSS $((hwm / 1024)) MiB, wall $(echo "$(date +%s.%N) - $start" | bc | cut -d. -f1) s" >> "$out"

#!/bin/bash
# One run of one engine (scripts/run_one.sh) with scripts/sampler.py attached to it.
#   BIN=<binary> DIR=<scratch> scripts/sampled_run.sh <engine> <output prefix>
# writes <prefix>.txt (the run) and <prefix>.jsonl (the samples).
set -u
: "${BIN:?}" "${DIR:?}"
here=$(dirname "$0")
engine=$1 out=$2
"$here/run_one.sh" "$engine" "$out.txt" &
runner=$!
pid=""
while [ -z "$pid" ]; do
  pid=$(pgrep -n -f "^$BIN" || true)
  kill -0 $runner 2>/dev/null || break
  sleep 0.05
done
[ -n "$pid" ] && python3 -I "$here/sampler.py" "$pid" "$out.jsonl" &
wait $runner
wait

#!/bin/bash
# Profiles one phase of a varaq run: starts the benchmark, attaches perf (all threads of the
# process) once the line that ends the phase before is printed, and stops it when the phase's
# own line is printed. Not for timing: perf takes CPU from the run.
#   BIN=<binary> DIR=<scratch> PERF=<perf binary> scripts/perf_phase.sh <after-regex> <until-regex> <out prefix>
# MODE=cpu (default) samples cpu-clock at 199 Hz; MODE=offcpu records every context switch
# (sched:sched_switch), each with its stack, to show what the threads block on.
set -u
: "${BIN:?}" "${DIR:?}" "${PERF:?}"
after=$1 until=$2 out=$3
rm -rf "$DIR/.benchmark"; mkdir -p "$DIR"
log="$out.log"
VS_REDB_ENGINES=varaq REDB_BENCHMARK_DIR=$DIR "$BIN" > "$log" 2>&1 &
pid=$!
if [ -n "$after" ]; then
  until grep -qE "$after" "$log"; do kill -0 $pid 2>/dev/null || exit 1; sleep 0.2; done
fi
if [ "${MODE:-cpu}" = offcpu ]; then
  events=(-e sched:sched_switch --call-graph=dwarf,8192)
else
  events=(-e cpu-clock -F 199 --call-graph=dwarf,16384)
fi
"$PERF" record "${events[@]}" -p "$pid" -o "$out.data" > "$out.perf.log" 2>&1 &
perf_pid=$!
until grep -qE "$until" "$log"; do kill -0 $pid 2>/dev/null || break; sleep 0.2; done
kill -INT $perf_pid; wait $perf_pid
kill $pid 2>/dev/null; wait $pid 2>/dev/null
rm -rf "$DIR/.benchmark"

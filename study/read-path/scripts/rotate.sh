#!/bin/bash
# Wall clock: varaq main and this branch (raw Tree), vmcache and cbtree's Db, on cbtree's
# in-memory phases (study/perf-vs-cbtree: harness/cbtree_layers.c, harness/vmcache_layers.cpp;
# here harness/bench layers.rs). Same keys, seeds, op counts and phases. The order rotates each
# round, so each round gives one ratio per pair, taken back to back.
# PREV, if given, adds a fifth engine, "round3": the branch built with a round's switches off.
#   OUT=<dir> CB=<cbtree_layers> VM=<vmcache_layers> MAIN=<layers, main> BRANCH=<layers, branch>
#   [PREV=<layers, branch with switches off>] [ROUNDS=7] scripts/rotate.sh
set -u
: "${OUT:?}" "${CB:?}" "${VM:?}" "${MAIN:?}" "${BRANCH:?}"
R=${ROUNDS:-7}
mkdir -p "$OUT" /tmp/opencode
load() { echo "# load: $(cut -d' ' -f1-3 /proc/loadavg); busiest: $(ps -eo pcpu,comm --sort=-pcpu | sed -n 2,3p | tr -s ' ' | tr '\n' ';')"; }
run() { case $1 in
  cbtree) "$CB" load,get,mt,scan,range 400000;;
  vmcache) rm -f /tmp/opencode/vmcache_bm; touch /tmp/opencode/vmcache_bm
           BLOCK=/tmp/opencode/vmcache_bm VIRTGB=4 PHYSGB=2 "$VM" load,get,mt,scan,range 400000;;
  main) "$MAIN" --mode tree --phases get,mt,scan,range --ops 400000 --threads 1,4,16;;
  branch) "$BRANCH" --mode tree --phases get,mt,scan,range --ops 400000 --threads 1,4,16;;
  round3) "$PREV" --mode tree --phases get,mt,scan,range --ops 400000 --threads 1,4,16;;
esac; }
engines=(cbtree vmcache main branch); [ -n "${PREV:-}" ] && engines+=(round3)
n=${#engines[@]}
for r in $(seq 1 "$R"); do
  # Round r runs the engines rotated right by r - 1: with four, cbtree vmcache main branch,
  # then branch cbtree vmcache main, and so on.
  order=""; for i in $(seq 0 $((n - 1))); do order="$order ${engines[$(( (i - (r - 1) % n + n) % n ))]}"; done
  for e in $order; do { load; run "$e"; } > "$OUT/layers_${e}_$r.txt" 2>&1; echo "layers $e $r"; done
done
rm -rf /tmp/opencode/varaq_layers /tmp/opencode/cbtree_layers.db* /tmp/opencode/vmcache_bm
echo ROTATE_DONE

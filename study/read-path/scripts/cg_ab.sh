#!/bin/bash
# Callgrind A/B on the layers bench (raw Tree, 1M keys, 1 thread): one run per build, with the
# phases toggled by exact name (a wildcard would also match generics instantiated with a phase's
# closure; study/perf-vs-cbtree README section 10). All builds run in parallel: callgrind's
# counts do not depend on load.
#   OUT=<dir> scripts/cg_ab.sh <label>=<layers binary> ...
# Summarise with: python3 scripts/cg_ab_summary.py <dir> <label>...
set -u
: "${OUT:?}"
mkdir -p "$OUT"
CG="valgrind --tool=callgrind --cache-sim=yes --D1=49152,12,64 --LL=8388608,16,64 --collect-atstart=no
 --toggle-collect=layers::phase_get --toggle-collect=layers::phase_full_scan
 --toggle-collect=layers::phase_range64 --toggle-collect=layers::phase_load_tree"
for arg in "$@"; do
  label=${arg%%=*} bin=${arg#*=}
  $CG --callgrind-out-file="$OUT/cg_$label.out" "$bin" --mode tree --phases get,scan,range --ops 200000 --threads 1 \
    > "$OUT/cg_$label.log" 2>&1 &
done
wait
echo CG_AB_DONE

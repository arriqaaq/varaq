#!/bin/bash
# Build the layers bench and the differential test against this branch's crates/varaq, once per
# variant, for callgrind (x86-64-v3, frame pointers, line tables; line tables leave the code as
# it is) or for wall clock (native). Each variant is a label and the rp_off_* cfgs it sets.
#   BIN=<dir> KIND=vg|native scripts/build_ab.sh <label>[=<cfg>,<cfg>...] ...
# Writes <BIN>/layers_<label>_<KIND> and <BIN>/difftest_<label>_<KIND>.
set -eu
: "${BIN:?}" "${KIND:?}"
here=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$BIN"
case $KIND in
  vg) base="-C target-cpu=x86-64-v3 -C force-frame-pointers=yes"; export CARGO_PROFILE_RELEASE_DEBUG=line-tables-only;;
  native) base="-C target-cpu=native";;
esac
for arg in "$@"; do
  label=${arg%%=*}; cfgs=""; [ "$arg" != "$label" ] && cfgs=${arg#*=}
  flags="$base"; for c in ${cfgs//,/ }; do flags="$flags --cfg $c"; done
  ( cd "$here/harness/bench" && RUSTFLAGS="$flags" CARGO_TARGET_DIR="$BIN/target-$label-$KIND" cargo build --release -q )
  cp "$BIN/target-$label-$KIND/release/layers" "$BIN/layers_${label}_$KIND"
  cp "$BIN/target-$label-$KIND/release/difftest" "$BIN/difftest_${label}_$KIND"
  echo "built $label ($KIND): $flags"
done

#!/usr/bin/env bash
# Files (or updates) a GitHub issue when the nightly Veil model check fails.
#
# Usage: veil-issue.sh <artifacts-dir>
# Needs GH_TOKEN, GH_REPO, RUN_ID and RUN_URL in the environment. Keeps one
# open issue per label: a new failure comments on it rather than opening
# another.
#
# A run fails in one of two ways. A model step failed -- `Model-check`, or
# `Build the models` or `Deep model-check` in the deep job -- and the issue is
# labelled `veil`. Or the run stopped before any model was checked -- a package
# source refusing `apt-get update`, say (issue #11) -- which says nothing about
# the models, and the issue is labelled `veil-setup`.
set -euo pipefail
artifacts="$1"
body=$(mktemp)

# "job: step" for every failed step of the run.
failed=$(gh run view "$RUN_ID" --json jobs | jq -r '
  .jobs[] | select(.conclusion == "failure") | .name as $job
  | .steps[] | select(.conclusion == "failure") | "\($job): \(.name)"')
model_step='^[^:]+: (Model-check|Build the models|Deep model-check)$'
if [ -n "$failed" ] && ! grep -qE "$model_step" <<< "$failed"; then
  label=veil-setup
  description="The nightly Veil run stopped before checking a model"
  title="Veil nightly run stopped before the model check"
else
  label=veil
  description="Found by the Veil model check"
  title="Veil model check failed"
fi

{
  if [ "$label" = veil-setup ]; then
    echo "The nightly Veil run stopped before any model was checked: $RUN_URL"
  else
    echo "The nightly Veil model check failed: $RUN_URL"
  fi
  if [ -n "$failed" ]; then
    echo
    echo "Failed steps:"
    sed 's/^/- /' <<< "$failed"
  fi
  echo
  if [ "$label" = veil-setup ]; then
    echo "No model step failed, so this is not a finding about the models: see"
    echo "the run's log for the cause."
  else
    echo "A violation means one of the models in \`verify/\` reached a state that"
    echo "breaks a property. Check first whether the code changed in a way the"
    echo "model does not reflect; if not, the trace below is a schedule of steps"
    echo "that leads the protocol into the bad state. If no trace is shown, the"
    echo "job failed for another reason (a build error, say): see the run."
  fi
  # Model-check job: each violation is an error line followed by its trace,
  # indented.
  for log in "$artifacts"/*/model-check.log; do
    [ -f "$log" ] || continue
    awk '/Violation/ {on=1; print; next} on && /^[ \t]/ {print; next} {on=0}' "$log" > "$body.mc"
    if [ -s "$body.mc" ]; then
      echo
      echo "### \`lake build\`"
      echo '```'
      head -c 30000 "$body.mc"
      echo '```'
    fi
  done
  # Deep job: summary, then the result of each failed check.
  for summary in "$artifacts"/*/summary.txt; do
    [ -f "$summary" ] || continue
    echo
    echo "### \`deep.sh\`"
    echo '```'
    cat "$summary"
    echo '```'
    for result in "$(dirname "$summary")"/check-*.json; do
      [ -f "$result" ] || continue
      grep -q '"no_violation_found"' "$result" && continue
      echo "<details><summary>$(basename "$result")</summary>"
      echo
      echo '```json'
      head -c 20000 "$result"
      echo '```'
      echo "</details>"
    done
  done
} > "$body"

gh label create "$label" --color B60205 --description "$description" --force >/dev/null
open=$(gh issue list --label "$label" --state open --json number --jq '.[0].number // empty')
if [ -n "$open" ]; then
  gh issue comment "$open" --body-file "$body"
else
  gh issue create --title "$title" --label "$label" --body-file "$body"
fi

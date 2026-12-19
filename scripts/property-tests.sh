#!/usr/bin/env bash
# Runs TMOP's property tests (proptest) with a random seed and many cases, for the nightly run
# (.github/workflows/nightly-properties.yml, #251). Also usable by hand:
#
#   scripts/property-tests.sh [SEED [CASES]]     # no seed: a random one; no cases: 5000
#
# Which tests: every test whose path contains `props::` (the modules `metrics::props`,
# `metrics::reading::props`, `ui::graph_map::props`, `ui::health::props`, `ui::processes::props`) plus the property tests that live in the
# `tests` module of their file (listed in EXTRA below). A new property test goes in a module named
# `props`; the check below fails when a file with a `proptest!` block is not known here.
#
# Writes the log to $PROPERTY_LOG (default property-tests.log) and a Markdown report (seed, failing
# tests, minimal failing inputs, command to reproduce) to $GITHUB_STEP_SUMMARY and, when it fails,
# to $PROPERTY_REPORT (default property-report.md, the body of the issue). Exits with cargo's status.
set -uo pipefail

seed=${1:-${PROPTEST_SEED_INPUT:-}}
cases=${2:-${PROPTEST_CASES_INPUT:-}}
cases=${cases:-5000}
log=${PROPERTY_LOG:-property-tests.log}
report=${PROPERTY_REPORT:-property-report.md}
summary=${GITHUB_STEP_SUMMARY:-/dev/null}
max_lines=${PROPERTY_MAX_INPUT_LINES:-400}

if [ -z "$seed" ]; then
  seed=$(od -An -N4 -tu4 /dev/urandom | tr -d ' \r\n')
fi
case "$seed$cases" in *[!0-9]*) echo "seed and cases must be numbers (seed '$seed', cases '$cases')" >&2; exit 2;; esac

FILTERS=(props::)
EXTRA=(
  no_reading_is_no_input
  a_fire_is_backed_by_values_close_together
  a_row_keeps_whether_each_reading_was_there
  the_speed_line_never_passes_the_base_off_as_current
  stats_stamps_follow_the_engines_clock
  rates_are_counter_changes_over_the_engine_interval
)
# Files that hold property tests outside a `props` module (their tests are in EXTRA).
KNOWN="src/alerts.rs src/docker/backend.rs src/pro/recorder.rs src/ui/mod.rs"

# Drift check: a file with a proptest! block that is neither a props module file nor listed above.
for f in $(grep -rl 'proptest!' src); do
  case "$f" in
    */props.rs) ;;
    src/metrics/reading.rs | src/ui/processes.rs) ;;
    *) case " $KNOWN " in *" $f "*) ;; *) echo "::warning::$f has property tests the nightly run does not select (scripts/property-tests.sh)";; esac;;
  esac
done

cmd="PROPTEST_RNG_SEED=$seed PROPTEST_CASES=$cases cargo test --locked --lib -- ${FILTERS[*]} ${EXTRA[*]}"
repro="scripts/property-tests.sh $seed $cases"

echo "=================================================="
echo " Property tests: seed $seed, $cases cases"
echo " Reproduce:      $repro"
echo "=================================================="
{
  echo "## Property tests, seed \`$seed\`, $cases cases"
  echo
  echo "- Seed: **$seed**"
  echo "- Cases per property: $cases"
  echo "- Reproduce locally: \`$repro\` (or \`$cmd\`)"
} >> "$summary"

export PROPTEST_RNG_SEED=$seed PROPTEST_CASES=$cases
start=$(date +%s)
cargo test --locked --lib -- "${FILTERS[@]}" "${EXTRA[@]}" 2>&1 | tee "$log"
status=${PIPESTATUS[0]}
secs=$(( $(date +%s) - start ))

passed=$(grep -E '^test result:' "$log" | tail -1)
echo "- Run time: ${secs} s (build included)" >> "$summary"
if [ "$status" -eq 0 ]; then
  echo "- Result: ${passed:-ok}" >> "$summary"
  exit 0
fi

{
  echo "# Nightly property run failed"
  echo
  echo "Seed **$seed**, $cases cases per property, on ${RUNNER_OS:-this machine} (run time ${secs} s)."
  echo
  echo "Reproduce locally:"
  echo
  echo '```sh'
  echo "$repro"
  echo '```'
  echo
  echo "which runs: \`$cmd\`"
  echo
  echo "## Failing tests"
  echo
  echo '```'
  grep -E '^test .* FAILED$' "$log" | sort -u
  echo '```'
  echo
  echo "## Minimal failing input"
  echo
  echo '```'
  awk '/Test failed:/{p=1} p&&(/^$/||/^note:/||/^failures:/){p=0} p' "$log" > "$log.minimal"
  head -n "$max_lines" "$log.minimal" | cut -c1-2000
  echo '```'
  total=$(wc -l < "$log.minimal" | tr -d ' ')
  if [ "$total" -gt "$max_lines" ]; then
    echo
    echo "_The minimal input has $total lines; the last $((total - max_lines)) are left out here. The rest is in the log of the run and in the artifact \`property-failure-*\` (file property-tests.log)._"
  fi
  echo
  echo "## Next step"
  echo
  echo "Take the saved case from the \`proptest-regressions\` artifact of the run (or the \`cc ...\` line in the log), fix the cause, commit the file with the fix and keep the smallest case as a named test (see TESTING.md, Property tests)."
} > "$report"
cat "$report" >> "$summary"
exit "$status"

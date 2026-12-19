#!/usr/bin/env bash
# Composes the text of the nightly property issue (.github/workflows/nightly-properties.yml, #277)
# from the downloaded report artifacts.
#
#   scripts/nightly-issue-text.sh REPORTS_DIR > issue.md
#
# Understands both layouts of actions/download-artifact: one folder per artifact
# (REPORTS_DIR/property-report-Linux/property-report.md) and, when only one artifact matched,
# the file directly in REPORTS_DIR. In the second case the platform is read from the report text.
# The output stays under $ISSUE_MAX_BYTES (default 60000; GitHub allows 65536 characters).
# Environment (all optional): GITHUB_RUN_ID, GITHUB_SERVER_URL, GITHUB_REPOSITORY.
set -uo pipefail

dir=${1:?usage: nightly-issue-text.sh REPORTS_DIR}
max=${ISSUE_MAX_BYTES:-60000}
run_url="${GITHUB_SERVER_URL:-https://github.com}/${GITHUB_REPOSITORY:-tekikaito/tmop}/actions/runs/${GITHUB_RUN_ID:-0}"

files=()
for f in "$dir"/*/property-report.md "$dir"/property-report.md; do
  [ -f "$f" ] && files+=("$f")
done

head_text="The nightly property run ([run ${GITHUB_RUN_ID:-?}]($run_url), $(date -u +%F)) failed."
tail_text="The saved cases are in the artifacts \`property-failure-*\` of the run (the \`proptest-regressions\` folder) together with the full log."

body=""
if [ "${#files[@]}" -eq 0 ]; then
  body=$'\n'"No report file was found in the artifacts. See the log of the run: $run_url"$'\n'
fi
for f in "${files[@]+"${files[@]}"}"; do
  parent=$(basename "$(dirname "$f")")
  case "$parent" in
    property-report-*) platform=${parent#property-report-} ;;
    *) platform=$(sed -n 's/^Seed \*\*[0-9]*\*\*, [0-9]* cases per property, on \([^ ]*\) .*/\1/p' "$f" | head -1)
       platform=${platform:-unknown platform} ;;
  esac
  section=$'\n'"### $platform"$'\n\n'"$(sed 's/^# .*//' "$f" | tr -d '\r')"$'\n'
  body+=$section
done

# Cut to size, with a note. Bytes are at least characters, so this is on the safe side.
reserve=1000
avail=$(( max - ${#head_text} - ${#tail_text} - reserve ))
if [ "$(printf '%s' "$body" | wc -c)" -gt "$avail" ]; then
  body=$(printf '%s' "$body" | head -c "$avail")
  fences=$(printf '%s\n' "$body" | grep -c '^```')
  if [ $((fences % 2)) -eq 1 ]; then body+=$'\n```'; fi
  body+=$'\n\n'"_The report was too long for an issue and is cut here. The full text is in the artifacts \`property-failure-*\` (property-report.md and property-tests.log) of the run: ${run_url}_"$'\n'
fi

printf '%s\n%s\n\n%s\n' "$head_text" "$body" "$tail_text"

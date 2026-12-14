#!/usr/bin/env bash
# Summarises the report the tests with a precondition write (src/testenv.rs, TMOP_TEST_REPORT):
# per group, how many tests really ran, skipped or failed for want of their precondition. Writes
# a Markdown table to stdout; CI appends it to the job summary. A skip in a group the job
# requires cannot happen (the test fails instead), so a skip here is a group the job does not
# provide.
#
#   scripts/test-report.sh REPORT_FILE [TITLE]
set -euo pipefail

report=${1:?usage: test-report.sh REPORT_FILE [TITLE]}
title=${2:-Tests with a precondition}

echo "### $title"
echo
if [ ! -s "$report" ]; then
  echo "No test with a precondition reported (no such test ran)."
  exit 0
fi
echo "| Group | Ran | Skipped | Failed |"
echo "|---|--:|--:|--:|"
awk '{ split($0, w, " "); n[w[2]]; c[w[2] "," w[1]]++ }
     END { for (g in n) printf "| %s | %d | %d | %d |\n", g, c[g ",ran"], c[g ",skipped"], c[g ",failed"] }' "$report" | sort
skips=$(grep -c '^skipped ' "$report" || true)
if [ "$skips" -gt 0 ]; then
  echo
  echo "<details><summary>Skipped ($skips)</summary>"
  echo
  grep '^skipped ' "$report" | sed 's/^skipped /- /' | sort
  echo
  echo "</details>"
fi

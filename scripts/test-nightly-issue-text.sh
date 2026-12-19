#!/usr/bin/env bash
# Checks scripts/nightly-issue-text.sh on sample report folders (#277): one platform in a folder,
# one platform directly in the folder, two platforms, a very long report, no report.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tool="$here/nightly-issue-text.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fail=0
check() { if ! eval "$2"; then echo "FAIL: $1"; fail=1; else echo "ok:   $1"; fi; }

report() { # platform, extra input lines
  {
    echo "# Nightly property run failed"; echo
    echo "Seed **42**, 64 cases per property, on $1 (run time 3 s)."; echo
    echo "## Failing tests"; echo
    echo '```'; echo "test x::props::p FAILED"; echo '```'; echo
    echo "## Minimal failing input"; echo; echo '```'
    echo "Test failed: minimal"
    for ((i = 0; i < $2; i++)); do echo "line $i of the input, padded with some text to make it longer"; done
    echo '```'
  }
}

mkdir -p "$work/one/property-report-Linux" "$work/two/property-report-Linux" "$work/two/property-report-Windows" "$work/flat" "$work/long/property-report-Linux" "$work/none"
report Linux 5 > "$work/one/property-report-Linux/property-report.md"
report Linux 5 > "$work/two/property-report-Linux/property-report.md"
report Windows 5 > "$work/two/property-report-Windows/property-report.md"
report Windows 5 > "$work/flat/property-report.md"
report Linux 5000 > "$work/long/property-report-Linux/property-report.md"

one=$(GITHUB_RUN_ID=7 "$tool" "$work/one")
two=$(GITHUB_RUN_ID=7 "$tool" "$work/two")
flat=$(GITHUB_RUN_ID=7 "$tool" "$work/flat")
long=$(GITHUB_RUN_ID=7 "$tool" "$work/long")
none=$(GITHUB_RUN_ID=7 "$tool" "$work/none")

check "one platform in a folder has its section" '[[ "$one" == *"### Linux"* && "$one" == *"test x::props::p FAILED"* ]]'
check "one platform directly in the folder has its section and name" '[[ "$flat" == *"### Windows"* && "$flat" == *"line 4 of the input"* ]]'
check "two platforms have both sections" '[[ "$two" == *"### Linux"* && "$two" == *"### Windows"* ]]'
check "a long report is cut under the limit" '[ "$(printf "%s" "$long" | wc -c)" -lt 65000 ]'
check "a long report says it was cut and where the rest is" '[[ "$long" == *"cut here"* && "$long" == *"property-failure-"* ]]'
check "a cut report keeps its code fences closed" '[ $(( $(printf "%s\n" "$long" | grep -c "^\`\`\`") % 2 )) -eq 0 ]'
check "no report gives a pointer to the run" '[[ "$none" == *"No report file"* ]]'
exit $fail

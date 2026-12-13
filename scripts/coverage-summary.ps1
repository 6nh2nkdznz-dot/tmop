<#
Line coverage per top-level module of src/ from an lcov file (#240). Windows PowerShell 5.1 or
PowerShell 7, no extra tools; the CI coverage job runs it on both OSes.

  .\scripts\coverage-summary.ps1 -Lcov lcov.info                      # table on screen
  .\scripts\coverage-summary.ps1 -Lcov lcov.info -Title "Windows"     # Markdown, for $GITHUB_STEP_SUMMARY
  .\scripts\coverage-summary.ps1 -Lcov lcov.info -Markdown

A directory under src/ (metrics, ui, ...) is one row; each file directly in src/ is a row of its own.
Code behind #[cfg(windows)] or #[cfg(target_os = "linux")] is only compiled, and so only counted,
on its own OS: read the numbers per OS, they are not meant to be added up across OSes.
#>
param(
    [Parameter(Mandatory)][string]$Lcov,
    [string]$Title,
    [switch]$Markdown
)

$ErrorActionPreference = 'Stop'
if ($Title) { $Markdown = $true }

# group name -> @{ found; hit }
$groups = @{}
$file = $null
foreach ($line in [System.IO.File]::ReadLines((Resolve-Path $Lcov))) {
    if ($line.StartsWith('SF:')) {
        $path = $line.Substring(3).Replace('\', '/')
        $i = $path.LastIndexOf('/src/')
        if ($i -ge 0) {
            $rel = $path.Substring($i + 5)
            $slash = $rel.IndexOf('/')
            $file = if ($slash -ge 0) { $rel.Substring(0, $slash) + '/' } else { $rel }
        } else {
            $file = '(outside src/)'
        }
        if (-not $groups.ContainsKey($file)) { $groups[$file] = @{ found = 0; hit = 0 } }
    } elseif ($line.StartsWith('DA:') -and $file) {
        $parts = $line.Substring(3).Split(',')
        $groups[$file].found++
        if ([long]$parts[1] -gt 0) { $groups[$file].hit++ }
    } elseif ($line -eq 'end_of_record') {
        $file = $null
    }
}

function Get-Pct($g) { if ($g.found -eq 0) { 'n/a' } else { (100.0 * $g.hit / $g.found).ToString('0.0', [cultureinfo]::InvariantCulture) } }

$total = @{ found = 0; hit = 0 }
foreach ($g in $groups.Values) { $total.found += $g.found; $total.hit += $g.hit }

# directories first, then single files, each alphabetical
$names = @($groups.Keys | Where-Object { $_.EndsWith('/') } | Sort-Object) +
         @($groups.Keys | Where-Object { -not $_.EndsWith('/') } | Sort-Object)

$rows = foreach ($n in $names) {
    $g = $groups[$n]
    [pscustomobject]@{ Module = "src/$n"; Lines = $g.found; Covered = $g.hit; Percent = Get-Pct $g }
}
$totalRow = [pscustomobject]@{ Module = 'Total'; Lines = $total.found; Covered = $total.hit; Percent = Get-Pct $total }

if ($Markdown) {
    if ($Title) { "### Line coverage - $Title"; '' }
    '| Module | Lines | Covered | Line coverage |'
    '|---|--:|--:|--:|'
    foreach ($r in $rows) { "| ``$($r.Module)`` | $($r.Lines) | $($r.Covered) | $($r.Percent) % |" }
    "| **Total** | **$($totalRow.Lines)** | **$($totalRow.Covered)** | **$($totalRow.Percent) %** |"
} else {
    @($rows) + $totalRow | Format-Table -AutoSize | Out-String -Width 200
}

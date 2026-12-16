# Print the product version. VERSION at the repo root is the only source.
#
#   .\scripts\version.ps1              # 0.1.0-dev.<sha7>  (development build)
#   .\scripts\version.ps1 -Release     # 0.1.0             (real release)
#   $env:MARKDOWNIFY_RELEASE = "1"; .\scripts\version.ps1   # same as -Release
#
# The development suffix is the first 7 characters of HEAD. When git is
# unavailable or the tree has no commit, the suffix is "unknown".
[CmdletBinding()]
param([switch]$Release)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
$Base = (Get-Content -Raw (Join-Path $Root "VERSION")).Trim()

if ($Release -or $env:MARKDOWNIFY_RELEASE -eq "1") {
    $Base
    exit 0
}

$Sha = $null
try {
    $Sha = (& git -C $Root rev-parse --short=7 HEAD 2>$null | Out-String).Trim()
} catch {
    # git is not installed: fall through to the unknown marker.
}
if (-not $Sha) { $Sha = "unknown" }
"$Base-dev.$Sha"

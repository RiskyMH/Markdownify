# Build the Rust core DLL + CLI and the WinUI 3 app for Windows.
#
#   .\scripts\build-windows.ps1                  # host architecture, release
#   .\scripts\build-windows.ps1 -Arch ARM64      # cross-build needs the ARM64 MSVC toolchain
#   .\scripts\build-windows.ps1 -Profile debug   # debug cargo profile + Debug app
#   .\scripts\build-windows.ps1 -Arch all -Publish
#
# Release is the default (-Profile debug is the opt-in; -Debug is taken by
# PowerShell's common parameters). Debug builds the Rust core/CLI with the
# debug cargo profile and the WinUI app with the Debug configuration.
#
# The app is architecture-neutral managed code; only the native core DLL
# differs per RID, so each Rust target is staged under
# runtimes/<rid>/native/. The CLI is built per target as well.
#
# SQLite (.db) conversion links the OS-provided winsqlite3.dll (see
# core/src/convert/sqlite.rs); nothing extra needs installing.
[CmdletBinding()]
param(
    [ValidateSet("x64", "ARM64", "all")]
    [string]$Arch,
    # -Profile is an alias: $Profile itself is a PowerShell automatic variable.
    [Alias("Profile")]
    [ValidateSet("release", "debug")]
    [string]$BuildProfile = "release",
    [switch]$Publish
)
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
$Root = (Get-Location).Path

# One version source (VERSION + commit SHA); the Release switch drops the
# development suffix. FileVersion must stay numeric, so it uses the base.
$VersionScript = Join-Path $Root "scripts/version.ps1"
$Version = (& $VersionScript | Out-String).Trim()
$BaseVersion = (& $VersionScript -Release | Out-String).Trim()
$FileVersion = "$BaseVersion.0"
$VersionArgs = @(
    "-p:Version=$Version",
    "-p:FileVersion=$FileVersion",
    "-p:InformationalVersion=$Version"
)

# PowerShell does not treat a native command's non-zero exit as an error.
function Assert-LastExit([string]$What) {
    if ($LASTEXITCODE -ne 0) { throw "$What failed with exit code $LASTEXITCODE" }
}

if ($env:OS -ne "Windows_NT") {
    throw "build-windows.ps1 targets Windows; run it on Windows (or a Windows CI runner)."
}

# PROCESSOR_ARCHITEW6432 is set when this PowerShell runs under emulation.
$hostArch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64" -or $env:PROCESSOR_ARCHITEW6432 -eq "ARM64") { "ARM64" } else { "x64" }
if (-not $Arch) { $Arch = $hostArch }

$targets = @()
if ($Arch -eq "all" -or $Arch -eq "x64") {
    $targets += @{ Name = "x64"; Rust = "x86_64-pc-windows-msvc"; Rid = "win-x64"; Platform = "x64" }
}
if ($Arch -eq "all" -or $Arch -eq "ARM64") {
    $targets += @{ Name = "ARM64"; Rust = "aarch64-pc-windows-msvc"; Rid = "win-arm64"; Platform = "ARM64" }
}

$cargoArgs = @()
$dotnetConfig = "Release"
if ($BuildProfile -eq "debug") { $dotnetConfig = "Debug" } else { $cargoArgs += "--release" }
if ($Publish -and $BuildProfile -eq "debug") {
    throw "Publish profiles are Release-only; use -Profile release with -Publish."
}

$installed = @(& rustup target list --installed)
Assert-LastExit "rustup target list"
foreach ($t in $targets) {
    if ($installed -notcontains $t.Rust) {
        if ($t.Name -ne $hostArch) {
            throw "Target $($t.Rust) is not installed. Cross-building $($t.Name) on a $hostArch host needs the $($t.Name) MSVC toolchain: run 'rustup target add $($t.Rust)' and install the Visual Studio $($t.Name) build tools."
        }
        & rustup target add $t.Rust
        Assert-LastExit "rustup target add $($t.Rust)"
    }
}

$artifacts = @()
foreach ($t in $targets) {
    if ($t.Name -ne $hostArch) {
        Write-Warning "Cross-building $($t.Name) on a $hostArch host: the result cannot run here, only be deployed or inspected."
    }

    & cargo build -p markdownify-core @cargoArgs --target $t.Rust
    Assert-LastExit "cargo build core ($($t.Name))"
    & cargo build -p markdownify-cli @cargoArgs --target $t.Rust
    Assert-LastExit "cargo build CLI ($($t.Name))"

    $nativeDir = Join-Path $Root "apps/windows/runtimes/$($t.Rid)/native"
    New-Item -ItemType Directory -Force -Path $nativeDir | Out-Null
    Copy-Item (Join-Path $Root "target/$($t.Rust)/$BuildProfile/markdownify_core.dll") $nativeDir -Force

    $cliDir = Join-Path $Root "build/windows/$($t.Rid)"
    New-Item -ItemType Directory -Force -Path $cliDir | Out-Null
    Copy-Item (Join-Path $Root "target/$($t.Rust)/$BuildProfile/markdownify.exe") $cliDir -Force

    & dotnet build (Join-Path $Root "apps/windows/Markdownify.csproj") -c $dotnetConfig "-p:Platform=$($t.Platform)" @VersionArgs
    Assert-LastExit "dotnet build ($($t.Name))"
    $appDir = Join-Path $Root "apps/windows/bin/$($t.Platform)/$dotnetConfig/net10.0-windows10.0.26100.0"

    $artifacts += [pscustomobject]@{
        Label = "core DLL ($($t.Name))"; Arch = $t.Name
        Path = Join-Path $nativeDir "markdownify_core.dll"
    }
    $artifacts += [pscustomobject]@{
        Label = "CLI ($($t.Name))"; Arch = $t.Name
        Path = Join-Path $cliDir "markdownify.exe"
    }
    $artifacts += [pscustomobject]@{
        Label = "WinUI app ($($t.Name))"; Arch = $t.Name
        Path = Join-Path $appDir "Markdownify.exe"
    }

    if ($Publish) {
        & dotnet publish (Join-Path $Root "apps/windows/Markdownify.csproj") -c $dotnetConfig "-p:PublishProfile=$($t.Rid)" @VersionArgs
        Assert-LastExit "dotnet publish ($($t.Name))"
        $artifacts += [pscustomobject]@{
            Label = "published exe ($($t.Name))"; Arch = $t.Name
            Path = Join-Path $appDir "$($t.Rid)/publish/Markdownify.exe"
        }
    }
}

function Format-Size([long]$Bytes) {
    if ($Bytes -ge 1GB) { return ("{0:N1}G" -f ($Bytes / 1GB)) }
    if ($Bytes -ge 1MB) { return ("{0:N1}M" -f ($Bytes / 1MB)) }
    if ($Bytes -ge 1KB) { return ("{0:N0}K" -f ($Bytes / 1KB)) }
    return "$Bytes B"
}

Write-Host ""
Write-Host ("{0,-24} {1,-8} {2,8}  {3}" -f "ARTIFACT", "ARCH", "SIZE", "PATH")
$built = 0
foreach ($a in $artifacts) {
    if (Test-Path -LiteralPath $a.Path) {
        $size = (Get-Item -LiteralPath $a.Path).Length
        Write-Host ("{0,-24} {1,-8} {2,8}  {3}" -f $a.Label, $a.Arch, (Format-Size $size), $a.Path)
        $built++
    } else {
        Write-Host ("{0,-24} {1,-8} {2,8}  {3} (MISSING)" -f $a.Label, $a.Arch, "-", $a.Path)
    }
}
Write-Host ""
$names = ($targets | ForEach-Object { $_.Name }) -join ", "
Write-Host "Summary: $built Windows artifacts ($BuildProfile profile) for $names (headers: apps/windows/runtimes, CLI: build/windows)"

# Package a release: copies the release exe to dist\ with a versioned name, writes
# SHA256SUMS.txt and release notes (the CHANGELOG section for this version).
#
#   powershell -ExecutionPolicy Bypass -File tools\package.ps1

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$version = (Select-String -Path (Join-Path $root "Cargo.toml") -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$exe = Join-Path $root "target\release\quietclip.exe"
if (-not (Test-Path $exe)) { throw "build first: cargo build --release" }

$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force $dist | Out-Null
$name = "quietclip-$version-x64.exe"
Copy-Item $exe (Join-Path $dist $name) -Force

$hash = (Get-FileHash (Join-Path $dist $name) -Algorithm SHA256).Hash.ToLower()
"$hash  $name" | Set-Content -Encoding ascii (Join-Path $dist "SHA256SUMS.txt")

# Release notes = this version's CHANGELOG section + install notes.
$log = Get-Content -Encoding UTF8 (Join-Path $root "CHANGELOG.md")
$start = ($log | Select-String "^## $([regex]::Escape($version))").LineNumber
if (-not $start) { throw "no CHANGELOG entry for $version" }
$end = ($log | Select-Object -Skip $start | Select-String "^## ").LineNumber | Select-Object -First 1
$section = if ($end) { $log[$start..($start + $end - 2)] } else { $log[$start..($log.Count - 1)] }
$notes = @(
    $section
    ""
    "### Install"
    "Download ``$name``, put it somewhere permanent and run it. It is not code-signed yet: if SmartScreen warns, choose **More info → Run anyway**. Requires Windows 11 and an NVIDIA GPU."
    ""
    "SHA-256: ``$hash``"
    ""
    "Free for noncommercial use (PolyForm Noncommercial 1.0.0); commercial use needs a license from the author."
)
# UTF-8 without BOM (Windows PowerShell's -Encoding utf8 adds one, which GitHub shows as a stray char).
[IO.File]::WriteAllLines((Join-Path $dist "NOTES.md"), [string[]]$notes, (New-Object Text.UTF8Encoding $false))
Write-Host "dist\$name  $([math]::Round((Get-Item (Join-Path $dist $name)).Length / 1KB)) KB  sha256 $hash"

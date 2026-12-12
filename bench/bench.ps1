# QuietClip M5 benchmark gate.
#
#   powershell -ExecutionPolicy Bypass -File bench\bench.ps1 [-Runs 10] [-Seconds 12] [-Iters 640]
#              [-Reference C:\path\to\ffmpeg.exe]
#
# Runs the deterministic GPU load (target\release\gpuload.exe) Runs times with QuietClip
# recording and Runs times on the baseline side, interleaved in alternating order (ABBA...) so
# thermal drift hits both sides equally. Compares average FPS and 1% lows with Welch's t-test.
#
# Baseline: nothing running (default), or with -Reference, FFmpeg capturing the same monitor the
# same way (Windows.Graphics.Capture via `gfxcapture`, 30 fps, HEVC NVENC P1, 8 Mbps). The M5
# gate uses -Reference: the cost of 30 fps screen capture itself is not QuietClip's to remove.
#
# PASS: for both metrics QuietClip is not significantly worse than the baseline (the 95%
# confidence interval of the difference does not lie entirely below 0) AND the mean drop is
# <= 0.5%.
#
# Needs: release build of quietclip.exe and gpuload.exe. Close games and other heavy apps.

param([int]$Runs = 10, [double]$Seconds = 12, [int]$Iters = 640, [int]$WarmupSeconds = 45, [string]$Out = "", [string]$Reference = "")

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$qc = Join-Path $root "target\release\quietclip.exe"
$load = Join-Path $root "target\release\gpuload.exe"
foreach ($f in $qc, $load) { if (-not (Test-Path $f)) { throw "missing $f (cargo build --release)" } }
if ($Reference -and -not (Test-Path $Reference)) { throw "missing reference $Reference (an ffmpeg.exe with gfxcapture and hevc_nvenc)" }
$baseName = if ($Reference) { "reference capture (FFmpeg gfxcapture 30 fps + hevc_nvenc P1 8 Mbps)" } else { "nothing running" }
$script:ref = $null

function Start-Reference {
    $a = "-hide_banner -loglevel error -y -filter_complex gfxcapture=monitor_idx=0:max_framerate=30 -c:v hevc_nvenc -preset p1 -rc vbr -b:v 8M -bf 0 -f null NUL"
    $script:ref = Start-Process $Reference -ArgumentList $a -PassThru -WindowStyle Hidden
}
function Stop-Reference {
    if ($script:ref) {
        # Guard, like the QuietClip one below: a reference that died didn't measure capture.
        if ($script:ref.HasExited) { throw "the reference capture exited early (code $($script:ref.ExitCode)). Aborting." }
        $script:ref | Stop-Process -ErrorAction SilentlyContinue
        $script:ref.WaitForExit(10000) | Out-Null
        $script:ref = $null
    }
}
if (-not $Out) { $Out = Join-Path $PSScriptRoot ("results\" + (Get-Date -Format "yyyy-MM-dd_HH-mm-ss")) }
New-Item -ItemType Directory -Force $Out | Out-Null

Add-Type -Namespace QcBench -Name U -MemberDefinition @'
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern System.IntPtr FindWindow(string c, string n);
[DllImport("user32.dll")] public static extern bool PostMessage(System.IntPtr h, uint m, System.IntPtr w, System.IntPtr l);
'@

function Stop-QuietClip {
    $h = [QcBench.U]::FindWindow("QuietClipHidden", "QuietClip")
    if ($h -ne [IntPtr]::Zero) { [void][QcBench.U]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) }
    Get-Process quietclip -ErrorAction SilentlyContinue | ForEach-Object { $_.WaitForExit(10000) | Out-Null }
    Get-Process quietclip -ErrorAction SilentlyContinue | Stop-Process -Force
}

function Invoke-Load([string]$tag, [int]$i) {
    $file = Join-Path $Out "$tag-$i.txt"
    & $load --seconds $Seconds --warmup 2 --iters $Iters --out $file | Out-Null
    $line = Get-Content $file
    $fps = [double]([regex]::Match($line, 'fps=([0-9.]+)').Groups[1].Value)
    $p1 = [double]([regex]::Match($line, 'p1low=([0-9.]+)').Groups[1].Value)
    [pscustomobject]@{ mode = $tag; run = $i; fps = $fps; p1low = $p1 }
}

function Get-Stats($xs) {
    $n = $xs.Count; $m = ($xs | Measure-Object -Average).Average
    $v = ($xs | ForEach-Object { ($_ - $m) * ($_ - $m) } | Measure-Object -Sum).Sum / [math]::Max($n - 1, 1)
    [pscustomobject]@{ n = $n; mean = $m; var = $v; sd = [math]::Sqrt($v) }
}

# Two-sided 97.5% quantile of Student's t (Hill's approximation; plenty for df >= 3).
function Get-TCrit([double]$df) {
    $z = 1.959963985
    $g1 = ($z * $z * $z + $z) / 4
    $g2 = (5 * [math]::Pow($z, 5) + 16 * $z * $z * $z + 3 * $z) / 96
    $g3 = (3 * [math]::Pow($z, 7) + 19 * [math]::Pow($z, 5) + 17 * $z * $z * $z - 15 * $z) / 384
    $z + $g1 / $df + $g2 / ($df * $df) + $g3 / ($df * $df * $df)
}

function Compare-Welch($off, $on) {
    $a = Get-Stats $off; $b = Get-Stats $on
    $se = [math]::Sqrt($a.var / $a.n + $b.var / $b.n)
    $df = [math]::Pow($a.var / $a.n + $b.var / $b.n, 2) / ([math]::Pow($a.var / $a.n, 2) / ($a.n - 1) + [math]::Pow($b.var / $b.n, 2) / ($b.n - 1))
    $diff = $b.mean - $a.mean
    $tc = Get-TCrit $df
    [pscustomobject]@{
        off = $a.mean; on = $b.mean
        diff_pct = 100 * $diff / $a.mean
        ci_lo_pct = 100 * ($diff - $tc * $se) / $a.mean
        ci_hi_pct = 100 * ($diff + $tc * $se) / $a.mean
        t = if ($se -gt 0) { $diff / $se } else { 0 }
        df = $df
        sd_off_pct = 100 * $a.sd / $a.mean; sd_on_pct = 100 * $b.sd / $b.mean
    }
}

Write-Host "QuietClip benchmark: $Runs x on/off, ${Seconds}s each, iters=$Iters, off = $baseName -> $Out"
Stop-QuietClip
# Warm the GPU to a steady temperature and boost clock first. Without this the first few
# runs (on and off alike) show unstable 1% lows while clocks settle (seen in the first
# gate run on 2026-12-11).
if ($WarmupSeconds -gt 0) {
    Write-Host "  warming up the GPU for ${WarmupSeconds}s..."
    & $load --seconds $WarmupSeconds --warmup 0 --iters $Iters | Out-Null
}
$rows = @()
for ($i = 1; $i -le $Runs; $i++) {
    # ABBA ordering: odd pairs off->on, even pairs on->off.
    $order = if ($i % 2) { @("off", "on") } else { @("on", "off") }
    foreach ($mode in $order) {
        if ($mode -eq "on") {
            Start-Process $qc | Out-Null
            Start-Sleep -Seconds 6   # pipeline + audio up and recording
        } else {
            Stop-QuietClip
            if ($Reference) { Start-Reference }
            Start-Sleep -Seconds 6   # same settle time
        }
        $r = Invoke-Load $mode $i
        if ($mode -eq "off") { Stop-Reference }
        Write-Host ("  {0,-3} run {1,2}: {2,8:N1} fps  1% low {3,8:N1}" -f $mode, $i, $r.fps, $r.p1low)
        $rows += $r
        if ($mode -eq "on") {
            Stop-QuietClip
            # Guard: an "on" run only counts if QuietClip really captured. With the display off
            # or asleep, desktop duplication delivers nothing and QuietClip idles, which would
            # make the gate pass without measuring anything (happened on 2026-12-11).
            $last = Get-Content (Join-Path $env:LOCALAPPDATA "QuietClip\quietclip.log") -Tail 30 |
                Select-String "Stats \{ delivered: (\d+)" | Select-Object -Last 1
            $delivered = if ($last) { [int]$last.Matches[0].Groups[1].Value } else { 0 }
            if ($delivered -lt [int]($Seconds * 10)) {
                throw "on-run ${i}: QuietClip captured only ${delivered} frames (display off or asleep?). Aborting: the result would not measure capture."
            }
        }
    }
}
$rows | Export-Csv -NoTypeInformation (Join-Path $Out "runs.csv")

$fps = Compare-Welch ($rows | Where-Object mode -eq off | ForEach-Object fps) ($rows | Where-Object mode -eq on | ForEach-Object fps)
$p1 = Compare-Welch ($rows | Where-Object mode -eq off | ForEach-Object p1low) ($rows | Where-Object mode -eq on | ForEach-Object p1low)
$pass = $true
$report = @("QuietClip benchmark gate ($(Get-Date -Format s))", "runs: $Runs on / $Runs off, ${Seconds}s each, gpuload iters=$Iters, GPU warm-up ${WarmupSeconds}s", "off = $baseName", "")
foreach ($pair in @(@("average FPS", $fps), @("1% low FPS", $p1))) {
    $name, $c = $pair
    $significantlyWorse = $c.ci_hi_pct -lt 0
    $ok = (-not $significantlyWorse) -and ($c.diff_pct -ge -0.5)
    if (-not $ok) { $pass = $false }
    $report += "{0}: off {1:N2}, on {2:N2}, diff {3:+0.00;-0.00}% (95% CI {4:+0.00;-0.00}% .. {5:+0.00;-0.00}%), t={6:N2}, df={7:N1}, run-to-run sd {8:N2}% / {9:N2}% -> {10}" -f `
        $name, $c.off, $c.on, $c.diff_pct, $c.ci_lo_pct, $c.ci_hi_pct, $c.t, $c.df, $c.sd_off_pct, $c.sd_on_pct, $(if ($ok) { "ok" } else { "FAIL" })
}
$report += ""; $report += "VERDICT: " + $(if ($pass) { "PASS" } else { "FAIL" })
$report | Set-Content (Join-Path $Out "summary.txt")
$report | ForEach-Object { Write-Host $_ }
if (-not $pass) { exit 1 }

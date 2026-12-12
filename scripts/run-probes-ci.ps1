[CmdletBinding()]
param(
    [string]$CefPath = "",
    [string]$ReportDir = "",
    [int]$TimeoutSeconds = 120
)
$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot "common.ps1")

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    $cef = Resolve-CefPath $CefPath
    Import-MsvcEnvironment
    Set-Utf8CompilerFlag
    $targetDir = Resolve-TargetDir
    $env:CARGO_TARGET_DIR = $targetDir
    $env:CEF_PATH = $cef
    # CI runners without hardware GPU run deterministically under SwiftShader + Software OSR.
    if ([string]::IsNullOrWhiteSpace($env:CEF_RS_DISABLE_GPU)) {
        $env:CEF_RS_DISABLE_GPU = "swiftshader"
    }

    if ([string]::IsNullOrWhiteSpace($ReportDir)) {
        $ReportDir = New-PocDirectory (Resolve-ValidationDir "ci-probes" "")
    } else {
        $ReportDir = New-PocDirectory $ReportDir
    }

    Write-Host "Building cef-rs-helper and live CEF probe binaries..."
    Invoke-Checked "cargo" @(
        "build", "--locked", "--target", $PocTarget,
        "-p", "cef-rs-helper", "--bin", "cef-rs-helper"
    )
    Invoke-Checked "cargo" @(
        "build", "--locked", "--target", $PocTarget,
        "-p", "cef-rs-runtime", "--features", "test-support",
        "--bin", "runtime-probe"
    )

    $binDir = Join-Path $targetDir "$PocTarget\debug"
    $helperSrc = Join-Path $binDir "cef-rs-helper.exe"
    $probeSrc = Join-Path $binDir "runtime-probe.exe"
    $stageDir = Join-Path $ReportDir "stage-runtime-probe"

    Write-Host "Staging runtime-probe bundle via package-component.ps1..."
    & (Join-Path $PSScriptRoot "package-component.ps1") `
        -HostExecutable $probeSrc `
        -HelperExecutable $helperSrc `
        -CefPath $cef `
        -OutputDirectory $stageDir `
        -HostBuildVersion "ci-probe" `
        -ComponentVersion "0.1.0" | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "package-component.ps1 failed ($LASTEXITCODE)" }

    $stagedExe = Join-Path $stageDir "runtime-probe.exe"
    $stagedHelper = Join-Path $stageDir "cef-rs-helper.exe"

    $probeCases = @(
        @{
            Name = "runtime-probe-threaded-software"
            Args = @("--mode", "Threaded", "--backend", "Software", "--helper", $stagedHelper)
        },
        @{
            Name = "runtime-probe-integrated-software"
            Args = @("--mode", "Integrated", "--backend", "Software", "--helper", $stagedHelper)
        }
    )

    foreach ($case in $probeCases) {
        $reportPath = Join-Path $ReportDir "$($case.Name).json"
        if (Test-Path -LiteralPath $reportPath) { Remove-Item -Force -LiteralPath $reportPath }

        $fullArgs = @($case.Args) + @("--report", $reportPath)
        Write-Host "Running probe $($case.Name)..."
        $proc = Start-Process -FilePath $stagedExe -ArgumentList $fullArgs -WorkingDirectory $stageDir -PassThru -NoNewWindow
        $null = $proc.Handle
        $exited = $proc.WaitForExit($TimeoutSeconds * 1000)
        if (-not $exited) {
            try { $proc.Kill() } catch {}
            throw "Probe $($case.Name) timed out after ${TimeoutSeconds}s"
        }
        $proc.WaitForExit()
        $exitCode = $proc.ExitCode
        if ($exitCode -ne 0) {
            if (Test-Path -LiteralPath $reportPath) {
                Write-Host (Get-Content -Raw -LiteralPath $reportPath)
            }
            throw "Probe $($case.Name) failed with exit code $exitCode"
        }
        if (-not (Test-Path -LiteralPath $reportPath)) {
            throw "Probe $($case.Name) did not produce report at $reportPath"
        }
        Write-Host "PASSED: $($case.Name) -> $reportPath"
    }
    Write-Host "ALL CI PROBES PASSED ($($probeCases.Count)/$($probeCases.Count))"
} finally {
    Pop-Location
}
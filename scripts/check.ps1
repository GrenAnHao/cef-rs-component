[CmdletBinding()]
param()
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    cargo fmt --all -- --check
    if ($LASTEXITCODE -ne 0) { throw "Formatting check failed" }
    & python -B (Join-Path $PSScriptRoot "lint-invariants.py") --check-docs
    if ($LASTEXITCODE -ne 0) { throw "Invariant lint check failed" }
    & python -B (Join-Path $PSScriptRoot "selftest\test-lint-invariants.py")
    if ($LASTEXITCODE -ne 0) { throw "Invariant lint self-test failed" }
    # Compile the real pure core once for its consumers, without CEF builds.
    $checkOut = New-PocDirectory (Resolve-CheckOutputDir)
    $coreLib = Join-Path $checkOut "libcef_rs_core.rlib"
    rustc --edition 2024 --crate-name cef_rs_core --crate-type lib crates/cef-rs-core/src/lib.rs -o $coreLib
    if ($LASTEXITCODE -ne 0) { throw "Core library compilation failed" }
    $checks = @(
        @{ Source = "crates/cef-rs-core/src/lib.rs"; Exe = (Join-Path $checkOut "core-state-tests.exe") },
        @{ Source = "crates/cef-rs-core/tests/contracts.rs"; Exe = (Join-Path $checkOut "core-contract-tests.exe") },
        @{ Source = "crates/cef-rs-core/tests/invariants.rs"; Exe = (Join-Path $checkOut "core-invariant-tests.exe") },
        @{ Source = "crates/cef-rs-core/tests/profiles.rs"; Exe = (Join-Path $checkOut "core-profile-tests.exe") },
        @{ Source = "crates/cef-rs-core/tests/closing.rs"; Exe = (Join-Path $checkOut "core-closing-tests.exe") },
        @{ Source = "crates/cef-rs-core/tests/shutdown.rs"; Exe = (Join-Path $checkOut "core-shutdown-tests.exe") }
    )
    foreach ($check in $checks) {
        rustc --edition 2024 --test $check.Source --extern cef_rs_core=$coreLib -o $check.Exe
        if ($LASTEXITCODE -ne 0) { throw "Test compilation failed: $($check.Source)" }
        & $check.Exe
        if ($LASTEXITCODE -ne 0) { throw "Pure logic tests failed: $($check.Source)" }
    }
} finally { Pop-Location }

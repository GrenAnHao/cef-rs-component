param(
    [Parameter(Mandatory = $true, Position = 0)][string]$Executable,
    [Parameter(ValueFromRemainingArguments = $true)][string[]]$ExecutableArguments
)
$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot "common.ps1")

# Cargo supplies the actual app/test path, including --target/--target-dir.
$Executable = (Resolve-Path -LiteralPath $Executable).Path
$name = [IO.Path]::GetFileName($Executable)
if ($name -match '^(?:cef[-_]rs[-_]runtime(?:-[0-9a-f]+)?|cef[-_]rs[-_]component(?:-[0-9a-f]+)?|cef[-_]rs[-_]helper(?:-[0-9a-f]+)?|(?:deployment|lifecycle|packaging|probe|process_timeout|profile_paths|profile_registry|subprocess|deployment_distribution)-[0-9a-f]+)\.exe$') {
    # CEF-linked Cargo test/binary runners keep local loader staging next to the exe.
    # In particular the upstream export-cef-dir stays independent of CEF.
    $cef = Resolve-CefPath ""
    $destDir = Split-Path -Parent $Executable
    $dstArchive = Join-Path $destDir 'archive.json'
    $srcArchive = Join-Path $cef 'archive.json'
    $dstLibCef = Join-Path $destDir 'libcef.dll'
    $srcLibCef = Join-Path $cef 'libcef.dll'
    $needsSync = (-not (Test-Path -LiteralPath $dstArchive -PathType Leaf)) -or
        (-not (Test-Path -LiteralPath $dstLibCef -PathType Leaf)) -or
        ((Get-Item -LiteralPath $dstLibCef).Length -ne (Get-Item -LiteralPath $srcLibCef).Length) -or
        ((Get-Content -Raw -LiteralPath $dstArchive) -cne (Get-Content -Raw -LiteralPath $srcArchive))
    if ($needsSync) {
        foreach ($obsolete in @('libEGL.dll', 'libGLESv2.dll', 'dxil.dll')) {
            $oldPath = Join-Path $destDir $obsolete
            if (Test-Path -LiteralPath $oldPath -PathType Leaf) {
                Remove-Item -LiteralPath $oldPath -Force -ErrorAction SilentlyContinue
            }
        }
        Copy-CefRuntime $cef $destDir
    }
}
# Windows PowerShell 5.1's native invocation drops empty arguments and quotes.
# Build the Windows argv command line explicitly instead of using that path.
$quotedArguments = foreach ($argument in $ExecutableArguments) {
    $escaped = [regex]::Replace($argument, '(\\*)"', '$1$1\"')
    '"' + [regex]::Replace($escaped, '(\\+)$', '$1$1') + '"'
}
$startInfo = New-Object System.Diagnostics.ProcessStartInfo
$startInfo.FileName = $Executable
$startInfo.Arguments = $quotedArguments -join " "
$startInfo.UseShellExecute = $false
$process = [System.Diagnostics.Process]::Start($startInfo)
$process.WaitForExit()
$exitCode = $process.ExitCode
$process.Dispose()
exit $exitCode

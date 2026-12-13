# Run this from a fresh PowerShell window with the x64 MSVC build tools installed.
param([switch]$Offline, [int]$Jobs=2)
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
$target = 'x86_64-pc-windows-msvc'
# Target-only flags keep dynamically loaded build scripts and proc macros on the host CRT.
$flags = @('-Ctarget-feature=+crt-static')
foreach ($base in @($env:USERPROFILE, $env:CARGO_HOME, (Get-Location).Path) | Where-Object { $_ }) {
    $flags += "--remap-path-prefix=$base=/build"
    $flags += "--remap-path-prefix=$($base.Replace('\','/'))=/build"
}
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = 'link.exe'
$env:CARGO_TARGET_DIR = Join-Path (Get-Location).Path 'target'
$arguments = @('build', '--locked', '--release', '--target', $target, '--bins', '--tests', '-j', "$Jobs", '--message-format=json-render-diagnostics')
if ($Offline) {
    $arguments += '--offline'
    if (Test-Path -LiteralPath 'target/vendor.toml') {
        $arguments += @('--config','target/vendor.toml')
    }
}
$tests = @()
& cargo @arguments | ForEach-Object {
    $message = $_ | ConvertFrom-Json
    if ($message.reason -eq 'compiler-artifact' -and $message.executable -and $message.profile.test) {
        $tests += $message.executable
    }
}
if ($LASTEXITCODE -ne 0) { throw 'The Windows build failed.' }
if ($tests.Count -ne 2) { throw 'Expected both test executables.' }
foreach ($program in $tests) {
    Write-Output "Testing $program"
    & $program --test-threads 2
    if ($LASTEXITCODE -ne 0) { throw "Tests failed in $program" }
}

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'
$cargo = (Get-Command cargo -CommandType Application -ErrorAction Stop).Source

& $cargo test --manifest-path (Join-Path $root 'Cargo.toml') --locked --offline --release --target $target --target-dir (Join-Path $root 'target')
if ($LASTEXITCODE -ne 0) { throw 'Cargo tests failed.' }

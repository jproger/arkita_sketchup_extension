$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'
$targetDirectory = Join-Path $root 'target'
$artifact = 'archita-skp-local-bridge.exe'
$cargo = (Get-Command cargo -CommandType Application -ErrorAction Stop).Source

& $cargo build --manifest-path (Join-Path $root 'Cargo.toml') --locked --offline --release --target $target --target-dir $targetDirectory
if ($LASTEXITCODE -ne 0) { throw 'Cargo build failed.' }

$output = Join-Path $root 'out'
New-Item -ItemType Directory -Force -Path $output | Out-Null
Copy-Item -LiteralPath (Join-Path $targetDirectory "$target/release/$artifact") -Destination (Join-Path $output $artifact)

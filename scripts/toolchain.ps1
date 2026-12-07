function Get-ArkitaCargo {
    $cargo = (Get-Command cargo -CommandType Application -ErrorAction Stop).Source
    $rustc = (Get-Command rustc -CommandType Application -ErrorAction Stop).Source
    $cargoVersion = & $cargo --version
    if ($LASTEXITCODE -ne 0 -or $cargoVersion -notmatch '^cargo 1\.100\.0(?:\s|$)') {
        throw 'Cargo 1.100.0 is required.'
    }
    $rustVersion = & $rustc --version --verbose
    if ($LASTEXITCODE -ne 0 -or $rustVersion -notcontains 'release: 1.100.0' -or
        $rustVersion -notcontains 'host: x86_64-pc-windows-msvc') {
        throw 'Rust 1.100.0 for Windows x64 MSVC is required.'
    }
    $env:RUSTC = $rustc
    $env:RUSTC_WRAPPER = ''
    $env:RUSTC_WORKSPACE_WRAPPER = ''
    $cargo
}

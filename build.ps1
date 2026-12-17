# ./build.ps1 [build|test|check] [cargo args...]
# Builds with the Rust/MinGW/xwin toolchain of LosslessSync (read-only there); cargo's home and target stay in this repo.
param([string]$Task = 'build', [Parameter(ValueFromRemainingArguments)][string[]]$CargoArgs)
$ErrorActionPreference = 'Stop'
if ($Task -notin 'build', 'test', 'check') { $CargoArgs = @($Task) + $CargoArgs; $Task = 'build' }

$root = $PSScriptRoot
$tc = if ($env:SYNMUX_TOOLCHAIN) { $env:SYNMUX_TOOLCHAIN } else { Join-Path $root '../LosslessSync/.lls/windows-x64' }
$rustBin = Join-Path $tc 'rust/rustup/toolchains/stable-x86_64-pc-windows-gnu/bin'
$mingw = Join-Path $tc 'mingw64/bin'
$xwin = (Join-Path $tc 'xwin') -replace '\\', '/'
foreach ($need in "$rustBin/cargo.exe", "$rustBin/rustc.exe", "$mingw/lld-link.exe", "$mingw/clang-cl.exe", "$mingw/llvm-lib.exe", "$tc/bin/fxc.exe", "$xwin/crt/lib") {
    if (-not (Test-Path $need)) { Write-Error "Toolchain missing: $need (set SYNMUX_TOOLCHAIN to a LosslessSync .lls/windows-x64 folder)"; exit 2 }
}

# A private cargo home, seeded once from the toolchain's registry so nothing is downloaded and nothing is written there.
$home_ = Join-Path $root '.cache/cargo'
$reg = Join-Path $home_ 'registry'
if (-not (Test-Path (Join-Path $reg 'cache'))) {
    New-Item -ItemType Directory -Force $reg | Out-Null
    foreach ($d in 'cache', 'index') { Copy-Item -Recurse (Join-Path $tc "rust/cargo/registry/$d") (Join-Path $reg $d) }
}

$triple = 'x86_64-pc-windows-msvc'
$t = $triple.Replace('-', '_')
$inc = ('crt/include', 'sdk/include/ucrt', 'sdk/include/um', 'sdk/include/shared', 'sdk/include/winrt' | ForEach-Object { "/imsvc $xwin/$_" }) -join ' '
$env:CARGO_HOME = $home_
$env:CARGO_TARGET_DIR = Join-Path $root 'build/cargo'
$env:RUSTC = Join-Path $rustBin 'rustc.exe'
$env:PATH = "$rustBin;$mingw;$env:PATH"
$env:LIBCLANG_PATH = $mingw
if (-not $env:CARGO_NET_OFFLINE) { $env:CARGO_NET_OFFLINE = 'true' }
Remove-Item Env:RUSTFLAGS, Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
Set-Item "Env:CARGO_TARGET_$($t.ToUpper())_LINKER" 'lld-link'
Set-Item "Env:CARGO_TARGET_$($t.ToUpper())_RUSTFLAGS" "-Lnative=$xwin/crt/lib/x86_64 -Lnative=$xwin/sdk/lib/um/x86_64 -Lnative=$xwin/sdk/lib/ucrt/x86_64 -C target-feature=+crt-static -C link-arg=/ignore:4099"
Set-Item "Env:CC_$t" 'clang-cl'; Set-Item "Env:CXX_$t" 'clang-cl'; Set-Item "Env:AR_$t" 'llvm-lib'
Set-Item "Env:CFLAGS_$t" $inc; Set-Item "Env:CXXFLAGS_$t" $inc
$env:GPUI_FXC_PATH = Join-Path $tc 'bin/fxc.exe'

Push-Location $root
try {
    & "$rustBin/cargo.exe" $Task --release --target $triple @CargoArgs
    $code = $LASTEXITCODE
    if ($code -eq 0 -and $Task -eq 'build' -and -not $CargoArgs) {
        $exe = Join-Path $env:CARGO_TARGET_DIR "$triple/release/synmux.exe"
        if (Test-Path $exe) {
            New-Item -ItemType Directory -Force (Join-Path $root 'build/app') | Out-Null
            Copy-Item -Force $exe (Join-Path $root 'build/app/synmux.exe')
        }
    }
    exit $code
} finally { Pop-Location }

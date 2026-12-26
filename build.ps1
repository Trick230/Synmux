# ./build.ps1 [build|test|check] [cargo args...]
# ./build.ps1 package    builds, then makes the portable zip in build/package
# Builds with the Rust/MinGW/xwin toolchain of LosslessSync (read-only there); cargo's home and target stay in this repo.
param([string]$Task = 'build', [Parameter(ValueFromRemainingArguments)][string[]]$CargoArgs)
$ErrorActionPreference = 'Stop'
$package = $Task -eq 'package'
if ($package) { $Task = 'build'; if ($CargoArgs) { Write-Error 'package takes no arguments'; exit 2 } }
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

# The licences of every crate and of the Rust library linked into the exes; the same text is written once.
function Get-Notices {
    $cargo = "$rustBin/cargo.exe"
    $encoding = [Console]::OutputEncoding
    try {
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new()   # cargo writes the authors in UTF-8
        $meta = & $cargo metadata --offline --locked --format-version 1 --filter-platform $triple
        if ($LASTEXITCODE) { throw 'cargo metadata failed' }
    } finally { [Console]::OutputEncoding = $encoding }
    $tree = & $cargo tree --offline --locked --target $triple -e normal,no-proc-macro --prefix none -f '{p}'
    if ($LASTEXITCODE) { throw 'cargo tree failed' }
    $linked = [Collections.Generic.HashSet[string]]::new()
    foreach ($line in $tree) { $name, $version = $line -split ' '; [void]$linked.Add("$name $($version.TrimStart('v'))") }

    $list = [Collections.Generic.List[string]]::new()
    $texts = [ordered]@{}   # text -> who uses it
    $add = {
        param($who, $file)
        $text = [IO.File]::ReadAllText($file).Replace("`r`n", "`n").Trim()
        if (-not $texts.Contains($text)) { $texts[$text] = [Collections.Generic.List[string]]::new() }
        if (-not $texts[$text].Contains($who)) { $texts[$text].Add($who) }
    }
    $packages = ($meta | ConvertFrom-Json).packages | Where-Object { $_.source -and $linked.Contains("$($_.name) $($_.version)") } | Sort-Object name, version
    foreach ($p in $packages) {
        $who = "$($p.name) $($p.version)"
        $by = if ($p.authors) { ", by $($p.authors -join ', ')" }
        $list.Add("$who - $($p.license)$by - $($p.repository)")
        $at = Split-Path $p.manifest_path
        $files = @(Get-ChildItem $at -File; Get-ChildItem "$at/src" -File -Recurse -ErrorAction Ignore) | Where-Object Name -Match '^(licen[sc]e|copying|copyright|notice|unlicense)'
        if (-not $files -and $p.license -notmatch 'MIT|Apache-2\.0') { throw "$who has no licence text: $($p.license)" }
        foreach ($f in $files) { & $add $who $f.FullName }
    }
    $doc = Join-Path $rustBin '../share/doc/rust'
    $list.Add('Rust standard library - MIT OR Apache-2.0 - https://github.com/rust-lang/rust')
    # crates that ship no licence text of their own use these two
    foreach ($f in 'LICENSE-MIT', 'LICENSE-APACHE') { & $add 'Rust standard library, and the crates above without a text of their own' (Join-Path $rustBin "../share/doc/cargo/$f") }
    $library = Join-Path $doc 'COPYRIGHT-library.html'
    if (-not (Test-Path $library)) { throw "missing: $library" }

    $rule = '=' * 80
    $out = "synmux.exe and synmux-cli.exe contain the open source software below, under these licences.`n`n" + ($list -join "`n") + "`n"
    foreach ($t in $texts.Keys) { $out += "`n$rule`n$($texts[$t] -join ', ')`n$rule`n`n$t`n" }
    @{ Text = $out; Library = $library }
}

# Copies both exes, or neither when one is missing or cannot be replaced.
function Copy-Exes($from, $to) {
    $names = 'synmux.exe', 'synmux-cli.exe'
    foreach ($n in $names) {
        if (-not (Test-Path "$from/$n")) { throw "not built: $from/$n" }
        if (Test-Path "$to/$n") {
            try { [IO.File]::Open("$to/$n", 'Open', 'ReadWrite', 'None').Close() }
            catch { throw "cannot replace $to/$n (is it running?): $($_.Exception.Message)" }
        }
    }
    New-Item -ItemType Directory -Force $to | Out-Null
    foreach ($n in $names) { Copy-Item -Force "$from/$n" $to }
}

# build/package/Synmux-<version>-windows-x64.zip: the two exes, an empty tools folder and the licences.
function New-Package {
    $version = [regex]::Match([IO.File]::ReadAllText("$root/Cargo.toml"), '(?m)^version = "([^"]+)"').Groups[1].Value
    if (-not $version) { throw 'no version in Cargo.toml' }
    $out = Join-Path $root 'build/package'
    $name = "Synmux-$version-windows-x64"
    $dir = Join-Path $out $name
    $zip = "$dir.zip"
    # only what an earlier run made: a folder that was used as the app holds settings or tools
    if ((Test-Path "$dir/settings.txt") -or (Get-ChildItem "$dir/tools" -ErrorAction SilentlyContinue)) { throw "$dir was used as the app: move it away first" }
    foreach ($old in $dir, $zip, "$zip.sha256") { if (Test-Path $old) { Remove-Item -Recurse -Force $old } }
    New-Item -ItemType Directory -Force "$dir/tools", "$dir/licenses" | Out-Null
    Copy-Item "$root/build/app/synmux.exe", "$root/build/app/synmux-cli.exe" $dir
    Copy-Item "$root/docs/portable.txt" "$dir/README.txt"
    Copy-Item "$root/LICENSE" "$dir/licenses/Synmux.txt"
    $notices = Get-Notices
    [IO.File]::WriteAllText("$dir/licenses/third-party.txt", $notices.Text)
    Copy-Item $notices.Library "$dir/licenses/rust-library.html"
    # keeps the empty tools folder, which makes the app use it and no other
    [IO.Compression.ZipFile]::CreateFromDirectory($dir, $zip, 'Optimal', $true)
    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
    [IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n")
    "{0} ({1:n1} MB) sha256 {2}" -f $zip, ((Get-Item $zip).Length / 1MB), $hash
}

Push-Location $root
try {
    & "$rustBin/cargo.exe" $Task --release --target $triple @CargoArgs
    $code = $LASTEXITCODE
    if ($code -eq 0 -and $Task -eq 'build' -and -not $CargoArgs) {
        Copy-Exes (Join-Path $env:CARGO_TARGET_DIR "$triple/release") (Join-Path $root 'build/app')
    }
    if ($code -eq 0 -and $package) { New-Package }
    exit $code
} finally { Pop-Location }

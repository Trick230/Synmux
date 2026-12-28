# Dot-sourced by build.ps1. The build.sh of Linux and of macOS run it with the folder to write the two files in.
# Not $triple: dot-sourcing would overwrite that of build.ps1.
param($to, $forTriple = 'x86_64-unknown-linux-gnu')

# The licences of every crate and of the Rust library linked into the programs; the same text is written once.
function Get-Notices($cargo, $toolchain, $triple) {
    $encoding = [Console]::OutputEncoding
    try {
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new()   # cargo writes the authors in UTF-8
        $meta = & $cargo metadata --offline --locked --format-version 1 --filter-platform $triple
        if ($LASTEXITCODE) { throw 'cargo metadata failed' }
    } finally { [Console]::OutputEncoding = $encoding }
    $tree = & $cargo tree --offline --locked --target $triple -e normal,no-proc-macro --prefix none -f '{p}'
    if ($LASTEXITCODE) { throw 'cargo tree failed' }
    $linked = [Collections.Generic.HashSet[string]]::new()
    foreach ($line in $tree) { if (-not $line) { continue }; $name, $version = $line -split ' '; [void]$linked.Add("$name $($version.TrimStart('v'))") }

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
    $list.Add('Rust standard library - MIT OR Apache-2.0 - https://github.com/rust-lang/rust')
    # crates that ship no licence text of their own use these two
    foreach ($f in 'LICENSE-MIT', 'LICENSE-APACHE') { & $add 'Rust standard library, and the crates above without a text of their own' "$toolchain/share/doc/cargo/$f" }
    $library = "$toolchain/share/doc/rust/COPYRIGHT-library.html"
    if (-not (Test-Path $library)) { throw "missing: $library" }

    $rule = '=' * 80
    $out = "synmux and synmux-cli contain the open source software below, under these licences.`n`n" + ($list -join "`n") + "`n"
    foreach ($t in $texts.Keys) { $out += "`n$rule`n$($texts[$t] -join ', ')`n$rule`n`n$t`n" }
    @{ Text = $out; Library = $library }
}

if ($to) {
    $ErrorActionPreference = 'Stop'
    $notices = Get-Notices cargo (rustc --print sysroot) $forTriple
    $to = (Resolve-Path $to).Path
    [IO.File]::WriteAllText("$to/third-party.txt", $notices.Text)
    Copy-Item $notices.Library "$to/rust-library.html"
}

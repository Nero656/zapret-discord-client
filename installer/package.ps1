#Requires -Version 7.0
[CmdletBinding()]
param(
    [string] $Cargo = 'cargo',
    [string] $Compiler = 'ISCC.exe',
    [switch] $SkipBuild
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = Join-Path $root 'target'
$packages = Join-Path $target 'packages'
$stageName = 'package-stage-' + [guid]::NewGuid().ToString('N')
$stage = Join-Path $target $stageName

Push-Location $root
try {
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version\s*=\s*"([^"]+)"\r?$').Groups[1].Value
    if (!$version) { throw 'Cargo package version was not found' }
    if (!$SkipBuild) {
        & $Cargo build --release --locked
        if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
    }

    $metadata = & $Cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Cargo dependency metadata failed' }
    $metadata = ConvertFrom-Json ($metadata -join "`n")
    $null = New-Item -ItemType Directory -Force $packages, $stage, (Join-Path $stage 'licenses')
    Copy-Item -LiteralPath (Join-Path $target 'release/zapret-manager.exe') -Destination $stage -Force
    Copy-Item -LiteralPath README.md,CHANGELOG.md,TASKS.md,WINDOWS-VERIFICATION.md,LICENSE -Destination $stage -Force

    $notice = [System.Collections.Generic.List[string]]::new()
    $notice.Add('# Zapret Manager third-party notices')
    $notice.Add('')
    $notice.Add('Zapret Manager uses Slint under GPL-3.0-only. The corresponding manager source, Cargo.lock, and build scripts accompany the release in the source archive. Cargo obtains the exact dependency sources recorded in that lockfile from crates.io.')
    $notice.Add('')
    $notice.Add('The separately installed Flowseal distribution and its components are supplied by upstream. They are outside these packages.')
    $notice.Add('')
    $notice.Add('| Dependency | Version | License expression | Notices |')
    $notice.Add('| --- | --- | --- | --- |')
    foreach ($crate in ($metadata.packages | Where-Object source | Sort-Object name, version)) {
        $crateRoot = Split-Path -Parent $crate.manifest_path
        $licenseDir = Join-Path $stage ("licenses/{0}-{1}" -f $crate.name, $crate.version)
        $found = @(
            Get-ChildItem -LiteralPath $crateRoot -File |
                Where-Object Name -Match '^(license|copying|notice|copyright|unlicense|ofl|attribution)($|[._-])'
            if ($crate.license_file) {
                Get-Item -LiteralPath (Join-Path $crateRoot $crate.license_file)
            }
            $nested = Join-Path $crateRoot 'LICENSES'
            if (Test-Path -LiteralPath $nested -PathType Container) {
                Get-ChildItem -LiteralPath $nested -File
            }
        ) | Sort-Object FullName -Unique
        if ($found) {
            $null = New-Item -ItemType Directory -Force $licenseDir
            foreach ($file in $found) {
                Copy-Item -LiteralPath $file.FullName -Destination $licenseDir -Force
                $copied = Get-Item -LiteralPath (Join-Path $licenseDir $file.Name)
                if ($copied.LastWriteTime.Year -lt 1980) {
                    $copied.LastWriteTime = [datetime]'1980-01-01'
                }
            }
            $link = '[License files](licenses/{0}-{1}/)' -f $crate.name, $crate.version
        } else {
            $link = '[Exact crate source](https://crates.io/crates/{0}/{1})' -f $crate.name, $crate.version
        }
        $license = if ($crate.license) { $crate.license } else { $crate.license_file }
        $notice.Add(('| {0} | {1} | {2} | {3} |' -f $crate.name, $crate.version, $license, $link))
    }
    $notice | Set-Content -Encoding utf8 -LiteralPath (Join-Path $stage 'THIRD-PARTY-NOTICES.md')

    $portable = Join-Path $packages "zapret-manager-$version-windows-x64-portable.zip"
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $portable -Force
    & $Compiler /Q "/DAppVersion=$version" "/DStageDir=$stage" (Join-Path $PSScriptRoot 'ZapretManager.iss')
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup compilation failed' }

    $sources = '.cargo/config.toml', 'Cargo.toml', 'Cargo.lock', 'build.rs', 'src', 'ui', 'assets', 'locales',
        'installer', 'README.md', 'CHANGELOG.md', 'TASKS.md', 'LICENSE', 'WINDOWS-VERIFICATION.md'
    $sourceZip = Join-Path $packages "zapret-manager-$version-source.zip"
    & tar.exe -a -cf $sourceZip @sources
    if ($LASTEXITCODE -ne 0) { throw 'Source package creation failed' }

    $setup = Join-Path $packages "zapret-manager-$version-windows-x64-setup.exe"
    Get-FileHash -LiteralPath $portable,$setup,$sourceZip -Algorithm SHA256 |
        ForEach-Object { '{0}  {1}' -f $_.Hash.ToLowerInvariant(), (Split-Path -Leaf $_.Path) } |
        Set-Content -Encoding ascii -LiteralPath (Join-Path $packages 'SHA256SUMS.txt')
    Get-ChildItem -LiteralPath $packages -File | Select-Object Name, Length
} finally {
    Pop-Location
    if (Test-Path -LiteralPath $stage -PathType Container) {
        $resolvedStage = (Resolve-Path -LiteralPath $stage).Path
        $resolvedTarget = (Resolve-Path -LiteralPath $target).Path
        if ((Split-Path -Parent $resolvedStage) -eq $resolvedTarget -and
            (Split-Path -Leaf $resolvedStage) -eq $stageName) {
            Remove-Item -Recurse -Force -LiteralPath $resolvedStage
        }
    }
}

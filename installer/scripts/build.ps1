<#
.SYNOPSIS
    Builds TS Remote and assembles a distributable folder.

.DESCRIPTION
    Runs the checks used for a stage build (format, clippy, tests), builds the
    release binaries for x86_64-pc-windows-msvc and copies them together with
    the scripts and the default configuration to dist\TSRemote-<version>-x64.
    The product is a single program, tsremote.exe.
    A SHA256SUMS.txt file is written next to the binaries.

    Needs no administrator rights and changes nothing outside the repository.

.PARAMETER SkipChecks
    Builds without running format check, clippy and tests.

.PARAMETER Zip
    Also creates dist\TSRemote-<version>-x64.zip.
#>
[CmdletBinding()]
param(
    [switch]$SkipChecks,
    [switch]$Zip
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$target = 'x86_64-pc-windows-msvc'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path

function Invoke-Cargo {
    param([string[]]$Arguments)
    Write-Host "> cargo $($Arguments -join ' ')" -ForegroundColor Cyan
    & cargo @Arguments
    if ($LASTEXITCODE -ne 0) { throw "cargo $($Arguments[0]) failed with exit code $LASTEXITCODE." }
}

try {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw 'cargo was not found. Install Rust from https://rustup.rs and open a new terminal.'
    }
    Push-Location $repo
    try {
        if (-not $SkipChecks) {
            Invoke-Cargo @('fmt', '--all', '--check')
            Invoke-Cargo @('clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings')
            Invoke-Cargo @('test', '--workspace', '--locked')
        }
        Invoke-Cargo @('build', '--workspace', '--release', '--locked', '--target', $target)

        $metadata = (& cargo metadata --no-deps --format-version 1 | ConvertFrom-Json)
        $version = ($metadata.packages | Where-Object { $_.name -eq 'tsremote-core' }).version
        $outDir = Join-Path $repo "target\$target\release"
        $dist = Join-Path $repo "dist\TSRemote-$version-x64"
        if (Test-Path -LiteralPath $dist) { Remove-Item -LiteralPath $dist -Recurse -Force }
        New-Item -ItemType Directory -Force -Path $dist | Out-Null

        # One program: window, command line tool, service and desktop agent.
        $binaries = @('tsremote.exe')
        foreach ($name in $binaries) {
            Copy-Item -LiteralPath (Join-Path $outDir $name) -Destination $dist
        }
        Copy-Item -LiteralPath (Join-Path $repo 'configs\default.toml') -Destination $dist
        Copy-Item -Path (Join-Path $PSScriptRoot '*.ps1') -Destination $dist -Exclude 'build.ps1'
        Copy-Item -LiteralPath (Join-Path $repo 'README.md') -Destination $dist
        Copy-Item -LiteralPath (Join-Path $repo 'docs\THIRD_PARTY_LICENSES.md') -Destination $dist

        $sums = foreach ($name in $binaries) {
            $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $dist $name)).Hash.ToLower()
            "$hash  $name"
        }
        # LF line endings, so that `sha256sum -c` accepts the file as well.
        [IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), (($sums -join "`n") + "`n"))

        Write-Host ''
        Write-Host "Built TS Remote $version" -ForegroundColor Green
        Get-ChildItem -LiteralPath $dist -Filter '*.exe' | ForEach-Object {
            '{0,-24} {1,10:N0} bytes' -f $_.Name, $_.Length
        }
        Write-Host "Output: $dist"

        if ($Zip) {
            $archive = "$dist.zip"
            if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
            Compress-Archive -Path (Join-Path $dist '*') -DestinationPath $archive
            $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash.ToLower()
            Write-Host "Archive: $archive"
            Write-Host "SHA256:  $hash"
        }
    }
    finally {
        Pop-Location
    }
    exit 0
}
catch {
    Write-Host "Build failed: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}

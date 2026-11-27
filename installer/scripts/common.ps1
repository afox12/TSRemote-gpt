# Shared helpers for the TS Remote scripts. Dot-source this file.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:ServiceName = 'TSRemoteService'
$script:Program = 'tsremote.exe'
$script:DefaultInstallDir = Join-Path $env:ProgramFiles 'TS Remote'

function Test-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Assert-Administrator {
    param([string]$Action)
    if (-not (Test-Administrator)) {
        throw ("$Action requires administrator rights. " +
            "Right-click PowerShell, choose 'Run as administrator' and run the script again.")
    }
}

function Assert-Windows64 {
    if (-not [Environment]::Is64BitOperatingSystem) {
        throw 'TS Remote supports 64-bit Windows 10/11 only.'
    }
    if ([Environment]::OSVersion.Version.Major -lt 10) {
        throw 'TS Remote supports Windows 10/11 only.'
    }
}

# Runs a program and fails when it exits with a non-zero code.
function Invoke-Checked {
    param([string]$FilePath, [string[]]$Arguments)
    & $FilePath @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "'$FilePath $($Arguments -join ' ')' failed with exit code $LASTEXITCODE."
    }
}

# Directory that holds the binaries to install: an explicit path, the
# directory of the scripts (release package), or the Cargo release output.
function Resolve-SourceDir {
    param([string]$Source)
    $candidates = @()
    if ($Source) { $candidates += $Source }
    $candidates += $PSScriptRoot
    $candidates += (Join-Path $PSScriptRoot '..')
    $repo = Join-Path $PSScriptRoot '..\..'
    $candidates += (Join-Path $repo 'target\x86_64-pc-windows-msvc\release')
    $candidates += (Join-Path $repo 'target\release')
    foreach ($dir in $candidates) {
        if (Test-Path -LiteralPath (Join-Path $dir $script:Program)) {
            return (Resolve-Path -LiteralPath $dir).Path
        }
    }
    throw ("tsremote.exe was not found. Build it first " +
        "(installer\scripts\build.ps1) or pass -Source <directory>.")
}

function Get-TsRemoteService {
    return Get-Service -Name $script:ServiceName -ErrorAction SilentlyContinue
}

# Path of the installed program, from the service registration
# ("C:\...\tsremote.exe" service run).
function Get-InstalledProgram {
    $service = Get-CimInstance Win32_Service -Filter "Name='$($script:ServiceName)'" -ErrorAction SilentlyContinue
    if (-not $service) { return $null }
    $path = $service.PathName.Trim()
    if ($path.StartsWith('"')) {
        $path = $path.Substring(1, $path.IndexOf('"', 1) - 1)
    } elseif ($path -match '^(.*?\.exe)\s') {
        $path = $Matches[1]
    }
    if (Test-Path -LiteralPath $path) { return $path }
    return $null
}

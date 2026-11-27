<#
.SYNOPSIS
    Removes TS Remote from this computer.

.DESCRIPTION
    Stops and removes the Windows service, removes the firewall rule and the
    PATH entry created by install.ps1, and deletes the installed programs.

    The device identity and the list of paired devices in
    %ProgramData%\TSRemote are kept unless -RemoveData is given, so that a
    later re-installation keeps its pairings.

.PARAMETER InstallDir
    Installation directory. Detected from the service registration.

.PARAMETER RemoveData
    Also deletes %ProgramData%\TSRemote. The device then gets a new identity
    on the next installation and every pairing is lost. Asks for confirmation
    unless -Force is given.

.PARAMETER Force
    Does not ask before deleting data.
#>
[CmdletBinding()]
param(
    [string]$InstallDir,
    [switch]$RemoveData,
    [switch]$Force
)

. (Join-Path $PSScriptRoot 'common.ps1')

try {
    Assert-Administrator 'Removing TS Remote'

    $installedCli = Get-InstalledCli
    if (-not $InstallDir) {
        $InstallDir = if ($installedCli) { Split-Path -Parent $installedCli } else { $script:DefaultInstallDir }
    }

    $service = Get-TsRemoteService
    if ($service) {
        if ($service.Status -ne 'Stopped') {
            Write-Host 'Stopping the service...'
            Stop-Service -Name $script:ServiceName -Force
            $service.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
        }
        if ($installedCli) {
            Invoke-Checked $installedCli @('service', 'uninstall')
        } else {
            Invoke-Checked (Join-Path $env:SystemRoot 'System32\sc.exe') @('delete', $script:ServiceName)
        }
    } else {
        Write-Host 'The service is not installed.'
    }

    Get-Process -Name 'tsremote-gui', 'tsremote-agent', 'tsremote-service' -ErrorAction SilentlyContinue |
        Stop-Process -Force -ErrorAction SilentlyContinue

    Get-NetFirewallRule -DisplayName 'TS Remote (QUIC, Tailscale interface)' -ErrorAction SilentlyContinue |
        Remove-NetFirewallRule

    $machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $entries = $machinePath -split ';' | Where-Object { $_ -and ($_ -ne $InstallDir) }
    if (($entries -join ';') -ne $machinePath) {
        [Environment]::SetEnvironmentVariable('Path', ($entries -join ';'), 'Machine')
    }

    # Only delete a directory that really is a TS Remote installation.
    if (Test-Path -LiteralPath $InstallDir) {
        if (Test-Path -LiteralPath (Join-Path $InstallDir 'tsremote-service.exe')) {
            foreach ($name in ($script:Binaries + 'default.toml')) {
                Remove-Item -LiteralPath (Join-Path $InstallDir $name) -Force -ErrorAction SilentlyContinue
            }
            if (-not (Get-ChildItem -LiteralPath $InstallDir -Force)) {
                Remove-Item -LiteralPath $InstallDir -Force
            } else {
                Write-Host "Kept $InstallDir because it contains other files."
            }
        } else {
            Write-Host "Skipped ${InstallDir}: it does not look like a TS Remote installation."
        }
    }

    $dataDir = Join-Path $env:ProgramData 'TSRemote'
    if ($RemoveData -and (Test-Path -LiteralPath $dataDir)) {
        $confirmed = $Force
        if (-not $confirmed) {
            Write-Host "This deletes the device identity and all pairings in $dataDir." -ForegroundColor Yellow
            $confirmed = (Read-Host 'Type YES to delete them') -eq 'YES'
        }
        if ($confirmed) {
            Remove-Item -LiteralPath $dataDir -Recurse -Force
            Write-Host "Deleted $dataDir."
        } else {
            Write-Host "Kept $dataDir."
        }
    } elseif (Test-Path -LiteralPath $dataDir) {
        Write-Host "Kept the device identity and pairings in $dataDir (use -RemoveData to delete them)."
    }

    Write-Host 'TS Remote was removed.' -ForegroundColor Green
    exit 0
}
catch {
    Write-Host "Removal failed: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}

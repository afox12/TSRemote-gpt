<#
.SYNOPSIS
    Installs TS Remote on this computer.

.DESCRIPTION
    Copies the TS Remote programs to the installation directory, registers the
    Windows service (LocalSystem, automatic start, restart on failure) and
    starts it.

    The script changes the following and nothing else:
      * files in the installation directory (default: %ProgramFiles%\TS Remote);
      * the Windows service "TSRemoteService";
      * optionally (-AddFirewallRule) one inbound Windows Firewall rule;
      * optionally (-AddToPath) the machine PATH.

    It does not change Tailscale, does not disable any security feature and
    does not open a port on a router.

.PARAMETER Source
    Directory containing the built programs. Detected automatically.

.PARAMETER InstallDir
    Installation directory.

.PARAMETER AddFirewallRule
    Adds an inbound rule allowing UDP to tsremote-service.exe on the Tailscale
    interface only. Without it, Windows Firewall may block connections from
    other devices.

.PARAMETER AddToPath
    Adds the installation directory to the machine PATH.

.PARAMETER NoStart
    Registers the service without starting it.
#>
[CmdletBinding()]
param(
    [string]$Source,
    [string]$InstallDir,
    [switch]$AddFirewallRule,
    [switch]$AddToPath,
    [switch]$NoStart
)

. (Join-Path $PSScriptRoot 'common.ps1')

try {
    Assert-Windows64
    Assert-Administrator 'Installing TS Remote'
    if (-not $InstallDir) { $InstallDir = $script:DefaultInstallDir }
    $sourceDir = Resolve-SourceDir $Source
    foreach ($name in $script:Binaries) {
        if (-not (Test-Path -LiteralPath (Join-Path $sourceDir $name))) {
            throw "$name is missing in $sourceDir."
        }
    }
    Write-Host "Installing TS Remote from $sourceDir"
    Write-Host "                     to   $InstallDir"

    # A running service locks its executable; stop it before copying.
    $existing = Get-TsRemoteService
    if ($existing -and $existing.Status -ne 'Stopped') {
        Write-Host 'Stopping the running service...'
        Stop-Service -Name $script:ServiceName -Force
        $existing.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
    }
    Get-Process -Name 'tsremote-gui', 'tsremote-agent' -ErrorAction SilentlyContinue |
        Stop-Process -Force -ErrorAction SilentlyContinue

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    foreach ($name in $script:Binaries) {
        Copy-Item -LiteralPath (Join-Path $sourceDir $name) -Destination $InstallDir -Force
    }
    $configSource = @(
        (Join-Path $sourceDir 'default.toml'),
        (Join-Path $PSScriptRoot '..\..\configs\default.toml')
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if ($configSource) {
        Copy-Item -LiteralPath $configSource -Destination (Join-Path $InstallDir 'default.toml') -Force
    }

    $cli = Join-Path $InstallDir 'tsremote.exe'
    $arguments = @('service', 'install')
    if ($NoStart) { $arguments += '--no-start' }
    Invoke-Checked $cli $arguments

    if ($AddFirewallRule) {
        $ruleName = 'TS Remote (QUIC, Tailscale interface)'
        Get-NetFirewallRule -DisplayName $ruleName -ErrorAction SilentlyContinue | Remove-NetFirewallRule
        $rule = @{
            DisplayName = $ruleName
            Description = 'Inbound TS Remote connections from devices of the tailnet.'
            Direction   = 'Inbound'
            Action      = 'Allow'
            Protocol    = 'UDP'
            Program     = (Join-Path $InstallDir 'tsremote-service.exe')
            # Tailscale addresses only: CGNAT range and the Tailscale IPv6 prefix.
            RemoteAddress = @('100.64.0.0/10', 'fd7a:115c:a1e0::/48')
            Profile     = 'Any'
        }
        New-NetFirewallRule @rule | Out-Null
        Write-Host "Added the firewall rule '$ruleName' (UDP, Tailscale addresses only)."
    } else {
        Write-Host 'No firewall rule was added. If other devices cannot connect, run this'
        Write-Host 'script again with -AddFirewallRule.'
    }

    if ($AddToPath) {
        $machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
        if (($machinePath -split ';') -notcontains $InstallDir) {
            [Environment]::SetEnvironmentVariable('Path', "$machinePath;$InstallDir", 'Machine')
            Write-Host 'Added the installation directory to the machine PATH (new terminals only).'
        }
    }

    Write-Host ''
    Write-Host 'TS Remote is installed.' -ForegroundColor Green
    Write-Host "  Status:     `"$cli`" status"
    Write-Host "  Window:     `"$(Join-Path $InstallDir 'tsremote-gui.exe')`""
    Write-Host '  Data:       %ProgramData%\TSRemote (device identity, paired devices, logs)'
    exit 0
}
catch {
    Write-Host "Installation failed: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}

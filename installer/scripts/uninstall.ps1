<#
.SYNOPSIS
    Removes TS Remote from this computer.

.DESCRIPTION
    Stops and removes the Windows service and its firewall rule
    (`tsremote.exe service uninstall`) and deletes the installed program.

    The device identity and the list of paired devices in
    %ProgramData%\TSRemote are kept unless -RemoveData is given, so that a
    later re-installation keeps its pairings.

.PARAMETER RemoveData
    Also deletes %ProgramData%\TSRemote. The device then gets a new identity
    on the next installation and every pairing is lost. Asks for confirmation
    unless -Force is given.

.PARAMETER Force
    Does not ask before deleting data.
#>
[CmdletBinding()]
param(
    [switch]$RemoveData,
    [switch]$Force
)

. (Join-Path $PSScriptRoot 'common.ps1')

try {
    Assert-Administrator 'Removing TS Remote'
    $installDir = $script:DefaultInstallDir
    $exe = Get-InstalledProgram
    if (-not $exe) { $exe = Join-Path $installDir $script:Program }

    if (Get-TsRemoteService) {
        if (Test-Path -LiteralPath $exe) {
            $process = Start-Process -FilePath $exe -ArgumentList @('service', 'uninstall') -Wait -PassThru -WindowStyle Hidden
            if ($process.ExitCode -ne 0) {
                throw "'tsremote.exe service uninstall' failed with exit code $($process.ExitCode)."
            }
        } else {
            Stop-Service -Name $script:ServiceName -Force -ErrorAction SilentlyContinue
            & (Join-Path $env:SystemRoot 'System32\sc.exe') delete $script:ServiceName | Out-Null
        }
    } else {
        Write-Host 'The service is not installed.'
    }

    Get-Process -Name 'tsremote' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 500

    # Only delete from a directory that really is a TS Remote installation.
    $installed = Join-Path $installDir $script:Program
    if (Test-Path -LiteralPath $installed) {
        Remove-Item -LiteralPath $installed -Force
        if (-not (Get-ChildItem -LiteralPath $installDir -Force)) {
            Remove-Item -LiteralPath $installDir -Force
        } else {
            Write-Host "Kept $installDir because it contains other files."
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

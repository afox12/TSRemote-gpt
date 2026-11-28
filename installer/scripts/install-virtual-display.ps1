<#
.SYNOPSIS
    Installs the pinned, signed open-source virtual display driver used by TS Remote.

.DESCRIPTION
    TS Remote cannot create a Windows display from a user-mode process. This
    helper downloads the x64 driver-only package from the Virtual Display Driver
    project, verifies its SHA-256 digest, verifies the catalog signature, and
    installs it with pnputil. Driver installation is deliberately a separate,
    elevated action because Windows treats display drivers as machine-wide code.

    The driver is left installed when TS Remote is removed. Use Windows Device
    Manager or pnputil to remove it after confirming that no other application
    uses the virtual display.

.PARAMETER SourceZip
    Use a previously downloaded driver-only ZIP instead of downloading it.

.PARAMETER DriverRoot
    Temporary extraction directory. It is removed after a successful install.
#>
[CmdletBinding()]
param(
    [string]$SourceZip,
    [string]$DriverRoot = (Join-Path $env:TEMP 'TSRemote-VirtualDisplayDriver-25.7.23')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not [Environment]::Is64BitOperatingSystem) {
    throw 'The bundled driver installer supports 64-bit Windows only.'
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Installing a virtual display driver requires an elevated PowerShell.'
}

# Release 25.7.23, x64 driver-only package. Keep this pin and digest together;
# changing either requires a reviewed update of this script and its license note.
$download = 'https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/25.7.23/VirtualDisplayDriver-x86.Driver.Only.zip'
$expectedSha256 = 'E24210692B442B39AF763536330CE78B423F19342B7A7792C26DE3944E418B3A'
$tempZip = Join-Path ([IO.Path]::GetTempPath()) 'tsremote-virtual-display-driver-25.7.23.zip'

try {
    $providedSource = -not [string]::IsNullOrWhiteSpace($SourceZip)
    if (-not $providedSource) {
        Write-Host 'Downloading the signed virtual display driver package...'
        Invoke-WebRequest -Uri $download -OutFile $tempZip
        $SourceZip = $tempZip
    }
    if (-not (Test-Path -LiteralPath $SourceZip -PathType Leaf)) {
        throw "Driver package was not found: $SourceZip"
    }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $SourceZip).Hash.ToUpperInvariant()
    if ($actual -ne $expectedSha256) {
        throw "Driver package SHA-256 mismatch. Expected $expectedSha256, got $actual."
    }

    if (Test-Path -LiteralPath $DriverRoot) {
        Remove-Item -LiteralPath $DriverRoot -Recurse -Force
    }
    New-Item -ItemType Directory -Path $DriverRoot | Out-Null
    Expand-Archive -LiteralPath $SourceZip -DestinationPath $DriverRoot -Force
    $inf = Get-ChildItem -LiteralPath $DriverRoot -Filter '*.inf' -File -Recurse | Select-Object -First 1
    $cat = Get-ChildItem -LiteralPath $DriverRoot -Filter '*.cat' -File -Recurse | Select-Object -First 1
    if ($null -eq $inf -or $null -eq $cat) {
        throw 'The package does not contain a driver INF and catalog.'
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $cat.FullName
    if ($signature.Status -ne 'Valid') {
        throw "The driver catalog signature is not valid: $($signature.Status)."
    }
    & pnputil.exe /add-driver $inf.FullName /install
    if ($LASTEXITCODE -ne 0) {
        throw "pnputil failed with exit code $LASTEXITCODE."
    }
    Write-Host 'Virtual display driver installed. Start or reconnect TS Remote and select it in Display settings.' -ForegroundColor Green
}
finally {
    if (Test-Path -LiteralPath $DriverRoot) {
        Remove-Item -LiteralPath $DriverRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
    if (-not $providedSource -and (Test-Path -LiteralPath $tempZip)) {
        Remove-Item -LiteralPath $tempZip -Force -ErrorAction SilentlyContinue
    }
}

# Inspects or installs the official signed PawnIO 2.2.0 kernel driver used by
# GLPH for read-only AMD CPU sensors (Tctl/CCD/RAPL), AMD SMU tuning, and
# NVIDIA RTX 50 (Blackwell) GPU Hotspot telemetry.
#
# Never downloads or runs unverified binaries: the official upstream installer
# is pinned by exact URL, byte length, SHA-256 digest, and Authenticode signature.
# Windows PowerShell 5.1.
#requires -Version 5.1
param(
    [ValidateSet('Inspect','Install')][string]$Mode = 'Inspect',
    [switch]$Interactive,
    [switch]$PauseOnError
)
$ErrorActionPreference = 'Stop'
trap {
    if ($PauseOnError) {
        Write-Host $_ -ForegroundColor Red
        [void](Read-Host 'Press Enter to close')
    }
    break
}

$pawnVersion = '2.2.0'
$pawnSetupUrl = 'https://github.com/namazso/PawnIO.Setup/releases/download/2.2.0/PawnIO_setup.exe'
$pawnSetupBytes = 3410960
$pawnSetupSha256 = '1F519A22E47187F70A1379A48CA604981C4FCF694F4E65B734AAA74A9FBA3032'
$pawnDriverSha256 = 'FCA6E7D58B0CF38DBB913A2B9E532F48629145D395F454B16A9F58E97B8D3940'

function Get-PawnIOStatus {
    $svc = Get-Service -Name 'PawnIO' -ErrorAction SilentlyContinue
    $driverPath = $null
    $svcKey = Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Services\PawnIO' -ErrorAction SilentlyContinue
    if ($null -ne $svcKey -and -not [string]::IsNullOrWhiteSpace($svcKey.ImagePath)) {
        $raw = [string]$svcKey.ImagePath
        if ($raw.StartsWith('\SystemRoot\', [StringComparison]::OrdinalIgnoreCase)) {
            $raw = Join-Path $env:SystemRoot $raw.Substring(12)
        } elseif ($raw.StartsWith('\??\', [StringComparison]::OrdinalIgnoreCase)) {
            $raw = $raw.Substring(4)
        }
        if (Test-Path -LiteralPath $raw -PathType Leaf) {
            $driverPath = $raw
        }
    }
    if ($null -eq $driverPath) {
        $fallback = Join-Path $env:SystemRoot 'System32\drivers\PawnIO.sys'
        if (Test-Path -LiteralPath $fallback -PathType Leaf) {
            $driverPath = $fallback
        }
    }
    $driverPresent = ($null -ne $driverPath)
    $driverHash = if ($driverPresent) {
        (Get-FileHash -LiteralPath $driverPath -Algorithm SHA256).Hash
    } else {
        $null
    }
    $qualified = $driverPresent -and ($driverHash -ceq $pawnDriverSha256)
    [pscustomobject]@{
        RequiredVersion = $pawnVersion
        ServiceInstalled = ($null -ne $svc)
        ServiceRunning = ($null -ne $svc -and $svc.Status -eq 'Running')
        DriverPath = $driverPath
        DriverSHA256 = $driverHash
        Qualified220 = $qualified
    }
}

$status = Get-PawnIOStatus
if ($Mode -eq 'Inspect') {
    $status | ConvertTo-Json -Depth 3
    return
}

if ($status.ServiceInstalled -and $status.Qualified220) {
    if (-not $status.ServiceRunning) {
        $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        if ($isAdmin) {
            Start-Service -Name 'PawnIO' -ErrorAction SilentlyContinue
            $status = Get-PawnIOStatus
        }
    }
    [pscustomobject]@{
        AlreadyInstalled = $true
        Installed = $true
        RebootRequired = $false
        Status = $status
    } | ConvertTo-Json -Depth 4
    return
}

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$isAdmin = ([Security.Principal.WindowsPrincipal]::new($identity)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    if ([string]::IsNullOrWhiteSpace($PSCommandPath)) {
        throw 'Run install-pawnio.ps1 from a script file or elevated Administrator PowerShell.'
    }
    $argsList = @('-NoProfile','-ExecutionPolicy','Bypass','-File',('"' + $PSCommandPath + '"'),'-Mode','Install','-PauseOnError')
    if ($Interactive) { $argsList += '-Interactive' }
    $proc = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList $argsList -Verb RunAs -Wait -PassThru
    if ($proc.ExitCode -ne 0) {
        throw "Elevated PawnIO installation failed with exit code $($proc.ExitCode)."
    }
    & $PSCommandPath -Mode Inspect
    return
}

$tempDir = Join-Path ([IO.Path]::GetTempPath()) ('GLPH-PawnIO-' + [Guid]::NewGuid().ToString('N'))
$setupPath = Join-Path $tempDir 'PawnIO_setup.exe'
New-Item -ItemType Directory -Force -Path $tempDir | Out-Null
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    Write-Host "Downloading official PawnIO $pawnVersion installer..."
    Invoke-WebRequest -UseBasicParsing -Uri $pawnSetupUrl -OutFile $setupPath

    $item = Get-Item -LiteralPath $setupPath
    if ($item.Length -ne $pawnSetupBytes) {
        throw "Downloaded PawnIO_setup.exe size ($($item.Length)) does not match pinned $pawnSetupBytes bytes."
    }
    $actualHash = (Get-FileHash -LiteralPath $setupPath -Algorithm SHA256).Hash
    if ($actualHash -cne $pawnSetupSha256) {
        throw "Downloaded PawnIO_setup.exe SHA-256 ($actualHash) differs from pinned $pawnSetupSha256."
    }
    $sig = Get-AuthenticodeSignature -FilePath $setupPath
    if ($sig.Status -ne 'Valid') {
        throw "PawnIO_setup.exe Authenticode signature verification failed ($($sig.Status))."
    }

    $setupArgs = if ($Interactive) { @() } else { @('-install', '-silent') }
    Write-Host "Installing PawnIO $pawnVersion (official signed kernel driver)..."
    $proc = if ($setupArgs.Count -gt 0) {
        Start-Process -FilePath $setupPath -ArgumentList $setupArgs -Wait -PassThru
    } else {
        Start-Process -FilePath $setupPath -Wait -PassThru
    }
    # 0 = success, 3010 = ERROR_SUCCESS_REBOOT_REQUIRED
    if ($proc.ExitCode -ne 0 -and $proc.ExitCode -ne 3010) {
        throw "PawnIO_setup.exe exited with code $($proc.ExitCode)."
    }
    $after = Get-PawnIOStatus
    if ($after.ServiceInstalled -and -not $after.ServiceRunning -and $proc.ExitCode -eq 0) {
        Start-Service -Name 'PawnIO' -ErrorAction SilentlyContinue
        $after = Get-PawnIOStatus
    }
    [pscustomobject]@{
        AlreadyInstalled = $false
        Installed = $after.ServiceInstalled
        RebootRequired = ($proc.ExitCode -eq 3010)
        Status = $after
    } | ConvertTo-Json -Depth 4
} finally {
    if (Test-Path -LiteralPath $setupPath) { Remove-Item -LiteralPath $setupPath -Force -ErrorAction SilentlyContinue }
    if (Test-Path -LiteralPath $tempDir) { Remove-Item -LiteralPath $tempDir -Force -ErrorAction SilentlyContinue }
}

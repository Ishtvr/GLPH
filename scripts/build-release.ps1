# Builds and stages a reproducible GLPH Windows x64 release archive, optional
# HP OMEN plugin package (.glph), and SHA-256 checksums.
# Windows PowerShell 5.1.
#requires -Version 5.1
param([switch]$SkipLocalDist)
$ErrorActionPreference = 'Stop'
$taskRepo = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $taskRepo
try {
    $taskMetadata = cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | Out-String | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed.' }
    $taskRootPackage = $taskMetadata.packages | Where-Object { $_.name -eq 'glph' }
    if ($null -eq $taskRootPackage) { throw 'Workspace package glph not found.' }
    $taskVersion = $taskRootPackage.version
    if ($taskVersion -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?$') { throw 'Invalid package version.' }

    # Fresh version-specific staging directory excludes old local binaries and unrelated files.
    $taskDist = [IO.Path]::GetFullPath((Join-Path $taskRepo ('target\package-staging\' + $taskVersion)))
    $taskStageRoot = [IO.Path]::GetFullPath((Join-Path $taskRepo 'target\package-staging'))
    if ([IO.Path]::GetDirectoryName($taskDist) -cne $taskStageRoot) { throw 'Invalid release staging target.' }
    $taskCheck = $taskDist
    while ($taskCheck.Length -ge $taskRepo.Length) {
        if ((Test-Path -LiteralPath $taskCheck) -and ((Get-Item -LiteralPath $taskCheck -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Release staging ancestor is redirected.' }
        if ($taskCheck -eq $taskRepo) { break }
        $taskCheck = [IO.Path]::GetDirectoryName($taskCheck)
    }
    if (Test-Path -LiteralPath $taskDist) {
        $taskPendingDirectories = [Collections.Generic.Stack[string]]::new()
        $taskPendingDirectories.Push($taskDist)
        while ($taskPendingDirectories.Count) {
            foreach ($taskEntry in Get-ChildItem -LiteralPath $taskPendingDirectories.Pop() -Force) {
                if ($taskEntry.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Release staging contains a redirected entry.' }
                if ($taskEntry.PSIsContainer) { $taskPendingDirectories.Push($taskEntry.FullName) }
            }
        }
        Remove-Item -LiteralPath $taskDist -Recurse -Force
    }

    cargo build --release --locked --workspace
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }

    New-Item -ItemType Directory -Force -Path $taskDist | Out-Null
    $taskOutput = Join-Path $taskDist 'glph.exe'
    $taskServiceOutput = Join-Path $taskDist 'glph-service.exe'
    Copy-Item -LiteralPath (Join-Path $taskRepo 'target\release\glph.exe') -Destination $taskOutput
    Copy-Item -LiteralPath (Join-Path $taskRepo 'target\release\glph-service.exe') -Destination $taskServiceOutput

    # build.rs embeds icon and version information together; both must be present.
    $taskInfo = (Get-Item -LiteralPath $taskOutput).VersionInfo
    if ($taskInfo.ProductName -cne 'GLPH' -or $taskInfo.ProductVersion -cne $taskVersion -or $taskInfo.IsPreRelease -ne ($taskVersion -match '-')) {
        throw "Embedded product/version/prerelease resources differ (ProductName=$($taskInfo.ProductName), ProductVersion=$($taskInfo.ProductVersion))."
    }

    # Include corresponding LGPL-2.1 source and notices for all embedded PawnIO modules.
    $taskPawnSource = Join-Path $taskRepo '.tools\pawnio\source-0.2.11'
    $taskModules = Join-Path $taskRepo '.tools\pawnio\modules-0.2.11'
    $hasCpuMod = Test-Path -LiteralPath (Join-Path $taskModules 'AMDFamily17.bin')
    $hasSmuMod = Test-Path -LiteralPath (Join-Path $taskModules 'RyzenSMU.bin')
    $hasNvidiaMod = Test-Path -LiteralPath (Join-Path $taskModules 'Nvidia.bin')
    if ($hasCpuMod -or $hasSmuMod -or $hasNvidiaMod) {
        foreach ($taskFile in @('AMDFamily17.p', 'Nvidia.p', 'COPYING', 'source-0.2.11.zip')) {
            if (-not (Test-Path -LiteralPath (Join-Path $taskPawnSource $taskFile))) {
                throw "PawnIO module license/source missing ($taskFile). Run scripts/prepare-cpu-module.ps1."
            }
        }
        $taskNoticeDir = Join-Path $taskDist 'third-party\PawnIO.Modules'
        New-Item -ItemType Directory -Force -Path $taskNoticeDir | Out-Null
        Copy-Item -LiteralPath (Join-Path $taskPawnSource 'AMDFamily17.p'), (Join-Path $taskPawnSource 'Nvidia.p'), (Join-Path $taskPawnSource 'COPYING'), (Join-Path $taskPawnSource 'source-0.2.11.zip') -Destination $taskNoticeDir
        if ($hasSmuMod -and (Test-Path -LiteralPath (Join-Path $taskPawnSource 'RyzenSMU.p'))) {
            Copy-Item -LiteralPath (Join-Path $taskPawnSource 'RyzenSMU.p') -Destination $taskNoticeDir
        }
        Copy-Item -LiteralPath (Join-Path $taskRepo 'docs\CPU_SENSORS.md') -Destination $taskNoticeDir
    }

    # Core installer, PawnIO 2.2.0 driver installer, service/startup scripts, double-click wrapper, and docs.
    Copy-Item -LiteralPath `
        (Join-Path $taskRepo 'scripts\install-app.ps1'), `
        (Join-Path $taskRepo 'scripts\install-pawnio.ps1'), `
        (Join-Path $taskRepo 'scripts\install-service.ps1'), `
        (Join-Path $taskRepo 'scripts\install-startup.ps1') -Destination $taskDist

    Set-Content -LiteralPath (Join-Path $taskDist 'Install.cmd') -Encoding ASCII -Value @(
        '@echo off',
        'setlocal',
        'set "PAWN_ARG="',
        'sc query PawnIO >nul 2>&1',
        'if errorlevel 1 (',
        '  echo.',
        '  echo PawnIO 2.2.0 kernel driver was not detected.',
        '  echo PawnIO enables AMD CPU sensors, SMU tuning, and NVIDIA RTX 50 GPU Hotspot.',
        '  choice /C YN /N /M "Install official signed PawnIO 2.2.0 driver automatically? [Y/N]: "',
        '  if not errorlevel 2 set "PAWN_ARG=-InstallPawnIO"',
        ')',
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-app.ps1" %PAWN_ARG% %*',
        'if errorlevel 1 pause'
    )

    Copy-Item -LiteralPath `
        (Join-Path $taskRepo 'LICENSE'), `
        (Join-Path $taskRepo 'README.md'), `
        (Join-Path $taskRepo 'docs\RECOVERY.md'), `
        (Join-Path $taskRepo 'docs\HARDWARE_MATRIX.md'), `
        (Join-Path $taskRepo 'docs\SYSTEM_CONTROLS.md'), `
        (Join-Path $taskRepo 'docs\FAN_HANDOVER.md'), `
        (Join-Path $taskRepo 'docs\POWER_LIFECYCLE.md'), `
        (Join-Path $taskRepo 'docs\HP_CONTROL.md') -Destination $taskDist

    # License texts of every crate linked into glph.exe and glph-service.exe.
    $taskPackages = @{}
    foreach ($taskPackage in $taskMetadata.packages) { $taskPackages[$taskPackage.id] = $taskPackage }
    $taskNodes = @{}
    foreach ($taskNode in $taskMetadata.resolve.nodes) { $taskNodes[$taskNode.id] = $taskNode }
    $taskSeen = @{}
    $taskPending = [Collections.Generic.Stack[string]]::new()
    foreach ($rootName in @('glph', 'glph-service')) {
        $rootPkg = $taskMetadata.packages | Where-Object { $_.name -eq $rootName }
        if ($null -ne $rootPkg) { $taskPending.Push($rootPkg.id) }
    }
    while ($taskPending.Count -gt 0) {
        $taskId = $taskPending.Pop()
        if ($taskSeen.ContainsKey($taskId)) { continue }
        $taskSeen[$taskId] = $true
        foreach ($taskDep in $taskNodes[$taskId].deps) {
            if (@($taskDep.dep_kinds | Where-Object { $null -eq $_.kind }).Count -gt 0) { $taskPending.Push($taskDep.pkg) }
        }
    }
    $taskRustNotices = Join-Path $taskDist 'third-party\rust'
    New-Item -ItemType Directory -Force -Path $taskRustNotices | Out-Null
    $taskRows = @('# Rust dependencies', '', 'Crates in the locked graph of `glph.exe` and `glph-service.exe`, including compile-time procedural macros. License files are copied from each crate source.', '', '| Crate | Version | License | License files |', '| --- | --- | --- | --- |')
    $taskMissing = @()
    foreach ($taskId in ($taskSeen.Keys | Sort-Object { $taskPackages[$_].name }, { $taskPackages[$_].version })) {
        if ($taskMetadata.workspace_members -contains $taskId) { continue }
        $taskPackage = $taskPackages[$taskId]
        $taskDir = Split-Path -Parent $taskPackage.manifest_path
        $taskTarget = Join-Path $taskRustNotices ($taskPackage.name + '-' + $taskPackage.version)
        $taskFiles = @(Get-ChildItem -LiteralPath $taskDir -File | Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE|COPYRIGHT)' })
        if ($taskFiles.Count -eq 0) { $taskMissing += $taskPackage.name }
        New-Item -ItemType Directory -Force -Path $taskTarget | Out-Null
        foreach ($taskFile in $taskFiles) { Copy-Item -LiteralPath $taskFile.FullName -Destination $taskTarget }
        $taskLicenseDirectory = Join-Path $taskDir 'LICENSES'
        if (Test-Path -LiteralPath $taskLicenseDirectory -PathType Container) {
            Copy-Item -LiteralPath $taskLicenseDirectory -Destination (Join-Path $taskTarget 'LICENSES') -Recurse
        }
        $taskRows += "| $($taskPackage.name) | $($taskPackage.version) | $($taskPackage.license) | $(($taskFiles | ForEach-Object Name) -join ', ') |"
    }
    if ($taskMissing.Count -gt 0) {
        $taskRows += ''
        $taskRows += 'No license file is shipped inside these crate sources; their SPDX license applies: ' + ($taskMissing -join ', ') + '.'
    }
    Set-Content -LiteralPath (Join-Path $taskDist 'third-party\RUST-DEPENDENCIES.md') -Encoding UTF8 -Value $taskRows
    Copy-Item -LiteralPath (Join-Path $taskRepo 'third-party\Slint') -Destination (Join-Path $taskDist 'third-party\Slint') -Recurse

    $taskHash = (Get-FileHash -LiteralPath $taskOutput -Algorithm SHA256).Hash
    $taskServiceHash = (Get-FileHash -LiteralPath $taskServiceOutput -Algorithm SHA256).Hash
    $taskCommit = $null
    $taskDirty = $null
    if (Test-Path -LiteralPath (Join-Path $taskRepo '.git')) {
        $taskCommit = (git rev-parse HEAD | Out-String).Trim()
        if ($LASTEXITCODE -ne 0) { throw 'Cannot identify release source commit.' }
        $taskDirty = @(git status --porcelain).Count -ne 0
        if ($LASTEXITCODE -ne 0) { throw 'Cannot inspect release source state.' }
    }
    [ordered]@{
        schema = 1
        product = 'GLPH'
        version = $taskVersion
        target = 'x86_64-pc-windows-msvc'
        source_commit = $taskCommit
        source_dirty = $taskDirty
        binary_sha256 = $taskHash
        service_sha256 = $taskServiceHash
        ui_framework = [ordered]@{ name = 'Slint'; version = ($taskMetadata.packages | Where-Object { $_.name -eq 'slint' } | Select-Object -First 1 -ExpandProperty version) }
        developer_mcp = $false
        cpu_sensor_module = $hasCpuMod
        cpu_smu_module = $hasSmuMod
        nvidia_sensor_module = $hasNvidiaMod
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $taskDist 'build-info.json') -Encoding UTF8

    $taskZip = Join-Path $taskRepo "target\GLPH-$taskVersion-win64.zip"
    if (Test-Path -LiteralPath $taskZip) { Remove-Item -LiteralPath $taskZip }
    Get-ChildItem -Recurse -LiteralPath $taskDist | Where-Object { $_.LastWriteTime.Year -lt 1980 } | ForEach-Object { $_.LastWriteTime = (Get-Date) }
    Compress-Archive -Path (Join-Path $taskDist '*') -DestinationPath $taskZip

    # Package optional standalone HP OMEN Control plugin (.glph) for the same release.
    & (Join-Path $taskRepo 'scripts\package-plugins.ps1') | Out-Null
    $omenManifest = Get-Content -LiteralPath (Join-Path $taskRepo 'plugins\hp-omen-control\plugin.json') -Raw | ConvertFrom-Json
    $omenPluginVersion = $omenManifest.version
    $omenPluginOut = Join-Path $taskRepo "target\hp-omen-control-$omenPluginVersion.glph"
    Copy-Item -LiteralPath (Join-Path $taskRepo 'plugins\hp-omen-control.glph') -Destination $omenPluginOut -Force
    $omenPluginHash = (Get-FileHash -LiteralPath $omenPluginOut -Algorithm SHA256).Hash

    if (-not $SkipLocalDist) {
        $taskLocalDist = Join-Path $taskRepo 'dist'
        New-Item -ItemType Directory -Force -Path $taskLocalDist | Out-Null
        foreach ($taskEntry in Get-ChildItem -LiteralPath $taskDist -Force) {
            $taskDestination = Join-Path $taskLocalDist $taskEntry.Name
            if (-not $taskEntry.PSIsContainer -and $taskEntry.Name -in @('glph.exe','glph-service.exe') -and
                (Test-Path -LiteralPath $taskDestination -PathType Leaf) -and
                (Get-FileHash -LiteralPath $taskEntry.FullName -Algorithm SHA256).Hash -eq
                (Get-FileHash -LiteralPath $taskDestination -Algorithm SHA256).Hash) { continue }
            Copy-Item -LiteralPath $taskEntry.FullName -Destination $taskLocalDist -Recurse -Force
        }
    }

    $taskChecksum = Join-Path $taskRepo "target\GLPH-$taskVersion-SHA256SUMS.txt"
    $taskZipHash = (Get-FileHash -LiteralPath $taskZip -Algorithm SHA256).Hash
    $taskSums = $taskHash.ToLowerInvariant() + '  glph.exe' + "`n"
    $taskSums += $taskServiceHash.ToLowerInvariant() + '  glph-service.exe' + "`n"
    $taskSums += $taskZipHash.ToLowerInvariant() + '  ' + [IO.Path]::GetFileName($taskZip) + "`n"
    $taskSums += $omenPluginHash.ToLowerInvariant() + '  ' + [IO.Path]::GetFileName($omenPluginOut) + "`n"

    # Optional Setup.exe when Inno Setup 6 is installed.
    $taskSetup = $null
    $taskIscc = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if ($taskIscc) {
        & $taskIscc /Q "/DAppVersion=$taskVersion" "/DStageDir=$taskDist" "/O$(Join-Path $taskRepo 'target')" (Join-Path $taskRepo 'installer\GLPH.iss')
        if ($LASTEXITCODE -ne 0) { throw 'Installer build failed.' }
        $taskSetup = Join-Path $taskRepo "target\GLPH-$taskVersion-Setup.exe"
        $taskSums += (Get-FileHash -LiteralPath $taskSetup -Algorithm SHA256).Hash.ToLowerInvariant() + '  ' + [IO.Path]::GetFileName($taskSetup) + "`n"
        if (-not $SkipLocalDist) { Copy-Item -LiteralPath $taskSetup -Destination (Join-Path $taskRepo 'dist') -Force }
    }
    [IO.File]::WriteAllText($taskChecksum, $taskSums, [Text.UTF8Encoding]::new($false))

    [pscustomobject]@{
        Version = $taskVersion
        File = $taskOutput
        Bytes = (Get-Item -LiteralPath $taskOutput).Length
        SHA256 = $taskHash
        ServiceSHA256 = $taskServiceHash
        Package = $taskZip
        PackageSHA256 = $taskZipHash
        OmenPlugin = $omenPluginOut
        OmenPluginSHA256 = $omenPluginHash
        Setup = $taskSetup
        Checksums = $taskChecksum
    } | Format-List
} finally { Pop-Location }

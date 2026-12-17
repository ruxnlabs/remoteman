# Usage: powershell -NoProfile -File tools\validate-hid-package.ps1 -InputDir PACKAGE -OutDir NEW -KitRoot WDK [-KitVersion 10.0.28000.0] [-ApiValidatorXml PATH_TO_X64_UniversalDDIs.xml]
# Prepare an unsigned x64 submission. KitRoot is the unpacked WDK NuGet package or Windows Kits\10.
#Requires -Version 5.1
param(
    [Parameter(Mandatory)][string]$InputDir,
    [Parameter(Mandatory)][string]$OutDir,
    [Parameter(Mandatory)][string]$KitRoot,
    [version]$KitVersion = '10.0.28000.0',
    [ValidateNotNullOrEmpty()][string]$ApiValidatorXml
)
$ErrorActionPreference = 'Stop'
$name = 'RemotemanHidLab'

function Assert-File([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf) -or (Get-Item -LiteralPath $Path).Length -eq 0) {
        throw "Missing or empty file: $Path"
    }
}

function Invoke-Tool([string]$Step, [string]$Exe, [string[]]$Arguments) {
    # Windows PowerShell joins ArgumentList with spaces. Quote each path, including switch values.
    $line = '"' + ($Arguments -join '" "') + '"'
    $process = Start-Process -FilePath $Exe -ArgumentList $line -WorkingDirectory $out `
        -NoNewWindow -Wait -PassThru -RedirectStandardOutput "$out\$Step.log" `
        -RedirectStandardError "$out\$Step.err"
    if ($process.ExitCode -ne 0) {
        throw "$Step failed ($($process.ExitCode)). See $out\$Step.log and $Step.err"
    }
    Write-Output "$Step passed"
}

function Get-DriverVersion([string]$Text) {
    $versions = [regex]::Matches($Text, '(?im)^\s*DriverVer\s*=\s*(\d{2}([/-])\d{2}\2\d{4})\s*,\s*(\d+(?:\.\d+){3})\s*(?:;.*)?$')
    if ($versions.Count -ne 1) { throw 'Expected one explicit DriverVer in the INF' }
    $versions[0].Groups[1].Value.Replace('-', '/'), $versions[0].Groups[3].Value
}

if (Test-Path -LiteralPath $OutDir) { throw "OutDir must be new: $OutDir" }
$source = (Get-Item -LiteralPath $InputDir).FullName
$kit = (Get-Item -LiteralPath $KitRoot).FullName
if (Test-Path -LiteralPath "$kit\c\bin\$KitVersion" -PathType Container) { $kit = "$kit\c" }
$bin = "$kit\bin\$KitVersion"
$stamp = "$bin\x64\stampinf.exe"
$verify = "$kit\tools\$KitVersion\x64\infverif.exe"
if (-not (Test-Path -LiteralPath $verify)) { $verify = "$kit\tools\x64\infverif.exe" }
$inf2cat = "$bin\x86\Inf2Cat.exe"
if (-not (Test-Path -LiteralPath $inf2cat)) { $inf2cat = "$bin\x64\Inf2Cat.exe" }
$makecab = "$env:SystemRoot\System32\makecab.exe"
$expand = "$env:SystemRoot\System32\expand.exe"
foreach ($tool in $stamp, $verify, $inf2cat, $makecab, $expand) { Assert-File $tool }
if ($ApiValidatorXml) {
    $api = "$bin\x64\apivalidator.exe"
    Assert-File $api
    Assert-File "$bin\x64\aitstatic.exe"
    Assert-File $ApiValidatorXml
    $ApiValidatorXml = (Get-Item -LiteralPath $ApiValidatorXml).FullName
}

$inputs = "$name.sys", "$name.inf", "$name.pdb"
foreach ($file in $inputs) { Assert-File "$source\$file" }
Assert-File "$source\BuildHashes.sha256"
$manifest = @(Get-Content -LiteralPath "$source\BuildHashes.sha256" | Where-Object { $_.Trim() })
if ($manifest.Count -ne $inputs.Count) { throw 'Expected three entries in BuildHashes.sha256' }
$out = (New-Item -ItemType Directory -Path $OutDir).FullName
$package = (New-Item -ItemType Directory -Path "$out\$name").FullName
foreach ($file in $inputs) {
    Copy-Item -LiteralPath "$source\$file" -Destination "$package\$file"
    $hash = (Get-FileHash -LiteralPath "$package\$file" -Algorithm SHA256).Hash
    if ($manifest -notcontains "$hash  $file") { throw "Build hash mismatch for $file" }
}
$inf = "$package\$name.inf"
$template = Get-Content -LiteralPath $inf -Raw
if ($template -notmatch '(?im)^\s*KmdfLibraryVersion\s*=\s*\$KMDFVERSION\$\s*(?:;.*)?$') {
    throw 'Expected KmdfLibraryVersion = $KMDFVERSION$ in the source INF'
}
$date, $version = Get-DriverVersion $template
(Get-Item -LiteralPath $inf).IsReadOnly = $false
Invoke-Tool 'StampInf' $stamp @('-f', $inf, '-a', 'amd64', '-k', '1.33', '-d', $date, '-v', $version)
$stamped = Get-Content -LiteralPath $inf -Raw
$newDate, $newVersion = Get-DriverVersion $stamped
if ($newDate -ne $date -or $newVersion -ne $version -or $stamped -match '\$KMDFVERSION\$' -or
    $stamped -notmatch '(?im)^\s*KmdfLibraryVersion\s*=\s*1\.33\s*(?:;.*)?$') {
    throw 'StampInf did not preserve DriverVer and set KMDF 1.33'
}

$oldPath = $env:PATH
try {
    $env:PATH = "$kit\build\$KitVersion\bin\x64;$oldPath"
    Invoke-Tool 'InfVerif-w' $verify @('/w', $inf)
    Invoke-Tool 'InfVerif-h' $verify @('/h', $inf)
} finally {
    $env:PATH = $oldPath
}
if ($ApiValidatorXml) {
    Invoke-Tool 'ApiValidator' $api @("-DriverPackagePath:$package", "-SupportedApiXmlFiles:$ApiValidatorXml", "-ApiExtractorExePath:$bin\x64")
} else {
    Write-Output 'ApiValidator skipped (no -ApiValidatorXml)'
}

Invoke-Tool 'Inf2Cat' $inf2cat @("/driver:$package", '/os:10_CO_X64,10_NI_X64,10_GE_X64,10_25H2_X64', '/verbose')
$files = $inputs + "$name.cat"
foreach ($file in $files) { Assert-File "$package\$file" }

# Keep paths relative to OutDir so the DDF is ASCII even with a non-ASCII output path.
$ddf = @(
    '.OPTION EXPLICIT'
    '.Set Cabinet=on'
    '.Set Compress=on'
    '.Set CompressionType=MSZIP'
    '.Set MaxDiskSize=0'
    '.Set DiskDirectoryTemplate=.'
    ".Set CabinetNameTemplate=$name.cab"
    ".Set DestinationDir=$name"
    foreach ($file in $files) { "$name\$file" }
)
Set-Content -LiteralPath "$out\$name.ddf" -Value $ddf -Encoding Ascii
Invoke-Tool 'MakeCab' $makecab @('/F', "$name.ddf")
Assert-File "$out\$name.cab"

# Expand separately to check both the directory layout and the actual bytes.
$check = (New-Item -ItemType Directory -Path "$out\cab-check").FullName
Invoke-Tool 'Expand' $expand @("$name.cab", '-F:*', $check)
if (@(Get-ChildItem -LiteralPath $check -File -Recurse -Force).Count -ne $files.Count) {
    throw 'Unexpected file count in the cabinet'
}
foreach ($file in $files) {
    $expected = (Get-FileHash -LiteralPath "$package\$file" -Algorithm SHA256).Hash
    if ((Get-FileHash -LiteralPath "$check\$name\$file" -Algorithm SHA256).Hash -ne $expected) {
        throw "Cabinet file mismatch: $name\$file"
    }
}
Remove-Item -LiteralPath $check -Recurse -Force
Write-Output "Unsigned cabinet: $out\$name.cab"

# Usage: .\tools\build-hid-x64.ps1 -VcBin HOSTX64_X64 -WdkC WDK_C -SdkC SDK_C -OutDir NEW_OUT [-RcExe PATH_TO_RC_EXE]
#Requires -Version 5.1
param(
    [Parameter(Mandatory)][string]$VcBin,
    [Parameter(Mandatory)][string]$WdkC,
    [Parameter(Mandatory)][string]$SdkC,
    [Parameter(Mandatory)][string]$OutDir,
    [string]$RcExe = '',
    [version]$KitVersion = '10.0.28000.0'
)
$ErrorActionPreference = 'Stop'
$name = 'RemotemanHidLab'
$src = Join-Path $PSScriptRoot '..\windows\hid-driver'
$bin = (Get-Item -LiteralPath $VcBin).FullName
$wdk = (Get-Item -LiteralPath $WdkC).FullName
$sdk = (Get-Item -LiteralPath $SdkC).FullName
$km = "$wdk\Lib\$KitVersion\km\x64"
$wdf = "$wdk\Lib\wdf\kmdf\x64\1.33"
$inc = @("$wdk\Include\$KitVersion\km", "$sdk\Include\$KitVersion\shared",
         "$wdk\Include\$KitVersion\km\crt", "$wdk\Include\wdf\kmdf\1.33",
         [IO.Path]::GetFullPath("$bin\..\..\..\include"))
$files = @('driver.c', 'protocol.h', 'descriptor.h', 'lease.h', 'releases.h', "$name.rc", "$name.inf")
$libs = @("$wdf\wdfdriverentry.lib", "$wdf\wdfldr.lib", "$km\ntoskrnl.lib",
          "$km\hal.lib", "$km\vhfkm.lib", "$km\bufferoverflowfastfailk.lib")
$tools = @("$bin\cl.exe", "$bin\link.exe")

if (-not $RcExe) {
    $candidates = @(
        (Join-Path (Split-Path $sdk -Parent) "bin\$KitVersion\x64\rc.exe"),
        (Join-Path (Split-Path $wdk -Parent) "bin\$KitVersion\x64\rc.exe"),
        (Join-Path $sdk "bin\$KitVersion\x64\rc.exe"),
        "${env:ProgramFiles(x86)}\Windows Kits\10\bin\$KitVersion\x64\rc.exe"
    )
    $RcExe = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $RcExe) {
        $found = Get-Command rc.exe -ErrorAction SilentlyContinue
        if ($found) { $RcExe = $found.Source }
    }
}
if (-not $RcExe -or -not (Test-Path -LiteralPath $RcExe -PathType Leaf)) {
    throw "Missing rc.exe. Supply -RcExe pointing to the Windows SDK x64 rc.exe."
}

foreach ($file in $tools + @($RcExe) + $libs + @("$($inc[0])\ntifs.h", "$($inc[1])\vhf.h", "$($inc[3])\wdf.h", "$($inc[4])\stdint.h")) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing $file" }
}
if (Test-Path -LiteralPath $OutDir) { throw 'Output directory must be new' }
$out = (New-Item -ItemType Directory -Path $OutDir).FullName
$inputs = (New-Item -ItemType Directory -Path "$out\input").FullName
foreach ($file in $files) { Copy-Item -LiteralPath "$src\$file" -Destination $out }

function Invoke-NativeBuild([string]$step, [string]$exe, [string[]]$options) {
    $line = '"' + ($options -join '" "') + '"'
    $p = Start-Process -FilePath $exe -ArgumentList $line -WorkingDirectory $out -NoNewWindow -PassThru -RedirectStandardOutput "$out\$step.log" -RedirectStandardError "$out\$step.err"
    [void]$p.Handle
    if (-not $p.WaitForExit(45000)) { throw "$step timed out after 45 seconds" }
    if ($p.ExitCode -ne 0) { throw "$step failed ($($p.ExitCode)). See $out\$step.log and $step.err" }
}
# Run in a separate build process. Restore the caller's environment even on a failed build.
$saved = @{}
foreach ($key in 'Path','CL','_CL_','LINK','_LINK_','INCLUDE','LIB','LIBPATH') {
    $saved[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
}
try {
    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key, $null, 'Process') }
    $env:Path = "$bin;$(Split-Path $RcExe -Parent);$env:SystemRoot\System32;$env:SystemRoot"
    Invoke-NativeBuild 'rc' $RcExe @('/nologo', "/fo$name.res", "$name.rc")
    $compile = @('/nologo','/TC','/std:c11','/kernel','/c','/GS','/O2','/Zl','/Z7','/W4','/WX',
        '/guard:cf','/Qspectre','/external:W0','/DWINNT=1','/DWIN32_LEAN_AND_MEAN','/DUNICODE','/D_UNICODE',
        '/D_AMD64_','/DAMD64','/D_WIN32_WINNT=0x0A00','/DNTDDI_VERSION=0x0A00000B',
        '/DKMDF_VERSION_MAJOR=1','/DKMDF_VERSION_MINOR=33','/DKMDF_MINIMUM_VERSION_REQUIRED=33')
    foreach ($dir in $inc) { $compile += "/external:I$dir" }
    Invoke-NativeBuild 'compile' $tools[0] ($compile + @('/Fodriver.obj','driver.c'))
    $link = @('/nologo','/kernel','/driver','/filealign:4096','/tsaware:no','/machine:x64','/nodefaultlib','/subsystem:native,10.00',
        '/osversion:10.0','/entry:FxDriverEntry','/release','/dynamicbase','/nxcompat','/guard:cf',
        '/integritycheck','/cetcompat','/incremental:no','/opt:ref,icf','/debug:full','/debugtype:cv,pdata','/manifest:no',
        "/out:$name.sys","/pdb:$name.pdb","/pdbaltpath:$name.pdb",'/map:driver.map','driver.obj',"$name.res")
    Invoke-NativeBuild 'link' $tools[1] ($link + $libs)
    Invoke-NativeBuild 'headers' $tools[1] @('/dump','/nologo','/headers','/loadconfig','/imports',"$name.sys")
} finally {
    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process') }
}
$hdr = Get-Content -LiteralPath "$out\headers.log" -Raw
if ($hdr -notmatch 'Check integrity' -or $hdr -notmatch 'Control Flow Guard') {
    throw 'Missing expected security characteristics in headers.log'
}
foreach ($ext in 'inf','sys','pdb') {
    $file = "$name.$ext"
    if ((Get-Item -LiteralPath "$out\$file").Length -eq 0) { throw "Empty $file" }
    Move-Item -LiteralPath "$out\$file" -Destination $inputs
    $digest = (Get-FileHash -LiteralPath "$inputs\$file" -Algorithm SHA256).Hash
    "$digest  $file" | Add-Content -LiteralPath "$inputs\BuildHashes.sha256" -Encoding Ascii
}
Get-Content -LiteralPath "$inputs\BuildHashes.sha256"

# Usage: .\tools\verify-hid-signature.ps1 -PackageDir C:\Returned -SubmittedDir C:\Submitted -SignTool 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.28000.0\x64\signtool.exe'
# Windows PowerShell 5.1. Check the extracted Microsoft attestation return for Windows 11 x64.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageDir,
    [Parameter(Mandatory)][string]$SubmittedDir,
    [Parameter(Mandatory)][string]$SignTool
)
$ErrorActionPreference = 'Stop'

function Invoke-DriverVerify([string]$File, [string]$Catalog) {
    # Check the embedded signature by default. SDK 28000 rejects /all and /o with /kp.
    $options = @()
    if ($Catalog) { $options = @('/c', $Catalog) }
    & $SignTool verify /kp /v /r Microsoft @options $File
    if ($LASTEXITCODE -eq 2) { throw "SignTool reported warnings (2) for $File ($options)." }
    if ($LASTEXITCODE -ne 0) {
        throw "SignTool failed ($LASTEXITCODE) for $File ($options). Microsoft kernel signing is required. Test certificates are rejected."
    }
}

function Assert-Attestation([string]$File) {
    # After /kp, inspect the signer of this file even if Windows prefers an installed catalog.
    $signature = Get-AuthenticodeSignature -LiteralPath $File
    if ($signature.SignatureType -eq 'Catalog') {
        try { $signer = [Security.Cryptography.X509Certificates.X509Certificate2]::new($File) }
        catch { throw "Cannot read the embedded signer of $File. $($_.Exception.Message)" }
    } else {
        $signer = $signature.SignerCertificate
        if (-not $signer) { throw "Missing signing certificate on $File." }
        if ($signature.Status -ne 'Valid') { throw "Invalid signature on $File ($($signature.Status))." }
    }
    if ($signer.Subject -eq $signer.Issuer -or "$($signer.Subject) $($signer.Issuer)" -match '\bTest') {
        throw "Self-signed or test certificate on $File ($($signer.Subject), issued by $($signer.Issuer))."
    }
    # https://learn.microsoft.com/windows-hardware/drivers/dashboard/code-signing-validate
    $attested = '1.3.6.1.4.1.311.10.3.5.1'
    $eku = $signer.Extensions['2.5.29.37']
    if ($eku.EnhancedKeyUsages.Value -notcontains $attested) {
        throw "Missing Microsoft driver attestation EKU $attested on $File ($($signer.Subject))."
    }
}

if (-not (Test-Path -LiteralPath $PackageDir -PathType Container)) {
    throw "Missing package directory $PackageDir."
}
$cat, $inf, $sys = foreach ($ext in 'cat', 'inf', 'sys') {
    $path = Join-Path $PackageDir "RemotemanHidLab.$ext"
    $item = Get-Item -LiteralPath $path -ErrorAction SilentlyContinue
    if ($item -isnot [IO.FileInfo] -or $item.Length -eq 0) { throw "Missing or empty package file $path." }
    $item.FullName
}

if (-not [IO.Path]::IsPathRooted($SignTool) -or -not (Test-Path -LiteralPath $SignTool -PathType Leaf)) {
    throw 'Supply the full path to the Microsoft Windows SDK signtool.exe.'
}
$tool = Get-Item -LiteralPath $SignTool
if ($tool.Name -ne 'signtool.exe' -or $tool.VersionInfo.OriginalFilename -ne 'signtool.exe') {
    throw "Expected the SDK signtool.exe at $SignTool."
}
$SignTool = $tool.FullName
$sdk = Get-AuthenticodeSignature -LiteralPath $SignTool
if ($sdk.Status -ne 'Valid' -or -not $sdk.SignerCertificate -or
    $sdk.SignerCertificate.Subject -eq $sdk.SignerCertificate.Issuer -or
    $sdk.SignerCertificate.GetNameInfo('SimpleName', $false) -ne 'Microsoft Corporation') {
    throw "Expected a valid Microsoft Corporation signature on $SignTool ($($sdk.Status))."
}

Invoke-DriverVerify $cat
Assert-Attestation $cat
Invoke-DriverVerify $inf $cat
Invoke-DriverVerify $sys $cat
Invoke-DriverVerify $sys
Assert-Attestation $sys
& "$PSScriptRoot\test-hid-membership.ps1" -PackageDir $PackageDir -SubmittedDir $SubmittedDir
Write-Output 'RemotemanHidLab attestation signatures and catalog membership verified. This does not establish WHQL certification or driver loading.'

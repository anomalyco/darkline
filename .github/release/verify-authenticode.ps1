# Checks the Authenticode signatures applied through Azure Artifact Signing.
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string[]]$Folders,
    [string[]]$Extensions = @('.exe')
)
$ErrorActionPreference = 'Stop'

$Extensions = @($Extensions | ForEach-Object { if ($_ -like '.*') { $_ } else { ".$_" } })
$files = @($Folders | ForEach-Object { Get-ChildItem -LiteralPath $_ -File | Where-Object Extension -in $Extensions })
if ($files.Count -eq 0) { throw "No $(($Extensions -join ', ')) files in $($Folders -join ', ')." }
foreach ($file in $files) {
    $signature = Get-AuthenticodeSignature -LiteralPath $file.FullName
    if ($signature.Status -ne 'Valid') {
        throw "$($file.Name) is not validly signed: $($signature.Status) $($signature.StatusMessage)"
    }
    if (-not $signature.TimeStamperCertificate) { throw "$($file.Name) has no RFC 3161 timestamp." }
    Write-Output "ok - $($file.Name) signed by $($signature.SignerCertificate.Subject)"
}

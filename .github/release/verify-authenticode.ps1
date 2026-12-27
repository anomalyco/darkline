# Checks the Authenticode signatures applied through Azure Artifact Signing.
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string[]]$Folders,
    [string[]]$Extensions = @('.exe'),
    [switch]$Recurse,
    [int]$ExpectedCount = 0
)
$ErrorActionPreference = 'Stop'

$Extensions = @($Extensions | ForEach-Object { if ($_ -like '.*') { $_ } else { ".$_" } })
$files = @($Folders | ForEach-Object {
    Get-ChildItem -LiteralPath $_ -File -Recurse:$Recurse | Where-Object Extension -in $Extensions
})
if ($files.Count -eq 0) { throw "No $(($Extensions -join ', ')) files in $($Folders -join ', ')." }
if ($ExpectedCount -gt 0 -and $files.Count -ne $ExpectedCount) {
    throw "Expected $ExpectedCount $(($Extensions -join ', ')) files in $($Folders -join ', '), found $($files.Count)."
}
foreach ($file in $files) {
    $signature = Get-AuthenticodeSignature -LiteralPath $file.FullName
    if ($signature.Status -ne 'Valid') {
        throw "$($file.FullName) is not validly signed: $($signature.Status) $($signature.StatusMessage)"
    }
    if (-not $signature.TimeStamperCertificate) { throw "$($file.FullName) has no RFC 3161 timestamp." }
    Write-Output "ok - $($file.Name) signed by $($signature.SignerCertificate.Subject)"
}

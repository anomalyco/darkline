# Checks a built Windows setup as a user's machine would see it: installs it silently into a folder
# of its own (--dir), checks what it put there (the app, which carries DXC, the CLI at this
# version, the uninstaller, the Apps & features entry), uninstalls it with the entry's own quiet
# command and checks it's gone. scripts/release-windows.sh runs it in CI (CI=true, a runner's
# profile) or when READER_VERIFY_INSTALL=1 asks.
#
#   scripts/verify-windows-release.ps1 -Setup <cli>-setup-<v>-windows-x64.exe -Version 0.1.0 -Name <Name> -Id <BUNDLE_ID> -CliName <cli>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$Setup,
    [Parameter(Mandatory)] [string]$Version,
    [Parameter(Mandatory)] [string]$Name,
    [Parameter(Mandatory)] [string]$Id,
    [Parameter(Mandatory)] [string]$CliName,
    [switch]$RequireSigned
)
$ErrorActionPreference = 'Stop'
# The setup's Apps & features entry (apps/setup/src/register.rs).
$entryKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$Id"
if (Test-Path $entryKey) { throw "$Name is already installed here; refusing to check over it." }
$dir = Join-Path ([IO.Path]::GetTempPath()) ("$CliName-verify-" + [Guid]::NewGuid().ToString('N'))
$app = Join-Path $dir ($Name.ToLowerInvariant() + '-desktop.exe')
$shellDll = Join-Path $dir ($Name.ToLowerInvariant() + '-shell.dll')
$thumbClsid = '{DC09B464-22DA-47F7-8884-12296D309045}'
$prevClsid = '{6A5C85D6-900D-420D-9200-666C1649E55F}'
$thumbKey = "HKCU:\Software\Classes\CLSID\$thumbClsid"
$prevKey = "HKCU:\Software\Classes\CLSID\$prevClsid"
$prevHandlersKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\PreviewHandlers'
$pdfThumbEx = 'HKCU:\Software\Classes\.pdf\ShellEx\{E357FCCD-A995-4576-B01F-234630154E96}'
$pdfPrevEx = 'HKCU:\Software\Classes\.pdf\ShellEx\{8895b1c6-b41f-4c1c-a562-0d564250836f}'
$defaultIconKey = "HKCU:\Software\Classes\$Id.pdf\DefaultIcon"

$p = Start-Process -FilePath $Setup -ArgumentList '--silent', '--dir', "`"$dir`"" -Wait -PassThru
if ($p.ExitCode -ne 0) { throw "The setup exited with $($p.ExitCode)." }
try {
    foreach ($f in @($app, $shellDll, (Join-Path $dir "bin\$CliName.exe"), (Join-Path $dir 'uninstall.exe'))) {
        if (-not (Test-Path $f)) { throw "The setup put no $f." }
    }
    if ($RequireSigned) {
        $verifyAuth = Join-Path $PSScriptRoot '..\.github\release\verify-authenticode.ps1'
        & $verifyAuth -Folders $dir -Extensions @('.exe', '.dll') -Recurse -ExpectedCount 4
    }
    $thumbInproc = (Get-ItemProperty "$thumbKey\InprocServer32").'(default)'
    if ($thumbInproc -ne $shellDll) { throw "Thumbnail InprocServer32 is '$thumbInproc', not '$shellDll'." }
    $prevInproc = (Get-ItemProperty "$prevKey\InprocServer32").'(default)'
    if ($prevInproc -ne $shellDll) { throw "Preview InprocServer32 is '$prevInproc', not '$shellDll'." }
    if ((Get-ItemProperty $prevKey).AppID -ne '{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}') { throw 'Preview handler AppID is missing or wrong.' }
    if ((Get-ItemProperty $pdfThumbEx).'(default)' -ne $thumbClsid) { throw '.pdf thumbnail ShellEx is not registered.' }
    if ((Get-ItemProperty $pdfPrevEx).'(default)' -ne $prevClsid) { throw '.pdf preview ShellEx is not registered.' }
    if (-not (Get-ItemProperty $prevHandlersKey -Name $prevClsid -ErrorAction SilentlyContinue)) { throw 'PreviewHandlers entry is missing.' }
    $expectedIcon = "`"$app`",-2"
    $actualIcon = (Get-ItemProperty $defaultIconKey).'(default)'
    if ($actualIcon -ne $expectedIcon) { throw "DefaultIcon is '$actualIcon', not '$expectedIcon'." }
    # Load and instantiate both COM classes in a short-lived child process matching the DLL's
    # architecture so the DLL is verified to export DllGetClassObject and is cleanly unloaded
    # before uninstall runs. On Windows ARM64, Windows PowerShell 5.1 (powershell.exe) runs
    # under x64 emulation and cannot load an ARM64 InprocServer32 DLL, whereas pwsh.exe is
    # native ARM64.
    $comHost = $null
    $pwsh = Get-Command pwsh.exe -ErrorAction SilentlyContinue
    if ($pwsh) { $comHost = $pwsh.Source } else { $comHost = 'powershell.exe' }
    $comScript = @'
$ErrorActionPreference = 'Stop'
$arch = [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture
try {
    foreach ($g in @('__THUMB__', '__PREV__')) {
        $t = [Type]::GetTypeFromCLSID([Guid]$g, $true)
        $o = [Activator]::CreateInstance($t)
        if ($null -eq $o) { throw "CoCreateInstance returned null for $g" }
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($o)
    }
} catch {
    [Console]::Error.WriteLine("COM check failed (host=$arch): $($_.Exception)")
    exit 1
}
'@
    $comScript = $comScript.Replace('__THUMB__', $thumbClsid).Replace('__PREV__', $prevClsid)
    $comEncoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($comScript))
    $comErr = Join-Path ([IO.Path]::GetTempPath()) ("$CliName-com-err-" + [Guid]::NewGuid().ToString('N') + '.txt')
    try {
        $cp = Start-Process -FilePath $comHost -ArgumentList '-NoProfile', '-STA', '-EncodedCommand', $comEncoded -Wait -PassThru -NoNewWindow -RedirectStandardError $comErr
        if ($cp.ExitCode -ne 0) {
            $detail = if (Test-Path $comErr) { (Get-Content -Raw $comErr).Trim() } else { '' }
            throw "COM instantiation check failed via $comHost with exit code $($cp.ExitCode). $detail"
        }
    } finally {
        Remove-Item -Force -ErrorAction SilentlyContinue $comErr
    }
    # The app carries DXC and unpacks it on first launch (apps/desktop/src/portable.rs).
    if (Test-Path (Join-Path $dir 'dxcompiler.dll')) { throw 'The setup put a dxcompiler.dll beside the app, which carries its own.' }
    $v = (& (Join-Path $dir "bin\$CliName.exe") --version | Out-String).Trim()
    if ($v -ne "$CliName $Version") { throw "The installed CLI says '$v', not '$CliName $Version'." }
    $entry = Get-ItemProperty $entryKey
    if ($entry.DisplayVersion -ne $Version) { throw "Apps & features says version $($entry.DisplayVersion), not $Version." }
    if (Test-Path (Join-Path $dir 'ocr-models')) { throw 'The models came without being asked for.' }
    "installed: $v, the app, the uninstaller, the Apps & features entry"
} finally {
    $quiet = (Get-ItemProperty $entryKey -ErrorAction SilentlyContinue).QuietUninstallString
    if ($quiet) { Start-Process -FilePath cmd.exe -ArgumentList '/d', '/s', '/c', "`"$quiet`"" -Wait -WindowStyle Hidden | Out-Null }
}
# The uninstaller removes its own folder a moment after it exits.
for ($i = 0; $i -lt 50 -and (Test-Path $dir); $i++) { Start-Sleep -Milliseconds 200 }
if (Test-Path $entryKey) { throw 'The Apps & features entry stayed after uninstalling.' }
if (Test-Path $thumbKey) { throw 'The thumbnail CLSID stayed after uninstalling.' }
if (Test-Path $prevKey) { throw 'The preview CLSID stayed after uninstalling.' }
if (Get-ItemProperty $prevHandlersKey -Name $prevClsid -ErrorAction SilentlyContinue) { throw 'The PreviewHandlers entry stayed after uninstalling.' }
if ((Test-Path $pdfThumbEx) -and ((Get-ItemProperty $pdfThumbEx -ErrorAction SilentlyContinue).'(default)' -eq $thumbClsid)) { throw 'The .pdf thumbnail ShellEx stayed after uninstalling.' }
if ((Test-Path $pdfPrevEx) -and ((Get-ItemProperty $pdfPrevEx -ErrorAction SilentlyContinue).'(default)' -eq $prevClsid)) { throw 'The .pdf preview ShellEx stayed after uninstalling.' }
if (Test-Path $dir) { throw "Uninstalling left $dir." }
"uninstalled: nothing left"

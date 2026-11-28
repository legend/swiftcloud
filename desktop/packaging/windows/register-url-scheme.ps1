# Registers SwiftCloud as the handler of swiftcloud:// links for the current user, so the
# browser sign-in ("Continue with SoundCloud") finds its way back to the app. Without it the
# sign-in sheet still takes the pasted swiftcloud://oauth/callback?... link.
#
#   powershell -ExecutionPolicy Bypass -File register-url-scheme.ps1 [-Exe C:\path\swiftcloud.exe]
#
# What it writes (HKCU only, no administrator rights; -Remove undoes it):
#   HKCU\Software\Classes\swiftcloud\shell\open\command  (Default) = "<exe>" "%1"
# The second process this starts forwards the link to the running window over loopback TCP
# (src/signin.rs) and exits.
param(
    [string]$Exe = (Join-Path $PSScriptRoot "swiftcloud.exe"),
    [switch]$Remove
)

$key = "HKCU:\Software\Classes\swiftcloud"

if ($Remove) {
    Remove-Item -Path $key -Recurse -ErrorAction SilentlyContinue
    Write-Host "swiftcloud:// is no longer registered."
    exit 0
}

if (-not (Test-Path $Exe)) {
    Write-Error "Not found: $Exe (pass -Exe with the full path of swiftcloud.exe)"
    exit 1
}
$Exe = (Resolve-Path $Exe).Path

New-Item -Path $key -Force | Out-Null
Set-ItemProperty -Path $key -Name "(Default)" -Value "URL:SwiftCloud sign-in"
New-ItemProperty -Path $key -Name "URL Protocol" -Value "" -Force | Out-Null
New-Item -Path "$key\shell\open\command" -Force | Out-Null
Set-ItemProperty -Path "$key\shell\open\command" -Name "(Default)" -Value "`"$Exe`" `"%1`""
Write-Host "swiftcloud:// links now open $Exe"

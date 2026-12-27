# Starts Soundboard, hidden next to the clock, when you sign in to Windows. Run with -Remove to undo.
param([switch]$Remove)
$link = Join-Path ([Environment]::GetFolderPath('Startup')) 'Soundboard.lnk'
if ($Remove) {
    if (Test-Path $link) { Remove-Item $link }
    "Autostart is off."
    return
}
$app = Split-Path $PSScriptRoot
$s = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
$s.TargetPath = Join-Path $app 'Soundboard.exe'
$s.WorkingDirectory = $app
$s.Arguments = '--minimized'
$s.Save()
"Autostart is on: $link"
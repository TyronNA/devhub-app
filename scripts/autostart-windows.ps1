# Windows, tương đương launch-agent.sh: mở Dev Hub lúc đăng nhập (khoá Run của user, không cần admin).
# Khác launchd: không tự mở lại khi app crash.
# Dùng: powershell -File scripts\autostart-windows.ps1 install [đường\dẫn\devhub.exe] | uninstall | status
param([ValidateSet('install', 'uninstall', 'status')][string]$Action = 'status', [string]$Exe = '')
$ErrorActionPreference = 'Stop'
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'; $name = 'DevHub'
switch ($Action) {
  'install' {
    if (-not $Exe) { $Exe = Join-Path $PSScriptRoot '..\dist\DevHub\devhub.exe' }
    $Exe = (Resolve-Path $Exe).Path
    Set-ItemProperty -Path $key -Name $name -Value "`"$Exe`""
    Write-Output "autostart: $Exe"
  }
  'uninstall' { Remove-ItemProperty -Path $key -Name $name -ErrorAction SilentlyContinue; Write-Output 'autostart: off' }
  'status' { $v = (Get-ItemProperty -Path $key -Name $name -ErrorAction SilentlyContinue).$name; Write-Output ($(if ($v) { "autostart: $v" } else { 'autostart: off' })) }
}

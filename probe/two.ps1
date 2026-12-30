$ErrorActionPreference = 'Continue'
mkdir C:\probe\out -Force | Out-Null
$pw = 'Aa1!' + [guid]::NewGuid().ToString('N').Substring(0, 16)
Write-Host "::add-mask::$pw"
New-LocalUser tester -Password (ConvertTo-SecureString $pw -AsPlainText -Force) | Out-Null
Add-LocalGroupMember Administrators tester
$ts = 'HKLM:\System\CurrentControlSet\Control\Terminal Server'
Set-ItemProperty $ts fDenyTSConnections 0
Set-ItemProperty "$ts\WinStations\RDP-Tcp" UserAuthentication 0
Set-ItemProperty "$ts\WinStations\RDP-Tcp" fDisableCam 0
$pol = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows NT\Terminal Services'
New-Item $pol -Force | Out-Null
Set-ItemProperty $pol fDisableCam 0
Set-ItemProperty $pol MaxMonitors 4
Enable-NetFirewallRule -DisplayGroup 'Remote Desktop'
'AudioEndpointBuilder', 'Audiosrv' | ForEach-Object { Set-Service $_ -StartupType Automatic; Start-Service $_ }
# No first-sign-in questions.
New-Item 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OOBE' -Force | Out-Null
Set-ItemProperty 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OOBE' DisablePrivacyExperience 1
Start-Service TermService
Get-NetTCPConnection -LocalPort 3389 -State Listen | Format-Table

wsl --version
wsl --install Ubuntu-24.04 --web-download --no-launch
wsl -l -v
(Get-Content probe/client.sh -Raw) -replace "`r", '' | Set-Content C:\probe\client.sh -NoNewline
wsl -d Ubuntu-24.04 -u root -- bash -c 'export DEBIAN_FRONTEND=noninteractive; apt-get update -qq && apt-get install -y -qq xvfb freerdp3-x11 x11-xserver-utils >/dev/null; which xfreerdp3 Xvfb xrandr'
$env:PW = $pw; $env:WSLENV = 'PW'
Start-Process wsl -ArgumentList '-d', 'Ubuntu-24.04', '-u', 'root', '--', 'bash', '/mnt/c/probe/client.sh' -RedirectStandardOutput C:\probe\out\client.txt -RedirectStandardError C:\probe\out\client-err.txt -NoNewWindow
$up = $false
foreach ($n in 1..40) { Start-Sleep 3; $q = quser 2>&1 | Out-String; if ($q -match 'tester.*Active') { $up = $true; break } }
$q
Get-Content C:\probe\out\client.txt, C:\probe\out\client-err.txt | Select-Object -Last 60
if (-not $up) { exit 1 }
Start-Sleep 20

Copy-Item probe/inside.ps1 C:\probe\inside.ps1
icacls C:\probe /grant 'tester:(OI)(CI)F' /T /Q
$a = New-ScheduledTaskAction -Execute powershell.exe -Argument '-NoProfile -ExecutionPolicy Bypass -File C:\probe\inside.ps1'
$p = New-ScheduledTaskPrincipal -UserId tester -LogonType Interactive -RunLevel Highest
Register-ScheduledTask probe -Action $a -Principal $p | Out-Null
Start-ScheduledTask probe
foreach ($n in 1..200) { Start-Sleep 3; if (Test-Path C:\probe\out\done.txt) { break } }
Get-Content C:\probe\out\inside.txt
if (-not (Test-Path C:\probe\out\done.txt)) { 'never finished'; exit 1 }

<#
.SYNOPSIS
Installs, upgrades and uninstalls Remu for real, and checks what is left on the
computer after each.

.DESCRIPTION
For a throwaway machine such as a GitHub runner, as an administrator. It writes
to the current user's own Remu settings and to Program Files, so it refuses to
run anywhere it has not been told to.

Everything is silent and has a time limit: a window waiting for an answer is a
failure here, not something to sit through.

.PARAMETER Setup
The installer as it will be published.

.PARAMETER Newer
The same with a higher version, to upgrade to.
#>
[CmdletBinding()]
param(
  [Parameter(Mandatory)][string]$Setup,
  [Parameter(Mandatory)][string]$Version,
  [Parameter(Mandatory)][string]$Newer,
  [Parameter(Mandatory)][string]$NewerVersion,
  [Parameter(Mandatory)][string]$Exe,
  [switch]$ThisMachineMayBeChanged
)
$ErrorActionPreference = 'Stop'
if (-not $env:CI -and -not $ThisMachineMayBeChanged) {
  throw 'This changes the Remu of whoever runs it. On a machine that may be, add -ThisMachineMayBeChanged.'
}

$guid = '{EFB32B52-DBE5-476E-B1E2-B3EFFFC7F793}'
$app = Join-Path $env:ProgramFiles 'Remu'
$mine = Join-Path $env:LOCALAPPDATA 'Programs/Remu'
$config = Join-Path $env:APPDATA 'Remu/Remu/config'
$uninstallKey = "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\${guid}_is1"
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$startMenu = Join-Path $env:ProgramData 'Microsoft/Windows/Start Menu/Programs/Remu.lnk'
$desktop = Join-Path $env:PUBLIC 'Desktop/Remu.lnk'
$logs = Join-Path ([IO.Path]::GetTempPath()) "remu-setup-logs-$PID"
New-Item -ItemType Directory -Force $logs | Out-Null

$script:last = $null

function Step([string]$text) { Write-Host "`n==> $text" -ForegroundColor Blue }

function Check([string]$what, $condition) {
  if ($condition) { Write-Host "    ok  $what"; return }
  if ($script:last -and (Test-Path $script:last)) {
    Write-Host "---- $script:last"
    Get-Content $script:last | Select-Object -Last 150 | Write-Host
  }
  throw "not so: $what"
}

# Runs an installer or uninstaller to its end and returns its exit code.
function Invoke-Setup([string]$file, [string]$name, [string[]]$arguments) {
  $script:last = Join-Path $logs "$name.log"
  $all = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$script:last`"") + $arguments
  $process = Start-Process -FilePath $file -ArgumentList $all -PassThru
  $null = $process.Handle   # or the exit code is lost once it has ended
  if (-not $process.WaitForExit(240000)) {
    Get-Process | Where-Object MainWindowTitle | Format-Table Id, ProcessName, MainWindowTitle | Out-String | Write-Host
    $process.Kill()
    Check "$name ends by itself within four minutes" $false
  }
  $process.ExitCode
}

function Get-Remu {
  Get-Process -Name remu -ErrorAction SilentlyContinue | Where-Object { $_.Path -like '*\Remu\remu.exe' }
}

function Wait-For([string]$what, [int]$seconds, [scriptblock]$test) {
  $until = (Get-Date).AddSeconds($seconds)
  while ((Get-Date) -lt $until) {
    if (& $test) { Write-Host "    ok  $what"; return }
    Start-Sleep -Milliseconds 500
  }
  Check $what (& $test)
}

function Get-Installed([string]$hive = 'HKLM') {
  $key = "${hive}:\$uninstallKey"
  if (Test-Path $key) { Get-ItemProperty $key }
}

function Get-StartEntry { (Get-ItemProperty $runKey -ErrorAction SilentlyContinue).Remu }

function Get-Rules {
  @(Get-NetFirewallApplicationFilter -PolicyStore PersistentStore -ErrorAction SilentlyContinue |
      Where-Object { $_.Program -like '*\Remu\remu.exe' } | Get-NetFirewallRule)
}

function Get-ShortcutId([string]$path) {
  $shell = New-Object -ComObject Shell.Application
  $item = $shell.Namespace((Split-Path $path)).ParseName((Split-Path $path -Leaf))
  $item.ExtendedProperty('System.AppUserModel.ID')
}

function Get-Fingerprint {
  # The settings somebody would miss, and the key the desk's ID belongs to.
  $files = 'settings.json', 'history.json', 'identity.json' | ForEach-Object {
    $path = Join-Path $config $_
    if (Test-Path $path) { "$_ $((Get-FileHash $path).Hash)" } else { "$_ missing" }
  }
  $files -join "`n"
}

# In the Credential Manager, or in Remu's own private file where a session has
# none, as one started over the network does.
function Test-Key {
  $file = Join-Path $config 'secrets.json'
  [bool]((cmdkey /list | Out-String) -match 'identity-key\.dev\.remu\.desk') -or
    ((Test-Path $file) -and (Get-Content -Raw $file) -match 'identity-key')
}

# ------------------------------------------------------------------------------

Step 'Somebody who used the zip before'
Check 'this machine has no Remu yet' (-not (Get-Installed) -and -not (Test-Path $app) -and -not (Get-Remu))
New-Item -ItemType Directory -Force $config | Out-Null
# A relay that is not there and no asking for updates, so that a test never
# turns up as a desk on the public server.
@'
{ "schema": 1, "relayUrl": "ws://127.0.0.1:9", "alias": "Reception PC", "checkForUpdates": false }
'@ | Set-Content -Encoding ascii (Join-Path $config 'settings.json')
@'
[ { "peerId": "987654321", "alias": "Warehouse", "favorite": true, "lastConnectedAt": 0 } ]
'@ | Set-Content -Encoding ascii (Join-Path $config 'history.json')

Step 'Install for everyone, without a question'
$code = Invoke-Setup $Setup 'install' @('/ALLUSERS', '/MERGETASKS="desktopicon"')
Check "exit code 0 (it was $code)" ($code -eq 0)
Check 'remu.exe is the one that was built' `
  ((Get-FileHash "$app/remu.exe").Hash -eq (Get-FileHash $Exe).Hash)
Check 'it says for whom it was installed' ((Get-Content -Raw "$app/installed-by-setup") -eq 'all-users')
Check 'the licences are beside it' ((Test-Path "$app/LICENSE-MIT") -and (Test-Path "$app/THIRD-PARTY-NOTICES.md"))
Check 'its file properties carry the version' ((Get-Item "$app/remu.exe").VersionInfo.ProductVersion -eq $Version)
$says = & "$app/remu.exe" --version | Out-String
Check "remu.exe --version says so (it said '$($says.Trim())')" ($says.Trim() -eq "Remu $Version")
foreach ($link in $startMenu, $desktop) {
  Check "$link starts it" `
    ((New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath -eq "$app\remu.exe")
  $id = Get-ShortcutId $link
  Check "and carries the ID notifications need (it is '$id')" ($id -eq 'dev.remu.desk')
}
$rules = Get-Rules
Check "one firewall rule (there are $($rules.Count))" ($rules.Count -eq 1)
Check 'which lets UDP in on every kind of network' `
  ($rules[0].Enabled -eq 'True' -and $rules[0].Action -eq 'Allow' -and $rules[0].Direction -eq 'Inbound' `
    -and $rules[0].Profile -eq 'Any' -and ($rules[0] | Get-NetFirewallPortFilter).Protocol -eq 'UDP')
$entry = Get-Installed
Check 'it is listed in Installed apps' ($entry.DisplayName -eq 'Remu' -and $entry.DisplayVersion -eq $Version)
Check 'with an icon, a publisher and a way out' `
  ($entry.DisplayIcon -like '*remu.exe' -and $entry.Publisher -and (Test-Path $entry.UninstallString.Trim('"')))
Check 'it starts at sign-in, by the entry Remu itself would write' ((Get-StartEntry) -eq "`"$app\remu.exe`"")
Check 'nothing was opened' (-not (Get-Remu))

Step 'Open it, with the settings from before'
$out = Join-Path $logs 'remu.log'
$script:last = $out
$remu = Start-Process "$app/remu.exe" -PassThru -RedirectStandardOutput $out -RedirectStandardError "$out.err"
Wait-For 'it runs and holds the lock' 60 { Test-Path (Join-Path $config 'remu.running') }
Start-Sleep -Seconds 10
$remu.Refresh()
if ($remu.HasExited) { Get-Content "$out.err" -ErrorAction SilentlyContinue | Write-Host }
Check 'it is still running after ten seconds' (-not $remu.HasExited)
Check 'the settings from the zip are the ones it uses' `
  ((Get-Content -Raw (Join-Path $config 'settings.json')) -match 'Reception PC')
Check 'it made the key its ID belongs to' ((Test-Path (Join-Path $config 'identity.json')) -and (Test-Key))
$before = Get-Fingerprint
# Changed by the user after installing; an upgrade must not change it back.
Remove-ItemProperty $runKey -Name Remu
Remove-Item $desktop

Step 'Upgrade it while it is running'
$code = Invoke-Setup $Newer 'upgrade' @()
Check "exit code 0 (it was $code)" ($code -eq 0)
$remu.Refresh()
Check 'the running copy is gone' $remu.HasExited
$text = Get-Content -Raw $script:last
Check 'because it was asked, not killed' ($text -match '--quit: 10')
Check 'the new version is the one installed' ((Get-Installed).DisplayVersion -eq $NewerVersion)
Wait-For 'it is open again' 60 { (Get-Remu | Measure-Object).Count -eq 1 }
Check 'as another process' ((Get-Remu).Id -ne $remu.Id)
Check 'the ID, the saved desks and the settings are untouched' ((Get-Fingerprint) -eq $before)
Check 'still one firewall rule' ((Get-Rules).Count -eq 1)
Check 'starting at sign-in is still off, as the user left it' (-not (Get-StartEntry))
Check 'the desktop shortcut the user deleted did not come back' (-not (Test-Path $desktop))

Step 'An older version over a newer one'
$running = (Get-Remu).Id
$code = Invoke-Setup $Setup 'downgrade' @()
Check "is refused with exit code 1 (it was $code)" ($code -eq 1)
Check 'and changes nothing' ((Get-Installed).DisplayVersion -eq $NewerVersion -and (Get-Remu).Id -eq $running)
$code = Invoke-Setup $Setup 'forced-downgrade' @('/FORCEDOWNGRADE')
Check "unless forced (exit code $code)" ($code -eq 0 -and (Get-Installed).DisplayVersion -eq $Version)
Check 'the ID, the saved desks and the settings are untouched' ((Get-Fingerprint) -eq $before)
Wait-For 'it is open again' 60 { (Get-Remu | Measure-Object).Count -eq 1 }

Step 'Uninstall it while it is running'
# On again, to see that it is taken away.
& "$app/remu.exe" --start-at-sign-in on | Out-Host
Wait-For 'it starts at sign-in again' 20 { Get-StartEntry }
$uninstaller = (Get-Installed).UninstallString.Trim('"')
$code = Invoke-Setup $uninstaller 'uninstall' @()
Check "exit code 0 (it was $code)" ($code -eq 0)
# The uninstaller ends a moment after its own file can be deleted.
Wait-For 'the folder is gone' 30 { -not (Test-Path $app) }
Check 'no copy is running' (-not (Get-Remu))
Check 'the shortcuts are gone' (-not (Test-Path $startMenu) -and -not (Test-Path $desktop))
Check 'the firewall rule is gone' ((Get-Rules).Count -eq 0)
Check 'it is no longer in Installed apps' (-not (Get-Installed))
Check 'nothing starts at sign-in' (-not (Get-StartEntry))
Check 'the settings are kept, as nobody said otherwise' ((Get-Fingerprint) -eq $before -and (Test-Key))

Step 'For one user, and gone without a trace'
$code = Invoke-Setup $Setup 'install-user' @('/CURRENTUSER', '/MERGETASKS="!startup"')
Check "exit code 0 (it was $code)" ($code -eq 0)
Check 'it is in the user''s own folder' ((Test-Path "$mine/remu.exe") -and -not (Test-Path $app))
Check 'and says so' ((Get-Content -Raw "$mine/installed-by-setup") -eq 'current-user')
Check 'it is listed for this user alone' ((Get-Installed 'HKCU') -and -not (Get-Installed))
Check 'no firewall rule was made' ((Get-Rules).Count -eq 0)
Check 'it does not start at sign-in' (-not (Get-StartEntry))
$uninstaller = (Get-Installed 'HKCU').UninstallString.Trim('"')
$code = Invoke-Setup $uninstaller 'uninstall-user' @('/REMOVESETTINGS')
Check "exit code 0 (it was $code)" ($code -eq 0)
Wait-For 'the folder is gone' 30 { -not (Test-Path $mine) }
Check 'it is no longer listed' (-not (Get-Installed 'HKCU'))
Check 'the settings are gone' (-not (Test-Path $config))
Check 'and so is the key' (-not (Test-Key))

Write-Host "`nThe installer does what it should." -ForegroundColor Green

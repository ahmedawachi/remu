Start-Process powershell.exe -ArgumentList '-NoProfile -STA -ExecutionPolicy Bypass -File C:\probe\form.ps1' -WindowStyle Hidden
$player = New-Object Media.SoundPlayer 'C:\probe\a4.wav'; $player.PlayLooping()
$env:NO_COLOR = '1'; $env:PROBE_PASSWORD = 'C:\probe\password.txt'; $env:PROBE_OUT = 'C:\probe\out'
Start-Sleep 5
cmd /c "C:\probe\test-probe_net.exe the_computer_that_is_called --ignored --nocapture > C:\probe\out\called.txt 2>&1"
Start-Sleep 1
'x' | Out-File C:\probe\out\call-done.txt

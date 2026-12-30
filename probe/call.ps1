quser
$pw = [guid]::NewGuid().ToString('N'); Write-Host "::add-mask::$pw"
Set-Content C:\probe\password.txt $pw -NoNewline
Copy-Item probe\form.ps1, probe\call-inside.ps1 C:\probe\
icacls C:\probe /grant 'tester:(OI)(CI)F' /T /Q | Out-Null
$a = New-ScheduledTaskAction -Execute powershell.exe -Argument '-NoProfile -ExecutionPolicy Bypass -File C:\probe\call-inside.ps1'
$p = New-ScheduledTaskPrincipal -UserId tester -LogonType Interactive -RunLevel Highest
Register-ScheduledTask call -Action $a -Principal $p | Out-Null
Start-ScheduledTask call
foreach ($n in 1..60) { Start-Sleep 1; if (Test-Path C:\probe\out\id.txt) { break } }
Start-Sleep 1
$rsa = [Security.Cryptography.RSA]::Create(); $rsa.ImportFromPem((Get-Content probe\call.pub.pem -Raw))
$plain = [Text.Encoding]::ASCII.GetBytes("$((Get-Content C:\probe\out\id.txt -Raw).Trim() -replace '\D','') $pw")
mkdir C:\probe\call | Out-Null
[IO.File]::WriteAllBytes('C:\probe\call\call.bin', $rsa.Encrypt($plain, [Security.Cryptography.RSAEncryptionPadding]::OaepSHA1))

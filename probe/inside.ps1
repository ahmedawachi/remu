$out = 'C:\probe\out\inside.txt'
function run($title, $exe, [string[]]$rest) {
  "`n===== $title" | Out-File $out -Append -Encoding utf8
  $o = "C:\probe\out\last.txt"
  cmd /c "C:\probe\$exe.exe $($rest -join ' ') > $o 2>&1"
  $code = $LASTEXITCODE
  Get-Content $o -Encoding UTF8 | Out-File $out -Append -Encoding utf8
  "----- exit $code" | Out-File $out -Append -Encoding utf8
}
function shoot($name) {
  $v = [Windows.Forms.SystemInformation]::VirtualScreen
  $b = New-Object Drawing.Bitmap $v.Width, $v.Height
  [Drawing.Graphics]::FromImage($b).CopyFromScreen($v.Location, [Drawing.Point]::Empty, $v.Size)
  $b.Save("C:\probe\out\$name.png")
}
$env:NO_COLOR = '1'
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type 'using System.Runtime.InteropServices; public class D { [DllImport("user32.dll")] public static extern bool SetProcessDPIAware(); }'
[D]::SetProcessDPIAware() | Out-Null
[Windows.Forms.Screen]::AllScreens | Format-List DeviceName, Primary, Bounds | Out-File $out -Append -Encoding utf8
Get-CimInstance Win32_SoundDevice | Format-List Name, Status | Out-File $out -Append -Encoding utf8
shoot 'desktop'
$one = @('--nocapture', '--test-threads=1')
run 'pointer corners' 'lib-remu_desk' (@('displays', '--ignored') + $one)
run 'capture' 'lib-remu_capture' (@('--ignored') + $one)
run 'two monitors, a real session' 'test-probe_two' $one
$n = Start-Process C:\probe\lib-remu_notify.exe -ArgumentList 'hardware_shows', '--ignored', '--nocapture' -PassThru -WindowStyle Hidden
Start-Sleep 3
shoot 'notification'
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null
try {
  $h = [Windows.UI.Notifications.ToastNotificationManager]::History.GetHistory('dev.remu.desk')
  "`n===== notifications Windows holds from Remu: $($h.Count)" | Out-File $out -Append -Encoding utf8
  $h | ForEach-Object { $_.Content.GetXml() } | Out-File $out -Append -Encoding utf8
} catch { "history: $_" | Out-File $out -Append -Encoding utf8 }
Add-Type 'using System; using System.Runtime.InteropServices; public class K { [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, UIntPtr e); }'
[K]::keybd_event(0x5B, 0, 0, [UIntPtr]::Zero); [K]::keybd_event(0x4E, 0, 0, [UIntPtr]::Zero)
[K]::keybd_event(0x4E, 0, 2, [UIntPtr]::Zero); [K]::keybd_event(0x5B, 0, 2, [UIntPtr]::Zero)
Start-Sleep 3
shoot 'notification-centre'
[K]::keybd_event(0x1B, 0, 0, [UIntPtr]::Zero); [K]::keybd_event(0x1B, 0, 2, [UIntPtr]::Zero)
$n.WaitForExit()
run 'chime' 'lib-remu_notify' (@('hardware_plays', '--ignored') + $one)

# A second of A4, over and over.
$rate = 48000; $ms = New-Object IO.MemoryStream; $w = New-Object IO.BinaryWriter $ms
$w.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $w.Write([int](36 + $rate * 2)); $w.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt '))
$w.Write([int]16); $w.Write([int16]1); $w.Write([int16]1); $w.Write([int]$rate); $w.Write([int]($rate * 2)); $w.Write([int16]2); $w.Write([int16]16)
$w.Write([Text.Encoding]::ASCII.GetBytes('data')); $w.Write([int]($rate * 2))
for ($i = 0; $i -lt $rate; $i++) { $w.Write([int16](8000 * [Math]::Sin(2 * [Math]::PI * 440 * $i / $rate))) }
[IO.File]::WriteAllBytes('C:\probe\a4.wav', $ms.ToArray())
$player = New-Object Media.SoundPlayer 'C:\probe\a4.wav'
$player.PlayLooping(); Start-Sleep 1
run 'sound of this computer' 'test-probe_sound' $one
$player.Stop()
run 'clipboard' 'lib-remu_clipboard' (@('--ignored') + $one)

$env:REMU_CONFIG_DIR = 'C:\probe\config'
$app = Start-Process C:\probe\bin-remu.exe -PassThru -RedirectStandardError C:\probe\out\app.txt
Start-Sleep 25
shoot 'app'
"app exited: $($app.HasExited) $($app.ExitCode)" | Out-File $out -Append -Encoding utf8
if (-not $app.HasExited) { $app.Kill() }
'x' | Out-File C:\probe\out\done.txt

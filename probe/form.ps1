Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type 'using System.Runtime.InteropServices; public class D { [DllImport("user32.dll")] public static extern bool SetProcessDPIAware(); }'
[D]::SetProcessDPIAware() | Out-Null
$boxes = @(); $n = 0; $log = 'C:\probe\out\typed.txt'; $script:was = ''
foreach ($s in [Windows.Forms.Screen]::AllScreens) {
  $f = New-Object Windows.Forms.Form
  $f.Text = "monitor $($s.DeviceName) $($s.Bounds)"; $f.StartPosition = 'Manual'; $f.Bounds = $s.WorkingArea
  $t = New-Object Windows.Forms.TextBox
  $t.Multiline = $true; $t.Dock = 'Fill'; $t.Font = New-Object Drawing.Font 'Segoe UI', 22; $t.Tag = $s.DeviceName
  $t.add_KeyDown({ if ($_.Control -and $_.KeyCode -eq 'A') { $this.SelectAll(); $_.SuppressKeyPress = $true } })
  $f.Controls.Add($t); $f.Show(); $boxes += $t
}
$timer = New-Object Windows.Forms.Timer; $timer.Interval = 250
$timer.add_Tick({
  $c = try { if ([Windows.Forms.Clipboard]::ContainsFileDropList()) { 'FILES ' + (([Windows.Forms.Clipboard]::GetFileDropList() | ForEach-Object { "$_ $((Get-Item $_).Length)" }) -join '; ') }
    elseif ([Windows.Forms.Clipboard]::ContainsImage()) { $i = [Windows.Forms.Clipboard]::GetImage(); "PICTURE $($i.Width)x$($i.Height)" }
    elseif ([Windows.Forms.Clipboard]::ContainsText()) { 'TEXT ' + [Windows.Forms.Clipboard]::GetText() } else { 'nothing' } } catch { "busy" }
  $now = (($boxes | ForEach-Object { "$($_.Tag) <$($_.Text)>" }) + "clipboard $c") -join "`n"
  if ($now -ne $script:was) { $script:was = $now; "--- $(Get-Date -Format HH:mm:ss.fff)`n$now" | Out-File $log -Append -Encoding utf8 }
})
$timer.Start()
[Windows.Forms.Application]::Run($boxes[0].FindForm())

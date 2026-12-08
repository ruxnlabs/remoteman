# Driving the viewer (remoteman-app.exe) in tests with nobody at the keyboard. Its window is GPUI's,
# which has no UI Automation: it drives itself through remoteman-ui's `drive`
# (crates/remoteman-ui/src/drive.rs) when REMOTEMAN_UI_DRIVE names a file, which this sets. A
# session is the engine's own window over the app's client area (drawn with Direct2D, as the old
# program's), put in each state by the engine's walk steps. Dot-source it, set $global:UiPid, then:
#   Ui-Wait NAME [SECONDS]   wait until words or a control of that name are on the window
#   Ui-Gone NAME [SECONDS]   wait until they aren't
#   Ui-Invoke NAME           press a button (a page in the sidebar, a menu, `MENU: ITEM` too)
#   Ui-Toggle NAME           flip a switch
#   Ui-Type NAME TEXT        put TEXT in a field
#   Ui-State                 what the window shows, as lines
#   Ui-Topmost / Ui-Rect     keep the window over the others / its frame on screen
#   Ui-Shot FILE             the window as it is on screen (the engine's pane and the frost included)
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices; using System.Text; using System.Collections.Generic;
public class ViewUi {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int size);
  public static List<IntPtr> WindowsOf(uint pid, string cls) {
    var found = new List<IntPtr>();
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); var sb = new StringBuilder(256); GetClassName(h, sb, 256);
      if (p == pid && sb.ToString() == cls) found.Add(h); return true; }, IntPtr.Zero);
    return found;
  }
}
'@
[ViewUi]::SetProcessDPIAware() | Out-Null
if (-not $global:UiLog) { $global:UiLog = "C:\rm\shots-viewer\ui.log" }
$env:REMOTEMAN_UI_DRIVE = Join-Path $env:TEMP "remoteman-viewer-drive"
function Ui-Say([string]$line) { Add-Content $global:UiLog ("{0} {1}" -f (Get-Date -Format "HH:mm:ss.fff"), $line) }

# The app's window (GPUI's class), and full screen's (the engine's).
function Ui-Hwnd { $h = [ViewUi]::WindowsOf([uint32]$global:UiPid, "Zed::Window") | Select-Object -First 1; if ($h) { $h } else { [IntPtr]::Zero } }
function Ui-Full { $h = [ViewUi]::WindowsOf([uint32]$global:UiPid, "remoteman-engine-full") | Where-Object { [ViewUi]::IsWindowVisible($_) } | Select-Object -First 1; if ($h) { $h } else { $null } }
function Ui-State {
  $f = "$env:REMOTEMAN_UI_DRIVE.$global:UiPid.state"
  if (Test-Path $f) { @(Get-Content $f -ErrorAction SilentlyContinue) } else { @() }
}
function Ui-Find([string]$name) {
  $state = Ui-State
  foreach ($line in @("button: $name", "text: $name", "button (off): $name")) { if ($state -contains $line) { return $line } }
  foreach ($line in $state) { if ($line -like "switch: $name = *" -or $line -like "switch (off): $name = *" -or $line -like "field: $name = *" -or $line -like "text: choice: $name = *") { return $line } }
  $null
}
function Ui-Wait([string]$name, [int]$seconds = 10) {
  for ($i = 0; $i -lt $seconds * 5; $i++) { $e = Ui-Find $name; if ($e) { return $e }; Start-Sleep -Milliseconds 200 }
  Ui-Say "not found: $name"; $null
}
function Ui-Gone([string]$name, [int]$seconds = 10) {
  for ($i = 0; $i -lt $seconds * 5; $i++) { if (-not (Ui-Find $name)) { return $true }; Start-Sleep -Milliseconds 200 }
  Ui-Say "still there: $name"; $false
}
function Ui-Invoke([string]$name) {
  for ($i = 0; $i -lt 25; $i++) {
    if ((Ui-State) -contains "button: $name") { Add-Content "$env:REMOTEMAN_UI_DRIVE.$global:UiPid" "press $name"; Ui-Say "pressed: $name"; Start-Sleep -Milliseconds 700; return $true }
    Start-Sleep -Milliseconds 200
  }
  Ui-Say "can't press: $name"; $false
}
function Ui-Toggle([string]$name) {
  for ($i = 0; $i -lt 25; $i++) {
    if ((Ui-State) | Where-Object { $_ -like "switch: $name = *" }) { Add-Content "$env:REMOTEMAN_UI_DRIVE.$global:UiPid" "press $name"; Ui-Say "flipped: $name"; Start-Sleep -Milliseconds 700; return $true }
    Start-Sleep -Milliseconds 200
  }
  Ui-Say "can't flip: $name"; $false
}
function Ui-Type([string]$name, [string]$text) { Add-Content "$env:REMOTEMAN_UI_DRIVE.$global:UiPid" "set $name = $text"; Ui-Say "typed into $name"; Start-Sleep -Milliseconds 500 }
function Ui-Topmost { $h = Ui-Hwnd; [ViewUi]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, 0x0001 -bor 0x0002 -bor 0x0010) | Out-Null }
function Ui-Rect([IntPtr]$h = (Ui-Hwnd)) { $r = New-Object ViewUi+RECT; [ViewUi]::DwmGetWindowAttribute($h, 9, [ref]$r, 16) | Out-Null; $r }
function Ui-Shot([string]$file) {
  $h = Ui-Full; if (-not $h) { $h = Ui-Hwnd }
  $r = Ui-Rect $h
  $image = New-Object System.Drawing.Bitmap ($r.Right - $r.Left), ($r.Bottom - $r.Top)
  $g = [System.Drawing.Graphics]::FromImage($image)
  $g.CopyFromScreen($r.Left, $r.Top, 0, 0, $image.Size)
  $image.Save($file, [System.Drawing.Imaging.ImageFormat]::Png)
  $g.Dispose(); $image.Dispose()
  Ui-Say "shot: $file"
}
function Ui-Close {
  $h = Ui-Hwnd
  if ($h -ne [IntPtr]::Zero) { [ViewUi]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null; Ui-Say "asked the window to close"; Start-Sleep -Milliseconds 1000 }
}

# Driving Remoteman Host (remoteman-host-app.exe) in tests with nobody at the keyboard, against
# test\fakehost.ps1. Its window is GPUI's, which has no UI Automation: it drives itself through
# remoteman-ui's `drive` (crates/remoteman-ui/src/drive.rs) when REMOTEMAN_UI_DRIVE names a file,
# which this sets. The icon's menu and the file dialog are Windows' own, reached through UI
# Automation. Dot-source it, then:
#   $global:UiPid = (Start-Process -PassThru remoteman-host-app.exe -ArgumentList '--port 7899').Id
#   Ui-Wait NAME [SECONDS]      wait until words or a control of that name are on the window (shown)
#   Ui-Gone NAME [SECONDS]      wait until they aren't
#   Ui-Invoke NAME              press a button (a page in the sidebar is one too)
#   Ui-Toggle NAME              flip a switch
#   Ui-IsOn NAME                a switch's state
#   Ui-Window                   the window's handle while it is on screen, else nothing
#   Ui-Front / Ui-Place X Y     bring the window forward / put it there
#   Ui-Shot FILE                the window as a PNG (as it draws itself)
#   Ui-ShotRect L T W H FILE    that part of the screen as a PNG (the icon's menu, notifications)
#   Ui-Dialog TITLE             a window of the app's with that title (the file dialog), for UI Automation
#   Tray-Menu / Tray-Click      the icon's menu as a right click opens it / a click on the icon
#   Fake-Say WORDS              tell the fake host something (as a device would make happen)
# Everything is scoped to the app's process.
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices; using System.Text; using System.Collections.Generic;
public class HostUi {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, uint data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int size);
  public static List<IntPtr> WindowsOf(uint pid, string title) {
    var found = new List<IntPtr>();
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); var sb = new StringBuilder(256); GetWindowText(h, sb, 256);
      if (p == pid && (title == null || sb.ToString() == title)) found.Add(h); return true; }, IntPtr.Zero);
    return found;
  }
  public static string Foreground() { var sb = new StringBuilder(256); GetWindowText(GetForegroundWindow(), sb, 256); return sb.ToString(); }
}
'@
[HostUi]::SetProcessDPIAware() | Out-Null
$global:UiRoot = [System.Windows.Automation.AutomationElement]::RootElement
if (-not $global:UiLog) { $global:UiLog = "C:\rm\shots-host\ui.log" }
if (-not $global:UiPort) { $global:UiPort = 7899 }
# The window's commands go to DRIVE.PID, and what it shows is in DRIVE.PID.state.
$env:REMOTEMAN_UI_DRIVE = Join-Path $env:TEMP "remoteman-ui-drive"
function Ui-Say([string]$line) { Add-Content $global:UiLog ("{0} {1}" -f (Get-Date -Format "HH:mm:ss.fff"), $line) }

# The app's window (GPUI's), shown or not.
function Ui-Hwnd { $h = [HostUi]::WindowsOf([uint32]$global:UiPid, "Remoteman Host") | Select-Object -First 1; if ($h) { $h } else { [IntPtr]::Zero } }
function Ui-Window { $h = Ui-Hwnd; if ($h -ne [IntPtr]::Zero -and [HostUi]::IsWindowVisible($h)) { $h } else { $null } }
# What the window shows now: "text: ...", "button: ...", "switch: NAME = on" lines; nothing while
# it is hidden (as UI Automation showed nothing of a closed window).
function Ui-State {
  if (-not (Ui-Window)) { return @() }
  $f = "$env:REMOTEMAN_UI_DRIVE.$global:UiPid.state"
  if (Test-Path $f) { @(Get-Content $f -ErrorAction SilentlyContinue) } else { @() }
}
function Ui-Find([string]$name) {
  $state = Ui-State
  foreach ($line in @("button: $name", "text: $name", "button (off): $name")) { if ($state -contains $line) { return $line } }
  foreach ($line in $state) { if ($line -like "switch: $name = *" -or $line -like "switch (off): $name = *" -or $line -like "field: $name = *") { return $line } }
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
function Ui-Press([string]$name, [string]$what) {
  Add-Content "$env:REMOTEMAN_UI_DRIVE.$global:UiPid" "press $name"
  Ui-Say "${what}: $name"; Start-Sleep -Milliseconds 700
}
function Ui-Invoke([string]$name) {
  for ($i = 0; $i -lt 25; $i++) {
    if ((Ui-State) -contains "button: $name") { Ui-Press $name "pressed"; return }
    Start-Sleep -Milliseconds 200
  }
  Ui-Say "can't press: $name"
}
function Ui-Toggle([string]$name) {
  for ($i = 0; $i -lt 25; $i++) {
    if ((Ui-State) | Where-Object { $_ -like "switch: $name = *" }) { Ui-Press $name "toggled"; return }
    Start-Sleep -Milliseconds 200
  }
  Ui-Say "can't toggle: $name"
}
function Ui-IsOn([string]$name) {
  for ($i = 0; $i -lt 25; $i++) {
    $line = (Ui-State) | Where-Object { $_ -like "switch: $name = *" -or $_ -like "switch (off): $name = *" } | Select-Object -First 1
    if ($line -like "*= on") { return $true }
    if ($line -like "*= off") { return $false }
    Start-Sleep -Milliseconds 200
  }
  Ui-Say "no switch: $name"; $null
}
# Put TEXT into the field of that name, as typing it would.
function Ui-Type([string]$name, [string]$text) { Add-Content "$env:REMOTEMAN_UI_DRIVE.$global:UiPid" "set $name = $text"; Ui-Say "typed into $name"; Start-Sleep -Milliseconds 500 }
function Ui-Front {
  $h = Ui-Hwnd
  # An Alt tap lets this process hand the foreground over.
  [HostUi]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [HostUi]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
  [HostUi]::SetForegroundWindow($h) | Out-Null
  Start-Sleep -Milliseconds 500
}
function Ui-Place([int]$x, [int]$y) { [HostUi]::SetWindowPos((Ui-Hwnd), [IntPtr]::Zero, $x, $y, 0, 0, 0x0001 -bor 0x0004) | Out-Null; Start-Sleep -Milliseconds 300 }
function Ui-Rect { $r = New-Object HostUi+RECT; [HostUi]::DwmGetWindowAttribute((Ui-Hwnd), 9, [ref]$r, 16) | Out-Null; $r }
function Ui-ShotRect([int]$left, [int]$top, [int]$width, [int]$height, [string]$file) {
  $image = New-Object System.Drawing.Bitmap $width, $height
  $g = [System.Drawing.Graphics]::FromImage($image)
  $g.CopyFromScreen($left, $top, 0, 0, $image.Size)
  $image.Save($file, [System.Drawing.Imaging.ImageFormat]::Png)
  $g.Dispose(); $image.Dispose()
  Ui-Say "shot: $file"
}
# The window alone, as it draws itself (PrintWindow, PW_RENDERFULLCONTENT), whatever is over it,
# cut to its visible frame (DWM's bounds, without the invisible resize border).
function Ui-Shot([string]$file) {
  $h = Ui-Hwnd
  $r = Ui-Rect
  $wr = New-Object HostUi+RECT; [HostUi]::GetWindowRect($h, [ref]$wr) | Out-Null
  $full = New-Object System.Drawing.Bitmap ($wr.Right - $wr.Left), ($wr.Bottom - $wr.Top)
  $g = [System.Drawing.Graphics]::FromImage($full)
  $hdc = $g.GetHdc(); [HostUi]::PrintWindow($h, $hdc, 2) | Out-Null; $g.ReleaseHdc($hdc); $g.Dispose()
  $cut = New-Object System.Drawing.Rectangle ($r.Left - $wr.Left), ($r.Top - $wr.Top), ($r.Right - $r.Left), ($r.Bottom - $r.Top)
  $image = $full.Clone($cut, $full.PixelFormat)
  $image.Save($file, [System.Drawing.Imaging.ImageFormat]::Png)
  $image.Dispose(); $full.Dispose()
  Ui-Say "shot: $file"
}
function Ui-Close {
  # WM_CLOSE, as the window's X sends.
  $h = Ui-Hwnd
  if ($h -ne [IntPtr]::Zero) { [HostUi]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null; Ui-Say "asked the window to close"; Start-Sleep -Milliseconds 1000 }
}

# Windows' own windows of the app (the icon's menu, the file dialog), through UI Automation.
function Ui-Tops {
  $c = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ProcessIdProperty, $global:UiPid)
  $UiRoot.FindAll([System.Windows.Automation.TreeScope]::Children, $c)
}
function Ui-Dialog([string]$title, [int]$seconds = 10) {
  $c = New-Object System.Windows.Automation.AndCondition(
    (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::Window)),
    (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, $title)))
  for ($i = 0; $i -lt $seconds * 5; $i++) {
    foreach ($h in [HostUi]::WindowsOf([uint32]$global:UiPid, $title)) {
      if ([HostUi]::IsWindowVisible($h)) { return [System.Windows.Automation.AutomationElement]::FromHandle($h) }
    }
    # UI Automation shows a dialog under the window it belongs to.
    foreach ($t in Ui-Tops) { $e = $t.FindFirst([System.Windows.Automation.TreeScope]::Subtree, $c); if ($e) { return $e } }
    Start-Sleep -Milliseconds 200
  }
  Ui-Say "no window: $title"; $null
}
function Tray-Menu([int]$x = 1700, [int]$y = 1000) {
  # The icon answers on a hidden window of the app's called "windows-notifyicon" (version 4: the
  # event in lParam's low word, the anchor in wParam).
  $h = [HostUi]::WindowsOf([uint32]$global:UiPid, "windows-notifyicon") | Select-Object -First 1
  if (-not $h) { Ui-Say "no notification icon window"; return }
  # The icon's menu always ends with Quit (the window's own system menu has no such item).
  $c = New-Object System.Windows.Automation.AndCondition(
    (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::MenuItem)),
    (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, "Quit remoteman")))
  for ($try = 0; $try -lt 3; $try++) {
    [HostUi]::PostMessage($h, 0x401, [IntPtr](($y -shl 16) -bor $x), [IntPtr]((1 -shl 16) -bor 0x7B)) | Out-Null
    Ui-Say "tray: context menu asked for"
    for ($i = 0; $i -lt 10; $i++) {
      Start-Sleep -Milliseconds 300
      foreach ($t in Ui-Tops) { if ($t.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $c)) { Start-Sleep -Milliseconds 300; return } }
    }
  }
  Ui-Say "tray: no menu came"
}
function Tray-Click {
  $h = [HostUi]::WindowsOf([uint32]$global:UiPid, "windows-notifyicon") | Select-Object -First 1
  [HostUi]::PostMessage($h, 0x401, [IntPtr]::Zero, [IntPtr]((1 -shl 16) -bor 0x400)) | Out-Null
  Ui-Say "tray: clicked"; Start-Sleep -Milliseconds 900
}
function Fake-Say([string]$words) {
  $pipe = New-Object System.IO.Pipes.NamedPipeClientStream(".", "remoteman-host-$global:UiPort", [System.IO.Pipes.PipeDirection]::InOut)
  $pipe.Connect(3000)
  $b = [System.Text.Encoding]::UTF8.GetBytes("$words`n"); $pipe.Write($b, 0, $b.Length); $pipe.Flush()
  $r = New-Object System.IO.StreamReader($pipe); $said = $r.ReadToEnd().Trim(); $pipe.Dispose()
  Ui-Say "fake host told: $words -> $said"; $said
}

# Driving the installer's pages in tests with nobody at the keyboard, always with --dry-run. The
# pages are GPUI's, which has no UI Automation: they drive themselves through remoteman-ui's
# `drive` (crates/remoteman-ui/src/drive.rs) when REMOTEMAN_UI_DRIVE names a file, which this sets.
# Dot-source it, then:
#   $global:SetupPid = (Start-Setup '--dry-run --theme dark').Id   the starter; the pages are its grandchild
#   Ui-Wait NAME [SECONDS]      wait until text or a button of that name is on screen (the pages' own)
#   Ui-Invoke NAME              press the button
#   Ui-Shot FILE                the window as a PNG (what is on screen there)
#   Ui-Close                    ask the window to close, as its X button does
#   Ui-Modules                  the DLLs the pages' process has loaded, with their paths
# Everything is scoped to the pages' process (the one started with --ui).
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public class SetupUi {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int size);
}
'@
[SetupUi]::SetProcessDPIAware() | Out-Null
if (-not $global:UiLog) { $global:UiLog = "C:\rm\shots-setup\walk.log" }
# The pages' commands go to DRIVE.PID, and what they show is in DRIVE.PID.state.
$env:REMOTEMAN_UI_DRIVE = Join-Path $env:TEMP "remoteman-ui-drive"
function Ui-Say([string]$line) { Add-Content $global:UiLog ("{0} {1}" -f (Get-Date -Format "HH:mm:ss.fff"), $line) }
function Check([bool]$ok, [string]$what) { Ui-Say ($(if ($ok) { "ok: " } else { "FAIL: " }) + $what) }

# The pages' process: the setup exe started with --ui, a descendant of the starter (the viewer's
# installer's when $global:SetupExeName says remoteman-viewer-setup.exe).
function Ui-Pid([int]$seconds = 20) {
  $exeName = if ($global:SetupExeName) { $global:SetupExeName } else { 'remoteman-host-setup.exe' }
  for ($i = 0; $i -lt $seconds * 5; $i++) {
    $p = Get-CimInstance Win32_Process -Filter "Name='$exeName'" | Where-Object { $_.CommandLine -match ' --ui ' } | Select-Object -First 1
    if ($p) { return [int]$p.ProcessId }
    Start-Sleep -Milliseconds 200
  }
  Ui-Say "no pages process"; 0
}
# What the pages show now: "text: ..." and "button: ..." / "button (off): ..." lines.
function Ui-State {
  $f = "$env:REMOTEMAN_UI_DRIVE.$global:UiPid.state"
  if (Test-Path $f) { @(Get-Content $f -ErrorAction SilentlyContinue) } else { @() }
}
function Ui-Find([string]$name) {
  $state = Ui-State
  foreach ($line in @("button: $name", "text: $name", "button (off): $name")) { if ($state -contains $line) { return $line } }
  $null
}
function Ui-Wait([string]$name, [int]$seconds = 15) {
  for ($i = 0; $i -lt $seconds * 5; $i++) { $e = Ui-Find $name; if ($e) { return $e }; Start-Sleep -Milliseconds 200 }
  Ui-Say "not found: $name"; $null
}
function Ui-Has([string]$name) { [bool](Ui-Find $name) }
function Ui-Invoke([string]$name) {
  for ($i = 0; $i -lt 50; $i++) {
    if ((Ui-State) -contains "button: $name") {
      Add-Content "$env:REMOTEMAN_UI_DRIVE.$global:UiPid" "press $name"
      Ui-Say "pressed: $name"; Start-Sleep -Milliseconds 500; return
    }
    Start-Sleep -Milliseconds 200
  }
  Ui-Say "can't press: $name"
}
function Ui-Enabled([string]$name) { (Ui-State) -contains "button: $name" }
function Ui-Hwnd {
  $p = Get-Process -Id $global:UiPid -ErrorAction SilentlyContinue
  if ($p) { $p.MainWindowHandle } else { [IntPtr]::Zero }
}
function Ui-Window { $h = Ui-Hwnd; if ($h -ne [IntPtr]::Zero) { $h } else { $null } }
function Ui-Front {
  $h = Ui-Hwnd
  [SetupUi]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [SetupUi]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
  [SetupUi]::ShowWindow($h, 9) | Out-Null
  [SetupUi]::SetForegroundWindow($h) | Out-Null
  Start-Sleep -Milliseconds 400
}
function Ui-Place([int]$x, [int]$y) { [SetupUi]::SetWindowPos((Ui-Hwnd), [IntPtr]::Zero, $x, $y, 0, 0, 0x0001 -bor 0x0004) | Out-Null; Start-Sleep -Milliseconds 300 }
function Ui-Rect { $r = New-Object SetupUi+RECT; [SetupUi]::DwmGetWindowAttribute((Ui-Hwnd), 9, [ref]$r, 16) | Out-Null; $r }
# The window alone, as it draws itself (PrintWindow, PW_RENDERFULLCONTENT), whatever is over it,
# cut to its visible frame (DWM's bounds, without the invisible resize border).
function Ui-Shot([string]$file) {
  Ui-Front
  $h = Ui-Hwnd
  $r = Ui-Rect
  $wr = New-Object SetupUi+RECT; [SetupUi]::GetWindowRect($h, [ref]$wr) | Out-Null
  $full = New-Object System.Drawing.Bitmap ($wr.Right - $wr.Left), ($wr.Bottom - $wr.Top)
  $g = [System.Drawing.Graphics]::FromImage($full)
  $hdc = $g.GetHdc(); [SetupUi]::PrintWindow($h, $hdc, 2) | Out-Null; $g.ReleaseHdc($hdc); $g.Dispose()
  $cut = New-Object System.Drawing.Rectangle ($r.Left - $wr.Left), ($r.Top - $wr.Top), ($r.Right - $r.Left), ($r.Bottom - $r.Top)
  $image = $full.Clone($cut, $full.PixelFormat)
  $image.Save($file, [System.Drawing.Imaging.ImageFormat]::Png)
  $image.Dispose(); $full.Dispose()
  Ui-Say "shot: $file"
}
function Ui-Close {
  $h = Ui-Hwnd
  # WM_CLOSE, as the X button sends.
  if ($h -ne [IntPtr]::Zero) { [SetupUi]::PostMessageW($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null; Ui-Say "asked the window to close"; Start-Sleep -Milliseconds 800 }
}
function Ui-Modules {
  (Get-Process -Id $global:UiPid).Modules | Select-Object ModuleName, FileName
}

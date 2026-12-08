# Every page, dialog and menu of the viewer, in light and dark, as pictures of its window: the
# engine is put into each state by the old program's walk steps (--ui: a made-up list, no
# network), the app's menus are opened through remoteman-ui's drive, and the session's (the
# engine's own) by walk steps. The window goes where -Pos says (left, top in pixels; by default
# the leftmost monitor here).
param([string[]]$Themes = @("light", "dark"), [string]$Exe = "$PSScriptRoot\..\..\..\target\release\remoteman-app.exe",
      [string]$Out = "C:\rm\shots-viewer", [string]$Pos = "-7500,-1900")
$sp = "$PSScriptRoot"
$global:UiLog = Join-Path $Out "ui.log"
New-Item -ItemType Directory -Force $Out | Out-Null
. "$sp\ui.ps1"
$steps = "empty,list,card-menu,pair,pair-waiting,pair-failed,code,paired,connecting,asleep,noanswer,notpaired,changed,refused,ended,loggingin,locked,settings,choice,computer,address,forget,about,session,session-keys,session-display,session-picture,session-share,session-more,hover,hover-keys,session-settings" -split ","
$failed = 0
function Check([bool]$ok, [string]$what) { if ($ok) { "ok: $what" } else { $script:failed++; "FAILED: $what" } }
foreach ($theme in $Themes) {
  $dir = Join-Path $Out $theme
  New-Item -ItemType Directory -Force $dir | Out-Null
  $walkFile = Join-Path $env:TEMP "remoteman-walk-step.txt"
  Set-Content $walkFile ""
  $env:REMOTEMAN_WALK_FILE = $walkFile
  $log = Join-Path $Out "walk-$theme.log"
  Remove-Item "C:\rm\state-viewer\viewer-window" -ErrorAction SilentlyContinue
  $id = & "$sp\launch.ps1" -Exe $Exe -Log $log -State "C:\rm\state-viewer" -Seconds 600 -More @("--ui", "all", "--shots", $dir, "--$theme", "--pos", $Pos, "--window", "1180x760")
  Remove-Item Env:REMOTEMAN_WALK_FILE
  $global:UiPid = $id
  Start-Sleep -Seconds 2
  Ui-Topmost
  $n = 0
  foreach ($step in $steps) {
    $n++
    Set-Content $walkFile $step
    for ($i = 0; $i -lt 40; $i++) { Start-Sleep -Milliseconds 150; if ((Get-Content $log -ErrorAction SilentlyContinue) -match "walk: $step$") { break } }
    Start-Sleep -Milliseconds 900
    $name = "{0:D2}-{1}" -f $n, $step
    switch ($step) {
      "list" {
        Check ([bool](Ui-Wait "Workshop PC" 5)) "the list shows Workshop PC"
        Ui-Shot (Join-Path $dir "$name.png")
        if (Ui-Invoke "More for Workshop PC") { Start-Sleep -Milliseconds 400; Ui-Shot (Join-Path $dir "$name-card-menu.png"); Add-Content "$env:REMOTEMAN_UI_DRIVE.$global:UiPid" "press More for Workshop PC" }
        continue
      }
      "settings" {
        Check ([bool](Ui-Wait "Session window" 5)) "Settings shows its groups"
        Ui-Shot (Join-Path $dir "$name.png")
        if (Ui-Invoke "Controls") { Start-Sleep -Milliseconds 400; Ui-Shot (Join-Path $dir "$name-controls.png"); Add-Content "$env:REMOTEMAN_UI_DRIVE.$global:UiPid" "press Controls" }
        continue
      }
      "pair" { Check ([bool](Ui-Wait "Pair a computer" 5)) "the pair dialog" }
      "session" { Check ((Ui-State) -contains "text: session") "the session's pane is the window's" }
    }
    Ui-Shot (Join-Path $dir "$name.png")
  }
  Ui-Close
  Start-Sleep -Seconds 2
  Check (-not (Get-Process -Id $id -ErrorAction SilentlyContinue)) "the app ends when its window closes"
  Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
  Check (Test-Path "C:\rm\state-viewer\viewer-window") "the window's place is kept"
  "walked $theme"
}
"failed: $failed"

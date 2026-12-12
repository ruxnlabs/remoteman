#!/bin/sh
# Remoteman Host tells its owner when a device connects, with nothing real involved: a host in a
# throwaway headless Mutter with a control socket, Remoteman Host on a private bus of its own
# (so the one in the top bar is left alone) with its choices kept in a folder of the test's, and
# the test client as the device. The window is read and pressed through its test hook
# (REMOTEMAN_UI_DRIVE, crates/remoteman-ui/src/drive.rs): a third device is paired by pressing
# Pair in the window's question.
# The desktop this is started from stays out of it: a host that finds Hyprland (by this name, or
# as the only one running) would make its monitor there and not in the compositor started here.
export HYPRLAND_INSTANCE_SIGNATURE=none
root=$(dirname "$(dirname "$(readlink -f "$0")")")
export RM_ROOT="$root" RM_LOGS="${RM_LOGS:-$(mktemp -d)}" RM_PORT="${RM_PORT:-7797}"
mkdir -p "$RM_LOGS/tstate/remoteman"
echo on > "$RM_LOGS/tstate/remoteman/tray-notify"
dbus-run-session -- sh -c '
  bin="${RM_BIN:-$RM_ROOT/target/release}"
  mutter --headless --wayland --no-x11 --wayland-display rm-e2e --virtual-monitor 1280x800@60 >"$RM_LOGS/mutter.log" 2>&1 &
  mpid=$!
  sleep 2
  "$bin/remoteman-agent" --listen 127.0.0.1:$RM_PORT --pair --state "$RM_LOGS/state" --control "$RM_LOGS/host.sock" --keep-output >"$RM_LOGS/agent.log" 2>&1 &
  apid=$!
  sleep 1
  env -u DISPLAY WAYLAND_DISPLAY=rm-e2e GDK_BACKEND=wayland XDG_STATE_HOME="$RM_LOGS/tstate" XDG_CONFIG_HOME="$RM_LOGS/tconfig" REMOTEMAN_HOST_SOCKET="$RM_LOGS/host.sock" REMOTEMAN_HOST_UNIT=remoteman-none.service REMOTEMAN_UI_DRIVE="$RM_LOGS/drive" REMOTEMAN_NO_SWITCH=1 \
    "$bin/remoteman-tray" --quit-after 20 >"$RM_LOGS/tray.log" 2>&1 &
  tpid=$!
  sleep 3
  "$bin/remoteman-testclient" 127.0.0.1:$RM_PORT --pair --state "$RM_LOGS/client" --seconds 4 >"$RM_LOGS/client.log" 2>&1
  # A second device asks to pair while pairing is open from here: the question comes up, and
  # is answered from elsewhere (the control socket) while it is showing, which must take the
  # question away and nothing else.
  tell() { printf "%s\n" "$1" | python3 -I -c "import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(sys.stdin.buffer.read()); s.shutdown(1); s.recv(4096)" "$RM_LOGS/host.sock"; }
  tell "pair on"
  "$bin/remoteman-testclient" 127.0.0.1:$RM_PORT --pair --state "$RM_LOGS/client2" --seconds 3 >"$RM_LOGS/client2.log" 2>&1 &
  sleep 2.5
  tell "pair accept"
  wait $!
  # A third, answered in the window.
  tell "pair on"
  "$bin/remoteman-testclient" 127.0.0.1:$RM_PORT --pair --state "$RM_LOGS/client3" --seconds 3 >"$RM_LOGS/client3.log" 2>&1 &
  for _ in $(seq 40); do grep -qs "^text: Pair with" "$RM_LOGS"/drive.$tpid.state && break; sleep 0.25; done
  cp "$RM_LOGS"/drive.$tpid.state "$RM_LOGS/question.state" 2>/dev/null
  echo "press Pair" >> "$RM_LOGS/drive.$tpid"
  wait $!
  wait $tpid
  kill $apid 2>/dev/null; sleep 0.5; kill $mpid 2>/dev/null
  wait 2>/dev/null
' 2>&1 | grep -vE "dbus-daemon|fusermount|Gdk-Message|A connection to the bus|portal|keyring|^$"
# (Seen as "the question never came up", with a Python error before it: another program on the port.)
grep -q "os error 98" "$RM_LOGS/agent.log" && { echo "the host never started: port $RM_PORT is taken by another program (set RM_PORT)"; echo "FAIL (logs in $RM_LOGS)"; exit 1; }
grep -E "notified|asking|told|icon|window" "$RM_LOGS/tray.log"
grep -q "^asking: pair with" "$RM_LOGS/tray.log" || { echo "the question about a new device never came up"; echo "FAIL (logs in $RM_LOGS)"; exit 1; }
grep -q "^ended" "$RM_LOGS/tray.log" || { echo "Remoteman Host did not live to the end (it crashed when the question was answered elsewhere?)"; echo "FAIL (logs in $RM_LOGS)"; tail -5 "$RM_LOGS/tray.log"; exit 1; }
grep -q "^text: Pair with" "$RM_LOGS/question.state" 2>/dev/null || { echo "the window never showed the question about the third device"; echo "FAIL (logs in $RM_LOGS)"; exit 1; }
grep -q "^told the host: pair accept -> ok" "$RM_LOGS/tray.log" || { echo "pressing Pair in the window didn't pair the third device"; echo "FAIL (logs in $RM_LOGS)"; exit 1; }
[ "$(grep -c '^notified: ' "$RM_LOGS/tray.log")" -ge 1 ] && { echo "PASS ($RM_LOGS)"; exit 0; }
echo "FAIL (logs in $RM_LOGS)"; tail -5 "$RM_LOGS/tray.log"; exit 1

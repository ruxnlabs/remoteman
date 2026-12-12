#!/bin/sh
# The Linux viewer sending game controllers, with no real controller and no real computer: the
# viewer in a throwaway headless Mutter, connected to a host with no screen that lists `gamepad`
# and prints every state it gets (padhost), and two virtual controllers made through
# /dev/uinput (scripts/uinput-pad.py) that press and push what the script says. What the host
# got must be those presses in the protocol's terms, under pad 0 and pad 1, with a held button
# said again every 100 ms and a controller that goes sent as gone. Then with the keyboard taken
# from the viewer's window while a button is held: the host must be told the button is let go
# and nothing more. Then with a host that doesn't list `gamepad`: the viewer must send it
# nothing and not even look for controllers.
#
# The two controllers ("remoteman test pad", "remoteman test pad 2") are real input devices on
# this computer for the few seconds they are pressed, so other programs here see them too.
# The desktop this is started from stays out of it, as in the other scripts.
export HYPRLAND_INSTANCE_SIGNATURE=none
root=$(dirname "$(dirname "$(readlink -f "$0")")")
export RM_ROOT="$root" RM_LOGS="${RM_LOGS:-$(mktemp -d)}" RM_PORT="${RM_PORT:-7797}"
[ -w /dev/uinput ] || { echo "SKIP: /dev/uinput can't be written here, so no controller can be made"; exit 0; }
bin="${RM_BIN:-$root/target/release}"

# One session: run NAME HOST-OPTIONS KEYBOARD-SECONDS FIRST-PAD-STEPS SECOND-PAD-STEPS. The
# viewer is up for 9 s; its Mutter has a keyboard from 1 s in for KEYBOARD-SECONDS; the
# controllers are made 4 s and 5 s in. Logs go to $RM_LOGS/NAME.
run() {
  RM_RUN="$RM_LOGS/$1"; export RM_RUN RM_KEYBOARD="$3" RM_PAD_A="$4" RM_PAD_B="$5"
  mkdir -p "$RM_RUN"
  # shellcheck disable=SC2086
  "$bin/padhost" --listen "127.0.0.1:$RM_PORT" --state "$RM_RUN/host" $2 >"$RM_RUN/host.log" 2>&1 &
  hpid=$!
  dbus-run-session -- sh -c '
    bin="${RM_BIN:-$RM_ROOT/target/release}"
    mutter --headless --wayland --no-x11 --wayland-display rm-pad-view --virtual-monitor 1920x1080@60 >"$RM_RUN/mutter-view.log" 2>&1 &
    mpid=$!
    sleep 2
    # A keyboard for that Mutter (it has none of its own), so that the window of the viewer has
    # the keyboard: controllers go to the computer only while it does.
    ( sleep 1; exec python3 -I "$RM_ROOT/scripts/inject.py" wait=$RM_KEYBOARD >"$RM_RUN/inject.log" 2>&1 ) &
    ( sleep 4; exec python3 -I "$RM_ROOT/scripts/uinput-pad.py" $RM_PAD_A >"$RM_RUN/pad-a.log" 2>&1 ) &
    [ -n "$RM_PAD_B" ] && ( sleep 5; exec python3 -I "$RM_ROOT/scripts/uinput-pad.py" "name=remoteman test pad 2" $RM_PAD_B >"$RM_RUN/pad-b.log" 2>&1 ) &
    env -u DISPLAY WAYLAND_DISPLAY=rm-pad-view GDK_BACKEND=wayland REMOTEMAN_DEBUG=1 timeout 30 "$bin/remoteman" 127.0.0.1:$RM_PORT --pair --state "$RM_RUN/vstate" --size 1920x1080 --scale 1 --refresh 60 --quit-after 9 >"$RM_RUN/viewer.log" 2>"$RM_RUN/viewer.err"
    sleep 1.5
    kill $mpid 2>/dev/null
    wait 2>/dev/null
  ' 2>&1 | grep -vE "dbus-daemon|fusermount|Gdk-Message|A connection to the bus|portal|keyring|^\[|kill: |^$"
  kill $hpid 2>/dev/null; wait $hpid 2>/dev/null
}

# The first controller: A held for 0.35 s; the left stick up and right; both triggers; the D-pad
# up and right; X, then Y; the right stick down and left; the shoulders, Back, Start, Guide and
# both stick buttons together; then B, still held when the controller goes. The second: B for a
# moment, and still plugged in when the session ends.
run with "" 9 \
  "wait=0.5 down=a wait=0.35 up=a wait=0.05 lx=32767 ly=-32768 wait=0.05 lx=0 ly=0 wait=0.05 lt=255 rt=51 wait=0.05 lt=0 rt=0 wait=0.05 hat=1,-1 wait=0.05 hat=0,0 wait=0.05 down=x wait=0.05 up=x down=y wait=0.05 up=y wait=0.05 rx=-32768 ry=32767 wait=0.05 rx=0 ry=0 wait=0.05 down=lb down=rb down=back down=start down=guide down=ls down=rs wait=0.05 up=lb up=rb up=back up=start up=guide up=ls up=rs wait=0.05 down=b wait=0.2" \
  "wait=0.5 down=b wait=0.25 up=b wait=4.5"
# B held from 4.5 s to 7.5 s; the keyboard goes about 6.8 s in.
run rest "" 5.5 "wait=0.5 down=b wait=3 up=b wait=1" ""
# A host that doesn't list `gamepad`.
run without "--without gamepad" 9 "wait=0.5 down=a wait=0.35 up=a wait=0.3" ""

host="$RM_LOGS/with/host.log"
echo "the viewer said:"; grep -h "controller" "$RM_LOGS/with/viewer.err" "$RM_LOGS/without/viewer.err" | sed 's/^/  /'
echo "the host got $(grep -c '^gamepad' "$host") states; each kind once:"
grep '^gamepad' "$host" | sed 's/^gamepad #[0-9]* //' | awk '!seen[$0]++' | sed 's/^/  /'
fail=0
neutral="triggers 0.00 0.00 left +0.00 +0.00 right +0.00 +0.00"
has() { grep -qF -- "$1" "$host" || { echo "the host never got: $1"; fail=1; }; }
grep -q "controller found: remoteman test pad (pad 0)" "$RM_LOGS/with/viewer.err" || { echo "the viewer didn't say it found the first controller"; fail=1; }
grep -q "controller found: remoteman test pad 2 (pad 1)" "$RM_LOGS/with/viewer.err" || { echo "the viewer didn't say it found the second controller"; fail=1; }
grep -q "controller gone: remoteman test pad$" "$RM_LOGS/with/viewer.err" || { echo "the viewer didn't say the first controller went"; fail=1; }
# The first thing the host hears of a pad is the pad at rest.
[ "$(grep '^gamepad' "$host" | head -1 | sed 's/^gamepad #1 //')" = "pad 0 connected buttons 0x0000 $neutral" ] || { echo "the first state was not pad 0 at rest"; fail=1; }
has "pad 0 connected buttons 0x1000 $neutral"
has "pad 0 connected buttons 0x0000 triggers 0.00 0.00 left +1.00 +1.00 right +0.00 +0.00"
has "pad 0 connected buttons 0x0000 triggers 1.00 0.20 left +0.00 +0.00 right +0.00 +0.00"
has "pad 0 connected buttons 0x0009 $neutral"
has "pad 0 connected buttons 0x4000 $neutral"
has "pad 0 connected buttons 0x8000 $neutral"
has "pad 0 connected buttons 0x0000 triggers 0.00 0.00 left +0.00 +0.00 right -1.00 -1.00"
has "pad 0 connected buttons 0x07f0 $neutral"
has "pad 0 connected buttons 0x2000 $neutral"
has "pad 0 unplugged buttons 0x0000 $neutral"
has "pad 1 connected buttons 0x0000 $neutral"
has "pad 1 connected buttons 0x2000 $neutral"
# A held for 0.35 s: said when pressed and again every 100 ms, so four times (three or five if
# the clocks fall badly), not once and not a flood.
held=$(grep -c "pad 0 connected buttons 0x1000 $neutral" "$host")
echo "A, held 0.35 s, was said $held times"
[ "$held" -ge 3 ] && [ "$held" -le 5 ] || { echo "a held button was not repeated every 100 ms"; fail=1; }
# The session ended with the second controller still plugged in: the last thing the viewer sends
# is that it is gone. (The connection closes straight after, so the host may never read it; a
# host lets go of every pad when a client leaves.) Everything before that must have arrived.
sent=$(grep -c '^input: Gamepad' "$RM_LOGS/with/viewer.err")
last=$(grep '^input: Gamepad' "$RM_LOGS/with/viewer.err" | tail -1)
echo "the viewer sent $sent states, the last as the session ended: $last"
echo "$last" | grep -q "pad: 1, flags: 0, buttons: 0, " || { echo "the second controller was not sent as gone when the session ended"; fail=1; }
if grep -qF "pad 1 unplugged" "$host"; then echo "(the host read that before the connection closed)"; else echo "(the host did not read that before the connection closed)"; fi
[ "$(grep '^gamepad' "$host" | grep -vc 'pad 1 unplugged')" = "$((sent - 1))" ] || { echo "the host did not get every state the viewer sent while the session was up"; fail=1; }
# The keyboard went while B was held: B was said for about 2.3 s of its 3 s (31 times if the
# keyboard had stayed), then let go, and then nothing until the session ended.
rest=$(grep '^gamepad' "$RM_LOGS/rest/host.log" | grep -v unplugged | sed 's/^gamepad #[0-9]* //')
held=$(echo "$rest" | grep -c "pad 0 connected buttons 0x2000 $neutral")
echo "B, held 3 s with the keyboard gone part way, was said $held times; then: $(echo "$rest" | tail -1)"
[ "$held" -ge 8 ] && [ "$held" -le 27 ] || { echo "a held button was not let go when the window lost the keyboard"; fail=1; }
[ "$(echo "$rest" | tail -1)" = "pad 0 connected buttons 0x0000 $neutral" ] || { echo "the last state after the keyboard went was not the pad at rest"; fail=1; }
# Nothing for a host without `gamepad`, which was connected to all the same.
grep -q "^connected:" "$RM_LOGS/without/host.log" || { echo "the viewer never reached the host without gamepad"; fail=1; }
none=$(grep -c '^gamepad' "$RM_LOGS/without/host.log")
echo "a host that doesn't list gamepad got $none states"
[ "$none" = 0 ] || { echo "a host without gamepad was sent controller states"; fail=1; }
grep -q "controller" "$RM_LOGS/without/viewer.err" && { echo "the viewer read controllers for a host without gamepad"; fail=1; }
[ $fail = 0 ] && { echo "PASS"; exit 0; }
echo "FAIL (logs in $RM_LOGS)"; tail -3 "$RM_LOGS/with/pad-a.log"; grep -v 'Gtk-\|^$' "$RM_LOGS/with/viewer.err" | tail -6; exit 1

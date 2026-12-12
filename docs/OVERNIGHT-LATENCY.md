# The night of 2026-12-12: latency, the Mac mini's size, and four features

Branch `latency-overnight` (from `origin/main` at `7613c7b`). Times are this PC's (PST). The
owner's list: latency as low as it goes on every pair of host and viewer, the Mac mini that
stays at 3840×2160 whatever the window does, bugs found on the way, and four features
(automatic picture size, where the time goes in the figures, game controllers in the Linux and
Windows viewers, picture size in the session's bar). Written as the night went; "measured" means
this session ran it, anything else says where it came from.

## The Mac mini stayed at 3840×2160: fixed in the Linux viewer

- **Cause.** This PC's viewer had the Mac mini saved with `picture-lines=0` ("This screen's
  own"): it was paired on 2026-12-08, a day before 0.1.22 gave new computers "The window's
  size", and computers saved before kept the old value. In that mode the viewer never asked for
  another size. The Mac's log agrees (the Mac session read it): two sessions from "blackbox" on
  2026-12-11, 3840×2160 at 240 Hz asked, and not one `configure` line.
- **Fix** (`1c5e2bd`). `picture-lines=0` is read as the window's size; "This screen's own",
  once chosen, is saved as `screen`. **This flips the setting once for a computer where
  "This screen's own" had been chosen on purpose**: the file could not tell a choice from the
  old default. Say so if that is unwanted and it becomes a one-time question instead.
- **Picture size in the session's bar (feature 5).** The Picture menu lists the four sizes; a
  size picked there, or in the computer's settings, is asked of the computer in the running
  session (it used to wait for the next connection).
- **Test:** `scripts/e2e-viewer-size.sh` (measured: fails on the viewer before the fix, "the
  old computer was asked for 2560 1440"; passes after: 1920×1080, 2560×1440 and the window's
  size asked for and sent, one connection).
- **Mac viewer** (the Mac session, `3428f48`, merged): the same trap in a milder form (a 0 saved
  before 2026-11-28 meant "the window's size when connecting" and never followed a resize);
  every saved 0 becomes "the window" once, tested on a scratch preferences domain. Its session
  menu gained the picture sizes too. iOS and iPadOS never had it. **Not tried by hand: the
  Mac viewer's menus.**
- Not done: the Windows viewer (it can't be built on this PC tonight, see Windows below).

## Found on the way

- **The test scripts' hosts ran on the real desktop (fixed, `6ecbae6`).** Since the desktop
  moved to Hyprland, a host started by `scripts/headless-host.sh` or any `e2e*.sh` from this
  session found Hyprland's socket and made its monitor on the owner's real desktop, not in the
  script's headless Mutter. **My first baseline runs did this about a dozen times between 00:17
  and 00:21** (a headless output added and removed for 12 to 15 s each; nothing of the screen
  was saved, and no output was left behind: `hyprctl monitors all` showed only the fallback
  afterwards). The scripts now name a Hyprland instance that does not exist.
- **The scripts' moving content never drew** where GTK keeps a window without a monitor: it
  leaves now, and `headless-host.sh`'s retry starts it once the client's monitor is there.

## Baseline

### Linux host (this PC, RTX 5090, headless Mutter) to the test client, loopback, 20 s each (measured)

| Stream | Frames a second | Capture to received, ms (median / p95 / p99) | Encode, ms (median / p99) |
|---|---|---|---|
| AV1 2560×1440 at 120 | 113 | 2.53 / 2.76 / 2.97 | 2.1 / 2.4 |
| AV1 2560×1440 at 240 | 215 | 2.32 / 2.43 / 2.56 | 1.9 / 2.1 |
| AV1 3840×2160 at 120 | 111 | 2.66 / 2.80 / 2.93 | 2.2 / 2.5 |
| AV1 3840×2160 at 240 | 212 | 2.60 / 2.89 / 3.32 | 2.2 / 2.4 |
| HEVC 2560×1440 at 120 | 113 | 2.30 / 2.50 / 2.69 | 1.9 / 2.5 |
| HEVC 3840×2160 at 120 | 111 | 2.43 / 2.56 / 2.79 | 2.0 / 2.6 |
| HEVC 4:4:4 3840×2160 at 120 | 112 | 3.87 / 4.62 / 5.08 | |
| AV1 1920×1080 at 60 | 60 | 2.17 / 2.55 / 2.95 | |

Nothing lost in any run. The content (GTK on the AMD chip) draws 111 to 113 and 212 to 215 a
second, so the rates are the content's, not the host's. "Capture" starts when the compositor's
frame reaches the host; what the compositor takes before that is not in these figures.

The Linux viewer in a second headless Mutter (60 Hz) showed those pictures 2.6 to 3.3 ms old,
decode up to 3.5 ms. So between two Linux machines there is little left to take out on the
host and in transit; the rest of the night goes to the Mac host, Windows, and the input path.

### Mac mini host (M4, a test host on port 7803) to this PC's test client over the LAN (measured)

HEVC 4:2:0, scale 1, 25 s each, nothing lost, round trip 2.3 to 3.0 ms. The picture was the
host's test window (moving squares on a flat colour, about 1 Mbit/s). Capture to received,
median / p95 / p99 ms:

| Asked for | As the night began (10-bit, full size) | 8-bit, full size | 8-bit, smaller picture allowed (the default now) | Sent |
|---|---|---|---|---|
| 3840×2160 at 120 | 23.6 / 28.3 / 29.5 | 18.8 / 27.9 / 29.8 | **9.6 / 10.5 / 12.9** | 2880×1620 |
| 3840×2160 at 60 | 17.1 / 18.5 / 20.9 | 13.1 / 14.7 / 20.7 | **12.9 / 14.3 / 16.9** | 3840×2160 |
| 2560×1440 at 120 | 9.9 / 11.3 / 13.3 | 7.4 / 8.5 / 11.2 | **7.2 / 8.5 / 10.7** | 2560×1440 |
| 1920×1080 at 120 | 7.2 / 8.5 / 10.6 | 5.6 / 6.9 / 9.5 | **5.6 / 6.9 / 8.8** | 1920×1080 |

All columns are on the corrected clock (below). One run is left out of the first column: the
first full-size run at 3840×2160 at 60 read 17.1 / 184 / 287; the host's log shows only its
first second slow (53 ms old when sent), so the rest of those outliers happened after the Mac
sent the frames, and they did not come back in three later runs at that size.

**Where the Mac's time goes.** Its encoder, and that goes with pixels (the host's figures,
median ms a frame, 10-bit then 8-bit): 17.5 → 13.2 at 3840×2160, 7.9 → 5.3 at 2560×1440, 5.0 →
3.3 at 1920×1080. At 3840×2160 and 120 Hz it dropped 92 frames a second as busy. The Linux
host's NVENC takes 2 ms at any of these sizes.

**8-bit for SDR (the Mac session's finding, `a6d7516`, merged).** The Mac host encoded SDR as
HEVC Main10 from a 10-bit capture of a screen that is 8 bits a colour. SDR 4:2:0 is now
captured and encoded at 8 bits (HDR and 4:4:4 stay 10-bit; `--sdr-depth 10` brings the old
way back): a quarter to a third off the encode time, as above. Not looked at by eye; the one
thing 10-bit could have had is less banding on gradients.

**A second device and 8-bit (`111caac`).** The core let a second device join a session only
if its decoder list held the running stream's mode exactly, depth included, and every viewer
lists depth 10: beside an 8-bit stream from the Mac it would have been refused as unable to
show the picture. A decoder now counts for the lower depths of its codec and chroma (test in
`tests/second_device.rs`, and `docs/PROTOCOL.md` says a host may send 8 to a device that lists
10). No viewer's code refuses a depth it didn't list.

**The Linux viewer on the 8-bit stream (measured, 01:48).** The real viewer (NVDEC, headless
Mutter) against the Mac test host, two 20 s runs: nothing lost, decode up to 1.2 ms, 8.0 to
9.3 ms old on arrival (computer 5.4 to 6.4, network 1.5 to 1.7). Mutter on NVIDIA takes the
8-bit picture (NV12) no more than it took the 10-bit one, so the viewer converts to RGB on
the GPU as before. Not tried: the viewer on Hyprland (the owner's desktop), the Windows,
Android and iOS viewers on 8-bit.

**Tried on the Mac's encoder and rejected** (the Mac session's bench: synthetic frames at 120
a second, medians at 3840×2160 / 2560×1440; now 15.1 / 5.3 ms): real-time mode on (16.1 / 5.6,
p95 26.6 / 18.8, three times the drops: off is right); low-latency rate control (slower, would
not encode Main10 at 3840×2160, frames clamped to an eighth of the size); H.264 (28.6 / 8.2);
speed-over-quality off (30 / 8.7: on is right); spatial adaptive QP off (4% faster, half the
bytes: a quality change, left alone); a frame delay of 0 (refused). Two sessions on half
pictures was not tried: the M4 has one media engine.

**Above 120 Hz** (the Mac session, adapt off, 10-bit): asked for 240, the host delivers 192 a
second at 1920×1080, 201 at 2560×1440, 193 at 1600×900: the same whatever the encoder's time,
so capture (or the test window's drawing) bounds it near 200, not the encoder. Nothing changed.

**The Mac's clock was ahead (found by the Mac session, fixed in `e37d36a`).** The Mac host
stamped a frame with ScreenCaptureKit's presentation time, which is 2 ms (120 Hz) to 6 ms
(60 Hz) in the future when the frame is handed over, so every age measured against the Mac
host was too low by that much: its own "old when sent", and every Mac figure of earlier
nights. A frame is now stamped with the earlier of that time and its handover. The first runs
of the night, on the old clock, read 21.0 / 27.8 / 305.9 at 3840×2160 at 120, 8.2 / 11.5 /
12.8 at 2560×1440, 5.1 / 8.1 / 10.3 at 1920×1080.

**The Mac viewer's own delay** (the Mac session, loopback, 2560×1440 at 120 on a 60 Hz virtual
screen, so up to "the GPU is done", not a panel): decode 1.6 ms median, arrival to the GPU
2.0 ms (p95 3.4 to 5.8), GPU done at 2.7 to 2.9. Tried and not kept: the decoder's real-time
property (no change in three runs each), two drawables in place of three (no gain at the
median, one run with a p95 of 31 ms).

### A hand's way into the picture (measured, Linux host)

- `remoteman-testclient --pointer-picture N` (`e3e705b`): on a still screen with the pointer
  drawn into the picture by the host, a pointer move until the next frame is received.
  Headless Mutter, 2560×1440 at 120, loopback, 300 moves: **4.6 ms median**, of which 2.3 ms
  before the frame's capture and 2.3 ms after (encode and the way here). At 240 Hz: 4.6 too.
- **About one move in seven takes 10 to 20 ms** (p95 17.4, p99 19.1), all of it before the
  capture. A probe on the host's input path (not committed) showed it is not the host: a move
  is read 0.1 to 0.2 ms after the client sends it and given to Mutter within 0.4 ms, slow
  moves included. So Mutter sometimes takes one to two more 120 Hz frames to draw a pointer
  move on a virtual monitor. Not something this code can change from outside; whether
  Hyprland and KDE do the same was not measured.
- `--pointer-delay N` (`379b680`), with the pointer drawn by the viewer: a move until the host
  reports the pointer there, with moving content: median 6.4 ms, p95 13.5. The Linux host
  learns the pointer's place with each captured frame, so that is the compositor's frame time;
  with a pointer drawn by the viewer itself (the default) the hand never waits for it.
- Not measured on the Mac: its pointer is the owner's one pointer, and the Mac was unlocked.
- Not measured under KDE or Hyprland: KWin is not installed on this PC, and the only Hyprland
  here is the owner's desktop.

## Feature 1: a smaller picture while the computer can't keep up

- **Mac host** (the Mac session wrote it to my description: `1e7cd2c`, `8e3f2b1`, `7dba964`,
  `10ffaf7`, merged). Only the stream changes: the display the device asked for, its desktop
  and the pointer's positions stay. Once a second, from seconds with at least 20 frames: if a
  frame's median encode time is over 1.2 times the frame time (or a tenth of the frames were
  dropped) three seconds running, the picture goes to the largest of 1, 3/4, 2/3, 1/2 of the
  display that is expected to fit; back up one step after ten such seconds in which the next
  size is expected to take under 0.7 of the frame time, never within 30 s of a step down. The
  times measured are remembered while the host runs, so the next session starts at the right
  size. Not below 1280×720.
- **Protocol** (`db01b32`, `docs/PROTOCOL.md`): the host lists `adapt`; `configure` may carry
  `"adapt": false` (stay at the display's size) or `true`. A field in a message that existed:
  older hosts and viewers ignore it.
- **Linux viewer** (`59dd175`): Picture menu, "Smaller while the computer can't keep up", for
  each computer, on unless switched off. **Mac viewer** (`892d7a3`): the same tick.
- **4:4:4** ("Sharp" on a device) steps down too: 3840×2160 at 120 asked with 4:4:4 first
  went to 2560×1440, 10.7 ms median, nothing lost (01:41, under the Mac's lock, where the test
  window draws about 90 frames a second in place of 107). 4:4:4 stays 10-bit for SDR: the
  Mac session measured 8-bit there (the hardware encoder takes it) and it is no faster (18.5
  against 18.7 ms at 3840×2160 at 120, 7.8 against 7.6 at 2560×1440): the gain at 4:2:0 came
  from the capture's conversion, which 4:4:4 doesn't share.
- **Measured.** The table above (with 8-bit the Mac settles a 3840×2160 display at 120 Hz on
  2880×1620, where 10-bit needed 2560×1440). With the real Linux viewer (in a headless Mutter) against a
  fresh host: 3840×2160 for three seconds (computer 16 to 18 ms), then 2560×1440 (6.3 to
  7.3 ms), 105 to 110 pictures shown a second throughout, nothing lost, one decode of 95 ms at
  the switch. One session by script: off gave 3840×2160, on gave 2560×1440, a `configure` to
  another display kept the right size, four keyframes, nothing lost. Moving for 0.4 s of every
  1.5 s, and 10 s moving / 10 s still: one step down each, and no step back and forth.
- **What it costs:** 2560×1440 scaled up on a 3840×2160 window is softer for small text. The
  tick is there for that.
- **Not tried** (the Mac session's list): HDR, 4:4:4, the Mac's own screen and the login
  window, a 2× display, a captured pointer (relative movement follows the stream's size), the
  Windows and Mac viewers seeing a size they didn't ask for. The bitrate ceiling is not lowered
  with the picture. No unit test target for the decision (it was checked with a scratch
  harness). The Linux and Windows hosts don't need it at these sizes.

## Feature 2: where a picture's time goes

- The core's host (every host built on it) sends `{"t":"status","host_us":N}` once a second:
  the last second's median from a frame's capture to its last piece handed to the network
  (`db01b32`).
- The Linux viewer's figures read `computer 2.0 ms · network 0.3 ms · decode 2.1 ms · on screen
  … ms after arriving` (measured against the Linux host; against the Mac: `computer 6.6,
  network 1.3`), and the age as before for a computer that doesn't say. The network's share is
  the second's median age on arrival less the computer's (`0bc4d7d`).
- The Mac viewer shows the same line (`892d7a3`; seen with values, not looked at by a person).
- Not done: the Windows, iOS and Android viewers.

## Feature 4: game controllers in the Linux and Windows viewers

Branch `gamepad-viewers`, draft pull request #96 on top of this branch (written by a subagent
in a worktree; I read it, rebased it and ran its tests again myself).

- The Windows viewer already sent controllers; the Linux viewer did not. A new shared crate,
  `remoteman-gamepad`, holds what both need (which controller is which pad, the protocol's
  buttons, sticks and triggers, the 100 ms repeat, "gone"); Linux reads evdev itself and
  Windows reads XInput, so no dependency came with it.
- **Measured** (by me, after the rebase): the crate's 20 tests pass; `sh
  scripts/e2e-viewer-gamepad.sh` passes: the real viewer in a headless Mutter, two virtual
  controllers through `/dev/uinput`, and a host that prints what it gets. A host that doesn't
  list `gamepad` got nothing.
- **Done on this PC for it:** virtual input devices named "remoteman test pad" and "remoteman
  test pad 2" existed for a few seconds each, about a dozen times in all; none is left.
- **Not tried:** a real controller, and anything on Windows (its part is type-checked; its
  pads are now numbered lowest free first, not by XInput's slot).
- The Linux host still takes no controllers from a viewer (the Windows and Mac hosts do). Not
  asked for tonight; it would be the other half for games on this PC.

## Windows

**Run in the morning, after the owner said what I had missed:** a Guesthouse Windows machine
with "remote view" on gets remoteman's own Windows host and display driver (Guesthouse
installs release **0.1.13** in the guest and forwards a port of this PC to it). In the night
I had looked at a copy with remote view off, found no remoteman host in it, and stopped
there; that was wrong. `guesthouse-vm set MACHINE remote-view on` on a throwaway copy of
`win-nvidia` (`rm-night-win`, deleted again when it stopped), pairing accepted through
`guesthouse-vm mcp-pair`.

### Windows host 0.1.13 in the VM (this PC's RTX 5090, shared with the guest) to the test client, loopback, 20 s each (measured)

AV1 4:2:0 10-bit, the display as the only one, a CSS animation in Edge full screen, nothing
lost:

| Stream | Frames a second | Capture to received, ms (median / p95 / p99) |
|---|---|---|
| 1920×1080 at 120 | 120 | 2.39 / 2.59 / 2.88 |
| 1920×1080 at 240 | 240 | 2.38 / 2.55 / 2.71 |
| 2560×1440 at 120 | 120 | 3.83 / 4.00 / 4.23 |
| 2560×1440 at 240 | 240 | 3.80 / 4.24 / 4.33 |
| 3840×2160 at 120 | 120 | 7.17 / 7.41 / 8.49 |
| 3840×2160 at 60 | 60 | 7.24 / 7.63 / 8.56 |

- **The Windows host's time goes with pixels**: 2.4 ms at 1920×1080, 3.8 at 2560×1440, 7.2 at
  3840×2160, where the Linux host on the same card stays at 2.3 to 2.7 at every size. That
  is about 0.6 ms a megapixel on top of the encoder: a copy or conversion of the whole frame
  somewhere between the display driver and NVENC. This is 0.1.13, in a VM whose card is
  shared; today's host has it too (below). It is the
  one clear place left to take time out on Windows.
- **A full 240 frames a second** at 1920×1080 and 2560×1440 (the Linux test content only
  draws 212 to 215).
- **A pointer's way** (`--pointer-delay`, 1920×1080 at 240): 2.7 ms median, p95 4.7, until the
  host reports the pointer there. **Into the picture** (`--pointer-picture`, still desktop):
  6.3 ms median, p95 8.5, p99 9.4 at 120 Hz (2.9 ms of it before the capture); 6.2 / 8.3 at
  240. None of Mutter's 10 to 20 ms moves: on Windows the tail is 2 ms above the median.
- **The Linux viewer against it** (headless Mutter, NVDEC on the same card): 2560×1440 at
  120: 5.4 to 5.8 ms old, decode up to 2.0 ms; 3840×2160 at 120: 10.4 to 10.6 ms old, decode
  up to 3.9; 1920×1080 at 240: 3.4 ms old, 243 decoded and 211 to 228 shown a second.
  Nothing lost. No "computer / network" split: 0.1.13 doesn't send `host_us`.
- **The size follows the window against a Windows host too**: a computer saved the old way
  (`picture-lines=0`) began at the window's 1160×740, and "Up to 1080 lines", "This screen's
  own" and "The window's size" were each asked for and sent in the same session (1920×1080,
  2560×1440, 1160×652).

### This branch's Windows host in the VM (measured, 09:07)

With the owner's word, a folder shared into a second throwaway (Guesthouse's `share`), the
host built here for `x86_64-pc-windows-gnu` put in place of the installed 0.1.13 and the
service started again. It runs, Guesthouse's screen and input go on working through it, and
it says how long a frame takes it (`status.host_us`), so the viewer's "computer / network"
split works against a Windows host.

| Stream | Frames a second | Capture to received, ms (median / p95 / p99) | At the computer, ms |
|---|---|---|---|
| AV1 1920×1080 at 120 | 120 | 2.48 / 2.74 / 3.79 | 2.31 |
| AV1 1920×1080 at 240 | 240 | 2.45 / 2.63 / 2.79 | 2.27 |
| AV1 2560×1440 at 120 | 120 | 3.91 / 4.12 / 4.94 | 3.71 |
| AV1 2560×1440 at 240 | 239 | 3.79 / 3.99 / 4.22 | 3.64 |
| AV1 3840×2160 at 120 | 118 | 7.18 / 8.45 / 16.09 | 6.97 |
| AV1 3840×2160 at 60 | 60 | 7.32 / 7.54 / 9.28 | 7.04 |
| HEVC 1920×1080 at 120 | 120 | 2.34 / 2.56 / 4.20 | 2.15 |
| HEVC 3840×2160 at 120 | 120 | 6.75 / 6.98 / 7.97 | 6.54 |
| HEVC 4:4:4 3840×2160 at 120 | 91 | 11.06 / 11.83 / 12.31 | 10.87 |

- **The same as 0.1.13**, so nothing of the night slowed or sped the Windows host.
- **Where its time goes** (the host's own log): taking the frame 0.09 ms; the NVENC call
  2.2 ms at 1920×1080, 3.6 at 2560×1440, 6.9 at 3840×2160. It is the same NVENC wrapper,
  preset and tuning as the Linux host, which on this card encodes 3840×2160 in 2.2 ms, and
  it is about three times slower in HEVC and 4:4:4 as well as AV1. So it is not a codec
  setting. What is left: the card shared into a VM, or the Direct3D conversion whose work
  lands inside that call. An earlier night on the real Windows PC read 3.0 to 3.8 ms for
  convert and encode (docs/HANDOFF.md). **Not settled:** it needs the same table on Windows
  itself, not in a VM.
- HEVC 4:4:4 at 3840×2160 doesn't hold 120 in the VM (91 a second, 10.9 ms a frame): the
  case the Mac host's smaller picture is for, which the Windows host doesn't have.

### Not run

- **The Windows viewer** (#97): still type-checked only. It needs a Windows build (MSVC and
  FFmpeg), which this PC doesn't have; the VM would run it once built.
- The VM and tools of the earlier Windows nights (`/mnt/data/vms/remoteman-win`,
  `cargo-xwin`) are gone from this PC. In the night a first throwaway (`rm-latency`) had its
  folder deleted under it while running (not by me); I stopped its orphaned process by pid.
  `agent-try`, which runs for someone else, was not touched at any time.
- **Draft pull request #97** (`windows-viewer-night`, on top of this branch): the Windows
  viewer's share of the size fix (the same trap: `most != WINDOW` returned early, and
  `picture-lines=0` stayed "This screen's own"), a size picked in a session asked for at once,
  AT THE COMPUTER / ON THE NETWORK in its figures, and the tick "Smaller while the computer
  can't keep up" in its Picture menu. **Type-checked, never linked or run.**

## Smaller things

- **The Linux viewer asked for 1280×800 and then again** (`5c95b4f`): the hello assumed a
  window "about to be" 1280×800 (left from when the window was grown for a session), so a
  session from a smaller window made the computer build its display twice in the first two
  seconds. It asks for the window's real size now (seen in the size test: one stream at
  1160×740, none behind it).
- **The Linux viewer's way to the screen was looked at and left alone.** It commits a picture
  from the decoding thread the moment it is decoded, on a desynchronized subsurface, as a
  DMA-BUF. In a headless Mutter at 120 Hz a picture is on screen 9 to 10 ms after arriving
  (`--quit-after` prints it now), which is decode plus the compositor's refresh; with no
  monitor on tonight there was no real display to measure against.
- **The transport was looked at and left alone.** Loopback hides what QUIC's pacing does to a
  large frame on a link with a real round trip, so I ran the Linux host and the test client in
  a private network namespace with a delay on its own loopback (measured; nothing on the real
  network was touched). AV1 2560×1440 at 120, 75 Mbit/s: capture to received 2.76 ms median
  with no delay, 4.02 / 4.19 / 4.44 (median / p95 / p99) with 1.5 ms each way: the link's
  delay and nothing more. 3840×2160 at 120 with 10 ms each way: 12.8 / 15.4 / 17.9, nothing
  lost. A frame's pieces are not held back on a LAN.
- **The Linux host was looked at and left alone:** NVENC is on its fastest preset with the
  ultra-low-latency tuning, no lookahead, no reordering; a frame leaves 2 ms after it arrives
  from the compositor at any size up to 3840×2160.

## The Mac was unlocked by a test (00:32:44 to 01:40:48)

At 00:32:44 the Mac mini's lock screen was unlocked by the test host when my test client
connected. The test host is signed as the everyday host, so it read the everyday host's saved
unlock password from the keychain, and it had been started with `--pair yes`, so it trusted my
test client as its first device: it did what the everyday host does for a paired device. From
00:37 the test host runs with `--no-unlock yes` (and `main.swift` now knows the option) and
pairing closed; pairing was opened once more for under two minutes at 00:58 for this PC's
viewer, with unlocking off. The Mac session told the owner there. No idle lock took the
Mac, so the Mac session locked the screen again at 01:40:48 (the same as Control-Command-Q):
it was unlocked for 68 minutes, with nobody's input in that time. **For the owner:** a test build that shares the everyday host's
keychain item will unlock the Mac for whatever it trusts; test hosts should start with
`--no-unlock yes` by default.

## What is left running

Nothing of the night. On the Mac the test host was stopped at 01:47:31, started once more
at 01:48:26 for the Linux viewer's check above and stopped after it (nothing listens on 7803;
the Mac session confirms in its own note), the screen is locked since 01:40:48, and the everyday host (port 7791) was never
touched. The Mac session's worktree `~/Projects/remoteman-latency` stays, with the test
host's state folder (its trusted devices: my test client, the Mac session's viewer, this PC's
viewer as "blackbox") and logs; delete it when the branches are dealt with. On this PC
`remotemand` and `remoteman-agent` ran untouched throughout; my test hosts were stopped by
pid, and the scratch results are in a session folder under `/tmp` that a restart clears.

## For the owner

- **Merged and released on the owner's word (2026-12-12, morning):** all four pull requests
  are in main as 0.1.25, and the Linux host and viewer 0.1.25 are on the site. The Mac
  builds wait for the owner (the Mac unlocked, and his word in the Mac session); Windows
  builds need this PC started in Windows. What follows was written before that.
- Four draft pull requests, none merged, nothing released: **#95** (this branch), **#96**
  (game controllers, on top of #95), **#97** (the Windows viewer, on top of #95, never run),
  **#98** (the iPhone and iPad viewer's figures and smaller-picture switch, on top of #95,
  built by the Mac session, never run).
- SDR from the Mac is now 8-bit. Nobody has compared it with 10-bit by eye, and only the Mac
  and Linux viewers were run on it; `--sdr-depth 10`
  on the host brings 10-bit back.
- The size setting flips once for a computer saved with "This screen's own" (above).
- Look at the Picture menu on the Mac viewer; nobody has.
- The tick "Smaller while the computer can't keep up" is on by default: say if it should be off.
- Try #97 on the Windows PC before it goes anywhere, and a real controller with #96.
- The Windows host's encode time at 3840×2160 (6.9 ms in a VM against 2.2 on Linux on the
  same card): measure it on Windows itself before anyone works on it.
- Test hosts on the Mac should not be able to unlock it (above).

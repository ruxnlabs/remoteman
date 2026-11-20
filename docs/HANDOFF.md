# Handoff: the Windows host and viewer

Written 2026-11-18 about 09:15 PST, when the owner paused the work to change accounts. Everything was stopped cleanly: no builder, VM or test host is running. `docs/PLAN.md`, section "Windows host and viewer (started 2026-11-18)", has the findings and numbers; this file says where the work stopped and how to pick it up. Check anything here against the machine before relying on it.

## What the owner asked for, in order

1. Plan the Windows host and viewer, with a design of the interface first. Done: the design was approved ("design is fine").
2. Research AMD and Intel GPU support, and whether the Windows apps can be built and tested in the VMs of the kvm-gpupv project. Both done; in the plan.
3. "Yes setup vm", then "Install whatever u need. If it helps we can install it on host too". Done.
4. "Yes start viewer first then host don't stop". In work when paused.
5. "can u pause the work", then "keep everything in handoff". This file.

The owner also pointed out that Guesthouse has a display driver that might help (it does: see below) and that this PC has an AMD iGPU (a Radeon 610M) that could help with AMD work.

## The design

The design sources are in `docs/design/windows/` (13 artboards as `.dc.html` and `canvas.json`): each file's `<style>` block has the colour tokens for light and dark and the control metrics, and the markup has the exact wording. Nobody has checked it rendered. It was drawn from the wording of the Linux viewer, the Mac host and the iPad app; the three earlier design pages were not found.

## What is committed and verified

On `main`:
- `328d708`: `crates/remoteman-core/examples/watch.rs`, a screenless client of the core alone (it builds wherever the core does), and `scripts/headless-host.sh`, a throwaway Linux host on 127.0.0.1:7799 for a viewer elsewhere.
- `61f2859`: `crates/remoteman-viewer-windows`, the viewer's first slice (`remoteman-windows.exe`). Verified by the main session in the VM.
- `927bf37` and this commit: the plan and this handoff.

On branch `worktree-agent-af375683c4a419185`, not merged into `main`:
- `b4778ea` to `ea249fc`: `crates/remoteman-host-windows` (`remoteman-host.exe`) and a Direct3D 11 input for `crates/remoteman-encode`. The first slice, verified: it streams the VM's monitor, and a Linux client on this PC connected to it across the VM's NAT.

## What was stopped partway (may not build)

- **`wip/windows-viewer-ui`, commit `19b06c4`** (one commit on top of `main` at `927bf37`'s parent): the viewer's designed interface, about 4,600 lines: a Direct2D and DirectWrite kit of our own in `src/ui/`, `app.rs`, `pages.rs`, `menus.rs`, and `store.rs`, `status.rs`, `features.rs` ported from the Linux viewer. The builder had just said "Now the Linux viewer's logic" when it was stopped. Nothing of it has been reviewed, and it has not been built since the builder's own last check.
- **`worktree-agent-af375683c4a419185`, commit `53a3d11`**: the start of the host's second slice, 32 lines across the NVENC shim and wrapper, `pipeline.rs` and the Linux test client. Barely begun.

The builders were subagents of the session that wrote this; another account can't resume them. Their briefs, for whoever continues:

**Viewer interface** (in `crates/remoteman-viewer-windows` only). Decided: drawn by ourselves with Direct2D and DirectWrite through the `windows` crate, no toolkit, no second language, nothing beyond MIT/Apache; text fields may be Win32 EDIT controls if that is much cheaper. Order: (1) the kit: layout in device-independent pixels, text, tokens for both themes, button, toggle, radio row, drop-down, card with rows, menu and flyout, dialog, text field, progress ring, tag, scrolling, hover/pressed/focused/disabled, keyboard focus, tooltips, icons from the design's SVG paths; (2) the computers list; (3) pairing by address (the six-digit code step built but gated); (4) connecting with the core's four stages and the failure pages, classified as the Linux viewer's `status.rs` does; (5) the session: our own title-bar command bar with correct hit-testing, the same bar floating in full screen, the figures panel, and the menus that work today (Send keys, Display placement, Picture quality and bitrate limit, Show figures, full screen, Disconnect), asking the host for a new size on resize; (6) Settings and settings for one computer. Controls for what the product can't do yet stay where the design has them, greyed out with "Not available yet", switched on in one file. Checks: a `--ui STEPS --shots DIR` walk that saves a PNG per screen and state, each looked at beside the design; make the exe a GUI-subsystem program. Things to check, not trust: Direct2D needs the device made with BGRA support and may not draw into the 10-bit back buffer (draw the interface into a BGRA8 texture and composite it, or another arrangement that keeps the video 10-bit and copy-free); `Present` must not wait inside the device lock.

**Host, second slice** (in the worktree branch). (1) Close what the first runs left open, using the Linux test client from the PC (`target/release/remoteman-testclient 127.0.0.1:7801 ...`, host listening on 0.0.0.0:7791): a click, the wheel and its pixels-per-notch scale against the Linux host, relative motion, text outside the layout, a live bitrate change and a size change through `configure`, dropped-datagram runs at several rates (one in 40 gave the client nothing: explain it). (2) HEVC used 1 MB where AV1 used 28 MB for the same ten seconds at a 40 Mbit/s target: find out why and fix it if it is ours. (3) A client that doesn't ask for the cursor channel sees no pointer: draw it into the picture. (4) Clipboard and files as the Linux host has them, behind `--allow clipboard,files`. (5) Sound through WASAPI loopback and Opus (the Linux crate links the system's libopus; Windows needs another route that still cross-builds). Later: per-device monitors (needs our own fork of the driver; in a Guesthouse guest the monitor is made at start and `DESTROYMONITOR` is ignored), HDR, the tray interface to the design (from the viewer's kit, which should then become a shared crate), a service for the sign-in screen and Windows' own prompts.

After both: merge the host branch and the interface branch into `main` (both change `Cargo.lock`), confirm `cargo build --release --locked` on Linux, and record it in the plan.

## After the night of 2026-11-18: the host's second slice

On branch `win-host-night-aa0044` (`main` merged in). `docs/PLAN.md`, "Windows host, second slice", has what was run and what it showed. In short: pairing by code through `remoteman-host ctl`, the features list, sound out, clipboard text, files in, mirroring, loss recovery and a monitor of the device's own (the driver's second monitor, attached and detached) work in the VM against the Linux test client and the Linux viewer. Not built: the pointer drawn into the picture for a client without the cursor channel, the tray interface, a service for the sign-in screen, HDR, pictures on the clipboard, files out, a second display for one device. Not run: the microphone (it needs Steam or VB-CABLE in the VM, which needs the owner's word), touch, a real PC with a screen, a Mac viewer.

The VM differs from before in this: the driver's settings allow two monitors, a second "Generic Monitor (Guesthouse)" exists outside the desktop once the host has run since the VM's start, and `C:\rm\steam\SteamSetup.exe` is there unrun. `tools/run.sh` (one host run with a client command on this PC), `tools/obs.ps1` (a window in the guest that writes down the input reaching it, or shows moving text) and `tools/disp.ps1` (Windows' list of displays; run it through `desk.py`) are in `/mnt/data/vms/remoteman-win/tools`.

## The VM and the tools

- `/mnt/data/vms/remoteman-win`: remoteman's own Windows 11 VM, a reflink copy of Guesthouse's test base `offload-test`, on lab slot 2, off. Its claim is a row in `~/.cache/kvm-gpupv-main/notes/handoff.md` (local commits `750ff791`, `79daef9c`, not pushed, with no AI attribution, as that repo's rules ask). The owner's `windows-11` and `offload-test` were never touched.
- `tools/vm.sh take NAME | give NAME | start | stop | run 'POWERSHELL' [SECONDS] | put FILE... | get GUESTPATH LOCAL`: one user of the VM at a time through take and give; `run` is SYSTEM in session 0, one command at a time; `put` lands files in `C:\rm`; `get` prints a harmless "base64: invalid input". Each start holds 16 GiB with the lab for 3 minutes, so a quick restart waits.
- `tools/desk.py 'POWERSHELL' [SECONDS] [--shot LOCAL.png] [--shot-at S]`: runs a snippet in the guest's logged-in desktop session (user `gpupv`), which a window with a swap chain, `SendInput` and the host need. No output comes back: use `--log` and files. It was edited after its last run and not run since.
- In the guest: Rust 1.100 in `C:\rust`, Visual Studio Build Tools 2022 (C++ and the Windows SDK), FFmpeg 9.0 LGPL shared in `C:\ffmpeg`, work files and logs in `C:\rm`. A firewall rule "remoteman-host" allows UDP 7791 in for `C:\rm\remoteman-host.exe`. No git, no WDK.
- A UDP forward: this PC's 127.0.0.1:7801 reaches the guest's 7791. The guest reaches this PC's loopback as 10.0.2.2.
- On this PC: the `x86_64-pc-windows-msvc` target and `cargo-xwin` 0.23.1 (Microsoft's CRT and SDK libraries, licence accepted with `XWIN_ACCEPT_LICENSE=1`), and the same FFmpeg build at `/mnt/data/vms/remoteman-win/ffmpeg`.
- Builds: `FFMPEG_DIR=/mnt/data/vms/remoteman-win/ffmpeg XWIN_ACCEPT_LICENSE=1 cargo xwin build --release --locked --target x86_64-pc-windows-msvc -p remoteman-viewer-windows` (and `-p remoteman-host-windows`, which needs no FFmpeg). Give `FFMPEG_DIR` inline and never export it: a Linux build with it set rebuilds the Linux programs against the Windows FFmpeg.
- Evidence: `/mnt/data/vms/remoteman-win/out/` (the viewer's screenshots) and `out/host/` (frames decoded from the Windows host's stream; `from-linux-client.png` is the cross-machine one).

## Rules that held throughout

- Never test against the everyday Linux host on port 7791: it would add a monitor to the owner's real desktop. Use `scripts/headless-host.sh` (it pairs only with the first unknown device after a start with a fresh `RM_LOGS`).
- Guest GPU work runs on the same RTX 5090 as the live Linux host, so VM runs stay out of the Mac session's measuring windows. It was not running on 2026-11-18, so it got no notice of the day's runs.
- The lab's rules for the VMs: no sudo, only our own copy, kill only what you started and by pid, nothing edited under `~/.cache/kvm-gpupv-main` beyond the claim row.
- Another session of the owner's had the `intel-replay` VM running during this work; it was left alone.

## Open questions for the owner

- The viewer's program is `remoteman-windows.exe`, because `remoteman` is the Linux viewer's name in a workspace build. Packaging can ship it as `remoteman.exe`, or the name can be settled otherwise.
- Signing the display driver for real PCs. The self-signed, per-machine route was only ever meant for VMs.
- Whether to make a second Windows VM on the Radeon 610M for AMD work (the lab has run Windows guests on it; whether hardware encode works in one was not looked into).
- Nothing of today's work is pushed.

## 2026-11-19: remoteman's own display driver, and a native Windows build

On the owner's word, remoteman no longer depends on Guesthouse: the display driver is forked into `windows/display-driver` (RemotemanDisplay) with its own hardware id, control GUID, shared-object names, settings folder and EDID (`RMN0001`), and Guesthouse's VM link taken out. **A host built from this tree no longer talks to Guesthouse's driver**: the VM above needs remoteman's driver installed (the host installer does it) before the host works there again. Everything is now built natively on the owner's Windows PC (`scripts/win-host-installer.ps1`; the driver's `build.ps1` needs only Build Tools and the driver kit's NuGet packages), and the host and the viewer were installed on that PC, a real one with three screens of its own. `docs/WINDOWS-PACKAGING.md` and `windows/display-driver/README.md` have the details.

### Later on 2026-11-19: the service, real-PC screens, and the apps moving to Reactor (in progress)

Uncommitted on `main` after `374c929` (the owner said to commit on main):
- **The host as a service** (`crates/remoteman-host-windows/src/service.rs`, `desk.rs`): the installer registers "remoteman host" (automatic, LocalSystem); it keeps one host running as SYSTEM, windowless, in the console's session and moves it with the console. The host follows the input desktop, its pipe admits the console's signed-in user, files go to that user's Downloads, Ctrl+Alt+Del goes through the service's `SendSAS` (policy `SoftwareSASGeneration` set by the installer, put back by the uninstaller). `remoteman-host ctl log [N]` gives the log without elevation. The old logon task (a console window that killed the host when closed: exit 0xC000013A) is removed by the installer.
- **Real-PC screens** (`display.rs`): with screens of its own the PC never shows the driver's monitors unless a device is connected; the PC's layout is written to `screens.txt` in the state folder before a device's monitor joins and put back exactly afterwards (or by the next host after a crash); an extra display goes right of the rightmost screen; mirror isn't offered (nothing of the PC's own can be captured yet). Windows draws the lock and sign-in screen on the main display only (seen: a device with an extra display got black frames during a lock). Making the device's display the main one while locked was tried and taken out the same hour: it blacked out the owner's own screens at the lock screen. Instead, as on the other hosts (PROTOCOL.md, "A locked host"): a device that comes to a locked PC is asked for the password or PIN (`locked: `), and the host types it into Windows' lock screen (`desk::unlock_with`), checks Windows unlocked, and locks again when the device leaves; a device connected when the PC locks is closed with a `locked: ` reason (`Host::close_client`, new in the core) so its app asks.
- Seen on the owner's PC: sessions from `crates/remoteman-core/examples/watch.rs` on 127.0.0.1 (AV1 and HEVC 1280x720@60, 0 lost), the layout put back exactly after each, the cursor thread following to Winlogon and back at lock and unlock. Not yet seen: the lock screen on the device after `LockWatch`, input typed at the lock screen from a device, sign-out, reboot, the sign-in screen at boot, sound and clipboard as SYSTEM, `--ask`'s box from SYSTEM.
- **Reactor** (the owner, 2026-11-19): both Windows apps move from C# to WinUI 3 in Rust with Microsoft's `windows-reactor` (blurman's patched, vendored copy, pinned windows-rs commit 63a5e3d). Three agents work in worktrees: the host's tray app in Reactor; the viewer's find/wake/microphone/camera/touch; the viewer's HDR/HEVC 4:4:4/variable refresh. The viewer's own port to Reactor comes after their branches are merged.
- A way back: the installer from `374c929` (logon task) is at `C:\rm\installer-backup\remoteman-host-setup-0.1.0-logon-task.exe`.
- **Seen across machines (2026-11-19, with the Mac session):** the Mac viewer paired with this PC's host over the LAN (10.0.0.76:7791) and got AV1 1920x1080@60, its clicks, scroll and sound; this PC's Win32 viewer (`target\release\remoteman-windows.exe HOST:PORT --pair --input-demo --sound --stats`) got the Mac test host's HEVC 1920x1080 at ~184 frames a second (age ~5 ms, 0 lost) and its click, keys h/i/Return and scroll all landed on the Mac. Two host bugs found and fixed: (1) Windows 11 restores windows it remembers for a monitor when that monitor returns, so the owner's windows appeared on a device's extra display (and were left off-screen when it went): `display::sweep` now moves windows off a device's display at join (for 3 s) and before it leaves; (2) a text event sent as one `SendInput` batch came out as the first word and then the last character repeated: now one character at a time (also for the lock-screen password). `watch --type TEXT` sends a text event for testing.
- **The Windows host announces itself** (DNS-SD `_remoteman._udp`, `advertise.rs`): seen from the Mac with `dns-sd -B/-L` and in the Mac viewer's nearby list (BLACKBOX.local:7791, v=0, fp, os=windows, the LAN card's MAC), from a `--announce-test` instance; not yet in an installed build.
- **The Reactor installer ran for real (2026-11-19 19:41 PST)** on the owner's PC, over the Inno install with the service: one UAC prompt, the owner's "worked nice"; afterwards the host's identity and both paired devices were kept, one Settings > Apps entry ("remoteman host 0.1.0", `uninstall.exe --uninstall`), Inno's entry and `unins000.*` gone, the service running without `--ask`, Remoteman Host (the Reactor tray app) running and in HKLM Run, and the host announcing itself as BLACKBOX. Built from `worktree-agent-a1e78cd8e7a5e995f` with `scripts\win-host-setup.ps1 -Payload` (19.4 MB). Not yet run: its uninstall, a fresh PC.

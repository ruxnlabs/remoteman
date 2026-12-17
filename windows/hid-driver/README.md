# Remoteman HID

One KMDF 1.33 source driver for Windows 11 x64 exposes four HID top-level
collections through VHF: absolute mouse (IDs 1 and 3, with vertical wheel and
horizontal AC Pan), NKRO keyboard (ID 2), relative mouse (ID 4, with vertical
wheel and horizontal AC Pan), and Consumer Control (ID 5, seven media/volume
buttons). Version 0.1.0.5 adds `RMH4`, `RM_HID_IOCTL_INFO`,
`RM_HID_IOCTL_SUBMIT_NKRO`, bounded transient VHF release retries with PnP
restart recovery (`WdfDeviceFailedAttemptRestart`), a WDF device interface GUID,
TraceLogging (`Remoteman.HID`), non-zero virtual VHF VID/PID/version metadata,
and embedded `VS_VERSION_INFO` resources while keeping `RMH2` and `RMH3`
backwards compatible. The Windows host defaults to SendInput. An administrator
can select desktop HID or a separate window-bound lab mode. The Viewer needs no
driver. With the optional `input_relative_start_v1` offer it can select the
games mouse before the first movement using an ordered zero delta.

## Device Manager

Package 0.1.0.5 names the parent under **System devices** and its service
**Remoteman HID**. Use **View → Devices by connection** to see the VHF
device underneath it and the four collections (absolute mouse, NKRO keyboard,
relative mouse, consumer control). Windows supplies their individual class
drivers and names. The hardware ID `Root\RemotemanHidLab`, service key, legacy
`\\.\RemotemanHidLab` symbolic link, and `RMH2`/`RMH3` host interfaces remain
compatible alongside the new device interface GUID. Update the existing device
with a newly validated and signed package. Editing an installed INF invalidates
its catalog.

## Desktop input on Windows x64

For relative input use a signed 0.1.0.3 or later build and verify that both mice
and the keyboard start on the test console. The previously tested
0.1.0.2 device supports the absolute mouse and keyboard only.
Set `RM_INPUT_HID=desktop` in the host process environment at startup.
For an installed service, preserve the other service-specific environment
entries and restart the service when the desktop is free. The console
worker inherits this setting. The serial worker must be enabled
(`RM_INPUT_WORKER=1` or unset). To return to the default remove the HID
setting and restart the host. An incompatible platform or worker setting
rejects the desktop connection.

Only a paired, authorized lead may send input on an unlocked local
`WinSta0\Default` console. Joined devices can watch. The first permitted
event opens the writer. The desktop host requests v3 first and can
negotiate v2 on a fresh handle with an older driver. If no writer can
be established, the connection uses the native backend under the same
desktop and permission checks.
A failed report, lost authorization, detected lock or session change
closes the writer. Reconnect after resolving the cause. The host cannot
observe a switch entirely between checks. HID reports affect the desktop
and may reach a different foreground window if focus changes.

Absolute motion and positioned clicks use the absolute mouse on a single
matching, unclipped screen at (0,0). A normal key or modifier uses the
HID keyboard. With v3, relative motion selects the second mouse for
deltas, button changes and vertical wheel steps. With v2, relative motion
and scrolling use the native path. Multi-monitor positioning, horizontal
and diagonal scrolling, text, media keys, overflow beyond six held
ordinary keys, pen, touch and gamepad retain their native paths. A held
key or mouse chord keeps its original owner across mode changes. The host
never retries a submitted HID report through SendInput.

Inspect `remoteman-host.exe ctl status` during the connection. In `input`,
`requested` names the setting. `state` and `reason` explain the current
selection. `active=hid-v3` or `active=hid-v2` shows the negotiated version.
The per-connection `hid_mouse` and `hid_keyboard` counters track accepted
reports. `hid_relative` counts the ID 4 subset of `hid_mouse`.
`native_routed` counts events sent to the native path, including display
selection. None of these counters confirms delivery to an application.

For a passive check run `hid-receiver.exe --desktop 180 > NEW.json` in
the connected desktop. The duration is 1 to 240 seconds. In the Viewer,
make two left clicks, hold Shift and drag with the left button. Release
the button first and then Shift. Verify `success`, `no_stuck`, the reported
hardware origins and rising host counters together. The receiver opens
no HID handle, sends no input and does not enable HID. Esc cancels.

To check the second mouse, run `hid-receiver.exe --relative 180 > NEW.json`
on the test console. Focus its window in Desktop (absolute), release the
button and choose Games (relative). Hold the mouse still while capturing
it in the Viewer. Click and release the left button once before moving.
Then move in all four directions, drag with the left button and release.
The wheel is optional. Movement before or during the first click ends the
test with `motion_before_click`. A later click cannot satisfy that check.
The receiver reads foreground Raw Input and queries the mouse's HID
capabilities. It stops on Esc or focus loss. Verify `success=true`,
`report4_caps=true`, `click_before_motion=true`, `absolute_packets=0`
and `no_stuck=true` alongside
`active=hid-v3` and a rising `hid_relative` counter. Matching capabilities
identify the report layout. They cannot uniquely identify the driver.

## Laboratory precautions

**HID input is system-wide.** Use an isolated, unlocked local test console
with a single monitor at (0,0). The Windows foreground can change between
the last check and delivery of a queued report. Keep other applications
closed and never use a real session for the first driver trial. The local
window and driver both have independent shutdown paths.

## One device check with a Viewer operator

The separate `hid-viewer-trial` example runs one fixed Shift-drag inside
its own foreground window on a reserved Windows test desktop. The existing
host handles the two confirmations. The trial sends the gesture to the
driver locally and measures only the Windows part of the path.

1. Build with `cargo build --release -p remoteman-host-windows --example hid-viewer-trial`.
   Run `hid-viewer-trial.exe once > NEW.csv 2> NEW.log` from a private,
   access-controlled directory in the visible test session with device access.
2. Move the pointer over START without clicking. Tap Enter, then tap Space
   within 15 seconds of the second prompt. Keep the pointer still. Esc
   cancels. The prompts require injected Viewer key events. A fresh
   acknowledgement is required for every invocation.
3. Check both the process exit code and `python3 -IB tools/read-hid-lab.py NEW.csv`.
   The test checks the hardware origin reported by Windows, the press at
   client pixel (160,140), release at (480,190) and the final button state.
   The origin field cannot distinguish a physical mouse from a virtual one.
   Keep other input devices idle. One sample gives no latency distribution.

The original hid-lab tool and the lab receiver retain their local Space requirement.

## One supervised comparison from the Viewer

The separate `hid-viewer-compare` example runs exactly three blocks of
SendInput Array, HID, HID, SendInput Array on the reserved single-monitor
desktop. Build with `cargo build --release -p remoteman-host-windows --example hid-viewer-compare`.
Run `hid-viewer-compare.exe abba > NEW.csv 2> NEW.log` in the visible session.
Point to START without clicking, tap Return and release it, then tap Space
after the second prompt. This confirms twelve Shift-drags in one window.
Leave the controls idle. Esc cancels the series.

The first gesture begins in START. Each following gesture requires neutral
controls at the exact previous endpoint B before pressing Shift. The pointer
must remain at B until the positioned press at A. The window retains capture
for the series and checks focus and desktop before each submission.
The four-second series limit starts after confirmation. A failed trial
stops the run. There is no automatic retry or fallback.

Check exit status, the origin and release checks in NEW.log and
`python3 -IB tools/read-hid-lab.py NEW.csv`. Position and Press share a call.
Extra or coalesced moves may reduce timing coverage. This is a small,
single-threaded Windows measurement with six observations per method and
three paired block differences.

## Supervised Viewer to Windows trial

1. Use a signed device supporting RMH2 on the test console. Check
   the standalone comparison below first. Exit it to free the device.
2. Build the Windows x64 host and receiver with
   `cargo build --release -p remoteman-host-windows --bin remoteman-host --example hid-receiver`.
   Keep `hid-receiver.exe` beside `remoteman-host.exe` or in its Cargo
   `examples` directory. Keep both in a trusted, access-controlled folder.
3. Use a separate test host process with `RM_INPUT_HID=lab`, the serial
   worker enabled and its usual authenticated Viewer. The host must have
   device write access. Keep the existing desktop resolution and mirror it.
   The host fails the connection if the device or the v2 handshake fails.
   It does not unlock Windows, wake the pointer, emit trial SendInput
   events, or advertise synchronous click samples in this mode. A joined
   device can only watch. The lead connection alone can send reports.
4. On that same console run `hid-receiver.exe 120 > NEW.csv` in a command
   prompt with a new filename. The receiver waits up to 60 seconds for
   a local Space press and release. The test duration is 1 to 240 seconds,
   default 120. Keep remote keys and buttons up until the local window
   shows **Test aktiv**. The first claim consumes the grant. A reconnect
   requires a new receiver trial.
5. In captured Desktop mode, click the stationary crosses marked with their
   pixel coordinates. Drag with and without Shift. Use only Shift, A–Z
   and the number row. The trial excludes system, media and other modifier
   keys. The driver accepts the wider keyboard format documented below.
   Relative capture, other displays, pen, touch, gamepad, text and horizontal
   scrolling are outside the trial. A vertical wheel notch is 50 protocol
   pixels. The viewer's eligible direct primary click uses the same
   `ButtonAt` event as the normal backend.
6. End with Esc on the Windows console. Focus, desktop, session or geometry
   changes invalidate the trial. The receiver stops after two seconds
   without host checks. Close the test connection before another trial.
   Leave `RM_INPUT_HID` unset to use SendInput. An input failure
   never triggers a retry through another backend.

The receiver records only its own observed button and key edges, physical
client coordinates, Shift state and QPC ticks at dequeue and dispatch.
The `#rm-hid-window-v1` CSV ends with the stop reason and counts.
It contains no characters, key codes, remote IDs or unique device marks.
Local input can also be observed. Check the known targets and counts,
and keep this file separate from the tagged SendInput timing corpus.
This window cannot establish per-event network latency or device origin.

## Local comparison

Build the separate test window from the repository root with
`cargo build --release -p remoteman-host-windows --example hid-lab` on
Windows x64. No driver is required for the three SendInput modes.
The HID mode requires a properly signed and provisioned lab device.
The unsigned cross-build only checks that the sources compile and link.

Use an isolated, single-monitor Windows test console. For one fixed
Shift-drag trial run `hid-lab.exe separate`, `hid-lab.exe array`,
`hid-lab.exe combined` or `hid-lab.exe hid`. Array submits one call
with two entries per button edge, including the position at release.
Combined uses one entry with both flags. Separate confirms the target
before the press. The HID mode uses separate keyboard and mouse reports.

For a comparison in the same window use `hid-lab.exe abba`. An optional
argument of 1, 2 or 3 selects the number of blocks. Every block contains
Array, Hid, Hid, Array in that order. For **each** trial, move the pointer
to START and press and release Space locally. Leave the devices idle until
the next prompt or exit. Esc cancels. The trial stops on a change of focus,
desktop, console, capture, target coverage or geometry. Closing the
HID handle lets the driver release the last accepted mouse state before
Shift, including after an I/O timeout. A queued event can still arrive.

Capture stdout in a new file per invocation. In a Windows command prompt
use `hid-lab.exe abba > trial.csv` with a fresh file. Check the process
exit code and every `#valid=true`. Inspect missing and duplicate messages and the signed
client coordinates for A and B. Extra moves have no latency sample.
A move at A may be coalesced with the press in a combined submission.
`#position_to_press_us` runs from the first position submission until
the window dequeues the down. In separate mode it includes waiting for
the window to confirm A and rechecking the target before pressing.
`#position_to_press_submit_us` measures this gap between calls.
The Press row starts at the individual press submission. These local
measurements exclude the network, screen presentation and physical input.

Use `python3 -IB tools/read-hid-lab.py trial.csv` from the repository root.
Each numbered CSV block includes the monitor geometry and QPC frequency.
The original columns remain in order. The two appended timestamps mark API
return and entry to the window procedure. Every accepted API call has one
`#call` record with submission, return and completion ticks. An asynchronous
driver request can return before completion. The same thread pumps the
window after the call completes, so the dequeue timestamp also includes
time spent in the call and waiting for I/O. It cannot tell when Windows
first made the message available. Additional moves have no independent
submission time. The primary comparison is submission to window procedure
for Press, Release, ShiftDown and ShiftUp. Negative HID-minus-Array values
favor HID. One to three blocks are a functional check with small samples.

## Build and offline acceptance

In a Visual Studio developer prompt with the matching Windows SDK and WDK,
build from this directory. The project produces unsigned output and has no
deployment step. Normal Windows driver signing requirements apply.

```bat
msbuild RemotemanHidLab.vcxproj /t:Build /p:Configuration=Release /p:Platform=x64
```

All build paths produce unsigned binaries. Follow the [package procedure](#package-validation-and-signing)
before a device trial. The INF in the source directory is a template.

For the offline check, set `OUT` to an existing capture directory. The
tests parse the actual descriptor, check every 16-bit encoding on each
relative axis, and exercise negotiation, mouse ownership, deadlines and
cleanup without a Windows device.

```sh
cc -std=c11 -Wall -Wextra -Werror tests/reports.c -o "$OUT/reports"
"$OUT/reports"
cc -std=c11 -Wall -Wextra -Werror tests/lease.c -o "$OUT/lease"
"$OUT/lease"
```

## Package validation and signing

The commands below run from the repository root. They neither install a device
nor add a certificate to a trust store. Keep all output outside the checkout.

1. Prepare `RemotemanHidLab.sys`, its matching `RemotemanHidLab.pdb` and
   the original `RemotemanHidLab.inf` in a single input directory. Use the
   release x64 build above or the native x64 MSVC tools with matching SDK
   and WDK headers and libraries. Pass the folder containing the x64
   `cl.exe` and `link.exe` and the respective unpacked kit roots. The
   helper writes the three input files and hashes to `NEW_BUILD\input`.
   Check the resulting PDB against the SYS before signing.

   ```powershell
   .\tools\build-hid-x64.ps1 -VcBin C:\Build\VC\bin\Hostx64\x64 -WdkC C:\Build\WDK\c -SdkC C:\Build\SDK\c -OutDir C:\Build\NEW_BUILD
   ```

   For an offline cross-build with LLVM, merge
   the `c` trees from the matching Microsoft.Windows.WDK.x64 and
   Microsoft.Windows.SDK.CPP NuGet packages in a private kit directory.
   Kit 10.0.28000.2526 uses header and library version 10.0.28000.0.
   The build checks the CodeView GUID and age against the PDB and writes
   the three files and `BuildHashes.sha256` to `NEW_BUILD/input`.
   Keep the manifest with the build inputs and the kit out of distributions.

   ```sh
   tools/build-hid-x64.sh /path/to/merged/c NEW_BUILD
   ```

   The 0.1.0.0 cross-build passed package validation and failed to load
   on Windows 11 build 26300 with Code 39 and status 0xC0000018.
   Verify the running device and all three HID children separately on Windows.

   For a native Visual Studio build, first confirm the PDB matches the
   binary with the SDK's `symchk RemotemanHidLab.sys /s .` in the input
   directory. Use the original INF template. Record the three hashes at
   the build machine before transferring the inputs.

   ```powershell
   'inf','sys','pdb' | ForEach-Object {
       $file = "RemotemanHidLab.$_"
       $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash
       "$hash  $file"
   } | Set-Content -Encoding Ascii -LiteralPath BuildHashes.sha256
   ```

2. On Windows, use the matching WDK tools. The following example uses
   the unpacked WDK NuGet package. For an installed kit use its Windows
   Kits\10 root and the corresponding XML path. The destination must be
   new. Pass the API list to include the x64 Universal API check.

   ```powershell
   $kit = 'C:\Build\WDK'
   .\tools\validate-hid-package.ps1 -InputDir C:\Build\input -OutDir C:\Build\checked -KitRoot $kit -ApiValidatorXml "$kit\c\build\10.0.28000.0\universalDDIs\x64\UniversalDDIs.xml"
   ```

   The script checks the staged files against the build manifest.
   StampInf preserves the source DriverVer and sets KMDF 1.33.
   [InfVerif](https://learn.microsoft.com/en-us/windows-hardware/drivers/devtest/running-infverif-from-the-command-line)
   checks both Windows Driver and signature requirements. ApiValidator
   checks the imports. [Inf2Cat](https://learn.microsoft.com/en-us/windows-hardware/drivers/devtest/inf2cat)
   creates the Windows 11 x64 catalog. MakeCab and Expand round-trip the
   four files in a single subdirectory. Preserve the resulting unsigned
   `checked\RemotemanHidLab.cab` and record its SHA-256. Rebuild the
   catalog and CAB after any change to the driver or stamped INF.

3. Optional offline test. On a build machine with OpenSSL, osslsigncode
   and Python 3, sign copies of the SYS and CAT from the checked directory.
   The command uses a new seven-day code-signing certificate, removes the
   private key, and verifies the signatures against the specific public
   certificate. It never writes to the original package. The separate
   test files are for file verification only. Do not install them, trust
   the test certificate, or include it in a submission.

   ```sh
   tools/test-sign-hid.sh checked/RemotemanHidLab NEW_TEST
   ```

   On Windows run the mandatory membership check for the test package.
   Windows computes the INF and SYS digests and compares them with the
   catalog and the original files. The check allows an embedded signature
   to change without changing the Authenticode digest.

   ```powershell
   .\tools\test-hid-membership.ps1 -PackageDir C:\Build\NEW_TEST -SubmittedDir C:\Build\checked\RemotemanHidLab
   ```

   The Microsoft attestation check below must reject the self-signed package.

4. For a Microsoft test submission use the **original unsigned CAB**.
   The [hardware dashboard requires an associated valid EV certificate](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs).
   Sign a copy of the CAB with a registered signing identity and a SHA-256
   timestamp using the provider's approved process. Verify the signed copy
   with `signtool verify /pa /v /tw RemotemanHidLab.cab` and check its signer
   against the registered identity. Submit only the approved copy through
   [Partner Center attestation](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation).
   Microsoft supplies a new catalog. Keep the unpacked return together and
   verify it using the Windows SDK's SignTool.

   ```powershell
   .\tools\verify-hid-signature.ps1 -PackageDir C:\Build\Returned -SubmittedDir C:\Build\checked\RemotemanHidLab -SignTool 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.28000.0\x64\signtool.exe'
   ```

   The verifier checks the specific catalog, both catalog members and
   the embedded SYS signature. It targets the Microsoft attestation EKU
   and compares the returned files against the submitted build. Use the
   original CAB contents as the reference, separate from the return.
   [Production certification](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings)
   uses the separate HLK/WHCP process. File verification alone does not
   prove that the target machine's driver policy will accept the driver.
   Before a user deployment, test enumeration of one root device,
   pointer mapping, release on close or timeout and suspend/resume in an
   isolated x64 lab with the intended Windows protection settings.

## Writer contract

Open `\\.\RemotemanHidLab` (or discover via `GUID_DEVINTERFACE_REMOTEMAN_HID`)
for write with no sharing. The device ACL permits SYSTEM and administrators.
Only the opening user-mode process and file object can submit. Use one
outstanding request at a time.

Use the buffered write IOCTLs defined by `protocol.h`. `INFO` (`0x0022A00C`)
takes no input and returns the 32-byte `RM_HID_INFO` structure (max ABI,
driver version, feature bitmask, lease duration, virtual VHF VID/PID, and
submit-error diagnostics) before or after `BEGIN`. All other IOCTLs return zero
bytes. Send `BEGIN` (`0x0022A004`) once with exactly four ASCII bytes:
`RMH4` enables IDs 1 through 5, AC Pan in byte 7 of IDs 3 and 4, extended
Page 7 keys (`0x67`, `0x85`, `0x8C..0x91`), and `SUBMIT_NKRO` (`0x0022A010`,
21-byte NKRO keyboard bitmap). `RMH3` enables IDs 1 through 4 (with zero byte 7),
and `RMH2` enables IDs 1 through 3 only. The version is fixed for that writer.
If an older driver rejects `INFO` or `RMH4`/`RMH3` with an invalid request or
revision mismatch, close that handle and open a fresh one for the next lower
version.

`SUBMIT` (`0x0022A000`) takes exactly nine bytes. Byte zero is the report ID.
For ID 2 via `SUBMIT`, the driver expands the 6KRO array into the 21-byte NKRO
keyboard report sent to VHF. `SUBMIT_NKRO` (`0x0022A010`) takes the 21-byte
NKRO report directly (`RMH4` only). `HEARTBEAT` (`0x0022A008`) takes no payload
and injects no input.

| ID | Bytes 1 through end | Bytes submitted to VHF |
| --- | --- | --- |
| 1 | Five button bits, X and Y as two unsigned little-endian 16-bit values in 0..32767, three zeros | 7 |
| 2 (`SUBMIT`) | Modifier bits E0..E7, one zero, six distinct nonzero page-7 usages or empty slots (zero) | 21 (expanded to NKRO bitmap) |
| 2 (`SUBMIT_NKRO`) | Modifier bits E0..E7, 19-byte key bitmap (bit `u` at byte `2 + (u >> 3)`, bit `u & 7`) | 21 |
| 3 | Five button bits, four reserved zero bytes, signed vertical wheel in -127..127, signed AC Pan in -127..127 (`RMH4`, zero on `RMH2`/`RMH3`), one zero | 8 |
| 4 | Five button bits, dx and dy as signed little-endian 16-bit values in -32767..32767, signed vertical wheel in -127..127, signed AC Pan in -127..127 (`RMH4`, zero on `RMH3`), one zero | 8 |
| 5 (`RMH4`) | Seven consumer button bits (Mute, Vol+, Vol-, Play/Pause, Next, Prev, Stop), seven zeros | 2 |

Under `RMH2`/`RMH3`, ID 2 accepts usages 0x04..0x65, 0x68..0x73, 0x7F..0x81 and
0x87..0x8B. Under `RMH4`, ID 2 also accepts 0x67 (Keypad `=`), 0x85 (Keypad
Comma) and 0x8C..0x91 (International 6..9 / LANG 1..2), while volume/media keys
use the native Consumer Control collection (ID 5). IDs 1 and 3 share the
absolute mouse. Only ID 1 supplies its X and Y. ID 3 updates buttons, vertical
wheel and AC Pan without moving. ID 4 has its own Mouse application collection
with one relative X/Y pair, one vertical wheel and one AC Pan. Duplicate value
capabilities within a mouse collection caused Code 10 with
HIDP_STATUS_BUFFER_TOO_SMALL in 0.1.0.1.

Each mouse report carries the complete five-button mask for its mouse.
The high three bits must be zero. A zero mask on the other mouse leaves
the current drag intact. The driver rejects a nonzero mask on the other
mouse while any button is down. To switch, release the original mouse
first. A neutral ID 3 releases the absolute mouse and a neutral ID 4
releases the relative mouse. Both use eight zero bytes after the ID.

The serial host worker checks local eligibility every 100 ms and before
delivery. While holding a key, button or consumer control it renews the lease
with accepted reports or a heartbeat after 500 ms of inactivity. The independent
KMDF timer expires a hold at two seconds. A late report cannot revive it.
An idle writer holds nothing and needs no heartbeat. Invalid requests
never reach VHF. During a hold they freeze the deadline and allow only
neutral reports for the owning mouse, keyboard and consumer control until all
controls are up. The supplied client closes on any I/O failure. After an
unconfirmed cancellation it keeps the buffers alive and refuses to
reopen until completion is proven.

On timeout, cancellation, VHF failure, handle cleanup or D0 exit, the
driver revokes the writer and releases the accepted state. Mouse buttons
go up first via ID 3 or 4 on the owning mouse, then keyboard modifiers
and keys via ID 2 (21-byte neutral NKRO report), then consumer controls via
ID 5. All release payloads are zero, so cleanup never replays a position, delta
or wheel step. Transient VHF backpressure (`STATUS_NO_MORE_ENTRIES` or
`STATUS_INSUFFICIENT_RESOURCES`) during cleanup retries up to five times at
2 ms intervals; if a release still fails, the driver logs via TraceLogging
(`Remoteman.HID`) and reports `WdfDeviceFailedAttemptRestart` so PnP can cleanly
reinitialize VHF instead of permanently disabling the device.

The [VHF source driver guide](https://learn.microsoft.com/en-us/windows-hardware/drivers/hid/virtual-hid-framework--vhf-)
describes the device-specific lower filter and the WDK library.
[Default buffering](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/vhf/nf-vhf-vhfreadreportsubmit)
permits immediate buffer reuse. A successful submission confirms VHF
acceptance. Measure window delivery separately. The driver stops submissions before
[synchronous deletion](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/vhf/nf-vhf-vhfdelete).
The [KMDF queue cancellation callback](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdfio/nc-wdfio-evt_wdf_io_queue_io_canceled_on_queue)
covers requests handed back from the caller-context callback.

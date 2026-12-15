# Remoteman GPUI replay for macOS

This local comparison opens a GPUI 0.2.2 window with the shared Remoteman palette and buttons. A GPUI session bar follows the layout of the Linux viewer. It shows the recording header and updates actual presentations per second using Metal's presented handler. Click Pause or use Space to stop and resume the recording. Use Hide bar or ⌘B to hide it. Click the picture or use ⌘B to show it. The window closes at the end of playback.

GPUI's AppKit handle supplies the host NSView. A sibling view below it owns the video CAMetalLayer. The Apple Recording, Bitstream, VideoDecoder and VideoRenderer sources handle the RMREC stream, hardware decode and Metal conversion. The renderer wraps the CVPixelBuffer planes through CVMetalTextureCache, draws on arrival and keeps the newest pending frame. GPUI receives controls, stream metadata and a one-second scalar presentation count. macOS composites the two surfaces.

From this Remoteman worktree on the test Mac:

    export DEVELOPER_DIR=/Applications/Xcode-27.2.0.app/Contents/Developer
    cargo build --locked --release -p remoteman-mac-replay
    ./target/release/remoteman-mac-replay ../../remoteman-mac-ab/motion.rmrec

The standalone directory next to this worktree contains the same executable and its Swift library. To start hidden, pass --hide-bar. To replay a prefix, pass --seconds 24. RM_REPLAY_TRACE=/absolute/path/run.csv enables the CSV and prints a window audit each second. Use a fresh trace path per run and allow the replay to finish so it can write the trace. Performance runs use the regular executable without the UI test driver.

The trace joins frames by recording frame number. The decoded row carries the VideoToolbox callback time and decode input time. The drawable row records acquisition start and completion. GPU and display rows use command-buffer gpuEndTime and drawable presentedTime. All timestamps are monotonic nanoseconds. Only positive presentedTime values are counted. The measurement covers local decoder callback to presentation, with independent frame intervals computed from consecutive presentedTime values.

This prototype plays a local recording at the refresh rate declared in its header, as the Swift reference does. The benchmark covers SDR HEVC 4:4:4 playback on the PD34. The user-facing controls operate the recording and its window. Connection management and remote input belong to the full viewer.

## Remoteman Viewer for macOS

On the Apple silicon build Mac, run from the Remoteman worktree:

    DEVELOPER_DIR=/Applications/Xcode-27.2.0.app/Contents/Developer tools/build-viewer-app.sh
    open "../viewer/Remoteman Viewer.app"

Rebuilding replaces the bundle on disk. A viewer that was open during the build
keeps its loaded executable and libraries. To open the new binary alongside
that session, use `open -n "../viewer/Remoteman Viewer.app"`. For an acceptance
test, give this new instance the separate `--state` directory described below.

Finder opens the same Rust/GPUI computer list, settings pages and pairing dialogs used by the Windows and Linux viewers. Select a saved computer to connect, or choose **VM koppeln** to enter an address and an optional display name. **Nur speichern** adds the computer for later pairing. **In der Nähe** opens a small window that searches the local network with Bonjour. Choose **Hinzufügen** beside a discovered VM to save it for pairing. Closing the window ends the search. Each VM opens in its own session window and the library stays open. Connecting to an open VM brings its existing window to the front. The Remoteman icon in the macOS menu bar lists all open VM sessions and **Remoteman** returns to the library. The monochrome buttons beside each name minimize, toggle full screen, and close that window, in that order. Closing **Remoteman** keeps the VM sessions open. **Alle schließen** disconnects every session and quits the viewer. Each saved computer has a menu for its settings, address and removal. Computers with a known MAC address can be woken separately or woken before connecting. The macOS platform adapter connects these controls to the native computer store, discovery service and Rust client.

The installed viewer and this bundle use the computer list and client identity in Application Support/remoteman. The new bundle has its own ID and reads the installed viewer’s preferences as defaults. To use a separate computer list, identity, preferences, pasteboard and downloads directory, open a new instance with a test state directory. An optional positional argument opens a uniquely named saved computer.

    open -n "../viewer/Remoteman Viewer.app" --args --state /path/to/test-directory

The viewer follows the macOS language preference, including the language set for this app. English and German are available. English is the fallback when neither is in the preferred list. The language setting defaults to **System default**. Choose **English** to use English regardless of the macOS preference.

Open **Einstellungen** from the sidebar or press ⌘, to show preferences in the main window. **Zurück** and Escape return to the previous view, including a running session. Move the pointer to the top of the video to show the session controls. A preference can keep them visible in windowed mode. **Desktop & Code** prefers HEVC 4:4:4 for fine text. **Geringe Latenz** requests 4:2:0 and prefers HEVC. **Ausgewogen** uses the hardware decoder order. **Beste Bildqualität** prefers full chroma and allows up to 300 Mbit/s. **Spiele** prefers 4:2:0, limits refresh to 120 Hz and adjusts the bitrate ceiling to the picture size and rate. Explicit bitrate limits take precedence. Profiles can be set globally or per computer. A change to the active profile reconnects the session. The toolbar reports the negotiated picture format and actual presentation rate.

The native ViewerView handles video and input. Both displays use VideoToolbox and Metal with two drawables per layer. When the host supports a second display, open it from **Anzeige**. Closing that window leaves the first connected. Only the focused VM receives input, plays remote audio, or shares this Mac’s microphone and camera. Focusing its second display keeps those devices with the same VM. Switching to the library or another app suspends them for every VM. Host capabilities determine available audio, microphone, camera, clipboard, file and input actions. Closing a VM’s primary window disconnects that VM. Closing the library window keeps all sessions running. Use the menu bar icon to show the library again.

Use **Bild** for resolution, frame rate and bitrate. **Anzeige → Vorschaubild speichern** saves the current frame to the computer card. To refresh it on disconnect, enable **Vorschaubild beim Trennen speichern** in Mac settings. Send one or more files through **Teilen** or by dropping them from Finder onto the picture. The transfer menu shows progress and can cancel the current file.

With **Follow window size**, leaving full screen for a smaller window scales the desktop locally so open windows keep their positions. The Mac window adjusts to the picture's aspect ratio to avoid black bars. To resume matching the remote resolution to the Mac window, resize the window or choose **Picture → Resolution → Match window size now**. Drag the computer name in the floating controls to move the Mac window.

Use the controller button between **Input** and **Stats** to switch the main picture to 4:2:0 with an 80 Mbit/s ceiling for this session. The display resolution and refresh rate stay the same. The host can reduce the video bitrate further when frames are lost. Click the controller again to restore the previous decoder preferences and bitrate limit. A limit you choose manually while gaming stays in effect. The video may pause briefly when the encoder switches. The lower rate can reduce queueing during games. Fine coloured text can look softer in 4:2:0.

The chart button and **Picture → Connection statistics** toggle the same draggable Stats card. The header shows the stream resolution and nominal refresh rate. Three independent graphs cover the last 30 seconds of displayed FPS, incoming video bitrate and the latest ping round trip from the Mac to the host and back. RTT excludes decoding and display time. The card refreshes twice a second and the host normally answers a ping once a second. Missing replies leave a gap after three seconds. Use **Show statistics when connecting** to open the card automatically.

The Mac session renders the card with Core Graphics and Core Text in the video’s Metal pass. Dragging only moves the texture. Click the card to focus its controls. Tab and Shift-Tab cycle through them, Return or Space activates the selection, and the arrow keys move the card. Hold Shift to move by one point. Escape or a click outside returns focus to the picture. Release mouse capture before interacting with the card. If the texture or shader is unavailable the original SwiftUI card takes over. For a local comparison, launch the executable with `-disableMetalStats YES` to request SwiftUI for that run.

The details view tracks the session maximum from GPU completion to Metal presentation and the number of frames exceeding 10 ms. These counters include only fresh video frames with both timestamps. The last 64 submissions can receive late callbacks. **Grid** counts runs of at least 30 consecutive presentation intervals within 5 µs of whole refresh periods. Changing displays or rates resets this count. A dash indicates a variable or unknown refresh interval. The pattern alone cannot identify the compositor or direct display path.

**Picture → Prefer newest frame when delayed (experimental)** is off by default. After more than 2 ms waiting for a drawable, the primary viewer can replace a pending video frame with a newer decoded frame from the same decoder and format. The option trades possible frame skips for fresher content during a backlog. It applies immediately to this window and is remembered for future windows.

Orange and red triangles mark RTT at 50 and 100 ms respectively. The lost-frame count covers the session, with orange for one or two new losses in the last two seconds and red for three or more. Received FPS, median decode time and video format are also shown.

Click **Video latency** to switch between the graphs and the stages of one displayed frame. With timing from the primary Windows stream, the headline covers the end of encoding through Metal presentation. The last row includes capture and encoding too. The viewer selects the median frame and the 95th percentile from the last half second of frames with complete timing. If no encoder timings are available, the subtitle changes to **Capture → display** and the host and network appear together. A dash means no valid sample.

The host measures the time before, during and after the encoder call up to send. The Mac measures preparation, VideoToolbox decode and time until Metal reports presentation. Transport includes all fragments, queueing and reassembly. Quantities spanning two clocks carry an ≈ sign. The clock estimate shows half of the round trip used for synchronization. Clock drift and different routes in each direction affect accuracy. This measurement excludes input, game simulation and the physical panel response.

**Click → picture change** shows the average, the latest valid reading and the number of matches among all clicks since connecting or pressing the reset arrow. The viewer automatically measures mouse presses forwarded in the primary remote picture, even while Stats is closed. It times each mouse-down on the Mac to the first Metal presentation with a significant video change within 24 source pixels of the click. Frames already received when the button went down cannot be responses. The viewer excludes its local cursor. For a captured mouse with a hidden remote pointer, it checks the picture center.

Both timestamps use the Mac clock. This includes the trip to the host, application response and returning picture, up to presentation. Mouse hardware and physical panel response are outside the measurement. Animations, hover effects and a cursor embedded in the video can trigger it. A distant or subtle change may go undetected. Only matches within 1.5 seconds enter the average. The viewer tracks up to four pending targets at once. A new press in an overlapping area replaces the prior unresolved press so one change only counts once for that area.

The session capsule has microphone, camera and speaker controls. The camera button and **Teilen → Kamera teilen** both toggle this Mac’s camera for the remote session. The speaker popover controls the current Windows or Linux output device on a host advertising `output_volume`. A slider changes the level and the button toggles mute independently. Changes made in the system mixer are reflected in the viewer. On Linux the desktop agent uses WirePlumber's `wpctl`; a daemon installation needs both the updated daemon and agent.

If the virtual display fails to produce its first picture and the host offers mirroring, choose **Im Spiegelmodus erneut verbinden** to try its main monitor. The next ordinary connection uses the computer’s saved display placement.

On a previously paired locked host, the native unlock dialog can remember the password in the Mac login keychain after the session starts. Using it again requires local authentication. Changing the address or forgetting the computer also removes the viewer’s saved password. An isolated test state uses an in-memory credential store.

Pass `--dmg` to the build script to package the bundle with a SHA-256 checksum and release manifest. A distribution build can supply `--developer-id IDENTITY`, `--notarize KEYCHAIN_PROFILE` and `--update-feed HTTPS_URL`. The sidebar’s **Check for Updates** uses the configured feed. For local builds, set the viewer’s macOS preference `RemotemanLocalUpdateDirectory` to the absolute path of the folder containing the packaged manifests and disk images. The viewer compares versions and verifies a newer image before revealing it in Finder. The local development bundle is ad hoc signed.

The older replay comparison and the standalone prototype under ../release have
separate entry points.

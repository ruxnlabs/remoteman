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

Finder opens the same Rust/GPUI computer list, settings pages and pairing dialogs used by the Windows and Linux viewers. Select a saved computer to connect, or choose **Rechner koppeln** to enter an address and an optional display name. **Nur speichern** adds the computer for later pairing. **Netzwerk durchsuchen** starts Bonjour discovery. Each saved computer has a menu for its settings, address and removal. Computers with a known MAC address can be woken separately or woken before connecting. The macOS platform adapter connects these controls to the native computer store, discovery service and Rust client.

The installed viewer and this bundle use the computer list and client identity in Application Support/remoteman. The new bundle has its own ID and reads the installed viewer’s preferences as defaults. To use a separate computer list, identity, preferences, pasteboard and downloads directory, open a new instance with a test state directory. An optional positional argument opens a uniquely named saved computer.

    open -n "../viewer/Remoteman Viewer.app" --args --state /path/to/test-directory

Open **Einstellungen** in the launcher for common preferences. Press ⌘, in either session window or the launcher for the Mac preferences. Move the pointer to the top of the video to show the session controls. A preference can keep them visible in windowed mode. **Desktop & Code** prefers HEVC 4:4:4 for fine text. **Geringe Latenz** requests 4:2:0 and prefers HEVC. **Ausgewogen** uses the hardware decoder order. **Beste Bildqualität** prefers full chroma and allows up to 300 Mbit/s. **Spiele** prefers 4:2:0, limits refresh to 120 Hz and adjusts the bitrate ceiling to the picture size and rate. Explicit bitrate limits take precedence. Profiles can be set globally or per computer. A change to the active profile reconnects the session. The toolbar reports the negotiated picture format and actual presentation rate.

The native ViewerView handles video and input. Both displays use VideoToolbox and Metal with two drawables per layer. When the host supports a second display, open it from **Anzeige**. Closing that window leaves the first connected. The foreground video window routes input to its display. Host capabilities determine available audio, microphone, camera, clipboard, file and input actions. Disconnect returns to the launcher. Closing the main window ends the session.

Use **Bild** for resolution, frame rate and bitrate. **Anzeige → Vorschaubild speichern** saves the current frame to the computer card. To refresh it on disconnect, enable **Vorschaubild beim Trennen speichern** in Mac settings. Send one or more files through **Teilen** or by dropping them from Finder onto the picture. The transfer menu shows progress and can cancel the current file.

The session capsule places a speaker button beside the microphone. Its popover controls the current Windows or Linux output device on a host advertising `output_volume`. A slider changes the level and the button toggles mute independently. Changes made in the system mixer are reflected in the viewer. On Linux the desktop agent uses WirePlumber's `wpctl`; a daemon installation needs both the updated daemon and agent.

On a previously paired locked host, the native unlock dialog can remember the password in the Mac login keychain after the session starts. Using it again requires local authentication. Changing the address or forgetting the computer also removes the viewer’s saved password. An isolated test state uses an in-memory credential store.

Pass `--dmg` to the build script to package the bundle with a SHA-256 checksum and release manifest. A distribution build can supply `--developer-id IDENTITY`, `--notarize KEYCHAIN_PROFILE` and `--update-feed HTTPS_URL`. A configured feed enables the app’s manual update check. The local development bundle is ad hoc signed.

The older replay comparison and the standalone prototype under ../release have
separate entry points.

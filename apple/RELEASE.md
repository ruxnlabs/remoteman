# remoteman for iPhone and iPad on the App Store

RUXN LLC publishes the iOS and iPadOS viewer on the App Store as `com.xnixy.remoteman` (Apple ID `6837835272`, Apple Developer Team `R82PLAJ45H`), one universal app for iPhone and iPad.

## What is in the repository

- **Bundle ID & signing**: `apple/project.yml` builds the `Remoteman` target as `com.xnixy.remoteman` under team `R82PLAJ45H` (RUXN LLC) with automatic signing.
- **Version & build number**: `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION` in `apple/project.yml`. Raise `CURRENT_PROJECT_VERSION` by one for every TestFlight or App Store upload within the same version.
- **App icon**: `apple/Support/Assets.xcassets/AppIcon.appiconset/ios-1024.png` (1024×1024, RGB, no alpha).
- **Privacy manifest**: `apple/Support/PrivacyInfo.xcprivacy` declares zero tracking, zero collected data types, and the three Required Reason APIs used by the app and Rust core:
  - `NSPrivacyAccessedAPICategoryUserDefaults` (`CA92.1`) — app settings and saved computer list.
  - `NSPrivacyAccessedAPICategorySystemBootTime` (`35F9.1`) — frame pacing and latency measurement (`ProcessInfo.processInfo.systemUptime`).
  - `NSPrivacyAccessedAPICategoryFileTimestamp` (`C617.1`) — app-container file metadata (Rust `std::fs` for client state and received files).
- **Usage descriptions** (`apple/Support/iOS-Info.plist`): Local Network (`_remoteman._udp`), Camera (QR pairing & optional camera forwarding), Microphone (optional mic forwarding), and Face ID (optional connection lock & saved-password unlock).
- **In-app privacy policy**: `Settings → About → Privacy policy` opens `https://remoteman.ruxn.com/privacy/`.
- **Screenshots**: `apple/store/screenshots/` (studio-framed opaque RGB PNGs rendered by `swift apple/store/render-screenshots.swift` from raw simulator captures in `apple/store/raw/`)
  - `iphone-6.9/`: five `1320×2868` PNGs (`01-hero.png`, `02-computers.png`, `03-fullscreen.png`, `04-displays.png`, `05-controls.png`).
  - `ipad-13/`: five `2064×2752` PNGs (`01-hero.png`, `02-computers.png`, `03-fullscreen.png`, `04-displays.png`, `05-controls.png`).

## Building and uploading a release

```sh
apple/build-core.sh            # builds apple/build/RemotemanCore.xcframework (iOS, iOS sim, macOS)
# Bump CURRENT_PROJECT_VERSION (and MARKETING_VERSION for a new release) in apple/project.yml
apple/package-ios.sh           # builds & verifies apple/build/release-ios/remoteman-<ver>-<build>.xcarchive
```

To upload straight to App Store Connect / TestFlight using the account signed in to Xcode:

```sh
UPLOAD=1 apple/package-ios.sh
```

Or export a signed `.ipa` locally (for Transporter or inspection):

```sh
EXPORT=1 apple/package-ios.sh
```

## App Store Connect setup (first release)

1. **Create the App record** in App Store Connect:
   - Platform: **iOS** (covers both iPhone and iPad).
   - Name: **remoteman**
   - Primary Language: **English (U.S.)**
   - Bundle ID: **`com.xnixy.remoteman`**
   - SKU: `remoteman-ios`
2. **App Privacy**:
   - Privacy Policy URL: `https://remoteman.ruxn.com/privacy/`
   - Data Collection: **No, we do not collect data from this app.** (The app has no accounts, no analytics, no crash SDKs, and no third-party tracking; sessions are direct peer-to-peer TLS 1.3 over QUIC to the user's own computer.)
3. **Export Compliance (first build)**:
   - Because `remoteman-core` bundles `rustls`/`quinn` (open-source TLS 1.3 over QUIC) rather than calling only Apple's OS TLS stack, answer the export compliance prompt in App Store Connect on the first upload (select standard encryption algorithms / publicly available open-source as applicable).
   - Once App Store Connect approves it, add the resulting `ITSEncryptionExportComplianceCode` (or `ITSAppUsesNonExemptEncryption: false` if exempt) to `Remoteman → info → properties` in `apple/project.yml` so subsequent TestFlight builds process automatically.
4. **Age Rating**: 4+ (Utilities; no user-generated content, no social features, no ads, no in-app purchases).
5. **Screenshots**:
   - Upload `apple/store/screenshots/iphone-6.9/01-*.png` through `05-*.png` (and optionally `06-session-landscape.png`) under **iPhone 6.9" Display** (Apple scales down automatically to smaller iPhones).
   - Upload `apple/store/screenshots/ipad-13/01-*.png` through `05-*.png` under **iPad 13" Display**.

## Listing copy (draft)

- **Name**: `remoteman`
- **Subtitle** (30 chars max): `Your computers, on any screen`
- **Category**: Primary `Utilities`, Secondary `Productivity`
- **Support URL**: `https://remoteman.ruxn.com`
- **Marketing URL**: `https://remoteman.ruxn.com`
- **Privacy Policy URL**: `https://remoteman.ruxn.com/privacy/`
- **Promotional Text**:
  > Stream your Mac, Windows, or Linux desktop to your iPhone or iPad at full clarity — direct over TLS 1.3 QUIC, with no accounts and no relay servers.
- **Keywords** (100 chars max):
  > remote desktop,second display,screen sharing,mac,windows,linux,vnc,rdp,virtual display,trackpad
- **Description**:
  > remoteman lets you see and control your own computers from your iPhone and iPad at full quality — with sound, keyboard, trackpad, Apple Pencil, game controllers, clipboard, file transfer, and optional microphone and camera forwarding.
  >
  > Your device connects straight to your computer over an end-to-end encrypted TLS 1.3 QUIC link. There are no accounts, no subscriptions, and no servers in between.
  >
  > **How it works**
  > 1. Install the free remoteman host on your Mac, Windows, or Linux computer from remoteman.ruxn.com.
  > 2. Pair once by scanning the computer's QR code or matching the 6-digit code.
  > 3. Connect on your local network or over any network you choose (such as your VPN or Tailscale).
  >
  > **Built for iPhone & iPad**
  > - Hardware-accelerated HEVC and AV1 decoding with 10-bit color and ProMotion support.
  > - Use your iPhone or iPad as an extra display, main display, or the computer's only display.
  > - Trackpad and direct touch modes, pinch-to-zoom, customizable on-screen key strip, and full hardware keyboard and mouse support.
  > - Multi-window and external display support on iPad.
  > - Optional Face ID lock before connecting and Wake-on-LAN for sleeping computers.

## App Review notes (draft — Guideline 2.1)

> remoteman is a direct, peer-to-peer remote desktop viewer with no user accounts or cloud login. To stream a live desktop, install the free companion host app on any Mac, Windows, or Linux computer from https://remoteman.ruxn.com (open source: https://github.com/ruxnlabs/remoteman).
>
> **How to test:**
> 1. Open remoteman host on a Mac, Windows, or Linux computer on the same local network and click "Pair a Device".
> 2. On iPhone or iPad, tap "+" in remoteman, scan the QR code (or choose the computer under Nearby / enter its address), and confirm the 6-digit pairing code.
> 3. Once paired, tap the computer to stream its desktop. Tap the edge handle (or tap with three fingers) to open the session controls for Trackpad/Direct touch, keyboard, display placement, sound, clipboard, and file transfer.
>
> All permissions (Local Network, Camera, Microphone, Face ID) are optional and requested only when the user initiates discovery, QR scanning, media forwarding, or Face ID locking.

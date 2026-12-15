<div align="center">

<img src="site/public/icon.svg" width="96" alt="remoteman">

# remoteman

**Your computers, on every screen you own.**

Hardware-encoded remote desktop streaming at full quality with sound, microphone, camera, pen, and game controllers, straight from device to computer over TLS 1.3 and QUIC with no accounts.

[Website](https://remoteman.ruxn.com) · [Download](https://remoteman.ruxn.com/#download) · [Privacy](https://remoteman.ruxn.com/privacy/) · [Protocol](docs/PROTOCOL.md) · [Enterprise](https://ruxn.com/enterprise/) · [Discord](https://discord.gg/rN3VARayZV)

[![Discord](https://img.shields.io/badge/discord-join-5865F2?style=flat-square&logo=discord&logoColor=white)](https://discord.gg/rN3VARayZV)
[![Google Play](https://img.shields.io/badge/Android%20%26%20TV-Google%20Play-01875f?style=flat-square&logo=googleplay&logoColor=white)](https://play.google.com/store/apps/details?id=com.ruxn.remoteman)
[![TestFlight](https://img.shields.io/badge/iPhone%20%26%20iPad-TestFlight%20beta-0d96f6?style=flat-square&logo=apple&logoColor=white)](https://testflight.apple.com/join/5wRbTvXB)
[![Licence](https://img.shields.io/github/license/ruxnlabs/remoteman?style=flat-square&color=555)](LICENSE)

<br>

<img src="site/public/shots/windows-viewer.jpg" alt="The remoteman viewer on Windows showing another computer's Windows 11 desktop at 1920 by 1080 and 240 Hz, with its session bar" width="100%">

<sub>A Windows 11 computer's desktop in the remoteman viewer, 1920 × 1080 at 240 Hz.</sub>

</div>

<br>

| | |
|:---:|:---:|
| <img src="site/public/shots/ipad-session.jpg" alt="remoteman on an iPad showing a Mac's desktop, with the session bar: Studio Mac, attached, 120 Hz, HDR"> | <img src="site/public/shots/mac-viewer.jpg" alt="The remoteman viewer in its own window on a Mac, showing another Mac's desktop"> |
| **iPad** · a Mac's desktop at 120 Hz in HDR | **Mac viewer** · another computer in a native window |
| <img src="site/public/shots/mac-host.jpg" alt="The remoteman host's menu-bar panel on a Mac: sharing Studio Mac, a MacBook Pro connected as an extra display at 2880 by 1800 and 60 Hz in HEVC 10-bit"> | <img src="site/public/shots/iphone-session.jpg" alt="remoteman on an iPhone in landscape, showing a Mac's desktop with Preview and a note open"> |
| **Mac host** · menu-bar sharing panel, 10-bit HEVC extra display | **iPhone** · full desktop in landscape |

<br>

| | | |
|:---:|:---:|:---:|
| <img src="site/public/shots/ios-card-1.jpg" alt="remoteman on iPhone showing a live Mac desktop and dark frosted session controls sheet with Trackpad, Keyboard, Sound, Clipboard, Files, and key strip"> | <img src="site/public/shots/ios-card-2.jpg" alt="remoteman's Computers list on iPhone with Studio Mac, Design PC, and Render Box desktop thumbnails"> | <img src="site/public/shots/ios-card-3.jpg" alt="remoteman streaming a Mac desktop full-screen in landscape on iPhone at up to 120 Hz over direct TLS 1.3 QUIC"> |

> [!NOTE]
> **Current releases.** The macOS viewer is on `0.1.30`, macOS host, Windows, and Android on `0.1.29`, and Linux on `0.1.28`. The iPhone and iPad viewer is in beta on TestFlight.

## Install

Grab installers and packages for every platform at **[remoteman.ruxn.com/#download](https://remoteman.ruxn.com/#download)**.

### Linux (`x86_64`)

- Host and Viewer AppImages (`0.1.28`) for GNOME or KDE Plasma 6.8; the host also runs on Hyprland 0.57 (output capture, input and the clipboard through its own Wayland protocols; signing in remotely is not supported there). GTK 4 and libadwaita come inside the AppImage for systems without GTK 4.20 / libadwaita 1.6.
- Sharing before anyone has signed in needs GDM, Plasma Login (`plasma-login-manager` instead of SDDM on KDE) or greetd with a Hyprland login screen.

### macOS (`Apple silicon`)

- Viewer (`0.1.30`) and Host (`0.1.29`) `.dmg` disk images.

### Windows 11 (`x64`)

- Host installer (includes the virtual display driver), Viewer installer, or portable Viewer `.zip`.
- Signed by RUXN LLC.

### iPhone &amp; iPad

- Viewer beta through [Apple TestFlight](https://testflight.apple.com/join/5wRbTvXB).

### Android &amp; Android TV

- Viewer (`0.1.29`) on [Google Play](https://play.google.com/store/apps/details?id=com.ruxn.remoteman) for phones, tablets, and TVs on Android 10 or newer (supports TV remotes and game controllers).

## What remoteman does

- **Hardware-encoded video up to 240 Hz and 10-bit HDR.** AV1, HEVC (4:2:0 and 4:4:4), and H.264 encoded on the host GPU (NVIDIA, AMD, Intel Arc, and Apple silicon).
- **Virtual displays and flexible placement.** Extend as an extra display, take over as main or only display, mirror the host's screen, or open a second remote display.
- **Full peripherals and sharing.** Bidirectional sound and microphone, device camera as host webcam, pressure-sensitive pen, touch, game controllers, clipboard, and file transfer.
- **Private by design, no accounts.** Direct peer-to-peer TLS 1.3 over QUIC pinned by certificate fingerprint, optional TOTP second factor, multi-device watch or control modes, and Wake-on-LAN ([docs/PROTOCOL.md](docs/PROTOCOL.md), [privacy policy](https://remoteman.ruxn.com/privacy/)).
- **Headless control and automation.** Ships `remoteman-ctl` for headless JSON-lines control and frame capture, and pairs with [Guesthouse](https://guesthouse.ruxn.com) for GPU virtual machines and [ruxn-mcp](https://github.com/ruxnlabs/ruxn-mcp) for MCP agent workflows.

## Building from source

One Rust core (`crates/remoteman-core`) shared across native apps for each platform:

- **Linux** (`crates/remoteman-daemon`, `crates/remoteman-agent`, `crates/remoteman-viewer`, `crates/remoteman-ctl`):
  ```sh
  cargo test
  cargo build --release -p remoteman-daemon -p remoteman-agent -p remoteman-viewer -p remoteman-ctl
  ```
- **Windows 11** (see [docs/WINDOWS-PACKAGING.md](docs/WINDOWS-PACKAGING.md)):
  ```powershell
  cargo test
  cargo build --release --locked -p remoteman-host-windows -p remoteman-vcam-windows
  ```
- **Apple (macOS &amp; iOS):** see [apple/README.md](apple/README.md) (`./build-core.sh` and XcodeGen).
- **macOS GPUI viewer (Apple silicon):** run `tools/build-viewer-app.sh --dmg` with a full Xcode installation. [Build and launch the GPUI viewer](crates/remoteman-mac-replay/README.md#remoteman-viewer-for-macos).
- **Android &amp; Android TV:** see [android/README.md](android/README.md).

The audio crate, Windows host, Win32 viewer and Windows GPUI viewer accept the
`ropus` feature. They use libopus by default. To test the Rust codec on its
own, run `cargo test --locked -p remoteman-audio --no-default-features --features ropus`.
Use the same feature flags when building a Windows package. For Linux audio
devices, also enable `remoteman-audio/pipewire`. If Cargo unifies both codec
features, the audio crate uses ropus and Cargo also builds the C dependency.

More design details in [docs/PROTOCOL.md](docs/PROTOCOL.md) and [docs/PLAN.md](docs/PLAN.md), and contributor guidelines in [CONTRIBUTING.md](CONTRIBUTING.md).

## Support &amp; bug reports

Questions and chat happen on [Discord](https://discord.gg/rN3VARayZV), and bugs go in [GitHub Issues](https://github.com/ruxnlabs/remoteman/issues).

## Commercial support

Teams using remoteman for remote workstations, headless GPU hosts or embedded streaming can arrange paid pilots, SLA support, custom engineering and commercial licensing through [RUXN LLC Enterprise](https://ruxn.com/enterprise/). Reach us at [x@ruxn.com](mailto:x@ruxn.com).

## Licence

Copyright (C) 2026 RUXN LLC

remoteman is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. It is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See [LICENSE](LICENSE) for the full text.

Some parts keep their own licences:

- [windows/display-driver](windows/display-driver): MIT, a fork of zako-vdd, with what is left of Microsoft's indirect display sample under the Microsoft Public License ([its README](windows/display-driver/README.md)).
- The optional [ropus codec](https://github.com/0x4D44/ropus) is distributed under the [BSD 3-Clause licence](https://github.com/0x4D44/ropus/blob/23a8b2885a01f1ce3e656249f3db0416fa904f30/ropus/LICENSE).
- [vendor/](vendor): the vendored crates keep their own licences (windows-rs and windows-reactor: MIT or Apache-2.0; nv-codec-headers: MIT, in each header), in their folders.
- Releases up to and including 0.1.2 were published under the MIT licence, and they stay under it.

<sub>Microsoft and Windows are trademarks of the Microsoft group of companies. Apple, Mac, macOS, iPhone, iPad, App Store, and TestFlight are trademarks of Apple Inc. Google, Android, Android TV, and Google Play are trademarks of Google LLC. Intel and Arc are trademarks of Intel Corporation. Linux is the registered trademark of Linus Torvalds. remoteman is a RUXN LLC project and is not made, endorsed, or supported by any of those organizations.</sub>

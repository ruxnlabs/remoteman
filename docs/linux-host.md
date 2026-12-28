# Linux host guide

Run a `remoteman` host on Linux (`x86_64`) to stream a Wayland desktop at up to 240 Hz and 10-bit HDR (AV1, HEVC 4:2:0/4:4:4, or H.264) over direct TLS 1.3 QUIC with no accounts.

## Install

Download the Linux `x86_64` host AppImage (`0.1.41`) and SHA-256 checksum from [ruxn.com/remoteman/#download](https://ruxn.com/remoteman/#download) (`https://files.ruxn.com/p/remoteman/`):

```sh
chmod +x remoteman-host-0.1.41-x86_64.AppImage
./remoteman-host-0.1.41-x86_64.AppImage
```

The AppImage bundles GTK 4 and libadwaita for distributions without GTK 4.20 / libadwaita 1.6.

To build from source instead:

```sh
cargo build --release -p remoteman-daemon -p remoteman-agent -p remoteman-viewer -p remoteman-ctl
```

## Supported desktops and login screens

- **Desktop sessions:** GNOME, KDE Plasma 6.8, and Hyprland 0.57 (Hyprland uses its own Wayland protocols for output capture, input, and clipboard; remote login is not supported on Hyprland user sessions).
- **Before anyone signs in (pre-login):** requires GDM, Plasma Login (`plasma-login-manager` instead of SDDM on KDE), or `greetd` with a Hyprland login screen.

## `remoteman-agent` options

Run `remoteman-agent` directly when scripting a host session or pairing with `remoteman-daemon`:

- `--state <DIR>`: directory holding paired devices, identity keys, and saved settings.
- `--bitrate <MBIT>`: target encode bitrate in Mbit/s.
- `--pair`: start in pairing mode so a viewer can enroll.
- `--daemon`: connect to `remoteman-daemon` (prefers the system daemon socket when present, falling back to the user socket).
- `--socket <PATH>`: explicit daemon Unix socket path.
- `--control <PATH>`: explicit control socket path.
- `--keep-output`: create the remote audio device without making it the desktop default output.
- `--allow files,clipboard`: enable file transfer and/or clipboard sharing for this run (combines with saved host toggles).
- `--advertise` / `--no-advertise` / `--advertise-as <NAME>`: control LAN DNS-SD announcement and displayed host name.
- `--input-backend auto|uhid|uhid-full|eis`: select the input injection backend (also configurable via `RM_INPUT_BACKEND`).
- `--lock-if-left-unlocked`: lock the desktop session if a host previously left it unlocked for a remote device.
- `--relay <HOST:PORT>`, `--relay-tls <HOST:PORT>`, `--relay-tls-fp <HEX>`, `--relay-token <TOKEN>`: connect outbound through a self-hosted `remoteman-relay`. See [WAN relay guide](wan-relay.md).

## Security and permissions

Clipboard, file transfer, and lock-screen unlock are opt-in and can be toggled live from the host UI. Paired viewers authenticate with mutual pinned TLS 1.3 certificates and optional TOTP second factor. See [PROTOCOL.md](PROTOCOL.md) for the wire contract and [ruxn.com/remoteman/privacy/](https://ruxn.com/remoteman/privacy/) for the privacy policy.

# KWin with adaptive sync on virtual outputs

Two patches against KWin 6.8.3 that let the virtual monitor the Linux host makes on KDE Plasma
run with adaptive sync (VRR), and a script that builds the distribution's own KWin package with
them for Arch Linux and CachyOS. KDE ships neither; they are kept here and built locally.

Without them nothing is lost: the host works with KDE's KWin as before, only its monitor keeps a
fixed refresh rate. The host turns adaptive sync on for its monitor only where KScreen offers it
(`crates/remoteman-desktop/src/kde.rs`, `prepare()`), so it asks nothing of a KWin without them.

## What the patches change

KWin 6.8.3 puts a game's frames onto two fixed grids on the way to the stream. On a 240 Hz
monitor a game at 90 fps reaches the client as 12.5 and 8.3 ms steps instead of 11.1 ms.

- `0001-drm-offer-adaptive-sync-on-virtual-outputs.patch`: the DRM backend's virtual outputs (the
  kind `zkde_screencast_unstable_v1.stream_virtual_output` makes) offer `Capability::Vrr`. In
  adaptive sync mode a frame is shown right away, but never sooner than one refresh interval of
  the mode after the previous one, and is reported as presented with adaptive sync; the output's
  render loop schedules in that mode too. The output starts with the policy "never" and now takes
  the policy from KScreen. Without adaptive sync it behaves exactly as before.
  `VsyncSource::armVariable()` is the timer without the grid.
- `0002-screencast-record-right-away-while-the-source-uses-a.patch`: a screen cast records each
  frame on a grid at the stream's maximum frame rate. While the streamed output presents with
  adaptive sync, it now records as soon as there is a new frame, only not more often than the
  stream's maximum frame rate. This holds for any output with adaptive sync, a real monitor too.
  Otherwise nothing changes.

Adaptive sync on the virtual monitor follows KWin's usual policy: with "automatic" (what the host
sets) only while the active window is full screen and wants it; "always" would include the
desktop. A virtual monitor that KWin has seen before keeps the policy stored for it in
`~/.config/kwinoutputconfig.json`. An unpatched KWin wrote "Automatic" there for its virtual
monitors without it meaning anything; with the patches it takes effect.

## Building (Arch Linux, CachyOS)

```sh
./build-arch.sh                     # CachyOS (image docker.io/cachyos/cachyos-v3)
IMAGE=docker.io/library/archlinux:latest ./build-arch.sh   # Arch
CHECK_ONLY=1 ./build-arch.sh        # only check that the patches apply
```

It needs podman and about 6 GB of memory (3 compile jobs; `JOBS`, `MEMORY`). In the container it
brings the system up to the repositories' state, takes the version of `kwin` there, clones Arch's
packaging repository at that version (CachyOS's `6.8.3-3.1` is Arch's `6.8.3-3` rebuilt; the
PKGBUILD is the same apart from `pkgrel`), adds the patches after the distribution's own, and
runs `makepkg`. Out come `out/kwin-<version>-x86_64.pkg.tar.zst` and a `.txt` beside it with the
checksums and the library versions it was built against.

The package has exactly the distribution's version. So `pacman -Syu` leaves it in place, and the
next KWin package of the distribution, even a plain rebuild, replaces it. That is on purpose:
KWin uses Qt's private API, and a KWin left behind after a Qt update would not start. It is told
apart by its description (`… (remoteman kwin-vrr: adaptive sync on virtual outputs)`), its
packager (`remoteman kwin-vrr build-arch.sh`) and `Provides: kwin-vrr`. (pacman's `pkgrel` takes
only `integer[.integer]`, so there is no room for a suffix that sorts before the next rebuild.)

A package fits only the libraries it was built against, and the repositories only have their
current ones. So the computer it goes on must be up to date first, and `qt6-base` there must be
the version the `.txt` names. The CPU target is `-march=x86-64-v3` (`MARCH`), as CachyOS's v3
packages; LTO is off unless `LTO=1` (it needs much more memory).

## After a KWin update

1. Update the computer as usual (`pacman -Syu`). It now has the distribution's KWin: everything
   works, only adaptive sync on the remote monitor is gone.
2. `CHECK_ONLY=1 ./build-arch.sh`. Exit 0: the patches apply, go on. Exit 2: they don't apply to
   the new KWin. Stay on the distribution's KWin until they are brought up to date (rebase them in
   a KWin clone onto the new tag, `git format-patch`, replace the files here).
3. `./build-arch.sh`, compare `qt6-base` in the `.txt` with the computer's
   (`pacman -Q qt6-base`), install with `pacman -U`, log out and in again (KWin restarts with
   the session).

Back to the distribution's KWin: `pacman -S kwin` (the same version from the repository), then
log out and in.

## Fedora (later)

The same patches would go into Fedora's `kwin` source package: `dnf download --source kwin`, add
them as `PatchNNNN:` lines to `kwin.spec` (Fedora's `%autosetup -p1` applies them), give
`Release:` a suffix such as `%{?dist}.vrr1`, and rebuild with `mock` for the installed Fedora
release. RPM sorts `1.fc45.vrr1` after `1.fc45` and before `2.fc45`, so there the version can
carry the marker and the next Fedora build still replaces it. Not done yet.

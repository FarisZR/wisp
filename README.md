# Wisp

Send files between your own devices. Pair once with a QR code; from then on a
photo is two taps away from your tablet, and a file is a right-click away from
your phone. It works on the same Wi-Fi, across networks and on mobile data.

## Principles

**Idle costs nothing.** On Android, nothing runs while nothing is being sent:
no service, no socket, no timer. When a paired device has something for the
phone, it wakes it with an encrypted push message, the phone dials back,
receives, and goes away again. On Linux a small daemon waits with one open
connection (about 27 MB of memory and 0.03% of one core).

**No server of ours.** The push goes from your laptop straight to the push
service the phone already uses: Google's, or any
[UnifiedPush](https://unifiedpush.org) provider such as ntfy on phones without
Google services. Each phone creates its own key for this and gives it only to
its paired devices. Connections are direct whenever the networks allow it, and
otherwise go through a relay that sees only encrypted data.

**Nothing is lost.** An interrupted transfer continues where it stopped, even
after a restart. If the other device is off, the files wait and go out when it
is back.

## Install on Linux (GNOME)

### Via Homebrew (recommended)

Requires [Homebrew](https://brew.sh) 6+ on Linux (x86_64 or ARM64) and GNOME
Shell 48–51:

```sh
brew tap fariszr/tap
brew trust fariszr/tap
brew install --cask wisp
```

Then enable the background service and GNOME Shell extension once:

```sh
systemctl --user daemon-reload
systemctl --user enable --now wisp.service
gnome-extensions enable wisp@fariszr.github.io   # log out/in first if needed
```

For the Files ("Send to") right-click menu, make sure your distro's
`nautilus-python` package (`python3-nautilus` on Debian/Ubuntu,
`nautilus-python` on Fedora, `python-nautilus` on Arch) is installed and
restart Files (`nautilus -q`).

To update later:

```sh
brew update && brew upgrade wisp
```

### From source

```sh
./linux/install.sh          # builds and installs into ~/.local
wisp pair                   # shows a QR code
```

This sets up the background service, the Wisp window, the GNOME Shell
extension and the "Send to" entry in Files. Everything also works from a
terminal: `wisp send photo.jpg`, `wisp text "hello"`, `wisp devices`.
`./linux/install.sh --uninstall` removes it.

## Install on Android

Download the latest signed APK from
[GitHub Releases](https://github.com/FarisZR/wisp/releases/latest), or track
`https://github.com/FarisZR/wisp` in
[Obtainium](https://github.com/ImranR98/Obtainium) for automatic updates.

### Build from source

Needs the Android SDK with an NDK, JDK 21, and Rust with the Android targets:

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cd android
./gradlew assembleRelease
```

## Cutting a release

Push a version tag to build signed Android APKs and Linux x86_64/ARM64 tarballs
and publish a GitHub Release:

```sh
git tag v0.1.0
git push origin v0.1.0
```

## Good to know

- Paired devices are trusted: files arrive without asking. Pair only your own.
- Relays and address lookup are the public ones run by the
  [iroh](https://www.iroh.computer) project. To use your own relay on Linux,
  set `WISP_RELAY` for the service.
- To wake a phone, the push service has to be reachable. On a network without
  internet, open Wisp on the receiving phone first.
- Not compatible with the original Wisp apps. The transfer protocol is new.

## Where things are

See [AGENTS.md](AGENTS.md).

Based on [Wisp](https://github.com/vigov5/wisp) by Nguyen Anh Tien and
[Drift](https://github.com/vsamarth/drift) by Samarth Verma, MIT licensed.

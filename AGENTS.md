# Wisp, native clients

Send files between your own paired devices. The rules that shape everything:

- **Idle costs nothing.** On Android no process, service, socket or timer runs
  while nothing is being transferred. A paired device wakes the phone with a
  Web Push message sent straight to its push service. On Linux one small
  daemon keeps one connection to a relay.
- **Pair once, then never ask.** Paired devices are trusted. Files arrive
  without a prompt and a tap on a device sends at once.
- **Nothing is lost.** Every transfer resumes where it stopped, and one for an
  unreachable device waits in a queue that survives restarts.
- **No server of ours.** Pairing is a QR code or link, addresses come from
  iroh's discovery, wake-ups go through the platform's push service.

## Layout

- `crates/engine`: everything about devices and transfers. No UI, no platform.
- `crates/ffi`: the engine for Kotlin through UniFFI. `android/native.sh`
  builds it and generates `io.github.fariszr.wisp.engine`.
- `crates/wisp`: Linux daemon and command line. `src/bus.rs` is the D-Bus
  contract that the desktop pieces use.
- `android`: Kotlin and Jetpack Compose app.
- `linux`: GNOME Shell extension, file manager menu, app window, packaging.

## Style

- Small and plain. No abstraction without a second user, no dependency for
  what a few lines do. Comments say why, not what.
- User-facing text is short, concrete, in sentence case, without jargon:
  "Waiting for Tablet", not "Peer unreachable".
- Commits follow Conventional Commits with short messages.

## Checks

- `cargo test --workspace`, `cargo clippy --workspace --all-targets`,
  `cargo fmt --check`

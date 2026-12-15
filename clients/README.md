# Freefall clients for Windows and Linux

Rust workspace: `core` (shared, OS-neutral), `windows`, `linux`. The macOS
client is the Swift package in `app/` (moving to `clients/macos/`). Layout,
technology choice and first tasks: `MONOREPO.md`.

```
make test-clients       # every Rust test, plus end-to-end runs against the real brain with the fake model
make test-windows       # Windows crate only
make check-windows      # type-check the real Windows backends from any OS (needs the msvc target in rustup)
make test-linux         # Linux crate only
make check-linux        # type-check the Linux backends for x86_64 Linux from any OS (rustup target)
make e2e-linux          # Linux only: real backends against Xvfb, at-spi2-core and GTK windows
linux/scripts/e2e-wayland-ext.sh  # from a Wayland desktop with ext-image-copy-capture: Private mode on two GTK windows
make appimage-linux     # Linux x86_64 only: AppImage with the bundled brain (never published)
make build-clients      # release binaries
```

The Windows client's real backends, its fixture app, end-to-end test and MSI
packaging: `windows/README.md`.

Every test runs on any OS: the OS seams (`core/src/backend.rs`: capture,
accessibility, input, process identity) have fakes (`core/src/fakes.rs`) that
never capture the real screen or touch the real pointer or keyboard. The
end-to-end tests start the brain with the scripted fake model
(`scripts/fake_brain.py`, loopback only, no key) when `FREEFALL_PYTHON` points
at a Python with the brain installed; `make test-clients` sets it.

Try a client against a local brain, with the fakes:

```
cargo run --manifest-path clients/Cargo.toml -p freefall-linux -- --fake --text "show me a dry run"
```

Modes: dry-run (the default), background, guide (explain, point and draw;
the client refuses every acting command itself) and drive (needs the app's
consent flow, so the headless binaries refuse it).

## Linux client

```
freefall-linux [--brain URL] [--text TEXT] [--mode dry-run|background|guide] [--private NAME|pid:N]
```

| Part | X11 | Wayland |
|---|---|---|
| Full screen (default) | root window, RandR monitors | `ext-image-copy-capture-v1` output source where the compositor has it (no dialog); else ScreenCast portal, monitor source, PipeWire (`pipewire` feature) |
| Private mode (fail closed) | the target's own window pixmaps (Composite) on a black frame; windows by `_NET_WM_PID` plus /proc start time; a window shows only after Damage reports the app redrew all of it since its pixmap was made (first redirect, map, resize) | `ext-image-copy-capture-v1` foreign-toplevel source where the compositor has it: the bound window's own buffer, no dialog (see below); else ScreenCast portal, window source (the compositor streams that one window) |
| Accessibility (Private mode only) | AT-SPI over zbus, only connections whose pid (and start time) is the target, checked again for every bus name met while walking; password text never read; full-screen runs never touch AT-SPI | same |
| Background mode | AT-SPI Action (a press-like action only, never "action 0"), EditableText, Component.GrabFocus; pointer and keyboard untouched; coordinate input refused | same |
| Drive mode | XTest (refused while the user holds a modifier) | RemoteDesktop portal (capture stays on the portal too) |
| Esc twice | XInput2 raw events; XTest input is tagged as the agent's | GlobalShortcuts portal stop shortcut (default Super+Esc), stops everything at once; counts only when the compositor reports the keys it bound |

Background mode needs a working stop monitor: without one (no XInput2, or a
stop shortcut the compositor did not bind) only dry-run and guide run.
Portal calls time out (10 s for a call, 120 s for a dialog answer).

`--private NAME` matches /proc comm, the executable name, X11 WM_CLASS or the
AT-SPI application name; two running instances are refused (use `pid:N`).

Wayland without a dialog (`ext_capture.rs`, `ext_wl.rs`): when the compositor
offers `ext-image-copy-capture-v1` with output and foreign-toplevel sources and
`ext-foreign-toplevel-list-v1` (COSMIC; wlroots 0.20, so Sway 1.12; labwc
0.20), dry-run, guide and background capture through them with no portal
dialog, like X11: Freefall's own disclosure before the first frame is the
consent. `FREEFALL_WAYLAND_CAPTURE=portal` keeps the portal. The window list
names no process, so Private mode binds the one window whose title is a title
of the target's own windows (AT-SPI, read over the target's own connections)
and whose app id matches the app's name (whole name against the app id or one
of its distinctive words: `brave` and `Brave-browser`). Both must hold and
exactly one window may match; anything else is refused. After that the
binding is the window's identifier, which the compositor never reuses; the
window closing or changing its app id ends capture for the run. An app whose
Wayland title differs from its AT-SPI window name (Chromium adds the profile
name there) is refused; use the portal for it. AT-SPI coordinates cover the
app's whole surface (GTK's shadow included) while the capture is the window
geometry, so the Private display starts at the window's corner in AT-SPI
coordinates (`content_origin`) and element rects land on the frame.
The client sends `platform: "linux"` in session.create (the core derives it
from the client name).

What has run where:

- macOS: every pure part (pixels and JPEG, window ownership, paint tracking,
  the AT-SPI walk over a scripted bus, key maps, XInput2 mapping, portal
  parsing, target resolution, the stop-monitor rule) is unit-tested;
  `make check-linux` type-checks and clippy-checks all Linux code except the
  `pipewire` module.
- Real Linux (Ubuntu 24.04, Xvfb, throwaway machine): `scripts/e2e.sh`
  passes, and `pw.rs` type-checks against libpipewire. The Wayland portals
  at runtime have not run; the AppImage script has run there (see the PR).
- Wayland Private mode: the portal does not say which process owns the
  window the user picked, so the binding is the user's pick in the dialog.
- Real Linux (Pop!_OS 24.04, COSMIC Wayland session): `scripts/e2e.sh`
  passes with #542; `scripts/e2e-wayland-ext.sh` passes (the target's window with
  another app fullscreen over it: 0 of its pixels in Private frames, and no
  frame after the target exits); the whole client against the fake brain,
  full screen and Private mode, over `ext-image-copy-capture-v1`. COSMIC's
  portal has no GlobalShortcuts, so background mode is refused there.

The AppImage script remaps build paths in the binary (`--remap-path-prefix`),
drops pip's `direct_url.json`, and fails if the home or repo path appears in
the client, the brain or its metadata.

Dependencies are pinned exactly in `Cargo.toml` and fixed with checksums in
`Cargo.lock`; build with `--locked`. Add one only pinned, with a reason.
Linux: `x11rb` 0.13.2, `zbus` 5.13.2 (pure Rust), `jpeg-encoder` 0.6.1 (pure
Rust, all OSes), `pipewire` 0.9.2 (optional, needs libpipewire-0.3 and clang),
`wayland-client` 0.31.15 and `wayland-protocols` 0.32.13 (pure Rust, no
libwayland), `rustix` 1.1.6 (memfd and poll; already in the tree).

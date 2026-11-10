# earth-control: Quickshell control panel for earth-native

A Quickshell 0.3.2 (Qt 6) config that shows the earth-native control overlay
(SPEC section 5). It talks to the renderer socket and draws info, status,
timeline, search palette and key help cards on one monitor.

## Requirements

- Quickshell 0.3.2 (`/usr/bin/qs`) on a Wayland compositor with the
  layer-shell protocol (Hyprland tested as the target).
- earth-native running, with its socket at `$XDG_RUNTIME_DIR/earth-native.sock`.
  The panel reconnects every 2 s if the renderer is not up.

## Install

```sh
mkdir -p ~/.config/quickshell
cp -r /mnt/ssd-cachy/earth-native-work/control/agents/panel/earth-control \
      ~/.config/quickshell/earth-control
```

Run it from any directory:

```sh
qs -c earth-control
```

Quickshell also picks the config up by name from `~/.config/quickshell/`, so
`qs -c earth-control` is the only launch command needed.

## Hyprland binds

Add to `~/.config/hypr/hyprland.conf`:

```
bind = SUPER ALT, I, exec, qs -c earth-control ipc call earth peek
bind = SUPER ALT, K, exec, qs -c earth-control ipc call earth palette
```

- Super+Alt+I shows the panel on the controlled monitor for 6 s (peek).
- Super+Alt+K opens the search palette. The panel takes keyboard focus only
  while the palette is open. Esc closes it.

Other IPC calls (`ipc call earth toggle`, `ipc call earth help`) are available
for scripts. `toggle` sends `control` with `on` flipped; `help` opens the key
help card (an addition beyond SPEC).

## Start with the session

Option A, exec-once in Hyprland:

```
exec-once = qs -c earth-control
```

Option B, systemd user unit at `~/.config/systemd/user/earth-control.service`:

```ini
[Unit]
Description=earth-control Quickshell panel
PartOf=graphical-session.target
After=graphical-session.target

[Service]
ExecStart=/usr/bin/qs -c earth-control
Restart=on-failure
RestartSec=2

[Install]
WantedBy=graphical-session.target
```

Enable it:

```sh
systemctl --user daemon-reload
systemctl --user enable --now earth-control.service
```

## Behaviour (SPEC section 5)

- One overlay surface, on the monitor named by `state.control` while control
  is on. Default monitor when control is off: `DP-2`. Override with the
  environment variable `EARTH_CONTROL_MONITOR`.
- Layer bottom (above the wallpaper, under every window), overlay only while
  search, key help or a peek is up. Transparent, no exclusive zone.
- The surface exists only while control is on, during a 6 s peek, or while
  the palette or help is open. When hidden, there is no surface at all.
- The input mask covers only the visible cards, so clicks elsewhere reach the
  wallpaper.
- Keyboard focus only while the palette or help is open. `/` or Ctrl+K also
  opens search, but only when the panel already holds focus, so use the
  Super+Alt+K bind from outside it.

## Files

- `shell.qml`: entry point, IPC handler `earth`, visibility logic.
- `EarthClient.qml`: socket client. Subscribes at 10 Hz, matches replies by id,
  times out pending requests after 15 s.
- `Theme.qml`: colours, fonts and `scale`, the one number every size comes from.
- `Card.qml`: the pane of dark glass every piece sits on.
- `Stat.qml`, `Chip.qml`: a reading (small-capital name over its value and
  unit, an optional state dot) and a rounded tag (the time mode).
- `Pill.qml`, `Group.qml`: a small button, and a frame for buttons that
  belong together (`flat` Pills inside).
- `OverlayPanel.qml`: the PanelWindow (layer-shell surface and input mask).
- `InfoCard.qml`, `StatusCard.qml`, `Timeline.qml`, `SearchPalette.qml`,
  `DatePicker.qml`, `KeyHelp.qml`: UI pieces.
- `Theme.qml` (styling tokens, singleton) and `Fmt.js` (formatting helpers).
- `qmldir`: module declaration for the EarthControl components; `Theme` is a singleton. `Fmt.js` is imported directly by the cards that use it.

## Limits and open items

- The panel needs a Wayland session with layer-shell. Under
  `QT_QPA_PLATFORM=offscreen` the PanelWindow backend is not loaded, so
  `qs -p` with offscreen fails at `OverlayPanel` ("No PanelWindow backend
  loaded"). The rest of the config loads cleanly. Verify on the real session,
  not offscreen.
- `camera iss 0 0 60` (the ISS preset in the palette) uses guessed arguments.
  Check them against the renderer's `ipc.rs` before relying on the preset.
- `camera live` is undocumented; it is not used by the palette.
- Search and events reply shapes beyond SPEC are read defensively; unknown
  fields are ignored.
- `help()` IPC is an addition beyond SPEC section 5.
- Lint with `/usr/bin/qmllint` (qmllint 1.0): unresolved Quickshell imports
  are expected. Do not use `function name(): void` return annotations, which
  crash qmllint 1.0 (exit 255, no output).

# earth-control

The control panel of earth-native, for [Quickshell](https://quickshell.org) on a Wayland compositor with layer-shell.

![The panel](../../docs/previews/panel.jpg)

It is written on the picture and has no windows or cards. What it says:

- **Where** (left): the place below you, on whatever world, its time of day and the Sun's height, and how you are looking.
- **When** (middle): the moment shown. Pick a date, go an hour back or ahead, let time run, or go back to now.
- **Where else** (right): the worlds in their order from the Sun, each in the colour measured of it; the moons of the
  one you are at; its views, from low orbit or whole; the look; and the next eclipse worth watching.
- **The ribbon** (bottom): two days of light at this place, from the Sun's height there: night, dawn, day, dusk. Drag it to
  move through time, scroll for an hour, click a mark to watch that eclipse.

**Search** begins with the world you are at: its views, its places, its moons. It finds places on every world, worlds,
eclipses and dates. **Keys** lists every key and gesture.

## Install

`install.sh --panel` puts it in `~/.config/quickshell/earth-control`. By hand:

```sh
mkdir -p ~/.config/quickshell && cp -r tools/earth-control ~/.config/quickshell/earth-control
qs -c earth-control
```

Start it with the session, and bind two keys (Hyprland):

```
exec-once = qs -c earth-control
bind = SUPER ALT, I, exec, qs -c earth-control ipc call earth peek
bind = SUPER ALT, K, exec, qs -c earth-control ipc call earth palette
```

Sway: `exec qs -c earth-control` and `bindsym Mod4+Mod1+i exec qs -c earth-control ipc call earth peek`.

`peek` shows the panel for six seconds, `palette` opens the search. The other calls are `toggle` (take the monitor or give it back),
`date`, `help` and `clouds`. Without a bind, the panel comes up with `earth-native control`.

## How it behaves

- It is there while a monitor is controlled, during a peek, and while search, the calendar or the keys are open.
  Otherwise there is no surface at all.
- It lies just above the wallpaper, under every window; only what a key summons comes on top.
- Only what can be pressed takes the mouse; everywhere else it reaches the wallpaper.
- It takes the keyboard only while search, the calendar or the keys are open.
- Everything is sized from the monitor's height. It shows on the controlled monitor, else on the first one;
  `EARTH_CONTROL_MONITOR` names another.
- It talks to the renderer's socket ([docs/CONTROL.md](../../docs/CONTROL.md)) and connects again by itself.

## Files

| | |
| --- | --- |
| `shell.qml` | start, IPC calls, when to show |
| `EarthClient.qml` | the renderer's socket |
| `OverlayPanel.qml` | the surface and where things stand on it |
| `Caption.qml`, `Clock.qml`, `Worlds.qml`, `DayRibbon.qml` | where, when, where else, the light |
| `SearchPalette.qml`, `DatePicker.qml`, `KeyHelp.qml` on `Sheet.qml` | what is summoned |
| `Word.qml`, `Theme.qml`, `Fmt.js` | a button, the colours and sizes, texts and numbers |
| `fonts/` | B612, the typeface drawn for Airbus cockpits (OFL 1.1) |

Quickshell 0.3.2 or newer. `qmllint` does not know Quickshell's imports and says so; that is expected.

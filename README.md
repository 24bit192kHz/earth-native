<div align="center">

# earth-native

**The real Earth, and every world of the solar system, live on your desktop.**

![Europe at night from the ISS window: Italy's city lights under thin cloud, aurora on the horizon](docs/previews/iss-europe-night.jpg)

[Install](#install) · [Gallery](#gallery) · [Use](#use) · [What it shows](#what-it-shows) · [How it works](docs/PHYSICS.md) · [Data](docs/DATA.md)

</div>

A desktop background that is a physically based picture of the Earth, drawn by your GPU:
the Sun, the Moon, the day and the night where they are right now, seen from the window of the
International Space Station. Or from anywhere else, at any time, or from above any other world.
Every picture on this page comes straight out of it.

## Install

**Linux**, in a terminal, as your own user:

```sh
curl -fsSL https://github.com/24bit192kHz/earth-native/releases/latest/download/install.sh | bash
```

**Windows 10 and 11**, in PowerShell, without administrator rights:

```powershell
irm https://github.com/24bit192kHz/earth-native/releases/latest/download/install.ps1 | iex
```

It fetches the ready-made program (3 MB) and the ready-made textures, and starts, now and each time you
sign in. Nothing is compiled and nothing is computed on your machine. There are two sizes:

| | Download | The Earth | The other worlds |
| --- | --- | --- | --- |
| **full** | 6 GB | 0.3 km a pixel | full resolution |
| **light** | 0.7 GB | 1.2 km a pixel | 4K maps |

The Linux installer asks which one; on Windows the line above fetches the full one, and the light one is
[an option](#windows-options).

The wallpaper runs after the first 0.2 GB; the rest arrives while you look at it. The full set holds 27 GB
of textures packed to 6 GB without loss, and the program reads them packed, so they take 6 GB on the disk too.
You can change your mind later: `earth-native data` lists the sets, `earth-native data get` fetches the full
ones, `earth-native data get base light` goes back.

**What you need:** a GPU with Vulkan 1.3 and its driver (Mesa, or the one of NVIDIA, AMD or Intel).

| System | |
| --- | --- |
| Wayland: Hyprland, Sway, KDE Plasma, niri, river, labwc, Wayfire and others with layer-shell | works |
| Xorg: any desktop | works |
| GNOME on Wayland | no (GNOME has no layer-shell); its Xorg session works where there still is one |
| ARM (`aarch64`) | a ready-made program is in the release; it has not been run on a real machine yet, so please report |
| Alpine and other musl systems | build it from source |
| Windows 10 (1809 or newer) | works, in the [max-realism look](#what-it-shows): today's clouds, aurora and snow and the control panel are for Linux. Tested on a virtual machine with a software GPU, one and two monitors; reports from real ones are welcome |
| Windows 11 | written for it, not tried on one yet; please report |
| macOS | no |

To update, run the same line again; it keeps your textures.

![The Windows desktop with the Nile delta, Sinai and Cyprus behind the icons, and the menu of the little Earth beside the clock](docs/previews/windows.jpg)

On Windows the little Earth beside the clock has a menu: steer, change the view, fly to another world, quit.
Commands work in any new terminal window. It pauses under a maximised window, on the lock screen and while the monitors are off.

<details>
<summary>All options, removing it, Arch package, building from source</summary>

**Linux**

| Option (after `\| bash -s --`) | |
| --- | --- |
| `--full`, `--light` | choose the textures without being asked |
| `--no-textures` | the program only |
| `--no-weather` | without the live clouds, aurora, ice and snow (they need Python 3 and 0.3 GB) |
| `--panel` | also the [control panel](tools/earth-control/README.md) (needs [Quickshell](https://quickshell.org)) |
| `--no-start` | install, but start and enable nothing |
| `--uninstall` | remove everything but the textures; with `--purge` those too |

It writes only to `~/.local/bin/earth-native`, `~/.local/share/earth-native`, `~/.config/systemd/user` and
`~/.config/autostart`. On a compositor that starts neither systemd's graphical session nor autostart entries, add
`exec-once = earth-native start` (Hyprland) or `exec earth-native start` (Sway).

<a id="windows-options"></a>**Windows**

```powershell
& ([scriptblock]::Create((irm https://github.com/24bit192kHz/earth-native/releases/latest/download/install.ps1))) -Light
```

| Option (in the place of `-Light`) | |
| --- | --- |
| `-Light` | the light textures |
| `-NoTextures` | the program only |
| `-NoStart` | install, but do not start it, now or at sign-in |
| `-Uninstall` | remove everything but the textures; with `-Purge` those too |

It writes only to `%LOCALAPPDATA%\Programs\earth-native`, `%LOCALAPPDATA%\earth-native`, your `PATH` and your `Run` key.

**Arch Linux:** `packaging/PKGBUILD` builds the program and installs it system-wide (`makepkg -si` in that
directory). Then, as your user: `earth-native data get` and `systemctl --user enable --now earth-native.service`.

**From source** (needs `cargo` and `glslc`, from the package `glslc` or `shaderc`):

```sh
git clone https://github.com/24bit192kHz/earth-native && cd earth-native && ./install.sh
```

The Windows program is built on Linux, with MinGW-w64: `tools/package-release windows`.

</details>

## Gallery

**From the ISS window**

| | |
|:-:|:-:|
| ![The Nile, Sinai and the eastern Mediterranean](docs/previews/iss-day.jpg) | ![Aurora over Canada](docs/previews/iss-aurora.jpg) |
| The Nile, Sinai and the Mediterranean | Aurora over Canada |
| ![Sunrise beyond Arabia](docs/previews/iss-sunrise.jpg) | ![The Persian Gulf at night](docs/previews/iss-gulf.jpg) |
| The Sun low beyond Oman and Arabia, the towns still lit | The Gulf at night |

**The globe**

| | | |
|:-:|:-:|:-:|
| ![Africa by day](docs/previews/earth-day.jpg) | ![Half-lit Earth at the equinox](docs/previews/earth-twilight.jpg) | ![The 2024 eclipse](docs/previews/earth-eclipse.jpg) |
| Africa at noon | Half lit, at the equinox | The Moon's shadow on Mexico, 8 April 2024 |

**The other worlds**

| | | | |
|:-:|:-:|:-:|:-:|
| ![The Moon](docs/previews/moon.jpg) | ![Mercury](docs/previews/mercury.jpg) | ![Venus](docs/previews/venus.jpg) | ![Mars](docs/previews/mars.jpg) |
| The Moon | Mercury | Venus | Mars |
| ![Jupiter](docs/previews/jupiter.jpg) | ![Saturn](docs/previews/saturn.jpg) | ![Uranus](docs/previews/uranus.jpg) | ![Neptune](docs/previews/neptune.jpg) |
| Jupiter | Saturn | Uranus | Neptune |
| ![Io](docs/previews/io.jpg) | ![Europa](docs/previews/europa.jpg) | ![Enceladus](docs/previews/enceladus.jpg) | ![Pluto](docs/previews/pluto.jpg) |
| Io | Europa | Enceladus | Pluto |

**Low over another world, as the ISS is over the Earth**

| | |
|:-:|:-:|
| ![Jupiter's cloud belts from low orbit](docs/previews/jupiter-orbit.jpg) | ![Mars from low orbit](docs/previews/mars-orbit.jpg) |
| Jupiter | Mars |

These are the renderer's own pictures (`earth-native capture_frame`), in the max-realism look with the full
texture set that the installer fetches. Nothing was retouched.

## Use

```sh
earth-native control                 # take the monitor under the mouse: drag, scroll, fly
earth-native body saturn             # fly to a world: planets, moons, dwarf planets, asteroids, the Sun
earth-native clouds toggle           # today's clouds, or the max-realism look
earth-native time unix 1712600280    # another moment (here the 2024 eclipse); `time live` comes back
earth-native camera orbit            # low over the world you are at, as the ISS is over the Earth
earth-native camera globe            # all of it; `camera live` returns to the ISS
earth-native status                  # what it is doing, in one line
earth-native stop                    # `start` and `restart` too
earth-native --help                  # everything else
```

In control mode drag or use the arrow keys to look around, scroll or **Q**/**E** to zoom, **W A S D** to fly (**Shift** for
four times the speed), **C** to change between low orbit and the whole globe, at any world, **R** to look ahead again,
**H** to come home to the ISS, **Ctrl+←/→** for the next world, and **Esc** to have your desktop back.

### The panel

![The control panel: the place below, the time, the worlds and a ribbon of daylight along the bottom](docs/previews/panel.jpg)

An optional control panel for [Quickshell](https://quickshell.org) (`install.sh --panel`). It names what lies below you, and
the ribbon along the bottom is the light of two days at that spot, from night through dawn to noon: drag it to
move through time. Search finds 39 000 places on the Earth, 8 800 on other worlds, 480 worlds, eclipses and dates; at Jupiter
it starts with Jupiter's storms and moons. [More about it](tools/earth-control/README.md).

<details>
<summary>More cameras</summary>

```sh
earth-native camera iss 90 auto 78   # from the ISS: heading, pitch below level ("auto"), lens (field of view)
earth-native camera pov 23 45 420 90 auto   # from any latitude, longitude, altitude (km), heading, pitch
earth-native camera aurora           # near tonight's strongest aurora, facing it
earth-native camera zoom in          # or `zoom out`
earth-native camera reset            # look ahead again through the usual lens
earth-native camera moon             # Artemis II's pass behind the Moon, the Earth setting
earth-native camera moon 180 0 4     # around the Moon: yaw, pitch, distance in lunar radii
earth-native camera artemis          # aboard Orion on its flown path (moves the clock to 2026-04-06 22:41 UTC)
earth-native camera artemis earth 0 0 5.2   # look at the Earth instead: heading, pitch, lens
earth-native camera next             # change between low orbit and the globe
earth-native capture_frame           # write each monitor's picture as JPEG, with its numbers as JSON
```

</details>

<details>
<summary>Settings</summary>

| Variable | Effect |
| --- | --- |
| `EARTH_NATIVE_CLOUD_LOOK` | `live` or `unreal`: the look at startup, whatever was chosen last |
| `EARTH_NATIVE_BODY` | the world at startup |
| `EARTH_NATIVE_BACKEND` | on Linux, `wayland` or `x11` (default: Wayland if there is one) |
| `EARTH_NATIVE_FOCUS_OUTPUT` | the monitor the globe is centred on (default: the largest) |
| `EARTH_NATIVE_DATA_DIR` | where the textures are |
| `EARTH_NATIVE_RENDER_SCALE` | `0.5` to `1` (default `1`): draw the scene smaller, for weak GPUs |

The rest are in [docs/ENVIRONMENT.md](docs/ENVIRONMENT.md).

</details>

## What it shows

- **The sky as it is now.** The Sun, the Moon and the planets agree with JPL Horizons to the arc-minute. Day and night,
  the Moon's phase and the shadows of eclipses are where they really are.
- **The Earth from satellite pictures.** Land from Sentinel-2 at 0.3 km, relief from GEBCO, and city lights as measured by VIIRS,
  including the far north.
- **Air worked out from physics.** Rayleigh, ozone and aerosol scattering with published constants give the blue
  edge, the orange twilight and the haze. The Sun flattens as it sets.
- **Two looks.** *Live* shows today's clouds, dust, sea ice, snow, wind on the sea, aurora and lightning, from NOAA,
  EUMETSAT and NASA. *Max realism* is graded against astronauts' photographs, with finer clouds and
  aurora curtains; only its snow and ice are today's.
- **Every world.** The planets, all 461 moons in JPL's table, the dwarf planets and the largest asteroids stand where
  Horizons puts them, with their true shape, axis and rotation. 31 of them wear maps made from the pictures of spacecraft and telescopes. Jupiter, Saturn, Uranus and Neptune
  wear the colours Hubble measured. Where no spacecraft has looked, the ground is left plain and nothing is made up.
- **Made to sit in the background.** Only what your windows leave visible is drawn on Hyprland, and nothing under a fullscreen one.
  On Windows a monitor rests while a window fills it.
  On an RTX 3080 Ti with two monitors (3440×1440 and 2560×1080) it shows 40 and 50 pictures a second
  with a third of the GPU at its lowest clocks, 670 MB of video memory and 3 % of one CPU core
  ([measurements](docs/PERFORMANCE.md)).

## How it works

One Rust program draws straight to each monitor: a fragment shader meets the exact ellipsoid with each line of sight and works out
the light there. The physics, the constants and the checks against JPL Horizons and photographs are in
[docs/PHYSICS.md](docs/PHYSICS.md), the sources and the texture pipeline in [docs/DATA.md](docs/DATA.md), the panel's
protocol in [docs/CONTROL.md](docs/CONTROL.md).

`tools/check` runs what CI runs. `tools/render-isolated` tries a build on a hidden display without touching the
wallpaper that is running.

## Credits

Pictures and measurements by NASA (Earth Observatory, Goddard SVS, GIBS, PDS), USGS Astrogeology, ESA, EOX, NOAA, EUMETSAT, GEBCO,
the Hubble OPAL programme, Björn Jónsson, Solar System Scope and others. The full list, with licences, is in
[CREDITS.md](CREDITS.md). None of them endorses this project. The code is under the MIT licence.

<div align="center">

# earth-native

**The real Earth — and every planet — live on your desktop.**
A physically based, native Vulkan desktop background for **Wayland** and **Xorg**,
driven by NASA imagery, live NOAA data and exact ephemerides.

![Earth over Africa, rendered by earth-native](docs/previews/earth-day.jpg)

[Features](#features) · [Gallery](#gallery) · [Install](#install) · [Use](#use) · [How it works](docs/PHYSICS.md) · [Data](docs/DATA.md) · [Before / after](docs/AB-REPORT.html)

</div>

---

## Features

- **The sky, right now.** Sun, Moon and planets come from Astronomy Engine and
  match JPL Horizons to the arc-minute; day and night, the terminator, lunar
  phase, and even **solar eclipse shadows** are where they really are. As
  in ISS footage, the stars and the Milky Way come out once the ground below
  is in night, and dim and redden as they set behind the atmosphere.
- **NASA imagery down to 500 m.** Blue Marble Next Generation, Black Marble
  city lights, GEBCO relief, the LRO Moon, and 41 394 Hipparcos stars drawn
  one by one. The release pack is 8K (~5 km); the optional 500 m set streams
  the current month's Blue Marble as a 65536×32768 virtual texture
  ([baked locally](docs/DATA.md#high-resolution-earth-500-m), ~3 GB per month).
- **Real atmosphere.** Multiple scattering with published Rayleigh, ozone and
  aerosol constants in true sRGB colour bands: a blue limb, cyan haze, orange
  twilight, Cox–Munk sunglint, moonlit clouds and night-side airglow. The
  Sun and the Moon flatten and linger on the limb as the air bends their
  light. City
  lights, night clouds and aurora keep a night exposure of their own, so
  they show beside the daylit globe and under a sunrise.
- **Live Earth.** Today's clouds from NOAA's geostationary mosaic, today's
  dust and smoke haze from NOAA GEFS-Aerosols, today's sea ice from EUMETSAT
  OSI SAF, today's snow from NOAA IMS, today's wind on the sea (it sets
  the width of the sunglint), the season on the land (monthly MODIS
  greenness), a volumetric **aurora** placed by NOAA's OVATION forecast, and
  lightning where the GOES mappers saw flashes (elsewhere on the coldest
  cloud tops where NOAA GFS has instability).
- **The view from the ISS.** A camera riding the real ISS orbit with a
  window-camera look: auto exposure, a glowing Sun, bloom,
  vignetting and grain.
- **Every planet, every known moon.** Mercury, Venus, Mars, Jupiter,
  Saturn (with rings), Uranus and Neptune, the Moon, the Sun, Pluto, all
  461 moons in JPL's satellite table, the dwarf planets and the largest
  asteroids — each where JPL Horizons puts it, with its IAU axis and
  rotation, its true shape (Phobos' 13 × 11 × 9 km) and its own light law.
  Fly to any of them: 23 moons and dwarf planets carry NASA/USGS surface
  maps (Io's volcanoes, Europa's cracks, Ceres' bright spots, Pluto's
  heart), their planets hang textured in their skies, moons cast their
  shadows on their planets and are lit by them at night.
- **Offline Max-Realism mode (toggleable).** Switch anytime between synced live
  NOAA clouds and a standalone offline look (`earth-native clouds unreal` /
  `live` / `toggle`, or `M` in the panel) with streamed 2D BC4 virtual-texture
  clouds (up to 32K, with finer structure where the view is closer than the
  map), Unreal's SkyAtmosphere with air of the real thickness, and ACES
  film grade, highlight-gated additive bloom for 1:1 native sharpness, and
  procedural volumetric vertical-curtain aurora with no weather feed: only the
  snow and ice are today's (6-8 MB a day). Nights are lit by the real Moon's
  phase, distance and height, and by the cities' measured light.
  Works immediately from your installed free NASA pack via
  `pipeline/unreal_pack.py`, or upgrades to a 32K cloud map (see
  [docs/DATA.md](docs/DATA.md#offline-max-realism-clouds)).
- **Built to sit in the background.** Packed 2D block-compressed virtual
  textures (no 2D-array slice padding), lazy Moon & cloud render-target
  residency, `B10G11R11` bloom, event-driven control subscribers, idle CPU
  priority, and sleep detection on supported Wayland compositors. From the ISS
  the scene is drawn in full only a few times a second; the 30-60 frames each
  monitor gets, on its own refresh clock, are made from those pictures
  ([how](docs/PERFORMANCE.md#smooth-motion-from-fewer-full-pictures--2026-12-25)).
  On Hyprland only what windows leave visible is drawn: under two tiled windows
  a strip and the borders, under a fullscreen one nothing (6–7 W of GPU power
  instead of 56–69 W with both monitors covered). On an RTX 3080 Ti driving
  **3440×1440 + 2560×1080** simultaneously at full native 1:1 resolution with
  the 500 m set, offline Max-Realism mode shows **40 and 50 frames a second**
  with **a third of the GPU at its lowest clocks** (about 400 MHz), **~670 MiB
  VRAM** (150 of it for the smooth motion) and **~3 % of one CPU core** at
  2.8 GHz. GPU time varies with the scene and GPU clocks; see the
  [measured A/B](docs/PERFORMANCE.md).
  The weather feed holds about 24 MB between updates; the Max-Realism look
  draws none of it, so while that is on it updates once in 12 hours.
- **Native everywhere.** Wayland via wlr-layer-shell (Hyprland, Sway, KDE
  Plasma, niri, river, labwc, Wayfire…) and Xorg via an EWMH desktop window on
  every monitor. Multi-monitor desktops share one continuous camera.

## Gallery

**From the ISS window**

| | |
|:-:|:-:|
| ![From the ISS window: the Nile, Sinai and the eastern Mediterranean by day](docs/previews/iss-day.jpg) | ![From the ISS window: the Himalaya and the Tibetan Plateau](docs/previews/iss-himalaya.jpg) |
| The Nile, Sinai and the Levant | The Himalaya and the Tibetan Plateau |
| ![From the ISS window: cloud over Spain and Morocco under a low Sun](docs/previews/iss-clouds.jpg) | ![From the ISS window: sunrise over the Arabian Sea](docs/previews/iss-sunrise.jpg) |
| Cloud over Spain and Morocco under a low morning Sun | Sunrise: the twilight arc, the Sun and the city lights below |
| ![From the ISS window: western Europe at night](docs/previews/iss-night.jpg) | ![Aurora from 1500 km](docs/previews/iss-aurora.jpg) |
| Western Europe at night | Tonight's aurora from 1500 km (live NOAA OVATION oval) |

**The globe**

| | | |
|:-:|:-:|:-:|
| ![Half-lit Earth at the equinox](docs/previews/earth-twilight.jpg) | ![2024-04-08 total solar eclipse](docs/previews/earth-eclipse.jpg) | ![Sunglint over the Atlantic](docs/previews/earth-glint.jpg) |
| Half-lit Earth at the equinox | The 8 April 2024 eclipse shadow over Mexico | Sunglint over the Atlantic |

**The Moon and the planets**

| | | | |
|:-:|:-:|:-:|:-:|
| ![The Moon](docs/previews/moon.jpg) | ![Mercury](docs/previews/mercury.jpg) | ![Venus](docs/previews/venus.jpg) | ![Mars](docs/previews/mars.jpg) |
| The Moon | Mercury | Venus | Mars |
| ![Jupiter](docs/previews/jupiter.jpg) | ![Saturn](docs/previews/saturn.jpg) | ![Uranus](docs/previews/uranus.jpg) | ![Neptune](docs/previews/neptune.jpg) |
| Jupiter | Saturn (rings as in October 2017) | Uranus | Neptune |

Every image is a direct Vulkan readback from the renderer (`earth-native
capture_frame`), not a screenshot, made by `tools/render-previews` with the
500 m data set. Clouds, aerosol and sea ice are the live feed of the day the
gallery was rendered.

## Install

**Requirements:** a Vulkan 1.3 GPU and driver (Mesa or NVIDIA), and a
Wayland compositor with wlr-layer-shell or any Xorg desktop. GNOME on Wayland
has no layer-shell; use the GNOME Xorg session there.

### Release bundle (recommended)

```sh
curl -LO https://github.com/24bit192kHz/earth-native/releases/latest/download/earth-native-x86_64-linux.tar.zst
tar -xf earth-native-x86_64-linux.tar.zst
cd earth-native-x86_64-linux && ./install.sh
```

This installs the binary to `~/.local/bin`, the 8K texture pack to
`~/.local/share/earth-native` (add the 500 m set later: see
[docs/DATA.md](docs/DATA.md#high-resolution-earth-500-m)), and a systemd user service that starts with
your graphical session (plus an XDG autostart entry as a fallback). The live
weather/aurora feed runs in its own small Python environment; skip it with
`./install.sh --no-weather`.

Hyprland or Sway without a systemd session target: add
`exec-once = earth-native start` (Hyprland) or `exec earth-native start` (Sway).

### Arch Linux

`packaging/PKGBUILD` builds from source and installs the release texture pack
system-wide: `makepkg -si` in that directory. Nothing starts for any user
until they opt in: `systemctl --user enable --now earth-native.service`, plus
`earth-native-weather.service` for the live feed (its Python modules are
optional dependencies; weather data goes to `~/.local/share/earth-native`).

### From source

```sh
git clone https://github.com/24bit192kHz/earth-native && cd earth-native
./install.sh            # needs cargo and glslc (shaderc); downloads no textures
```

Then get the texture pack from the latest release
(`earth-native-data-*.tar.zst`, extract into `~/.local/share/earth-native`)
or build it yourself: see [docs/DATA.md](docs/DATA.md).

## Use

```sh
earth-native status                  # one-line state: outputs, fps, GPU time, data ages
earth-native clouds toggle           # switch between live NOAA clouds and offline max-realism (`live` / `unreal` / `toggle`)
earth-native body saturn             # fly there: any planet, moon, dwarf planet, asteroid or the Sun (titan, io, pluto, s/2003 j 23, 606 ...)
earth-native body saturn instant     # switch at once (scripts and tests)
earth-native control                 # take the monitor under the cursor for interaction
earth-native time unix 1712600280    # jump to a moment (here: the 2024 eclipse); `time live` to return
earth-native camera live             # ride the ISS: the view from its window (default)
earth-native camera iss 90 auto 78   # from the ISS: heading, pitch below level ("auto"), lens FOV
earth-native camera pov 23 45 420 90 auto   # from any lat/lon/altitude (km), heading, pitch
earth-native camera globe            # the whole Earth, following the ISS (zoom out to 80 Earth radii)
earth-native camera moon             # orbit the Moon: Artemis II's far-side pass, Earth setting behind it
earth-native camera moon 180 0 4     # yaw/pitch (0 = far side facing Earth) and distance in lunar radii
earth-native camera artemis          # aboard Orion on Artemis II's flown path (jumps to 2026-04-06 22:41 UTC)
earth-native camera artemis earth 0 0 5.2   # aim at the Earth instead, heading/pitch offsets, lens FOV (2-120°)
earth-native camera next             # switch between the ISS window and the globe
earth-native camera aurora           # hover near tonight's strongest aurora and face it
earth-native camera zoom in          # or `zoom out`: the lens from the ISS, the distance on the globe
earth-native camera reset            # look ahead again with the default 78° lens
earth-native camera 180 20 8         # fixed yaw/pitch/distance
earth-native capture_frame           # write JPEG + JSON readbacks of every output
earth-native stop
```

In control mode: drag (or the arrow keys) to look around from the ISS or to
orbit the globe, **W/A/S/D** to fly over the Earth (from the window; on the
globe they orbit faster) for as long as they are held, **Shift** for 4× the
speed, scroll or Q/E to zoom, **C** to switch between the close view and the globe, centred on what you were looking at (and to ride
the ISS again after flying), **R** to reset the look, **Ctrl+←/→** to tour
the planets (each a flight there), Esc to hand the desktop back. In the Moon view drag orbits the
Moon and scroll zooms (139 km to 139 000 km up); aboard Orion drag looks
around and scroll changes the lens. `camera live` or `camera globe` leaves
them (and, after `camera artemis` moved the clock to the flyby, returns to
live time).

| Variable | Effect |
| --- | --- |
| `EARTH_NATIVE_BACKEND` | `wayland` or `x11` (default: Wayland if available) |
| `EARTH_NATIVE_BODY` | body at startup |
| `EARTH_NATIVE_CLOUD_LOOK` | `live` or `unreal` (`max`): override the persisted cloud look at startup |
| `EARTH_NATIVE_FOCUS_OUTPUT` | monitor the globe is centred on (default: the largest) |
| `EARTH_NATIVE_DATA_DIR` | texture pack location |
| `EARTH_NATIVE_RENDER_SCALE` | internal scene scale, `0.5`–`1` (default `1`); output stays native. `0.875` cut ~20 % of GPU work in night and limb views at 3440×1440 (clock-normalised) and slightly softens city lights. |

Use `tools/render-isolated` to try a build on a private hidden display without
stopping the running wallpaper, and `tools/replay-dusk` to replay a twilight
crossing with its exposure trace.

## How it works

A single Rust binary renders straight to each monitor's swapchain: stars
first, then the body as one fullscreen triangle whose fragment shader
ray-intersects the exact ellipsoid and evaluates the lighting. The physics,
constants and the verification against JPL Horizons and ISS footage are in
[docs/PHYSICS.md](docs/PHYSICS.md); the data sources and the texture
pipeline are in [docs/DATA.md](docs/DATA.md).

## Credits

Imagery courtesy of NASA (Earth Observatory, Goddard SVS, Visible Earth),
NOAA (GFS, SWPC) and Solar System Scope (CC BY 4.0); ephemerides by
Astronomy Engine; SGP4 by Daniel Warner. Full list and licences in
[CREDITS.md](CREDITS.md). Code: MIT.

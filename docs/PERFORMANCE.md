# Native visual and resource A/B — 2026-10-05

Open the [compact, offline HTML before/after report](AB-REPORT.html) to inspect
retained changes and discarded experiments across both displays.

Baseline commit: `2c5576a`. The retained changes reduce texture cache allocation
and clear-air sampling while preserving the existing rendering style. Temporary
NOAA download failures now retain the last verified cloud observation, with its
original freshness limits. Wayland outputs stop drawing when powered off.

## Measurements

RTX 3080 Ti, NVIDIA driver, Hyprland, 3440×1440 plus rotated 2560×1080, locally
baked high-resolution Earth virtual textures. Release builds; identical frozen
weather, UTC, camera and viewport; six seconds settling and eight seconds of
samples per scene. GPU timestamps measure renderer passes; medians exclude
captures. VRAM is the process allocation reported by `nvidia-smi`.

The first snapshot had GFS/OVATION fields but no NOAA cloud payload following a
failed download, so this table uses the NASA cloud fallback and climatological
haze. A separate real NOAA mosaic observed at 2026-10-05 11:05 UTC was then
frozen and compared in four scenes.

| Fixed view | Earth pass before, ms | After, ms | Change |
|---|---:|---:|---:|
| Day | 2.01 | 1.92 | −4.5% |
| Clouds | 2.29 | 2.21 | −3.5% |
| Sunrise | 1.83 | 1.73 | −5.5% |
| Night | 3.40 | 3.29 | −3.2% |
| Globe | 0.56 | 0.53 | −5.4% |
| Aurora | 2.83 | 2.82 | −0.4% |

Process VRAM fell **539 → 458 MiB**, or **81 MiB / 15%**, across all six
fallback scenes. With the separate live NOAA cloud payload it fell
**581 → 500 MiB**, again 81 MiB. An isolated cache-only experiment produced the
same reduction. Driver allocations exceed the atlas budget itself.

A 45-second live ISS movement test on each build maintained 20 fps; Earth-pass
medians were 2.32 → 2.21 ms. Those live images have different positions and are
not used for pixel comparisons. The smaller caches streamed throughout the
movement without renderer errors. This validates this two-monitor desktop;
larger desktops can increase the budgets.

An unrelated GPU workload ran during the initial experiments. Its clocks were
approximately 1935–1965 MHz, and a repeated baseline confirmed similar Earth
pass timings. That workload ended during the NOAA tests; the GPU dropped to
approximately 330–480 MHz with much lower memory clocks. **The NOAA timing
series cannot establish a speed change.** Whole-card watts cannot be attributed
to this app. CPU and RAM were recorded, but no reduction in either is claimed.
The installed weather updater returned to about 24 MB of service memory after
an update, but systemd recorded a **2.32 GiB peak** while processing satellite
fields. This remains a substantial transient cost; the renderer changes do not
reduce it. Lowering that peak is a separate pipeline optimization opportunity.

## Visual checks and retained changes

Both monitor images were captured directly from Vulkan and inspected, including
full scenes and cloud crops. The comparison tool asserts matching frame metadata
before measuring 16×16 block means, reducing the effect of grain and JPEG noise.
This measures image preservation, not physical realism.

For the retained render changes the landscape monitor's mean block difference
was 0.002–0.076 / 255 in the six fallback scenes, and 0.005–0.079 / 255 with
NOAA clouds. Small differences are comparable to a cache-only noise control.
Terrain, limb, twilight, clouds and city-light appearance were preserved.

![Matched NOAA scenes: baseline on the left, retained changes on the right](previews/ab-resource-comparison.jpg)

- Day and static atlas defaults are now 24 MiB each, previously 48 and 40.
- Ground-looking rays use 12 clear-air steps when view cosine exceeds 0.35.
  Grazing rays keep 16 steps; the limb keeps 32; the below-cloud march keeps six.
- Optional wlr output-power events suspend each sleeping output. When all are
  asleep, animation, streaming and GPU submissions stop while IPC stays active.
  Wake resets exposure and requests a redraw. Compositors without usable power
  notifications retain the ordinary render policy; X11 is unchanged.
  A real Hyprland DPMS test verified one suspended output and a capture of only
  the awake monitor, then both asleep at 0 fps with zero process CPU ticks over
  two seconds. Capture requests returned immediately while asleep. Both outputs
  resumed at 20 fps and produced valid captures after wake.
- Cloud fetch failures retain a checksum-verified observation for less than six
  hours. Aerosol and ice timestamps stay unchanged. Cleanup protects the old
  referenced generation until replacement or expiry, keeping at most one extra
  cloud generation beyond the ordinary two.

Stronger cloud relief, a brighter highlight knee, earlier cloud averaging and
skipping daylight lunar shading were tested and discarded. They did not provide
a convincing combined improvement. Cloud height variation and layered morphology
remain the largest visual opportunity; improving them requires another measured
experiment rather than simply increasing texture size or march counts.

## Covered wallpaper — 2026-11-10

Until this date the wallpaper drew every frame whole, also under opaque
windows. On Hyprland it now draws only what windows leave visible
(`src/wayland/visibility.rs`): the window list comes from the compositor
once a second, and five one-pixel probe surfaces per window, asked through
`wp_presentation` whether they were shown or discarded, tell an opaque
window from a see-through one. An output is drawn whole, as a set of
rectangles (the scissor of every pass), or not at all. Covered parts are
refreshed once a second so a window that moves away uncovers a current
picture; under a fullscreen window nothing is drawn. The moment Hyprland
reports a workspace, window or fullscreen change on its event socket, every
output is drawn whole again (`wake_ms` in `status` is how long that frame
took to come), so a wallpaper switched to is live at once. Other compositors
keep drawing whole frames. `EARTH_NATIVE_DRAW_HIDDEN=1` turns it off;
`earth-native status` reports `hidden_outputs` and `drawn_share` per output.

Whole-card power from `nvidia-smi` (RTX 3080 Ti, 3440×1440 at 240 Hz plus
2560×1080), the wallpaper running against the same desktop with the
wallpaper process stopped (SIGSTOP), fullscreen or tiled opaque windows on
both monitors, two runs each:

| Build | Running, W | Stopped, W | The wallpaper's share |
|---|---:|---:|---:|
| Before (`5276140`) | 200 / 193 | 131 / 136 | 56-69 W |
| After | 139.7 / 138.9 | 132.4 / 133.0 | 6-7 W |

In the hidden test renderer (`tools/render-isolated`, 3440×1440) a whole
frame took 3.46 ms of GPU time and the strip under a 36 px bar plus the
borders of two tiled windows 0.52 ms. Captures of a partly drawn output
matched whole-frame captures within the run-to-run noise. The other
processes on the card were not controlled, so the watts are a difference
between runs minutes apart, not a calibrated figure.

The same day the virtual-texture reader stopped mapping its files
(`read_exact_at` instead of `mmap`): the old process showed 5.3-7.2 GB
resident after 24-33 hours, nearly all of it file pages of the maps (page
cache the kernel could reclaim, but counted against the process); the new
one started at 274 MB.

## Max-realism look — 2026-12-21

Real air thickness, the ground curve and the fine cloud structure
([PHYSICS.md](PHYSICS.md#the-max-realism-look-by-day)), paid for by marching the
air over the ground in 6 samples instead of 8 (9 instead of 12 at grazing
angles; the difference is at most 3.4 of 255). RTX 3080 Ti, one 3440×1440
output, builds alternated, three launches a view, steady frames at 1815 MHz.

| | Before | After |
| --- | ---: | ---: |
| Earth pass, Atlantic, Pacific and Sahara by day | 1.11 ms | 1.06 ms |
| Earth pass, Europe at night | 1.03 ms | 1.04 ms |
| Stars and post | 0.42 ms | 0.42 ms |
| Process VRAM | 436 MiB | 441 MiB |
| CPU time to start | 1.91 s | 2.03 s |

For about 1.4 s after a jump the Earth pass costs up to 40 % more while tiles
stream, in both builds: leave that out of a comparison.

The weather feed used 16 % of a core over 58 hours (4.3 GB at its peak) while
this look, which draws none of it, was on. It now updates every 12 hours under
this look (about 2 a day instead of 48; the daily saving is calculated, not
measured) and used 0.04 s of CPU in 34 s of waiting.

## Smooth motion from fewer full pictures — 2026-12-25

While nobody steered, every frame was the scene drawn in full, 20 or 24 a
second (15 when the card clocked down): the ground moved in steps of up to two
pixels, each landing on whichever refresh came next. Now (`src/wayland/pace.rs`,
`src/wayland/smooth.rs`, `src/vulkan/between.rs`), for the view from the ISS at
the clock's own speed:

- The scene is drawn in full only 3 to 8 times a second per monitor, for moments
  a little ahead ("stills"), in strips of about 2 ms of GPU time, so that no
  frame waits for one.
- Each monitor gets a frame every whole number of its own refreshes, 30 to 60 a
  second by how fast the ground moves there (at most two thirds of a pixel a
  frame), timed by what the compositor reports as presented.
- A frame is made of the three stills around its moment, moved over the globe to
  where the camera then is; the sky stays at infinity.

What is steered or flown, other bodies, and a stopped or fast clock are drawn
directly, as before. `EARTH_NATIVE_SMOOTH=0` does that for everything. `status`
reports `smooth`, `shown` (each monitor's changes a second and the longest one
stood, from the compositor), `stills_per_s`, `between_ms` and `missed`.

RTX 3080 Ti limited to 125 W, CPU to 2.8 GHz, a private compositor with a copy
of the maintainer's two monitors (3440×1440 at 240 Hz, 2560×1080 at 100 Hz
turned), the same minute of flight over the Sahara, two runs of 10 s each in
turn. Before is the look and the pacing of 2026-12-21, after is this version
with its new ground, sea, snow and air:

| | Before | After |
| --- | ---: | ---: |
| Frames a second, 3440×1440 / 2560×1080 | 23 / 23 | 40 / 50 |
| Longest a frame stood | 50-51 ms | 27-34 ms |
| Frames that missed their refresh | not recorded | 0 of 2103 |
| GPU busy (at 380-420 MHz) | 33 % | 32 % |
| Whole-card power | 63-65 W | 62-63 W |
| CPU, of one core (both built without link-time optimisation; the release build: 3.0 %) | 4.0-4.1 % | 3.6 % |
| Process VRAM, both monitors / 3440×1440 alone | 513 / 446 MiB | **666 / 556 MiB** |

In a nested Hyprland that refreshes 60 times a second the same minute went from 15.5
to 59.3 pictures a second, the longest standing 69 → 29 ms.

The memory is the price: four stills a monitor. A full picture itself costs
6.6 % more than before, 14.12 → 15.05 ms (Earth pass 8.82 → 9.35 ms; mean of
eight views at the card's lowest clocks, 210/405 MHz, 3440×1440). Most of that
is the aurora, 13.68 → 17.75 ms with an oval in view; the desert costs what it
did.

Against the same moments drawn with four times the pixels, a frame made from
stills is off by 1.18-1.20 of 255 on average, one drawn directly by 0.99-1.07
(night with aurora, twilight).

Four older faults of the covered-window logic showed up on the way and are fixed:

- **Drawn on behind full-screen windows and games.** Hyprland stops composing the
  wallpaper there, so the probes never answered again and their last answer,
  "visible" from the opening animation, stood: 10-12 full pictures a second for
  as long as the game ran. Silence under a full-screen window now counts as
  covered; the drawing ends 2-5 s after the window opened.
- **One frame a second behind a see-through terminal that redraws a lot.** Its
  probes were taken for covered in 34 of 60 samples; now in none.
- **A stall after an uncover.** Once a window that hid the wallpaper for 6.5 s
  closes, the first new frame is there in 45-63 ms and 58-60 follow in the first
  second (before: 15-16, the longest gap 81-145 ms).
- Asking for the next swapchain image with no time allowed could skip frames, or
  stop them for good; it waits now.

## Reproduce

Save each release binary separately, so later builds cannot change a run's
provenance. The first run freezes weather files into the shared output directory.
Use a fresh directory for a different weather observation.

```sh
cargo build --release
cp target/release/earth-native /tmp/earth-before
# Apply candidate changes, build, then save /tmp/earth-after.
python tools/render-ab --binary /tmp/earth-before --out /tmp/earth-ab --label before
python tools/render-ab --binary /tmp/earth-after --out /tmp/earth-ab --label after
python tools/compare-ab /tmp/earth-ab/before /tmp/earth-ab/after /tmp/earth-ab/compare
```

`render-ab` temporarily stops the installed user service and restores it on exit.
It saves images, frame metadata, logs, raw timing samples, CPU/RAM, GPU clocks,
process VRAM, weather provenance and the binary checksum. `compare-ab` requires
NumPy and Pillow. Do not compare live camera captures as identical scenes.
Weather freshness uses wall time, so ensure cloud flags remain equal between runs.

Budget overrides remain available:

```sh
EARTH_NATIVE_EARTHVT_BUDGET_MB=48 EARTH_NATIVE_STATIC_VT_BUDGET_MB=40 earth-native serve
```

Local raw artifacts and contact sheets for this audit are in a local archive
(`<artifact root>/2026-10-05/`); they are not distributed with the repo.

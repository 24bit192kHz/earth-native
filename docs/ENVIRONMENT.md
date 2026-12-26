# Environment variables

Everything the renderer, the weather pipeline, the build and the tools read
from the environment. All are read once at start-up (the renderer) or per
run (pipeline, tools). A few are settings a user may want; most are asset
paths the renderer sets for itself from the texture pack, or switches for
tests and measurements. `tools/render-isolated --env NAME=VALUE` passes any
of them to a private test renderer.

Kinds: **setting** (meant for users), **asset path** (a file to load; the
renderer fills these in from the data directory unless already set),
**build** (read by `build.rs`), **test hook** (tests, measurements, tools).

## Renderer

| Variable | Read in | Kind | What it does |
|---|---|---|---|
| `EARTH_NATIVE_BACKEND` | `src/main.rs` | setting | `wayland` or `x11` forces the display backend (not on Windows, which has one); otherwise Wayland when a Wayland display exists, then Xorg. |
| `EARTH_NATIVE_DATA_DIR` | `src/data_dir.rs`, `src/wayland/control.rs`, `pipeline/data_pipeline.py` | setting | The data directory (textures, virtual textures, weather, places, climate) instead of `$XDG_DATA_HOME/earth-native`. |
| `EARTH_NATIVE_DATA_URL` | `src/packs.rs` | setting | Where `earth-native data` fetches from instead of the release: another mirror, or a folder as `file:///path`. |
| `EARTH_NATIVE_DATA_MANIFEST` | `src/packs.rs` | test hook | A list of texture sets to use instead of the one compiled in (`assets/data-manifest.json`). |
| `EARTH_NATIVE_RENDER_SCALE` | `src/vulkan.rs` | setting | Internal scene resolution as a fraction of the output, 0.5 to 1.0 (default 1.0); the camera stage still runs at full resolution. |
| `EARTH_NATIVE_RENDER_QUALITY` | `src/asset_bundle.rs` | setting | `compat` (default) or `production` (requires a validated asset bundle). |
| `EARTH_NATIVE_FOCUS_OUTPUT` | `src/wayland.rs` | setting | Name of the monitor the camera centres on; empty selects the largest. |
| `EARTH_NATIVE_EARTHVT_BUDGET_MB` | `src/vulkan.rs` | setting | GPU memory for the streamed ground map's tile cache. |
| `EARTH_NATIVE_STATIC_VT_BUDGET_MB` | `src/vulkan.rs` | setting | GPU memory for the streamed night-light, cloud-map and relief tiles. |
| `EARTH_NATIVE_LOOK` | `src/vulkan.rs` | setting | `physical` for the ungraded raw-camera colours and exposure; `sen-ungraded` for the Sen exposure without its grade; anything else is the default graded look. |
| `EARTH_NATIVE_DRAW_HIDDEN` | `src/wayland/visibility.rs` | setting | Set to draw every frame whole even where opaque windows cover the wallpaper (Hyprland). |
| `EARTH_NATIVE_SMOOTH` | `src/wayland/smooth.rs` | setting | `0` draws every frame in full instead of making the frames of the ISS view from a few full pictures a second (Wayland). |
| `EARTH_NATIVE_BODY` | `src/body.rs` | setting | The body shown at start-up (default the Earth). |
| `EARTH_NATIVE_BOOKMARKS` | `src/wayland/control.rs` | setting | Path of the bookmarks file used by the control socket. |
| `EARTH_NATIVE_PLACES_DIR` | `src/wayland/control.rs` | setting | Directory of the place-name files for search and "what is here". |
| `EARTH_NATIVE_TYPICAL_CLOUDS` | `src/wayland/control.rs` | test hook | `0`, `off` or `false`: always show the observed clouds, also for scene times far from now. |
| `EARTH_NATIVE_WEATHER_MANIFEST` | `src/weather.rs` | asset path | The weather manifest (`weather/current.json`); set by the renderer from the data directory, or to a frozen copy by test tools. |
| `EARTH_NATIVE_NASA_DATA` | `src/data_dir.rs`, `src/vulkan.rs` | asset path | The texture directory in use. If already set, the renderer assumes a launcher configured every asset variable itself. |
| `EARTH_NATIVE_NASA_CLOUDS` | `src/data_dir.rs`, `src/vulkan.rs` | asset path | Set when the static cloud map is present. |
| `EARTH_NATIVE_ASSET_BUNDLE` | `src/asset_bundle.rs` | asset path | A validated asset bundle manifest (production quality). |
| `EARTH_NATIVE_EARTHVT` | `src/asset_bundle.rs`, `src/data_dir.rs` | asset path | The streamed ground map (`earth-day.earthvt`, or the current month's). |
| `EARTH_NATIVE_STATIC_VT` | `src/data_dir.rs`, `src/vulkan.rs` | asset path | The streamed night-light, cloud-map and relief container (`earth-static.earthvt`). |
| `EARTH_NATIVE_EPHEMERIS` | `src/ephemeris.rs` | asset path | `ephemeris.bin`: positions of the moons, dwarf planets and asteroids. |
| `EARTH_NATIVE_DAY_COLOR_EAST`, `EARTH_NATIVE_DAY_COLOR_WEST` | `src/day_color.rs` | asset path | The two halves of the low-resolution day map. |
| `EARTH_NATIVE_SURFACE_NORMAL_EAST`, `EARTH_NATIVE_SURFACE_NORMAL_WEST` | `src/day_color.rs` | asset path | The two halves of the surface-normal map. |
| `EARTH_NATIVE_NIGHT_EMISSION` | `src/day_color.rs` | asset path | The night-light map (or its always-resident tail). |
| `EARTH_NATIVE_CLOUDS_A`, `EARTH_NATIVE_CLOUDS_BA` | `src/day_color.rs`, `src/data_dir.rs` | asset path | The static cloud map (one channel) and the live cloud texture slot. |
| `EARTH_NATIVE_RELIEF` | `src/vulkan.rs` | asset path | Relief normals; without it the ground is flat-shaded. |
| `EARTH_NATIVE_HEIGHT` | `src/day_color.rs` | asset path | The packed height map. |
| `EARTH_NATIVE_GROUND_WHITE` | `src/ground_today.rs` | asset path | The max-realism look's map of today's snow and ice (default: `ground-white.bc4` beside the weather manifest). |
| `EARTH_NATIVE_TILING_NOISE` | `src/day_color.rs` | asset path | The tiling noise texture for cloud detail and aurora rays. |
| `EARTH_NATIVE_DESERT_CLOUD_MASK` | `src/day_color.rs` | asset path | A mask texture loaded with the day maps. |
| `EARTH_NATIVE_CLOUD_HEIGHT` | `src/vulkan.rs` | asset path | An authored cloud height texture; unset in normal use. |
| `EARTH_NATIVE_STAR_PANORAMA`, `EARTH_NATIVE_STAR_PANORAMA_METADATA` | `src/star_panorama.rs` | asset path | The star map and its sidecar. |
| `EARTH_NATIVE_MOON`, `EARTH_NATIVE_MOON_RELIEF`, `EARTH_NATIVE_MOON_HEIGHT` | `src/day_color.rs` | asset path | The Moon's colour, relief and height maps. |
| `EARTH_NATIVE_MERCURY`, `EARTH_NATIVE_VENUS`, `EARTH_NATIVE_MARS`, `EARTH_NATIVE_JUPITER`, `EARTH_NATIVE_SATURN`, `EARTH_NATIVE_SATURN_RING`, `EARTH_NATIVE_URANUS`, `EARTH_NATIVE_NEPTUNE` | `src/day_color.rs` | asset path | The planets' maps and Saturn's ring profile. |
| `EARTH_NATIVE_BODY_RESIDENCY` | `src/vulkan.rs` | test hook | `1` or `true` lets the renderer evict the Earth's textures while another body is shown (off by default). |
| `EARTH_NATIVE_CONTINUOUS` | `src/wayland.rs` | test hook | `1` draws every tick instead of only when the picture moves, and times every frame instead of one in 30: a steady load for GPU timing. `tools/render-isolated` sets it. |
| `EARTH_NATIVE_NO_CLOUDS` | `src/vulkan.rs` | test hook | Draws the Earth without clouds. |
| `EARTH_NATIVE_NO_CLOUD_VOLUME` | `src/vulkan.rs` | test hook | Keeps the flat cloud layer at every zoom (no ray-marched cumulus). |
| `EARTH_NATIVE_SUN_OVERHEAD` | `src/wayland.rs` | test hook | Keeps the ground under the camera in daylight (Sun 30 degrees off the zenith) for texture review. |
| `EARTH_NATIVE_REPLAY_TIME` | `src/wayland.rs` | test hook | `1`: small `time unix` steps ease the exposure instead of re-metering as a cut (dusk replays). |
| `EARTH_NATIVE_DEBUG_VIEW` | `src/vulkan.rs` | test hook | `x,y,w,h;x,y,w,h`: redraw only these output rectangles on most frames, to test partial frames. |
| `EARTH_NATIVE_SMOOTH_DEBUG` | `src/wayland/smooth.rs` | test hook | Logs every frame made between stills: its moment, the scene's time and how late it was. |
| `EARTH_NATIVE_VISIBILITY_DEBUG` | `src/wayland/visibility.rs` | test hook | Logs every change of what the renderer believes windows cover. |
| `EARTH_NATIVE_METER_DEBUG` | `src/vulkan/post.rs` | test hook | Prints the exposure meter's reading every frame. |
| `EARTH_NATIVE_SHADER_STATS` | `src/vulkan/shader_stats.rs` | test hook | `1` logs the driver's per-shader statistics (register count, binary size) at pipeline creation. |
| `EARTH_NATIVE_VT_DEBUG` | `src/vulkan.rs` | test hook | Logs virtual-texture requests and residency once a second. |
| `EARTH_NATIVE_HORIZONS_CHECK`, `EARTH_NATIVE_HORIZONS_OBSERVER` | `src/ephemeris.rs`, `src/wayland/travel.rs` | test hook | JSON files of JPL Horizons values for the two ignored comparison tests. |
| `EARTH_NATIVE_VIEW_BODY`, `EARTH_NATIVE_VIEW_UNIX`, `EARTH_NATIVE_VIEW_OFFSET` | `src/wayland/travel.rs` | test hook | Inputs of the two ignored tests that print camera angles and eclipse times for a body. |

## Weather pipeline

| Variable | Read in | Kind | What it does |
|---|---|---|---|
| `EARTH_NATIVE_NO_CLOUD_DETAIL` | `pipeline/data_pipeline.py` | test hook | Skips the 1 km geostationary imagery (`clouds-detail.bc4`). |
| `EARTH_NATIVE_NO_CLOUD_VEIL` | `pipeline/data_pipeline.py` | test hook | Skips the thin-cloud veil from GOES optical depth. |
| `EARTH_NATIVE_NO_CLOUD_WIND` | `pipeline/data_pipeline.py` | test hook | Leaves the clouds where they were observed (no carrying along the model wind). |
| `EARTH_NATIVE_NO_SNOW` | `pipeline/data_pipeline.py` | test hook | Skips the NOAA IMS snow and lake-ice layer, and the max-realism look's map of both. |
| `EARTH_NATIVE_NO_GLM` | `pipeline/data_pipeline.py` | test hook | Skips the GOES lightning mappers; storms are placed by the model and cold cloud tops only. |

The unit tests set the five `NO_` switches so they stay offline.

## Build and tools

| Variable | Read in | Kind | What it does |
|---|---|---|---|
| `EARTH_NATIVE_GLSLC` | `build.rs` | build | The shader compiler to run instead of `glslc` on `PATH`. |
| `EARTH_NATIVE_WINDRES` | `build.rs` | build | The resource compiler for the Windows program instead of `x86_64-w64-mingw32-windres`. |
| `EARTH_NATIVE_RELEASES` | `install.sh`, `install.ps1` | test hook | Where the installers fetch the program instead of the latest release on GitHub. |
| `EARTH_NATIVE_LIBSGP4_DIR` | `build.rs` | build | A libsgp4 source directory instead of the vendored one. |
| `EARTH_NATIVE_CHECK_PYTHON` | `tools/check` | test hook | The Python that runs the pipeline tests. |
| `EARTH_NATIVE_BIN` | `tools/earth-native-aim` | test hook | The renderer CLI the tool drives (default: `earth-native` on `PATH`). |
| `EARTH_NATIVE_AIM_DIR` | `tools/earth-native-aim` | test hook | Where the tool writes its captures (default `/tmp/earth-native-aim`). |
| `EARTH_NATIVE_CAPTURE_DIR` | `tools/replay-dusk`, `tools/control-e2e` | test hook | Passed to a private renderer so its captures land in the tool's own directory. |

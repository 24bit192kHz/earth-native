# User review preference

For every task that changes this project, deliver one concise, self-contained
HTML report with before/after evidence for each meaningful change. Include
matched images for visual changes, measurements for resource changes, and a
brief better/unchanged/worse/uncertain verdict. Cover discarded experiments and
material limitations. Clearly label unmeasured before states; never invent an
A/B result. Keep details collapsible and avoid external page dependencies.

# Build and test

Run `tools/check` before you call a change done. It runs everything CI runs:

1. `cargo test --release --locked`
2. `cargo build --release --locked`
3. `cargo clippy --release --locked --all-targets`
4. `cargo build --manifest-path tools/earth-bake/Cargo.toml --locked`
5. `shellcheck` on the shell scripts (skipped with a message if shellcheck is missing)
6. The pipeline unit tests, `python -m unittest` over the `test_*.py` modules in `pipeline/`

It runs the tests of the web page's clock too (`node --test web/test/`; skipped with a message without node).

It also compiles the Windows program and its tests (CI does not; skipped with a message without the Rust target
`x86_64-pc-windows-gnu` and MinGW-w64). They run only on a Windows machine: copy the test `.exe` there.

`tools/check --quick` skips the two release builds (steps 2 and 4). The tests
do not need them. The script ends with `check: all passed` on success.

Prerequisites: `cargo`, `glslc` (package `shaderc` or `glslc`), and
for the pipeline tests a Python with `numpy`, `pillow`, `eccodes`, `h5py` and
`OpenEXR`. Set `EARTH_NATIVE_CHECK_PYTHON` to pick that Python.

# Tests that need data

These Rust tests are `#[ignore]`d. Each returns early unless its variable is set.
Run one with `cargo test --release <name> -- --ignored --nocapture`.

- `src/ephemeris.rs` `the_installed_file_matches_horizons`: `EARTH_NATIVE_EPHEMERIS`, `EARTH_NATIVE_HORIZONS_CHECK`
- `src/wayland/travel.rs` `the_bodies_match_horizons_from_the_earth`: `EARTH_NATIVE_HORIZONS_OBSERVER`
- `src/wayland/travel.rs` `print_planet_behind_moon_angles` and `print_eclipse_times` (view printers): `EARTH_NATIVE_VIEW_BODY`, `EARTH_NATIVE_VIEW_UNIX`; the first also reads `EARTH_NATIVE_VIEW_OFFSET`
- `src/places.rs` `bench_real_dir`: `PLACES_BENCH_DIR`. `bench_synthetic_30k` needs no variable.
- `src/wayland/control.rs` `analog_bench_on_live_data`: reads the live weather data directory
- `src/sky.rs` `multiscatter_over_cloud`: no variable; slow

# Never do this on the maintainer's machine

- Do not stop, restart or replace the running wallpaper. That means no
  `systemctl --user ... earth-native*`, no copying into `~/.local/bin` or
  `~/.local/share/earth-native`, and no `./install.sh`.
- Do not `pip install` into `~/.local/share/earth-native/venv`. It belongs to the
  running weather service. Read it, never change it.
- Do not start GPU jobs (`tools/render-isolated`, `tools/control-e2e`, `gamescope`)
  unless the task asks for one. The GPU is shared.
- Do not run `pipeline/body_maps.py` builds in parallel. Each one uses several GB
  of RAM. Run them one at a time.

# Layout

- `src/`: Rust renderer (Vulkan; Wayland, Xorg via `EARTH_NATIVE_BACKEND=x11`, or Windows). `src/wayland.rs` is the
  app itself on all three; `wayland/shell.rs`, `wayland/x11.rs` and `wayland/win32.rs` hold its windows
- `shaders/`: GLSL, compiled by `build.rs` with `glslc`
- `pipeline/`: Python weather service and asset builders
- `tools/`: scripts without file extensions
- `web/`: the same app as a page for Wallpaper Engine (WebAssembly and WebGL 2); see `web/README.md`
- `fuzz/`: cargo-fuzz targets (nightly toolchain)

# Releasing

1. `tools/package-data DATA_DIR`: only when textures change. Makes the sets and rewrites
   `assets/data-manifest.json`, which is compiled into the program. Upload `dist/data/assets/*` to a new
   `data-N` release with `--latest=false`: older programs keep reading theirs.
2. `tools/package-release` (needs `cargo-zigbuild`, `zig` and MinGW-w64): the portable programs for Linux x86_64 and
   aarch64 and Windows, and both installers. Upload `dist/release/*` as `vX.Y.Z`; `install.sh` and `install.ps1`
   follow the latest release.

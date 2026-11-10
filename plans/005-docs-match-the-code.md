# Plan 005: The README, the physics notes and the help text say what the code does, and every switch is listed

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Prerequisite check (run first)**: `git status --short -- README.md src/main.rs`
> must print nothing. If it lists either file, the maintainer's working tree
> is not committed yet: STOP and report "working tree not committed".
>
> **Drift check**: `git diff --stat 5276140..HEAD -- docs/PHYSICS.md` should
> print nothing; for `README.md` and `src/main.rs` compare the "Current
> state" excerpts with the live files. On a mismatch, STOP.

## Status

- **Priority**: P2
- **Effort**: S
- **Risk**: LOW
- **Depends on**: the maintainer committing the working tree (see `plans/README.md`, "Blocker")
- **Category**: docs
- **Planned at**: commit `5276140` plus the uncommitted working tree of 2026-11-10

## Why this matters

Three documents state things the code no longer does, and 59 of the 70
`EARTH_NATIVE_*` switches the code reads are documented nowhere. A reader of
the README gets frame rates and memory figures that are a third of today's;
the physics notes list approximations that have since been removed and omit
ones that remain; the two usage messages of the same command disagree. Each
of these costs a user or an agent a wrong assumption.

## Current state

1. `README.md`, section "Features", last-but-one bullet (lines 51-57):

   ```markdown
   - **Built to sit in the background.** Block-compressed maps, streamed
     virtual textures, motion-gated redraws (20 fps while riding the ISS, 8 on
     the globe), idle CPU priority, and sleep detection on supported Wayland
     compositors. On an RTX 3080 Ti driving 3440×1440 and 2560×1080 monitors
     with the high-resolution set: ~458 MiB of VRAM with static clouds or
     ~500 MiB with live NOAA clouds, ~1–3 % of one CPU core. GPU time varies
     with the scene and GPU clocks; see the [measured A/B](docs/PERFORMANCE.md).
   ```

   The code (`src/wayland.rs`): `ONBOARD_FRAME_RATE` 20 and
   `WEATHER_ANIMATION_FRAME_RATE` 8 are now only the *lowest* rates; a
   motion-adaptive cadence raises the rate so the picture moves at most
   `MOTION_STEP_PX` (2.0) pixels a frame, up to `MOTION_MAX_FRAME_RATE` (60).
   Measured on that same machine on 2026-11-09 with live clouds: 862 MiB of
   VRAM for the process with both monitors, 1.5 % of one CPU core averaged
   over 24 hours.

2. `docs/PHYSICS.md`, last section (line 701):

   ```markdown
   ## Remaining approximations

   Spherical Earth surface (WGS84 equatorial radius), UTC ≈ UT1 (< 0.9 s),
   three colour bands (exact only for thin paths), forward-scattered reflected
   light as a two-stream correction (plane-parallel; the haze over clouds is the
   climatology), aerosol sampled once per ray
   (the Sun's path uses the tables' climatology), a 2004 surface composite
   (seasonal but not today's snow or vegetation), clouds as one 5.5 km shell,
   empirical aurora structure, cloud relief from derivatives (no cast
   self-shadows), and a two-parameter camera colour rendering.
   ```

   Facts in the code today:
   - Today's snow and lake ice *are* drawn: `pipeline/data_pipeline.py`
     `weather()` writes `clouds-snow.bgra` from NOAA IMS (`pipeline/snow_cover.py`).
   - Clouds are a ray-marched volume where a pixel is finer than 130 m
     (`shaders/cloud_volume.glsl`: `VOLUME_NEAR_KM = 0.10`, `VOLUME_FAR_KM = 0.13`).
   - Clouds shade themselves: `float self_shadow` in
     `shaders/cloud_layer.frag` (line 406) and `shaders/earth_textured.frag`
     (line 1790).
   - There is no atmospheric refraction anywhere (`grep -ri refract shaders src`
     finds nothing), and no shadows cast by terrain or from one cloud onto
     another.

3. `src/main.rs` has two usage messages for the camera command. The one for
   `earth-native camera` with a bad argument (line 102) is the accurate one:

   ```
   camera {live|globe|next|aurora|zoom in|zoom out|reset|iss HEADING PITCH|auto FOV|pov LAT LON ALT_KM HEADING PITCH|auto [FOV]|moon [YAW PITCH MOON_RADII]|artemis [earth] [HEADING PITCH FOV]|YAW PITCH DISTANCE}
   ```

   The top-level `usage()` (line 231) writes the same part as:

   ```
   camera {live|globe|next|aurora|reset|zoom {in|out}|iss HEADING PITCH FOV|pov LAT LON ALT_KM HEADING PITCH|moon [YAW PITCH MOON_RADII]|artemis [earth] [HEADING PITCH FOV]|YAW PITCH DISTANCE}
   ```

   It omits `auto` for the pitch and the optional `[FOV]` of `pov`. (The
   third grammar, in `src/ipc.rs` line 169, describes the socket protocol,
   where the lens is required; it is correct and stays.)

4. Switches: `grep -rhoE "EARTH_NATIVE_[A-Z0-9_]+" src build.rs pipeline tools | sort -u`
   prints 70 names; the same grep over `README.md docs/*.md AGENTS.md tools/earth-control/README.md`
   prints 11. There is no `docs/ENVIRONMENT.md`.

Conventions: the docs are plain Markdown with short declarative sentences and
exact numbers; file names and constants are in backticks.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Build (the usage string is Rust source) | `cargo build --release --locked` | exit 0 |
| Tests | `cargo test --release --locked` | `0 failed` |
| Names in code | `grep -rhoE "EARTH_NATIVE_[A-Z0-9_]+" src build.rs pipeline tools \| sort -u` | 70 lines (more if other plans added switches) |

## Scope

**In scope** (the only files you should modify):
- `README.md` — only the bullet quoted above
- `docs/PHYSICS.md` — only the "Remaining approximations" paragraph
- `src/main.rs` — only the string in `usage()` (line 231)
- `docs/ENVIRONMENT.md` (create)

**Out of scope** (do NOT touch):
- `docs/PERFORMANCE.md` — a dated measurement report; it stays as written.
- Any behaviour: no parser, no constant, no other string changes.
- `src/ipc.rs` — its grammar is the wire protocol's and is right.
- `tools/control-e2e` and `src/events.rs` mention a missing `SPEC.md`: plan
  006 fixes those.

## Git workflow

- Branch: `advisor/005-docs-match-code`
- One commit, message: `Docs: today's cadence, memory and approximations; every switch listed`
- Do NOT push or open a PR.

## Steps

### Step 1: README bullet

Replace the bullet quoted in "Current state" item 1 with:

```markdown
- **Built to sit in the background.** Block-compressed maps, streamed
  virtual textures, motion-gated redraws (at least 20 fps while riding the
  ISS and 8 on the globe, more only while the picture moves faster than two
  pixels a frame, never above 60), idle CPU priority, and sleep detection on
  supported Wayland compositors. On an RTX 3080 Ti driving 3440×1440 and
  2560×1080 monitors with the high-resolution set and live NOAA clouds:
  about 860 MiB of VRAM and 1–3 % of one CPU core (measured 2026-11-09).
  GPU time varies with the scene and GPU clocks; see the
  [measured A/B](docs/PERFORMANCE.md).
```

**Verify**: `grep -c "458 MiB" README.md` → `0`; `grep -c "never above 60" README.md` → `1`

### Step 2: Physics notes

Replace the paragraph under `## Remaining approximations` with:

```markdown
Spherical Earth surface (WGS84 equatorial radius), UTC ≈ UT1 (< 0.9 s),
three colour bands (exact only for thin paths), forward-scattered reflected
light as a two-stream correction (plane-parallel; the haze over clouds is the
climatology), aerosol sampled once per ray
(the Sun's path uses the tables' climatology), a static surface composite
(today's snow and lake ice are drawn from NOAA IMS while the weather feed
runs; vegetation keeps the map's season), clouds as one 5.5 km shell
(a ray-marched volume only where a pixel is finer than 130 m), cloud relief
from derivatives with one self-shadow step toward the Sun (no shadows cast
from cloud to cloud or by terrain), no atmospheric refraction, empirical
aurora structure, and a two-parameter camera colour rendering.
```

**Verify**: `grep -c "no atmospheric refraction" docs/PHYSICS.md` → `1`; `grep -c "2004 surface composite" docs/PHYSICS.md` → `0`

### Step 3: One camera grammar in the help text

In `src/main.rs` `usage()`, inside the long string, replace the substring

`iss HEADING PITCH FOV|pov LAT LON ALT_KM HEADING PITCH|moon`

with

`iss HEADING PITCH|auto FOV|pov LAT LON ALT_KM HEADING PITCH|auto [FOV]|moon`

Change nothing else in that string.

**Verify**: `grep -c "pov LAT LON ALT_KM HEADING PITCH|auto \[FOV\]" src/main.rs` → `2`
**Verify**: `cargo build --release --locked` → exit 0

### Step 4: `docs/ENVIRONMENT.md`

Create the file with a one-paragraph introduction (these variables are read
at start-up; most are test hooks, a few are user settings) and one table with
the columns `Variable | Read in | Kind | What it does`.

- Get the names with the grep from "Commands you will need". One row each.
- "Read in": the first `file:line` from
  `grep -rn "<NAME>" src build.rs pipeline tools | head -1` (path and line).
- "Kind": `setting` for variables a user is meant to set
  (`EARTH_NATIVE_DATA_DIR`, `EARTH_NATIVE_BACKEND`, `EARTH_NATIVE_RENDER_SCALE`,
  `EARTH_NATIVE_RENDER_QUALITY`, `EARTH_NATIVE_FOCUS_OUTPUT`,
  `EARTH_NATIVE_EARTHVT_BUDGET_MB`, `EARTH_NATIVE_STATIC_VT_BUDGET_MB`,
  `EARTH_NATIVE_LOOK`, `EARTH_NATIVE_DRAW_HIDDEN`, `EARTH_NATIVE_BOOKMARKS`,
  `EARTH_NATIVE_PLACES_DIR`); `asset path` for variables that name a texture
  or data file (those the code sets itself in `src/data_dir.rs`, and the
  planet names); `build` for `EARTH_NATIVE_GLSLC` and
  `EARTH_NATIVE_LIBSGP4_DIR`; `test hook` for everything else.
- "What it does": one line taken from the code and the comment at the place
  it is read. If you cannot tell from the code what a variable does, write
  `(not determined)` — do not guess.

**Verify**: every name is in the table:
`for n in $(grep -rhoE "EARTH_NATIVE_[A-Z0-9_]+" src build.rs pipeline tools | sort -u); do grep -q "\`$n\`" docs/ENVIRONMENT.md || echo "missing $n"; done`
→ prints nothing.
**Verify**: `grep -c "(not determined)" docs/ENVIRONMENT.md` → report the number in your summary (0 is the goal; above 10 is a STOP condition).

### Step 5: Whole suite

**Verify**: `cargo test --release --locked 2>&1 | grep "test result"` → both lines `0 failed`

## Test plan

No new tests. The checks are the greps above and an unchanged test suite.

## Done criteria

- [ ] `grep -c "458 MiB" README.md` prints `0`
- [ ] `grep -c "no atmospheric refraction" docs/PHYSICS.md` prints `1`
- [ ] `grep -c "pov LAT LON ALT_KM HEADING PITCH|auto \[FOV\]" src/main.rs` prints `2`
- [ ] The loop in Step 4 prints nothing
- [ ] `cargo test --release --locked` reports `0 failed`
- [ ] `git status --short` lists only the four in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- The prerequisite check lists `README.md` or `src/main.rs`.
- A quoted paragraph or string is not in the file as shown.
- More than 10 variables end up as `(not determined)`.
- You are tempted to correct a number that is not listed in this plan: the
  figures here were measured; others would be guesses.

## Maintenance notes

- When plan 004's hidden-screen drawing is confirmed on the desktop, the
  README bullet should also say that only the parts windows leave visible are
  redrawn (Hyprland). Left out here because it is not verified live yet.
- `docs/ENVIRONMENT.md` will drift. The loop in Step 4 is a ready-made check
  for `tools/check` if the maintainer wants one.
- Reviewer: read the "What it does" column against the code for the ten
  `setting` rows; those are the ones users will act on.

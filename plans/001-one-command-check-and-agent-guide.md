# Plan 001: One command says "the codebase works", and AGENTS.md tells an agent how to run it

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- AGENTS.md .github/workflows/ci.yml tools/check`
> If any in-scope file changed since this plan was written, compare the
> "Current state" excerpts against the live code before proceeding; on a
> mismatch, treat it as a STOP condition.

## Status

- **Priority**: P1
- **Effort**: S
- **Risk**: LOW
- **Depends on**: none
- **Category**: dx
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

The checks that decide whether a change is safe exist only as separate steps
in the CI file. Nobody working locally (a person or an agent) has one command
to run, and `AGENTS.md` says nothing about building or testing. Every other
plan in `plans/` needs a verification baseline; this plan creates it. After
it lands, `tools/check` runs exactly what CI runs, and `AGENTS.md` tells an
agent which commands to use and what it must never touch on this machine.

## Current state

- `AGENTS.md` (repo root) — 9 lines, only a reporting preference. Its full
  content today:

  ```markdown
  # User review preference

  For every task that changes this project, deliver one concise, self-contained
  HTML report with before/after evidence for each meaningful change. Include
  matched images for visual changes, measurements for resource changes, and a
  brief better/unchanged/worse/uncertain verdict. Cover discarded experiments and
  material limitations. Clearly label unmeasured before states; never invent an
  A/B result. Keep details collapsible and avoid external page dependencies.
  ```

- `.github/workflows/ci.yml` — the only list of checks. Its steps, in order:

  ```yaml
      - name: Tests
        run: cargo test --release --locked
      - name: Release build
        run: cargo build --release --locked
      # Not -D warnings yet: existing warnings are being fixed separately.
      # No `cargo fmt --check` either: the tree is not rustfmt-formatted.
      - name: Clippy
        run: cargo clippy --release --locked --all-targets
      - name: Texture baker build
        run: cargo build --manifest-path tools/earth-bake/Cargo.toml --locked
      - name: Shell scripts
        run: shellcheck install.sh uninstall.sh tools/package-release
      ...
      - name: Pipeline unit tests
        working-directory: pipeline
        run: python -m unittest -v test_data_pipeline
  ```

- `tools/` holds executable scripts **without a file extension** (for example
  `tools/package-release` is bash, `tools/render-isolated` is Python). A new
  script follows that convention: `tools/check`, no extension, executable.
- Measured on 2026-11-10: `cargo test --release --locked` → 242 passed, 0
  failed, 8 ignored (plus 9 in the `earthvt_pack` binary). `cargo clippy` →
  29 warnings, 0 errors. Pipeline: `test_data_pipeline` 67 tests OK.
- The pipeline tests need a Python with numpy, pillow, eccodes and h5py. On
  the maintainer's machine that is `~/.local/share/earth-native/venv/bin/python`.
  That venv belongs to the running weather service: read it, never install
  into it.
- Eight Rust tests are `#[ignore]`d and return early unless an environment
  variable is set. They are listed in Step 3 so the guide can name them.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Rust tests | `cargo test --release --locked` | `test result: ok.` twice, 0 failed |
| Build | `cargo build --release --locked` | exit 0 |
| Clippy | `cargo clippy --release --locked --all-targets` | exit 0 |
| Shell lint | `shellcheck install.sh uninstall.sh tools/package-release tools/check` | exit 0, no output (CI has shellcheck; the maintainer's machine did NOT on 2026-11-10) |
| Shell syntax (fallback) | `bash -n tools/check` | exit 0, no output |
| Pipeline tests | `cd pipeline && ~/.local/share/earth-native/venv/bin/python -B -m unittest test_data_pipeline` | `OK` |

## Scope

**In scope** (the only files you should modify):
- `tools/check` (create)
- `AGENTS.md`
- `.github/workflows/ci.yml` (only the `shellcheck` line, Step 4)

**Out of scope** (do NOT touch):
- `README.md` — it has uncommitted edits by the maintainer; plan 005 owns it.
- Any file under `src/`, `shaders/`, `pipeline/`.
- `install.sh`, `uninstall.sh`.
- Do not add rustfmt, a clippy config or pre-commit hooks: formatting the
  tree is a separate decision the maintainer has not made.

## Git workflow

- Branch: `advisor/001-check-and-agent-guide`
- One commit. Message style used in this repo is `Area: what is now true`,
  for example `Fuzz: cargo-fuzz targets for the parsers; weather times overflow-safe`.
  Use: `Tooling: one check command; build and test guide for agents`
- Do NOT push or open a PR.

## Steps

### Step 1: Create `tools/check`

Create `tools/check` as a bash script. Requirements:

- First lines: `#!/usr/bin/env bash` then `set -euo pipefail`.
- `cd` to the repo root (the parent of the script's directory).
- Run, in this order, printing a one-line header before each
  (`echo "== <name>"`):
  1. `cargo test --release --locked`
  2. `cargo build --release --locked`
  3. `cargo clippy --release --locked --all-targets`
  4. `cargo build --manifest-path tools/earth-bake/Cargo.toml --locked`
  5. `shellcheck install.sh uninstall.sh tools/package-release tools/check`
     — only if `command -v shellcheck` succeeds; otherwise print
     `skipped: shellcheck not installed` and continue.
  6. The pipeline tests, from the `pipeline` directory:
     `"$python" -B -m unittest test_data_pipeline`
     where `python` is chosen as: the value of `$EARTH_NATIVE_CHECK_PYTHON`
     if set; else `$HOME/.local/share/earth-native/venv/bin/python` if that
     file is executable; else `python3`. If the chosen Python cannot
     `import numpy`, print `skipped: no Python with numpy (set EARTH_NATIVE_CHECK_PYTHON)`
     and continue.
- A `--quick` flag skips steps 2 and 4 (the two builds that tests do not need).
- Last line on success: `echo "check: all passed"`.
- Never install anything, never write outside `target/`.

Make it executable: `chmod +x tools/check`.

**Verify**: `bash -n tools/check` → no output, exit 0.
**Verify**: if `command -v shellcheck` prints a path, `shellcheck tools/check` → no output, exit 0. If shellcheck is not installed, skip this line and say so in your report (CI will run it); do not install it.
**Verify**: `tools/check --quick` → ends with `check: all passed`, exit 0.

### Step 2: Run the full check once

**Verify**: `tools/check` → ends with `check: all passed`. In its output the
Rust test lines read `test result: ok. 242 passed; 0 failed; 8 ignored` (the
count may be higher if other plans landed first; `0 failed` is required) and
the pipeline line reads `OK`.

### Step 3: Extend `AGENTS.md`

Keep the existing `# User review preference` section **unchanged** and add the
following sections after it (write them in plain, short sentences):

1. `# Build and test` — state that `tools/check` runs everything CI runs and
   `tools/check --quick` skips the two release builds; list the six commands
   it runs; state the prerequisites: `cargo`, `glslc` (package `shaderc`),
   the Wayland development files (`libwayland-dev` on Debian/Ubuntu,
   `wayland` on Arch), `pkg-config`, and for the pipeline tests a Python with
   `numpy`, `pillow`, `eccodes`, `h5py`.
2. `# Tests that need data` — list the eight ignored tests with the variable
   each needs, exactly:
   - `src/ephemeris.rs` `the_installed_file_matches_horizons` — `EARTH_NATIVE_EPHEMERIS`, `EARTH_NATIVE_HORIZONS_CHECK`
   - `src/wayland/travel.rs` (Horizons observer check) — `EARTH_NATIVE_EPHEMERIS`, `EARTH_NATIVE_HORIZONS_OBSERVER`
   - `src/wayland/travel.rs` (two view printers) — `EARTH_NATIVE_VIEW_BODY`, `EARTH_NATIVE_VIEW_UNIX`
   - `src/places.rs` (two benchmarks) — `PLACES_BENCH_DIR`
   - `src/wayland/control.rs` `analog_bench_on_live_data` — reads the live weather data directory
   - `src/sky.rs` `multiscatter_over_cloud` — slow, no variable
   and the command form: `cargo test --release <name> -- --ignored --nocapture`.
   Before writing, confirm each name with
   `grep -n -A3 "#\[ignore" src/ephemeris.rs src/sky.rs src/places.rs src/wayland/travel.rs src/wayland/control.rs`
   and use the function names you actually find.
3. `# Never do this on the maintainer's machine` — four rules:
   - Do not stop, restart or replace the running wallpaper: no
     `systemctl --user ... earth-native*`, no copying into `~/.local/bin` or
     `~/.local/share/earth-native`, no `./install.sh`.
   - Do not `pip install` into `~/.local/share/earth-native/venv`.
   - Do not start GPU jobs (`tools/render-isolated`, `tools/control-e2e`,
     `gamescope`) unless the task says so; the GPU is shared.
   - Do not run `pipeline/body_maps.py` builds in parallel (each needs up to
     10 GB of RAM).
4. `# Layout` — five lines: `src/` Rust renderer (Vulkan, Wayland/Xorg);
   `shaders/` GLSL compiled by `build.rs` with `glslc`; `pipeline/` Python
   weather service and asset builders; `tools/` scripts without file
   extensions; `fuzz/` cargo-fuzz targets (nightly toolchain).

**Verify**: `grep -c "^# " AGENTS.md` → `5`
**Verify**: `head -1 AGENTS.md` → `# User review preference`

### Step 4: Lint the new script in CI

In `.github/workflows/ci.yml` change the one line

```yaml
        run: shellcheck install.sh uninstall.sh tools/package-release
```

to

```yaml
        run: shellcheck install.sh uninstall.sh tools/package-release tools/check
```

Change nothing else in that file.

**Verify**: `git diff --stat -- .github/workflows/ci.yml` → `1 file changed, 1 insertion(+), 1 deletion(-)`

## Test plan

No new unit tests: the script is its own test. The verification is Step 2
(the full run passes) plus `bash -n` (and `shellcheck` where installed).

## Done criteria

- [ ] `test -x tools/check` succeeds
- [ ] `bash -n tools/check` exits 0; where shellcheck is installed, `shellcheck install.sh uninstall.sh tools/package-release tools/check` exits 0 with no output
- [ ] `tools/check` ends with `check: all passed`
- [ ] `grep -c "^# " AGENTS.md` prints `5` and the first section is unchanged
- [ ] `git status --short` lists only `tools/check`, `AGENTS.md`, `.github/workflows/ci.yml`, `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- `cargo test --release --locked` fails before you changed anything (the
  baseline is broken; report the failing test names).
- `AGENTS.md` no longer starts with `# User review preference`.
- A step's verification fails twice after a reasonable fix attempt.

## Maintenance notes

- When CI gains or loses a step, change `tools/check` in the same commit.
  Plan 002 adds four pipeline test modules to CI: whoever lands it second
  adds them to `tools/check` too.
- A clippy warning ratchet (fail when the count rises above today's 29) was
  considered and left out: it belongs with a decision on formatting the tree.

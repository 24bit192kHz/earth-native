# Plan 011: A test fails when the cloud shader's copy of the air constants or phase functions drifts from the Earth shader's

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- src/sky.rs`
> must print nothing. The two shaders have uncommitted edits in the
> maintainer's tree; the test below reads whatever is on disk, so that does
> not block this plan.

## Status

- **Priority**: P3
- **Effort**: S
- **Risk**: LOW (adds one test; no shader or renderer change)
- **Depends on**: none
- **Category**: tech-debt
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

`shaders/cloud_layer.frag` (the cloud pre-pass) carries its own copy of the
atmosphere's scattering constants and of the two phase functions that
`shaders/earth_textured.frag` also defines. If one copy is changed and the
other is not, clouds are lit by a slightly different sky than the ground
under them, and nothing fails to compile. `src/sky.rs` already has a test
that ties the Earth shader's constants to the Rust tables; the cloud
shader's copies are guarded by nothing. Moving the shared text into an
include was considered and rejected: it would reorder the compiled shader,
and this project measures the Earth shader's GPU register count per driver.
A test gives the same protection with no effect on the compiled shaders.

## Current state

- `shaders/cloud_layer.frag` lines 67-69 and 122-130:

  ```glsl
  const vec3 RAYLEIGH_SCATTERING = vec3(6.767600e-3, 1.307020e-2, 3.160150e-2);
  const vec3 AEROSOL_EXTINCTION = vec3(5.562149e-2, 6.027460e-2, 6.708204e-2);
  const float AEROSOL_ALBEDO = 0.94;
  ```

  ```glsl
  float rayleigh_phase(float c) {
      return 0.0596831 * (1.0 + c * c);
  }

  float aerosol_phase(float c) {
      const float g = AEROSOL_G;
      const float k = 3.0 / (8.0 * PI) * (1.0 - g * g) / (2.0 + g * g);
      return k * (1.0 + c * c) / pow(1.0 + g * g - 2.0 * g * c, 1.5);
  }
  ```

  `shaders/earth_textured.frag` has the same constants (lines 107, 125, 126)
  and byte-identical functions (lines 293-301). Both files also define
  `AEROSOL_G = 0.68;` and `AEROSOL_SCALE = 3.0;`. Checked on 2026-11-10: all
  of these are equal today, so the new test passes as written.

- `src/sky.rs` — the Rust source of the values (`pub const RAYLEIGH_SCATTERING`,
  `AEROSOL_ALBEDO`, `AEROSOL_G`, `AEROSOL_SCALE_KM`, and
  `fn aerosol_extinction() -> [f64; 3]`) and, in its tests module, the
  existing test to model on (line 615):

  ```rust
      #[test]
      fn the_earth_shader_uses_these_constants() {
          let shader = include_str!("../shaders/earth_textured.frag");
          let vec3 = |v: [f64; 3]| format!("vec3({:.6e}, {:.6e}, {:.6e})", v[0], v[1], v[2]);
          assert!(shader.contains(&format!("RAYLEIGH_SCATTERING = {};", vec3(RAYLEIGH_SCATTERING))), "Rayleigh");
          ...
          assert!(shader.contains(&format!("AEROSOL_EXTINCTION = {};", vec3(aerosol_extinction()))), "aerosol {}", vec3(aerosol_extinction()));
          assert!(shader.contains(&format!("AEROSOL_ALBEDO = {AEROSOL_ALBEDO:?};")), "albedo");
          assert!(shader.contains(&format!("AEROSOL_SCALE = {AEROSOL_SCALE_KM:?};")), "scale");
          assert!(shader.contains(&format!("AEROSOL_G = {AEROSOL_G:?};")), "g");
  ```

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| The new test | `cargo test --release --locked the_cloud_shader_carries_the_same_air` | 1 passed |
| Whole suite | `cargo test --release --locked` | `0 failed` |

## Scope

**In scope** (the only file you should modify):
- `src/sky.rs` — one new test in its tests module

**Out of scope** (do NOT touch):
- Every file under `shaders/`. Do not move code into an include, do not
  reformat, do not "fix" a difference you find: report it.
- `build.rs`.

## Git workflow

- Branch: `advisor/011-shader-copies-test`
- One commit, message: `Sky: a test keeps the cloud shader's air equal to the Earth shader's`
- Do NOT push or open a PR.

## Steps

### Step 1: Add the test

Directly after the test `the_earth_shader_uses_these_constants` in
`src/sky.rs`, add:

```rust
    /// The cloud pre-pass repeats the Earth shader's air (constants and
    /// phase functions): the copies must stay equal.
    #[test]
    fn the_cloud_shader_carries_the_same_air() {
        let earth = include_str!("../shaders/earth_textured.frag");
        let cloud = include_str!("../shaders/cloud_layer.frag");
        let vec3 = |v: [f64; 3]| format!("vec3({:.6e}, {:.6e}, {:.6e})", v[0], v[1], v[2]);
        assert!(cloud.contains(&format!("RAYLEIGH_SCATTERING = {};", vec3(RAYLEIGH_SCATTERING))), "Rayleigh");
        assert!(cloud.contains(&format!("AEROSOL_EXTINCTION = {};", vec3(aerosol_extinction()))), "aerosol");
        assert!(cloud.contains(&format!("AEROSOL_ALBEDO = {AEROSOL_ALBEDO:?};")), "albedo");
        assert!(cloud.contains(&format!("AEROSOL_SCALE = {AEROSOL_SCALE_KM:?};")), "scale");
        assert!(cloud.contains(&format!("AEROSOL_G = {AEROSOL_G:?};")), "g");
        let function = |source: &'static str, signature: &str| -> &'static str {
            let start = source.find(signature).unwrap_or_else(|| panic!("{signature} is missing"));
            let end = start + source[start..].find("\n}\n").expect("the function's end") + 3;
            &source[start..end]
        };
        for signature in ["float rayleigh_phase(float c) {", "float aerosol_phase(float c) {"] {
            assert_eq!(function(earth, signature), function(cloud, signature), "{signature} differs between the shaders");
        }
    }
```

**Verify**: `cargo test --release --locked the_cloud_shader_carries_the_same_air` → `1 passed`

### Step 2: Prove it can fail

Temporarily change `0.0596831` to `0.0596832` in the `rayleigh_phase`
function of `shaders/cloud_layer.frag`, run the same command → it fails with
`float rayleigh_phase(float c) { differs between the shaders`. Then undo that
edit exactly (`git diff -- shaders/cloud_layer.frag` must show no line of
yours) and run again → `1 passed`.

### Step 3: Whole suite

**Verify**: `cargo test --release --locked 2>&1 | grep "test result"` → both lines `0 failed`

## Test plan

The new test is the deliverable. Step 2 shows it fails on a one-digit drift.

## Done criteria

- [ ] `cargo test --release --locked the_cloud_shader_carries_the_same_air` reports `1 passed`
- [ ] `cargo test --release --locked` reports `0 failed`
- [ ] `git status --short` lists only `src/sky.rs` and `plans/README.md` beyond what was listed before you started (the shaders must be exactly as you found them)
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- The test fails in Step 1: the copies have already drifted. Report which
  assertion fails and the two texts; change no shader.
- `aerosol_extinction` or one of the named constants does not exist in
  `src/sky.rs`.

## Maintenance notes

- Other copies exist and are **not** covered: `sphere_intersection` (four
  shader files, with small deliberate differences) and `hash21` (three
  files). They are pure functions with no physical constants; add them to
  this test only if one of them ever drifts in a way that shows.
- Anyone changing the air model edits `src/sky.rs` first; the two tests then
  say which shader lines to follow.

# Plan 012: Helpers that only tests call are compiled only for tests, and events have one JSON encoder

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Prerequisite check (run first)**: `git status --short -- src/vulkan.rs src/wayland.rs src/wayland/control.rs`
> must print nothing. If it lists a file, the maintainer's working tree is
> not committed yet: STOP and report "working tree not committed".
>
> **Drift check**: `git diff --stat 5276140..HEAD -- src/sky.rs src/events.rs`
> should print nothing (plan 011 adds a test to `src/sky.rs` and plan 006
> edits a comment in `src/events.rs`; both are fine). Compare the excerpts
> below with the live files; on a mismatch, STOP.

## Status

- **Priority**: P3
- **Effort**: S
- **Risk**: LOW
- **Depends on**: the maintainer committing the working tree (see `plans/README.md`, "Blocker")
- **Category**: tech-debt
- **Planned at**: commit `5276140` plus the uncommitted working tree of 2026-11-10

## Why this matters

`cargo build` prints nine "never used" warnings. Three are functions that
only unit tests call; they are compiled into the release binary for nothing
and their warnings hide real ones. A fourth is `Event::to_json`: its doc
comment calls it the protocol's encoder, but the control socket builds the
same nine-key object with a second function, `event_json`, and only a test
calls `to_json`. So the encoder the tests check is not the one that runs.

## Current state

- `src/sky.rs` line 55: `pub fn air_column_above(h: f64) -> f64 {` — every
  caller is inside a `#[cfg(test)]` module of the same file (lines 556-625).
- `src/vulkan.rs` line 681: `fn projected_sphere_half_ndc(` — callers at
  lines 8824, 8831 and 9450, all inside `#[cfg(test)]` modules (which start
  at lines 8551 and 9588; check each caller's module yourself in Step 1).
- `src/wayland.rs` line 2923:
  `fn active_timestamp(fixed_unix_seconds: Option<i64>, wall: (i64, i32)) -> (i64, i32) {`
  — callers at lines 3126-3127, inside the tests module that starts at 2986.
- `src/events.rs`:

  ```rust
  //! [`Event`], which can be serialised to the JSON shape used by the wire
  //! protocol (SPEC section 4) with [`Event::to_json`].
  ```

  ```rust
      /// Serialises the event as a single-line JSON object. Missing values are
      /// written as `null`.
      pub fn to_json(&self) -> String {
          json!({
              "kind": self.kind,
              "unix": self.unix,
              "title": self.title,
              "detail": self.detail,
              "subtype": self.subtype,
              "lat": self.lat,
              "lon": self.lon,
              "start": self.start,
              "end": self.end,
          })
          .to_string()
      }
  ```

  Its only caller is the test `json_has_all_keys_and_nulls` (line 614):
  `let v: serde_json::Value = serde_json::from_str(&e.to_json()).unwrap();`
- `src/wayland/control.rs` line 1591, the encoder production uses:

  ```rust
  fn event_json(e: &crate::events::Event) -> Value {
      json!({"kind": e.kind, "unix": e.unix, "title": e.title, "detail": e.detail, "subtype": e.subtype,
             "lat": e.lat, "lon": e.lon, "start": e.start, "end": e.end})
  }
  ```

  called at line 1240 (`.map(|e| event_json(&e))`) and line 1390
  (`.iter().map(event_json).collect()`).
- Warning baseline, measured 2026-11-10: `cargo clippy --release --locked --all-targets`
  prints 29 warnings for the `earth-native` binary.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Build, count warnings | `cargo build --release --locked 2>&1 \| grep -c "^warning: .*never used"` | a number; note it before Step 1 |
| Tests | `cargo test --release --locked` | `0 failed` |

## Scope

**In scope** (the only files you should modify):
- `src/sky.rs`, `src/vulkan.rs`, `src/wayland.rs` — one attribute line each
- `src/events.rs` — the encoder and its one test
- `src/wayland/control.rs` — the two call sites and the removed function

**Out of scope** (do NOT touch):
- `src/events.rs` `local_solar_eclipse` and `local_solar_event`: unused, but
  they look like the start of a "eclipse seen from this place" feature. The
  maintainer decides whether to wire them up or delete them.
- `src/places.rs` (the unused `Gazetteer` accessors) — it has the
  maintainer's uncommitted work.
- The JSON keys and their order. The reply must stay byte-compatible.

## Git workflow

- Branch: `advisor/012-test-only-and-one-encoder`
- Two commits: `Build: test-only helpers are test-only` and
  `Events: one JSON encoder, the one the tests check`
- Do NOT push or open a PR.

## Steps

### Step 1: Three test-only helpers

For each of `air_column_above` (`src/sky.rs`), `projected_sphere_half_ndc`
(`src/vulkan.rs`) and `active_timestamp` (`src/wayland.rs`):

1. Confirm every caller is in test code:
   `grep -n "<name>(" src -r | grep -v "fn <name>"` and check that each line
   number lies inside a `#[cfg(test)] mod ...` block of that file.
2. If so, add `#[cfg(test)]` on its own line directly above the function
   (below its doc comment, if any). Do not move the function.

**Verify**: `cargo build --release --locked 2>&1 | grep -c "^warning: .*never used"` → 3 lower than the number you noted
**Verify**: `cargo test --release --locked 2>&1 | grep "test result"` → both lines `0 failed`

### Step 2: One encoder

In `src/events.rs` replace `to_json` by a method returning the value:

```rust
    /// The event as the JSON object the control socket sends
    /// (docs/CONTROL.md, `events`). Missing values are `null`.
    pub fn to_value(&self) -> serde_json::Value {
        json!({
            "kind": self.kind,
            "unix": self.unix,
            "title": self.title,
            "detail": self.detail,
            "subtype": self.subtype,
            "lat": self.lat,
            "lon": self.lon,
            "start": self.start,
            "end": self.end,
        })
    }
```

Update the module comment's last words from `[`Event::to_json`]` to
`[`Event::to_value`]`. In the test `json_has_all_keys_and_nulls` replace the
line that parses the string with `let v = e.to_value();`.

In `src/wayland/control.rs`:
- line 1240: `.map(|e| event_json(&e))` → `.map(|e| e.to_value())`
- line 1390: `.iter().map(event_json).collect()` → `.iter().map(crate::events::Event::to_value).collect()`
- delete `fn event_json`.

**Verify**: `grep -rn "event_json\|to_json" src | grep -v "next_event_json"` → no output
**Verify**: `cargo test --release --locked events 2>&1 | grep "test result"` → `0 failed`

### Step 3: Whole suite and warning count

**Verify**: `cargo test --release --locked 2>&1 | grep "test result"` → both lines `0 failed`
**Verify**: `cargo build --release --locked 2>&1 | grep -c "^warning: .*never used"` → 4 lower than the number noted before Step 1

## Test plan

No new tests. The existing `json_has_all_keys_and_nulls` now checks the
encoder production uses. The test suite and a lower warning count are the
evidence.

## Done criteria

- [ ] `cargo test --release --locked` reports `0 failed`
- [ ] "never used" warnings dropped by 4
- [ ] `grep -rn "fn event_json" src` prints nothing
- [ ] `git status --short` lists only the five in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- A helper has a caller outside test code (then it is not test-only: leave
  it and report the caller).
- Adding `#[cfg(test)]` breaks the non-test build (something else uses the
  helper through a re-export).
- The two encoders do not have the same nine keys in the live code.

## Maintenance notes

- Remaining "never used" warnings after this plan: the two local-eclipse
  functions in `src/events.rs`, the `Gazetteer` accessors in `src/places.rs`
  and two never-read struct fields. Each needs a decision, not a mechanical edit.
- If plan 006 landed, `docs/CONTROL.md` describes the event object; its keys
  must match `Event::to_value`.

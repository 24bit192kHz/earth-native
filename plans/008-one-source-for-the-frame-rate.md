# Plan 008: The reported `fps` is derived from the frame timer's interval, not from a second copy of the policy

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Prerequisite check (run first)**: `git status --short -- src/wayland.rs`
> must print nothing. If it lists the file, the maintainer's working tree is
> not committed yet: STOP and report "working tree not committed".
>
> **Drift check**: compare the "Current state" excerpts with the live
> `src/wayland.rs`; on a mismatch, STOP.

## Status

- **Priority**: P2
- **Effort**: S
- **Risk**: MED (touches frame scheduling code; the change itself only affects a status number)
- **Depends on**: the maintainer committing the working tree; land after plan 004 if both are open (same file)
- **Category**: tech-debt
- **Planned at**: commit `5276140` plus the uncommitted working tree of 2026-11-10

## Why this matters

`src/wayland.rs` decides how often to draw in `next_frame_interval()` and
repeats the same chain of conditions in `current_frame_rate()`, whose only
use is the `fps=` field of `earth-native status`. The two copies already
disagree: at idle the timer uses a predicted interval between 66 ms and 1 s
while the status always says 15; the 100 ms cap while a typical-day cloud
frame is being made exists in one only; a monitor asleep is 1 s in one and
0 in the other. Every new mode has to be added twice (the hidden-screen work
of plan 004 just did). After this plan there is one policy, and `fps` is
what the timer really does.

## Current state

`src/wayland.rs`, inside `impl NativeApp` (line 614):

```rust
    pub fn next_frame_interval(&self) -> Duration {
        let mode = if self.renderer.all_outputs_suspended() {
            return IDLE_MAX_INTERVAL;
        } else if let Some(wait) = self.covered_idle() {
            return wait.clamp(Duration::from_millis(5), visibility::REFRESH);
        } else if self.debug_mode {
            return frame_interval(DEBUG_FRAME_RATE);
        } else if self.is_interactive(Instant::now()) {
            frame_interval(INTERACTIVE_FRAME_RATE)
        } else if self.riding_iss() {
            frame_interval(ONBOARD_FRAME_RATE)
        } else if self.time.is_running() {
            frame_interval(INTERACTIVE_FRAME_RATE)
        } else if self.time.is_live() && self.renderer.has_weather_animation() {
            frame_interval(WEATHER_ANIMATION_FRAME_RATE)
        } else {
            self.idle_interval
        };
        // A typical-day cloud frame on its way: look again soon to show it.
        let mode = if self.climate.busy() { mode.min(Duration::from_millis(100)) } else { mode };
        match self.motion_frame_rate() {
            0 => mode,
            rate => mode.min(frame_interval(rate)),
        }
    }

    fn current_frame_rate(&self) -> u32 {
        let mode = if self.renderer.all_outputs_suspended() {
            return 0;
        } else if self.covered_idle().is_some() {
            return 1;
        } else if self.debug_mode {
            return DEBUG_FRAME_RATE;
        } else if self.is_interactive(Instant::now()) {
            INTERACTIVE_FRAME_RATE
        } else if self.riding_iss() {
            ONBOARD_FRAME_RATE
        } else if self.time.is_running() {
            INTERACTIVE_FRAME_RATE
        } else if self.time.is_live() && self.renderer.has_weather_animation() {
            WEATHER_ANIMATION_FRAME_RATE
        } else {
            IDLE_FRAME_RATE
        };
        mode.max(self.motion_frame_rate())
    }
```

(If plan 004 has not landed, the two `covered_idle` branches may be absent;
that is fine — the plan works either way.)

- `current_frame_rate()` has exactly one caller: the status line
  (`self.current_frame_rate(),` near line 1836), printed as `fps=`.
- A free function already converts a rate to an interval (line 100):
  `fn frame_interval(frame_rate: u32) -> Duration`.
- The tests module is at the end of the file (`mod tests`); an existing test
  to model on:

  ```rust
    #[test]
    fn frame_intervals_match_the_native_idle_interactive_policy() {
        assert_eq!(
            frame_interval(IDLE_FRAME_RATE),
            Duration::from_nanos(66_666_666)
        );
  ```

- Status also prints `measured_fps=` (frames actually drawn in the last
  second); it is computed elsewhere and is not touched.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Build | `cargo build --release --locked` | exit 0 |
| The new test | `cargo test --release --locked the_reported_rate_is_the_timers_interval` | 1 passed |
| Whole suite | `cargo test --release --locked` | `0 failed` |

## Scope

**In scope** (the only file you should modify):
- `src/wayland.rs` — `current_frame_rate`, one new free function, one new test

**Out of scope** (do NOT touch):
- `next_frame_interval()` — not one character. It is the policy.
- `motion_frame_rate`, the constants, `FrameCadence`, the status line's format.
- `tools/` scripts that parse `fps=`.

## Git workflow

- Branch: `advisor/008-one-frame-rate-policy`
- One commit, message: `Status: fps is the frame timer's own interval`
- Do NOT push or open a PR.

## Steps

### Step 1: A pure conversion

Next to `fn frame_interval` add:

```rust
/// The whole frames per second an interval amounts to (0 for none).
fn frame_rate_of(interval: Duration) -> u32 {
    let seconds = interval.as_secs_f64();
    if seconds > 0.0 { (1.0 / seconds).round() as u32 } else { 0 }
}
```

### Step 2: Derive the reported rate

Replace the whole body of `current_frame_rate` with:

```rust
    /// What `status` reports as `fps`: the frame timer's own cadence.
    fn current_frame_rate(&self) -> u32 {
        if self.renderer.all_outputs_suspended() {
            // The timer still ticks once a second to notice a wake-up; no
            // frame is drawn.
            return 0;
        }
        frame_rate_of(self.next_frame_interval())
    }
```

**Verify**: `cargo build --release --locked` → exit 0, and
`grep -c "IDLE_FRAME_RATE" src/wayland.rs` is at least `2` (the constant and
its test still exist). If the compiler now warns that `IDLE_FRAME_RATE` is
unused outside tests, add `#[cfg_attr(not(test), allow(dead_code))]` on the
constant's line — do not delete the constant.

### Step 3: Test the conversion

Add to `mod tests`:

```rust
    #[test]
    fn the_reported_rate_is_the_timers_interval() {
        for rate in [1, 8, 10, 15, 20, 24, 30, 40, 60] {
            assert_eq!(frame_rate_of(frame_interval(rate)), rate);
        }
        assert_eq!(frame_rate_of(Duration::from_millis(100)), 10);
        assert_eq!(frame_rate_of(Duration::ZERO), 0);
    }
```

**Verify**: `cargo test --release --locked the_reported_rate_is_the_timers_interval` → `1 passed`

### Step 4: Whole suite

**Verify**: `cargo test --release --locked 2>&1 | grep "test result"` → both lines `0 failed`
**Verify**: `git diff -- src/wayland.rs | grep -c "^[-+].*fn next_frame_interval"` → `0`

## Test plan

One new test of the pure conversion (all rates the scheduler uses round-trip
through `frame_interval`). `current_frame_rate` itself needs a full
`NativeApp` (a Vulkan renderer) and stays covered by the type checker and by
the maintainer's look at `earth-native status`.

## Done criteria

- [ ] `cargo test --release --locked` reports `0 failed`, including the new test
- [ ] `grep -c "ONBOARD_FRAME_RATE" src/wayland.rs` dropped by exactly 1 against before your change (note the count before Step 2)
- [ ] `next_frame_interval` is byte-for-byte unchanged (`git diff` shows no line of it)
- [ ] `git status --short` lists only `src/wayland.rs` and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- `current_frame_rate` has more than one caller
  (`grep -n "current_frame_rate()" src -r` shows more than the status line).
- The round-trip test fails for any rate (then `frame_interval` rounds
  differently than assumed; report the pair).
- You find you need to change `next_frame_interval`.

## Maintenance notes

- Visible effect for the maintainer: at idle `fps=` now shows the real,
  motion-predicted cadence (between 1 and 15) instead of a constant 15, and
  10 while a typical-day cloud frame is being computed. `measured_fps=` is
  unchanged. Scripts that compare `fps` to a fixed 15 at idle need a look
  (`tools/render-isolated` sets `EARTH_NATIVE_CONTINUOUS=1` and is not affected).
- New scheduling modes are added in `next_frame_interval` only.

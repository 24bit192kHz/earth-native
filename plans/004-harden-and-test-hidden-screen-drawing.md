# Plan 004: The hidden-screen logic keeps its state when the compositor does not answer, and its state machine is tested

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Prerequisite check (run first)**: `git log --oneline -1 -- src/wayland/visibility.rs`
> must print a commit. If it prints nothing, the file is still uncommitted
> work in the maintainer's tree: STOP and report "working tree not committed".
>
> **Drift check**: with `BASE` = the commit printed above,
> `git diff --stat $BASE..HEAD -- src/wayland/visibility.rs src/wayland/layer_fade.rs src/wayland.rs`
> If any of these changed after `BASE`, compare the "Current state" excerpts
> against the live code before proceeding; on a mismatch, STOP.

## Status

- **Priority**: P1
- **Effort**: M
- **Risk**: MED (it changes code that decides whether the wallpaper is drawn)
- **Depends on**: the maintainer committing the working tree (see `plans/README.md`, "Blocker")
- **Category**: bug + tests
- **Planned at**: commit `5276140` plus the uncommitted working tree of 2026-11-10

## Why this matters

`src/wayland/visibility.rs` is new. It finds which parts of each monitor are
hidden under opaque windows, so the renderer redraws only the rest (measured:
a frame costs 0.52 ms instead of 3.46 ms with a typical tiled layout; the
installed build wastes 33 W drawing a covered wallpaper). A review found
three defects around its compositor queries, and only its geometry helpers
have tests. A mistake here shows as a frozen or needlessly redrawn wallpaper,
so the decision logic must be testable without a compositor. This plan fixes
the three defects and adds those tests. It does **not** install or run the
wallpaper: the on-desktop check is the maintainer's (last section).

## Current state

- `src/wayland/visibility.rs` (about 720 lines). How it works: about once a
  second `Visibility::tick` asks Hyprland for its monitors and windows
  (`j/monitors`, `j/clients` on the compositor's Unix socket), turns each
  visible window into a `Cover` with five `Probe`s (1×1 transparent
  subsurfaces just inside the window's box), and asks the compositor for
  presentation feedback on each probe. `discarded` means opaque content lies
  over that point; `presented` means the wallpaper shows there. A window
  counts as cover only while all five probes are covered. `Watch::steady_view`
  turns the covers into `OutputView::Full`, `Region(rects)` or `Hidden`.

  Defect 1 — a failed query drops every cover (in `tick`):

  ```rust
            let listed = request(&socket, "j/monitors").zip(request(&socket, "j/clients"));
            let mut changed = false;
            for output in outputs {
                let windows = match &listed {
                    Some((monitors, clients)) => windows_on(monitors, clients, output.name, output.origin, output.size, self.rounding),
                    // No answer: nothing is known to cover anything.
                    None => Vec::new(),
                };
  ```

  One timed-out request (`SOCKET_TIMEOUT` is 100 ms) makes every output
  redraw in full and rebuilds all probes, then the next poll covers it again.

  The probe struct holds live Wayland objects, which is why nothing above
  the geometry helpers can be unit-tested today:

  ```rust
  struct Probe {
      id: u64,
      surface: WlSurface,
      subsurface: WlSubsurface,
      /// A feedback is out since then.
      asked: Option<Instant>,
      /// The output's frame count when it was asked.
      asked_at_frame: u64,
      answered: Option<Instant>,
      covered: Option<bool>,
  }

  impl Probe {
      fn destroy(self) {
          self.subsurface.destroy();
          self.surface.destroy();
      }
  }
  ```

  The decision function to test:

  ```rust
  impl Watch {
      /// The view the covers allow, without the periodic refresh.
      fn steady_view(&self, now: Instant) -> OutputView {
          if now.duration_since(self.changed) < SETTLE {
              return OutputView::Full;
          }
          let frames = self.frames;
          let opaque: Vec<Rect> = self.covers.iter()
              .filter(|cover| !cover.probes.is_empty() && cover.probes.iter().all(|probe| match probe.covered {
                  Some(covered) => covered,
                  // Never answered while the wallpaper kept drawing: the
                  // compositor is not composing this layer.
                  None => probe.asked.is_some_and(|at| now.duration_since(at) >= UNANSWERED_AFTER)
                      && frames.saturating_sub(probe.asked_at_frame) >= UNANSWERED_FRAMES,
              }))
  ```

  Constants at the top of the file: `SETTLE` 400 ms, `UNANSWERED_AFTER`
  300 ms, `UNANSWERED_FRAMES` 3, `REFRESH` 1 s, `WORTHWHILE_SHARE` 0.9.
  Existing tests (bottom of the file, `mod tests`) cover only `uncovered()`
  and `windows_on()`.

- `src/wayland/layer_fade.rs` (191 lines) repairs a Hyprland quirk (a
  wallpaper mapped under a fullscreen window stays invisible). Defect 2 — a
  failed query resets its two-sightings counter:

  ```rust
        self.next_check = now + CHECK_EVERY;
        let current = query_stranded(socket).unwrap_or_default();
        let (confirmed, suspects) = split_confirmed(current, &self.suspects);
        self.suspects = suspects;
        confirmed
  ```

  `query_stranded` returns `None` when the socket does not answer; that is
  turned into "nothing is stranded", which clears `self.suspects`.

- Defect 3 — the same socket client exists twice with identical bodies:
  `layer_fade.rs` `fn request(socket: &Path, command: &str) -> Option<Value>`
  and the same function at the end of `visibility.rs`, plus the same socket
  path code in both `new()` functions:

  ```rust
        let socket = env::var_os("HYPRLAND_INSTANCE_SIGNATURE").and_then(|signature| {
            let runtime = env::var_os("XDG_RUNTIME_DIR")?;
            Some(PathBuf::from(runtime).join("hypr").join(signature).join(".socket.sock"))
        });
  ```

- `src/wayland.rs` declares the submodules near the top:
  `pub mod x11;` `mod control;` `mod layer_fade;` `mod travel;` `mod visibility;`
- Conventions: comments are short sentences that say *why*; tests are
  `#[cfg(test)] mod tests` at the bottom of the same file with sentence-like
  names (`a_fullscreen_window_leaves_nothing_and_no_window_leaves_everything`).

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Build | `cargo build --release --locked` | exit 0, no new warnings in the files you touched |
| These tests | `cargo test --release --locked visibility` | all pass |
| These tests | `cargo test --release --locked layer_fade` | all pass |
| Whole suite | `cargo test --release --locked` | `0 failed` |

## Scope

**In scope** (the only files you should modify):
- `src/wayland/hypr_ipc.rs` (create)
- `src/wayland/visibility.rs`
- `src/wayland/layer_fade.rs`
- `src/wayland.rs` — one added line: `mod hypr_ipc;`

**Out of scope** (do NOT touch):
- `src/vulkan.rs`, `src/vulkan/*` — the drawing side (`OutputView`,
  `view_scissors`) is verified separately.
- The constants' values and the behaviour of `view()`, `idle_for()`, `drew()`.
- Moving the compositor queries to another thread. It was considered and is
  deferred until the on-desktop check shows it is needed.
- Installing, starting or restarting anything (see "House rules").

**House rules for this machine**: never run `systemctl --user ... earth-native*`,
never copy into `~/.local/bin` or `~/.local/share/earth-native`, never run
`./install.sh`, never start `gamescope`, `Hyprland` or `tools/render-isolated`.

## Git workflow

- Branch: `advisor/004-visibility-hardening`
- One commit per step is fine. Message style: `Area: what is now true`, e.g.
  `Visibility: a compositor that does not answer changes nothing`
- Do NOT push or open a PR.

## Steps

### Step 1: One Hyprland socket client

Create `src/wayland/hypr_ipc.rs`:

```rust
//! Hyprland's request socket: one JSON question, one JSON answer. Used by
//! `layer_fade` and `visibility`; on other compositors there is no socket.

use std::{
    env,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::Value;

/// A compositor that does not answer in this time is treated as silent.
pub(super) const SOCKET_TIMEOUT: Duration = Duration::from_millis(100);

/// The request socket of the Hyprland instance this session runs in.
pub(super) fn socket_path() -> Option<PathBuf> {
    let signature = env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(runtime).join("hypr").join(signature).join(".socket.sock"))
}

/// `None`: no answer, or not JSON.
pub(super) fn request(socket: &Path, command: &str) -> Option<Value> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    stream.write_all(command.as_bytes()).ok()?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).ok()?;
    serde_json::from_slice(&reply).ok()
}
```

Add `mod hypr_ipc;` in `src/wayland.rs` on the line before `mod layer_fade;`.

In `layer_fade.rs` and `visibility.rs`: delete the local `fn request`, the
local `SOCKET_TIMEOUT` constant and the now-unused imports
(`io::{Read, Write}`, `os::unix::net::UnixStream`, and `Path` where no longer
used); call `super::hypr_ipc::request(...)` instead; build the socket path
with `super::hypr_ipc::socket_path()`. In `visibility.rs` the
`EARTH_NATIVE_DRAW_HIDDEN` switch must keep working: the socket stays `None`
when that variable is set.

**Verify**: `grep -c "fn request" src/wayland/layer_fade.rs src/wayland/visibility.rs src/wayland/hypr_ipc.rs` →
`layer_fade.rs:0`, `visibility.rs:0`, `hypr_ipc.rs:1`
**Verify**: `cargo build --release --locked` → exit 0
**Verify**: `cargo test --release --locked layer_fade` → all pass (3 tests)

### Step 2: A failed query changes nothing

In `layer_fade.rs` `stranded_outputs`, replace
`let current = query_stranded(socket).unwrap_or_default();` with:

```rust
        // No answer is not "nothing is stranded": the count carries on.
        let Some(current) = query_stranded(socket) else {
            return Vec::new();
        };
```

In `visibility.rs` `tick`, a poll without an answer must leave every cover as
it is. Change the block quoted in "Current state" so that when `listed` is
`None` the `for output in outputs` loop is skipped entirely, `changed` stays
`false`, and `self.next_poll` is still set (to `now + POLL_EVERY`). Remove
the `None => Vec::new()` arm and its comment. Write the comment
`// No answer: keep what is known; the probes still report any change.`
at the skip.

**Verify**: `grep -c "unwrap_or_default" src/wayland/layer_fade.rs` → `0`
**Verify**: `grep -c "nothing is known to cover anything" src/wayland/visibility.rs` → `0`
**Verify**: `cargo build --release --locked` → exit 0

### Step 3: Make a probe constructible without Wayland

In `visibility.rs` replace the two fields `surface: WlSurface` and
`subsurface: WlSubsurface` of `struct Probe` by one field:

```rust
    /// The probe's surface and subsurface (None only in unit tests).
    handles: Option<(WlSurface, WlSubsurface)>,
```

and adapt the three users:

- `Probe::destroy`: `if let Some((surface, subsurface)) = self.handles { subsurface.destroy(); surface.destroy(); }`
- in `adopt`, where a probe is built: `handles: Some((surface, subsurface))`
- in `ask`: skip a probe whose `handles` is `None`; otherwise call
  `presentation.feedback(surface, ...)` and `surface.commit()` on the
  surface inside `handles`, exactly as before.

No behaviour changes.

**Verify**: `cargo build --release --locked` → exit 0
**Verify**: `cargo test --release --locked visibility` → the 4 existing tests pass

### Step 4: Test the decision logic

Add to `mod tests` in `visibility.rs` two helpers and six tests. Helpers:

```rust
    fn probe(covered: Option<bool>, asked: Option<Instant>, asked_at_frame: u64) -> Probe {
        Probe { id: 0, handles: None, asked, asked_at_frame, answered: None, covered }
    }

    /// A 1920x1080 output with one window whose five probes share a state.
    fn watch(rect: Rect, fullscreen: bool, probes: Vec<Probe>, changed: Instant, frames: u64) -> Watch {
        Watch {
            size: (1920, 1080),
            covers: vec![Cover { address: "0x1".into(), rect, fullscreen, probes }],
            changed,
            refresh_due: changed + REFRESH,
            frames,
            last_view: OutputView::Full,
            last_steady: OutputView::Full,
        }
    }
```

(If `Watch` or `Cover` have other fields in the live file, fill them the way
`adopt` does.) Use `let start = Instant::now();` and compute later instants as
`start + Duration::from_secs(2)` so no test sleeps. Tests, each asserting on
`watch.steady_view(now)`:

1. `a_window_whose_probes_are_all_covered_leaves_only_the_rest` — rect
   `{x:1, y:37, w:1918, h:1042}`, five probes `covered: Some(true)`,
   `now = start + 2 s`: result is `OutputView::Region(r)` and the areas of
   `r` sum to `1920*1080 - 1918*1042`.
2. `one_probe_showing_through_means_the_window_is_not_cover` — same, but one
   probe `Some(false)`: `OutputView::Full`.
3. `nothing_is_trusted_while_the_windows_settle` — all covered, but
   `now = start + 100 ms` (inside `SETTLE`): `OutputView::Full`.
4. `a_fullscreen_window_hides_the_output` — rect `{0,0,1920,1080}`,
   `fullscreen: true`, all covered, `now = start + 2 s`: `OutputView::Hidden`.
5. `probes_never_answered_while_frames_went_by_count_as_covered` — fullscreen
   rect, five probes `covered: None`, `asked: Some(start)`,
   `asked_at_frame: 10`, watch `frames: 13`, `now = start + 2 s`:
   `OutputView::Hidden`. Same with watch `frames: 11`: `OutputView::Full`.
6. `a_probe_showing_through_wakes_the_frame_at_once` — build a `Visibility`
   with `Visibility::new(start)`, insert the watch of test 4 into its
   `watches` map under key `7` with distinct probe ids 1..=5, call
   `answer(ProbeToken { output_id: 7, probe: 3 }, true, start + 2 s)`:
   assert `visibility.wake` is `true` and
   `visibility.watches[&7].steady_view(start + 2 s + 10 ms)` is
   `OutputView::Full` (the change restarts `SETTLE`).

**Verify**: `cargo test --release --locked visibility` → 10 tests pass, 0 failed

### Step 5: Whole suite

**Verify**: `cargo test --release --locked 2>&1 | grep "test result"` → two lines, both `0 failed`
**Verify**: `cargo clippy --release --locked --all-targets 2>&1 | grep -c "src/wayland/\(visibility\|layer_fade\|hypr_ipc\).rs"` → not higher than before your change (check before Step 1 with the same command and note the number)

## Test plan

Six new tests in `src/wayland/visibility.rs` `mod tests` (Step 4), structured
like the four existing ones there. They cover: cover → region, a probe
showing through, the settle window, fullscreen → hidden, the never-answered
rule in both directions, and the wake on reveal. The failed-poll paths of
Step 2 need a live socket and are covered by the build and by reading the
diff, not by a test.

## Done criteria

- [ ] `cargo build --release --locked` exits 0
- [ ] `cargo test --release --locked visibility` reports 10 passed, 0 failed
- [ ] `cargo test --release --locked` reports `0 failed` in both result lines
- [ ] `grep -rn "fn request" src/wayland/` shows exactly one definition, in `hypr_ipc.rs`
- [ ] `grep -c "unwrap_or_default" src/wayland/layer_fade.rs` prints `0`
- [ ] `git status --short` lists only the four in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- The prerequisite check prints nothing (the working tree is not committed).
- `struct Probe`, `Watch::steady_view` or the `tick` block differ from the
  excerpts above.
- A new test fails and the cause looks like the logic, not your test: for
  example test 5 failing means the never-answered rule behaves differently
  from its comment. Report the test and the values; do not change constants
  or `steady_view` to make it pass.
- The change seems to need edits in `src/vulkan.rs` or to `view()`/`drew()`.

## Maintenance notes

- **The on-desktop check is the maintainer's, not the executor's**: install
  the build, then with windows covering both monitors `earth-native status`
  must show `drawn_share` well below 1 on the covered monitor, GPU power must
  drop against the old build (33 W was measured between drawing and not
  drawing), and closing a window must redraw at once
  (`EARTH_NATIVE_VISIBILITY_DEBUG=1` logs every decision).
- Known limits left as they are: the compositor queries run on the main loop
  (up to 100 ms each when Hyprland is slow); other compositors get no partial
  drawing; a probe that the compositor never answers stays "covered" until
  the window list changes.
- Plan 008 edits `next_frame_interval` / `current_frame_rate` in
  `src/wayland.rs`; it does not conflict with this plan's one-line change there.

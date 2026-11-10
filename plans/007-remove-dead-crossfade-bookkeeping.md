# Plan 007: The tile streamer no longer keeps a cross-fade list that nothing reads and nothing empties

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Prerequisite check (run first)**: `git status --short -- src/vt_streamer.rs src/vulkan.rs`
> must print nothing. If it lists either file, the maintainer's working tree
> is not committed yet: STOP and report "working tree not committed".
>
> **Drift check**: compare the "Current state" excerpts with the live files;
> on a mismatch, STOP.

## Status

- **Priority**: P2
- **Effort**: S
- **Risk**: LOW (removes bookkeeping no code path reads)
- **Depends on**: the maintainer committing the working tree (see `plans/README.md`, "Blocker")
- **Category**: bug
- **Planned at**: commit `5276140` plus the uncommitted working tree of 2026-11-10

## Why this matters

`src/vt_streamer.rs` records a "cross-fade" for every uploaded tile whose
parent tile is resident, and pins that parent. The list is drained only by
`VirtualTextureStreamer::crossfades()`, and no production code calls that
function: the renderer and the shaders have no cross-fade. So for the life of
the process (days) every such upload appends a record that is never removed,
and every such parent stays marked pinned for ever. It is a slow leak, and the
pins protect nothing, because the slot allocator that really evicts tiles
(`VtSlotAllocator::request` in `src/vulkan.rs`) never looks at them. The
tested admission policy next to it (`plan_upload`) is never called either.
This plan removes the dead bookkeeping.

## Current state

- `src/vt_streamer.rs` (about 920 lines):

  ```rust
  const CROSSFADE_FRAMES: u64 = 6;
  ```

  ```rust
  #[derive(Clone, Copy, Debug, Eq, PartialEq)]
  pub struct Crossfade {
      pub parent: TileKey,
      pub child: TileKey,
      pub started_frame: u64,
  }

  impl Crossfade {
      pub fn child_weight(self, frame: u64) -> f32 { ... }
      pub fn is_complete(self, frame: u64) -> bool { ... }
  }
  ```

  Fields of `pub struct VirtualTextureStreamer`:

  ```rust
      residency: ResidencyTracker,
      crossfades: Vec<Crossfade>,
      crossfade_pins: BTreeMap<TileKey, usize>,
  ```

  The upload bookkeeping (line 395):

  ```rust
      pub fn plan_upload(&self, job: &UploadJob, now: Instant) -> AdmissionPlan {
          self.residency.plan_admission(job.payload.len() as u64, now)
      }

      pub fn mark_uploaded(
          &mut self,
          job: &UploadJob,
          frame: u64,
          now: Instant,
      ) -> Result<(), StreamError> {
          let parent = job
              .parent
              .filter(|parent| self.residency.is_resident(*parent));
          if let Some(parent) = parent {
              *self.crossfade_pins.entry(parent).or_default() += 1;
              self.residency.set_pinned(parent, true);
          }
          if let Err(error) =
              self.residency
                  .mark_resident(job.key, job.payload.len() as u64, now, false)
          {
              if let Some(parent) = parent {
                  self.release_crossfade_pin(parent);
              }
              return Err(StreamError::Worker(error.to_string()));
          }
          if let Some(parent) = parent {
              self.crossfades.push(Crossfade {
                  parent,
                  child: job.key,
                  started_frame: frame,
              });
          }
          Ok(())
      }

      pub fn crossfades(&mut self, frame: u64) -> impl Iterator<Item = Crossfade> + '_ { ... }

      fn release_crossfade_pin(&mut self, parent: TileKey) { ... }
  ```

  Two tests exist only for this: `crossfade_is_bounded` and
  `shared_parent_pin_releases_after_both_crossfades`.

- The only production caller, `src/vulkan.rs` in `fn pump_vt_uploads`
  (about line 1936):

  ```rust
              if let Err(error) = streamer.mark_uploaded(job, frame, now) {
  ```

- Proof that nothing reads the list (run these yourself in Step 1):
  `grep -rn "crossfade" src shaders | grep -v "^src/vt_streamer.rs"` prints
  nothing; `grep -rn "plan_upload" src` prints only its definition.
- `src/earthvt.rs` owns `ResidencyTracker` (with `set_pinned`,
  `plan_admission`, `AdmissionPlan`) and has its own tests for them. That
  file is **not** changed by this plan.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Build | `cargo build --release --locked` | exit 0 |
| Streamer tests | `cargo test --release --locked vt_streamer` | all pass (11 today, 9 after this plan) |
| Whole suite | `cargo test --release --locked` | `0 failed` |

## Scope

**In scope** (the only files you should modify):
- `src/vt_streamer.rs`
- `src/vulkan.rs` — the single call `streamer.mark_uploaded(job, frame, now)`

**Out of scope** (do NOT touch):
- `src/earthvt.rs` — the residency tracker keeps its pin and admission API.
- `VtSlotAllocator` and the eviction policy in `src/vulkan.rs`.
- Implementing a real cross-fade. If the maintainer wants one later it needs
  shader work; this plan only removes what is unused.

## Git workflow

- Branch: `advisor/007-remove-dead-crossfade`
- One commit, message: `Streamer: no cross-fade list that nothing reads or empties`
- Do NOT push or open a PR.

## Steps

### Step 1: Confirm nothing uses it

**Verify**: `grep -rn "crossfade" src shaders | grep -v "^src/vt_streamer.rs"` → no output
**Verify**: `grep -rn "plan_upload\|\.crossfades(" src | grep -v "^src/vt_streamer.rs"` → no output

If either prints a line, STOP.

### Step 2: Remove the bookkeeping from `src/vt_streamer.rs`

Delete:

- the constant `CROSSFADE_FRAMES`;
- `pub struct Crossfade` and its `impl` block;
- the fields `crossfades` and `crossfade_pins` and their initialisers in the
  constructor(s) (search for `crossfades: Vec::new()` and
  `crossfade_pins: BTreeMap::new()`);
- the methods `plan_upload`, `crossfades` and `release_crossfade_pin`;
- the tests `crossfade_is_bounded` and
  `shared_parent_pin_releases_after_both_crossfades`;
- `AdmissionPlan` from the `use crate::earthvt::{...}` list, and any other
  import the compiler now reports as unused.

Rewrite `mark_uploaded` to exactly:

```rust
    /// Records an uploaded tile as resident.
    pub fn mark_uploaded(&mut self, job: &UploadJob, now: Instant) -> Result<(), StreamError> {
        self.residency
            .mark_resident(job.key, job.payload.len() as u64, now, false)
            .map_err(|error| StreamError::Worker(error.to_string()))
    }
```

If the doc comment above `plan_upload` ("Applies fixed-budget LRU policy
before a Vulkan upload…") remains, delete it with the function.

**Verify**: `grep -c -i "crossfade" src/vt_streamer.rs` → `0`

### Step 3: Adapt the one caller

In `src/vulkan.rs` `pump_vt_uploads`, change
`streamer.mark_uploaded(job, frame, now)` to `streamer.mark_uploaded(job, now)`.
If the compiler then reports the function's `frame` parameter as unused,
leave the parameter in place and prefix it with an underscore in the
signature only if a warning appears (it is used elsewhere in the function
today; do not remove it).

**Verify**: `cargo build --release --locked 2>&1 | grep -E "^(warning|error)" | grep -c "vt_streamer\|unused"` → `0`

### Step 4: Tests

**Verify**: `cargo test --release --locked vt_streamer 2>&1 | grep "test result"` → `9 passed; 0 failed`
**Verify**: `cargo test --release --locked 2>&1 | grep "test result"` → both lines `0 failed`

## Test plan

No new tests: two tests of removed code go away, the remaining nine streamer
tests keep passing. The observable effect is the absence of growth, which
needs no test once the list no longer exists.

## Done criteria

- [ ] `grep -rn -i "crossfade" src shaders` prints nothing
- [ ] `grep -rn "plan_upload" src` prints nothing
- [ ] `cargo test --release --locked` reports `0 failed`; the streamer module has 9 tests
- [ ] `git status --short` lists only `src/vt_streamer.rs`, `src/vulkan.rs` and `plans/README.md`
- [ ] `git diff --stat -- src/vulkan.rs` shows `1 insertion(+), 1 deletion(-)`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- Step 1 finds a use of `crossfades()`, `Crossfade` or `plan_upload` outside
  `src/vt_streamer.rs` (someone wired it up since this plan was written).
- Removing the code makes a test outside `vt_streamer` fail.
- The compiler asks for changes in `src/earthvt.rs`.

## Maintenance notes

- `ResidencyTracker` in `src/earthvt.rs` still offers pins and an admission
  plan that production code does not use; the real eviction is the
  least-recently-used slot in `VtSlotAllocator::request` (`src/vulkan.rs`).
  Unifying the two is a larger change the maintainer may want later; it was
  left out because it touches the upload hot path.
- If a visible cross-fade between tile levels is wanted one day, start from
  the shader side; the removed list recorded intent only.

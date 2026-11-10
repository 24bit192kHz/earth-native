# Plan 009: The ephemeris, kernel and place-file parsers are fuzzed, and a bad ephemeris header is refused before it allocates

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- src/ephemeris.rs src/pck.rs fuzz/`
> must print nothing; `git status --short -- src/places.rs` must print
> nothing (that file has uncommitted work in the maintainer's tree: if it is
> listed, do Steps 1-3 for `ephemeris` and `pck` only and say so in your report).

## Status

- **Priority**: P2
- **Effort**: M
- **Risk**: LOW
- **Depends on**: none for `ephemeris` and `pck`; the maintainer's commit for `places`
- **Category**: tests + bug
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

The renderer runs for days with `panic = "abort"`: a parser that panics or
allocates wildly on a damaged file takes the wallpaper down. Four parsers
already have fuzz targets (`earthvt`, `ipc`, `weather_state`,
`aurora_grid`). Three that read files from the data directory do not: the
binary ephemeris (`textures/ephemeris.bin`), the NASA text kernel
(`assets/pck00011.tpc`) and the place files. One defect is already known:
the ephemeris parser sizes a hash map from a header field before checking it
against the file, so a header saying "4 billion entries" asks for gigabytes.

## Current state

- `src/ephemeris.rs` — constants (line 13) and the start of the parser (line 164):

  ```rust
  const MAGIC: &[u8; 8] = b"ENEPHEM2";
  const HEADER: usize = 16;
  const ENTRY: usize = 80;
  const ROW: usize = 32;
  ```

  ```rust
      pub fn parse(bytes: &[u8]) -> Result<Self, EphemerisError> {
          if bytes.get(..8) != Some(MAGIC.as_slice()) {
              return Err(EphemerisError::Format("not an ENEPHEM2 file"));
          }
          let count = u32_at(bytes, 8)? as usize;
          let mut tracks = HashMap::with_capacity(count);
          let mut window = (f64::INFINITY, f64::NEG_INFINITY);
          for index in 0..count {
              let at = HEADER + index * ENTRY;
  ```

  Its tests module ends with:

  ```rust
      fn corrupt_files_are_refused() {
          assert!(Ephemeris::parse(b"ENEPHEM1").is_err());
          let mut bytes = file(&[(601, 699, 4.0e7, 2_460_000.5, 1.0, [0.0, 0.0, 1.0], vec![[1.0e5, 0.0, 0.0, 0.0, 0.0, 0.0]; 2])]);
          bytes.truncate(bytes.len() - 4);
          assert!(Ephemeris::parse(&bytes).is_err());
      }
  ```

  The file imports only `std`.
- `src/pck.rs` — `fn parse(text: &str) -> HashMap<String, Vec<f64>>` (line 20,
  private). Imports only `std`.
- `src/places.rs` — `fn parse_places(text: &str) -> (Vec<Place>, usize)`
  (line 675) and `fn parse_regions(text: &str) -> HashMap<u16, Region>`
  (line 743), both private. Imports only `std`.
- `fuzz/` is its own crate (`fuzz/Cargo.toml`, nightly toolchain,
  `cargo-fuzz 0.13.2` is installed). `fuzz/src/lib.rs` compiles the real
  source files; this is how a module with private items is exposed:

  ```rust
  #[path = "../../src/earthvt.rs"]
  pub mod earthvt;
  ...
  pub mod weather {
      include!("../../src/weather.rs");

      // Keep validation identical to WeatherState::load without reading paths
      // supplied by mutated JSON. This adapter adds no production API.
      pub fn validated(state: &WeatherState) -> bool {
          state.validate().is_ok()
      }
  }
  ```

  A target (`fuzz/fuzz_targets/weather_state.rs`) looks like:

  ```rust
  #![no_main]
  use earth_native_fuzz::weather::{self, WeatherState};
  use libfuzzer_sys::fuzz_target;
  ...
  fuzz_target!(|data: &[u8]| {
      let Ok(input) = serde_json::from_slice::<Input>(data) else { return };
      ...
  });
  ```

  Each target has a `[[bin]]` block in `fuzz/Cargo.toml`:

  ```toml
  [[bin]]
  name = "weather_state"
  path = "fuzz_targets/weather_state.rs"
  test = false
  doc = false
  bench = false
  ```

  seeds in `fuzz/seeds/<target>/`, and its name in `fuzz/run.py`:
  `RUST_TARGETS = ["earthvt", "ipc", "weather_state", "aurora_grid"]`.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Unit tests | `cargo test --release --locked ephemeris` | all pass |
| Build one target | `cargo +nightly fuzz build <target>` (run in the repo root) | exit 0 |
| Short run | see Step 5 | `Done` line, no `ERROR`, no artifact files |
| Whole suite | `cargo test --release --locked` | `0 failed` |

## Scope

**In scope** (the only files you should modify):
- `src/ephemeris.rs` — the bound in `parse` and one new test
- `src/pck.rs` and `src/places.rs` — three `fn` → `pub(crate) fn` visibility words only (Step 2)
- `fuzz/src/lib.rs`, `fuzz/Cargo.toml`, `fuzz/run.py` (the `RUST_TARGETS` list only)
- `fuzz/fuzz_targets/ephemeris.rs`, `pck.rs`, `places.rs` (create)
- `fuzz/seeds/ephemeris/`, `fuzz/seeds/pck/`, `fuzz/seeds/places/` (create, small files)

**Out of scope** (do NOT touch):
- Any logic in `src/pck.rs` and `src/places.rs` (only the three visibility
  words of Step 2 change). If the fuzzer finds a crash in them, that is a
  finding to report, not something to fix in this plan.
- `src/star_catalog.rs` (it parses data compiled into the binary, not a file).
- `fuzz/runs/`, `fuzz/regressions/` and the existing targets.

## Git workflow

- Branch: `advisor/009-fuzz-more-parsers`
- Two commits: `Ephemeris: a header count beyond the file is refused` and
  `Fuzz: targets for the ephemeris, the text kernel and the place files`
- Do NOT push or open a PR.

## Steps

### Step 1: Refuse an impossible entry count (test first)

Add to the tests module of `src/ephemeris.rs`:

```rust
    #[test]
    fn a_header_count_beyond_the_file_is_refused_without_allocating() {
        let mut bytes = b"ENEPHEM2".to_vec();
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        assert!(Ephemeris::parse(&bytes).is_err());
    }
```

Then in `parse`, between `let count = ...;` and `let mut tracks = ...;` add:

```rust
        // The entries must fit the file: the count sizes the map below.
        if count > bytes.len().saturating_sub(HEADER) / ENTRY {
            return Err(EphemerisError::Format("more entries than the file holds"));
        }
```

**Verify**: `cargo test --release --locked ephemeris 2>&1 | grep "test result"` → `0 failed`, one test more than before
**Verify**: the test is fast: the whole filter run takes under 5 seconds

### Step 2: Expose the three parsers to the fuzz crate

`src/pck.rs` and `src/places.rs` begin with `//!` module comments, so they
cannot be pulled in with `include!` the way `weather.rs` is (the compiler
rejects inner doc comments in an included file). Use `#[path]` modules and
make the three private parse functions visible inside their crate:

- `src/pck.rs` line 20: `fn parse(text: &str)` → `pub(crate) fn parse(text: &str)`
- `src/places.rs` line 675: `fn parse_places(` → `pub(crate) fn parse_places(`
- `src/places.rs` line 743: `fn parse_regions(` → `pub(crate) fn parse_regions(`

Change only those three words. (If the compiler then warns that a type in
one of these signatures is more private than the function — `Region` may be —
give that type the same `pub(crate)` and nothing more.) Then append to
`fuzz/src/lib.rs`:

```rust
#[path = "../../src/ephemeris.rs"]
pub mod ephemeris;
#[path = "../../src/pck.rs"]
pub mod pck;
#[path = "../../src/places.rs"]
pub mod places;

// The text parsers as production calls them; these adapters add no API.
pub fn pck_entries(text: &str) -> usize {
    pck::parse(text).len()
}

pub fn place_lines(text: &str) -> usize {
    let (places, skipped) = places::parse_places(text);
    places.len() + skipped + places::parse_regions(text).len()
}
```

**Verify**: `cargo +nightly check --manifest-path fuzz/Cargo.toml --lib` → exit 0.
If `places.rs` or `pck.rs` fail to compile here because they need a crate
this manifest lacks, add that crate to `fuzz/Cargo.toml` `[dependencies]`
with the same version as the root `Cargo.toml`. If they need another
*module* of the renderer (`crate::...`), STOP for that parser and continue
with the others.
**Verify**: `cargo build --release --locked 2>&1 | grep -c "^warning: unused\|never used.*parse"` → not higher than before your change

### Step 3: Three targets

`fuzz/fuzz_targets/ephemeris.rs`:

```rust
#![no_main]
use earth_native_fuzz::ephemeris::Ephemeris;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = Ephemeris::parse(data);
});
```

`fuzz/fuzz_targets/pck.rs`:

```rust
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = earth_native_fuzz::pck_entries(text);
    }
});
```

`fuzz/fuzz_targets/places.rs`: the same as `pck.rs` with
`earth_native_fuzz::place_lines(text)`.

Add three `[[bin]]` blocks to `fuzz/Cargo.toml` (names `ephemeris`, `pck`,
`places`), copying the block shown in "Current state". Extend
`RUST_TARGETS` in `fuzz/run.py` with the three names.

**Verify**: `for t in ephemeris pck places; do cargo +nightly fuzz build $t || echo "FAILED $t"; done` → no `FAILED` line

### Step 4: Seeds

- `fuzz/seeds/ephemeris/empty.bin`: the 16 bytes `ENEPHEM2` followed by
  eight zero bytes (`printf 'ENEPHEM2\0\0\0\0\0\0\0\0' > fuzz/seeds/ephemeris/empty.bin`).
- `fuzz/seeds/pck/sample.tpc`: the first 60 lines of `assets/pck00011.tpc`
  that contain a `\begindata` block (`head -400 assets/pck00011.tpc | sed -n '/\\begindata/,/\\begintext/p' | head -60`).
- `fuzz/seeds/places/sample.txt`: write five short lines in the format
  `parse_place_line` reads — read that function (`src/places.rs` line 692)
  first and build the lines from the fields it splits; each line must be
  accepted (check with the unit tests' sample lines in that file's tests
  module if present).

**Verify**: `wc -c fuzz/seeds/ephemeris/empty.bin` → `16`; each seed directory has at least one file under 16 KiB

### Step 5: A minute of fuzzing each, in a scratch directory

For each target `T` in `ephemeris pck places`:

```sh
work=$(mktemp -d) && cp fuzz/seeds/T/* "$work"/ && mkdir "$work/artifacts" && \
cargo +nightly fuzz run T "$work" -- -max_total_time=60 -timeout=3 \
  -rss_limit_mb=768 -malloc_limit_mb=256 -max_len=16384 \
  -artifact_prefix="$work/artifacts/" 2>&1 | tail -5; ls "$work/artifacts" | wc -l
```

**Verify** (each target): the tail shows a `Done ... runs` line and the
artifact count printed last is `0`.

### Step 6: Whole suite

**Verify**: `cargo test --release --locked 2>&1 | grep "test result"` → both lines `0 failed`
**Verify**: `git status --short` shows no files under `fuzz/runs`, `fuzz/artifacts` or `fuzz/corpus`

## Test plan

One new unit test (Step 1) for the known defect. Three fuzz targets with
seeds; Step 5 is their first campaign. Before the fix of Step 1 the
`ephemeris` target hits the 256 MB allocation limit within seconds — that is
the regression the test pins.

## Done criteria

- [ ] `cargo test --release --locked` reports `0 failed`
- [ ] `cargo +nightly fuzz build ephemeris`, `... pck`, `... places` exit 0
- [ ] Step 5 printed `0` artifacts for every target
- [ ] `grep -c '"ephemeris", "pck", "places"' fuzz/run.py` prints `1` (or the three names are in `RUST_TARGETS` in another order)
- [ ] `git status --short` lists only in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- A fuzz run produces an artifact (a crash, a hang or an out-of-memory) in
  `pck` or `places`: copy the artifact file into your report directory, give
  the command that reproduces it, and stop. Do not fix those parsers here.
- A crash appears in `ephemeris` *after* Step 1: report it the same way.
- `cargo +nightly` is not available or `cargo fuzz` fails to build for a
  reason unrelated to your change.
- `src/places.rs` cannot be compiled into the fuzz crate without other
  renderer modules (see Step 2).

## Maintenance notes

- `fuzz/run.py` drives longer campaigns for all targets and archives them
  under `fuzz/runs/<label>`; the three new names are now in its list.
- A crash input worth keeping goes to `fuzz/regressions/` with a unit test
  beside the parser, as was done for the weather overflow cases.
- The fourth unfuzzed reader, the texture sidecar JSON in `src/day_color.rs`,
  is already compiled into the fuzz crate (`pub mod day_color`) but has no
  target; it was left out to keep this plan small.

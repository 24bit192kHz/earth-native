# Plan 010: The install script builds the locked dependencies, CI runs with read-only rights on pinned actions, and the orbit download stays on HTTPS

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- install.sh .github/workflows/ci.yml src/orbit.rs`
> Plans 001 and 002 each change one line of `ci.yml` (the `shellcheck` line
> and the `unittest` line); those are expected. Anything else: compare the
> "Current state" excerpts with the live files and STOP on a mismatch.

## Status

- **Priority**: P3
- **Effort**: S
- **Risk**: LOW
- **Depends on**: none (touches `ci.yml` like plans 001 and 002: land after them to avoid conflicts)
- **Category**: security
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

Three small gaps in how code and data reach a user's machine. `install.sh`
builds without `--locked`, so a source install can resolve newer crates than
the ones CI tested. The CI workflow uses actions by movable tag and has no
`permissions:` block, so a retagged action would run with whatever the
repository's default token allows. The renderer fetches the ISS orbit with
`curl --location` and no protocol restriction, so a redirect could leave
HTTPS. None is an active vulnerability; each is a one-line fix.

## Current state

- `install.sh` line 46 (inside the "build from source" branch):

  ```sh
      cargo build --release --manifest-path "$here/Cargo.toml"
  ```

  CI builds the same crate with `cargo build --release --locked`.

- `.github/workflows/ci.yml` — the top of the file and its three actions:

  ```yaml
  name: ci
  on:
    push:
      branches: [main]
    pull_request:
  jobs:
    build:
      runs-on: ubuntu-24.04
      steps:
        - uses: actions/checkout@v4
  ```

  ```yaml
        - uses: Swatinem/rust-cache@v2
  ```

  ```yaml
        - uses: actions/setup-python@v5
  ```

  Commits behind those tags on 2026-11-10 (`git ls-remote`):
  - `actions/checkout` `v4` → `11d5960a326750d5838078e36cf38b85af677262`
  - `Swatinem/rust-cache` `v2` → `d1527c8f67ef9af357290475d4af4b0fab8f12e0`
    (the tag object is `e9d7b9f1…`; the commit it points to is the one above)
  - `actions/setup-python` `v5` → `a26af69be951a213d495a4c3e4e4022e16d87065`

- `src/orbit.rs`, `fn refresh_tle_cache` (line 276):

  ```rust
      let status = Command::new("curl")
          .args([
              "--fail",
              "--silent",
              "--show-error",
              "--location",
              "--max-time",
              "5",
              "--user-agent",
              concat!("earth-native/", env!("CARGO_PKG_VERSION"), " (+https://github.com/24bit192kHz/earth-native)"),
              ISS_TLE_URL,
              "--output",
          ])
  ```

  `ISS_TLE_URL` (line 14) is an `https://celestrak.org/...` address.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Shell syntax | `bash -n install.sh` | no output |
| Build | `cargo build --release --locked` | exit 0 |
| Orbit tests | `cargo test --release --locked orbit` | all pass |
| YAML parses | `python3 -c "import yaml,sys; yaml.safe_load(open('.github/workflows/ci.yml'))"` | no output (if `yaml` is missing, skip and say so) |
| Tag → commit | `git ls-remote https://github.com/<owner>/<repo> 'refs/tags/<tag>' 'refs/tags/<tag>^{}'` | prints the hash(es) |

## Scope

**In scope** (the only files you should modify):
- `install.sh` — one line
- `.github/workflows/ci.yml` — a `permissions:` block and three `uses:` lines
- `src/orbit.rs` — the `curl` argument list

**Out of scope** (do NOT touch):
- `pipeline/requirements.txt`. Pinning the Python packages with hashes was
  considered and left to the maintainer: it changes how the weather service's
  environment is built and needs a lock file kept up to date.
- `packaging/PKGBUILD` (`sha256sums=('SKIP' 'SKIP')` is a documented
  placeholder filled at release time).
- Replacing `curl` by a Rust HTTP client.
- Never run `./install.sh`.

## Git workflow

- Branch: `advisor/010-supply-chain-hardening`
- One commit, message: `Build: locked source installs; CI read-only on pinned actions; the orbit fetch stays on HTTPS`
- Do NOT push or open a PR.

## Steps

### Step 1: `install.sh`

Change line 46 to
`    cargo build --release --locked --manifest-path "$here/Cargo.toml"`

**Verify**: `bash -n install.sh` → no output; `grep -c -- "--release --locked --manifest-path" install.sh` → `1`

### Step 2: CI permissions and pins

First confirm the three hashes still match the tags (they move): run the
"Tag → commit" command for each action. For a tag that prints two lines, use
the hash on the line ending in `^{}`. If a hash differs from the one in
"Current state", use the one you just read and note it in your report.

In `.github/workflows/ci.yml`:

- add, between the `on:` block and `jobs:`:

  ```yaml
  permissions:
    contents: read
  ```

- replace the three `uses:` lines by the commit with the tag as a comment:

  ```yaml
        - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
        - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2
        - uses: actions/setup-python@a26af69be951a213d495a4c3e4e4022e16d87065 # v5
  ```

  Keep each line's position and the `with:` blocks below them unchanged.

**Verify**: `grep -c "uses: .*@[0-9a-f]\{40\} # v" .github/workflows/ci.yml` → `3`
**Verify**: `grep -A1 "^permissions:" .github/workflows/ci.yml` → `permissions:` then `  contents: read`

### Step 3: Keep the orbit download on HTTPS

In `src/orbit.rs` add two argument pairs directly after `"--location",`:

```rust
            // A redirect must not leave HTTPS.
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
```

**Verify**: `cargo build --release --locked` → exit 0
**Verify**: `cargo test --release --locked orbit 2>&1 | grep "test result"` → `0 failed`
**Verify** (flags exist in the installed curl): `curl --proto =https --proto-redir =https --silent --max-time 5 --output /dev/null --write-out "%{http_code}\n" "https://celestrak.org/NORAD/elements/gp.php?CATNR=25544&FORMAT=TLE"` → `200` (a network failure here is not a STOP: report it and continue)

## Test plan

No new tests. The orbit tests keep passing; the curl flags are checked by
running curl once by hand (Step 3).

## Done criteria

- [ ] `bash -n install.sh` prints nothing and the build line has `--locked`
- [ ] `ci.yml` has `permissions: contents: read` and three 40-hex pins with tag comments
- [ ] `cargo test --release --locked` reports `0 failed`
- [ ] `git status --short` lists only the three in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- `git ls-remote` cannot reach GitHub: do Steps 1 and 3, leave the `uses:`
  lines as tags, add only the `permissions:` block, and report it.
- `ci.yml` has other jobs or other actions than the three listed.
- The `curl` argument list in `src/orbit.rs` differs from the excerpt.

## Maintenance notes

- Pinned actions do not update themselves. When bumping, change the hash and
  the comment together; Dependabot can do this if the maintainer enables it.
- `--locked` makes a source install fail when `Cargo.lock` is stale: that is
  intended (CI has the same rule).

# Plan 002: Every pipeline test runs under `unittest`, locally and in CI

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- pipeline/test_body_maps.py pipeline/test_ephemeris_kit.py .github/workflows/ci.yml`
> If any in-scope file changed since this plan was written, compare the
> "Current state" excerpts against the live code before proceeding; on a
> mismatch, treat it as a STOP condition.

## Status

- **Priority**: P1
- **Effort**: S
- **Risk**: LOW
- **Depends on**: none (if plan 001 landed first, also see Step 4)
- **Category**: tests
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

Seventeen tests exist that never run anywhere. `pipeline/test_body_maps.py`
(12 tests) and `pipeline/test_ephemeris_kit.py` (5 tests) are written as bare
`def test_...()` functions, which only pytest collects. pytest is not in
`pipeline/requirements.txt`, not in CI and not in the installed environment,
and `python -m unittest` reports "Ran 0 tests" for both files. On top of that,
CI runs only one of the five pipeline test modules. A regression in the map
builder or in the ephemeris file writer (whose binary layout the Rust reader
depends on) would pass every check today.

## Current state

- `pipeline/test_body_maps.py` — 12 module-level test functions, four of them
  take pytest's `tmp_path` fixture. Start of the file:

  ```python
  """Body maps: the longitude roll to 0 degrees east in the middle, the
  unimaged fill and the colour balance."""
  import sys
  from pathlib import Path

  import numpy as np
  from PIL import Image

  sys.path.insert(0, str(Path(__file__).resolve().parent))
  import body_maps  # noqa: E402


  def test_a_map_centred_on_180_east_is_rolled_half_a_turn(tmp_path):
  ```

- `pipeline/test_ephemeris_kit.py` — 5 module-level test functions, none uses
  a fixture. It also imports `Path` from `pathlib` at the top.
- `pipeline/test_moon_kit.py` (5 tests) and `pipeline/test_saturn_rings.py`
  (2 tests) are `unittest.TestCase` classes and pass, but CI does not run them.
- `.github/workflows/ci.yml`, last step:

  ```yaml
      - name: Pipeline unit tests
        working-directory: pipeline
        run: python -m unittest -v test_data_pipeline
  ```

- Measured 2026-11-10 with `~/.local/share/earth-native/venv/bin/python -B -m unittest <module>`:
  `test_data_pipeline` 67 OK, `test_moon_kit` 5 OK, `test_saturn_rings` 2 OK,
  `test_body_maps` "Ran 0 tests", `test_ephemeris_kit` "Ran 0 tests".
- The fix in this plan was tried on scratch copies of both files on
  2026-11-10: with the hook from Step 1 appended, `test_body_maps` ran 12
  tests OK (2 s) and `test_ephemeris_kit` ran 5 tests OK. The test bodies
  need no change.
- Repo convention: tests use the standard library's `unittest` runner. Do not
  add pytest as a dependency.

## Commands you will need

Set once: `PY=~/.local/share/earth-native/venv/bin/python` (a Python with
numpy and pillow; never `pip install` into this venv — it belongs to the
running weather service). Always pass `-B` so no bytecode is written.

| Purpose | Command (run inside `pipeline/`) | Expected on success |
|---|---|---|
| One module | `$PY -B -m unittest test_body_maps` | `Ran 12 tests` … `OK` |
| One module | `$PY -B -m unittest test_ephemeris_kit` | `Ran 5 tests` … `OK` |
| All five | `$PY -B -m unittest test_data_pipeline test_body_maps test_ephemeris_kit test_moon_kit test_saturn_rings` | `Ran 91 tests` … `OK` |

## Scope

**In scope** (the only files you should modify):
- `pipeline/test_body_maps.py` (append one function)
- `pipeline/test_ephemeris_kit.py` (append one function)
- `.github/workflows/ci.yml` (one line)
- `tools/check` — only if it exists (Step 4)

**Out of scope** (do NOT touch):
- The bodies of the existing test functions. They pass as they are.
- `pipeline/requirements.txt` — no pytest.
- `pipeline/body_maps.py`, `pipeline/ephemeris_kit.py` and every other
  non-test file.

## Git workflow

- Branch: `advisor/002-run-every-pipeline-test`
- One commit, message: `Tests: the body-map and ephemeris tests run under unittest; CI runs all five modules`
- Do NOT push or open a PR.

## Steps

### Step 1: Add the `load_tests` hook to `pipeline/test_body_maps.py`

Append exactly this at the end of the file (two blank lines before it):

```python
def load_tests(loader, tests, pattern):
    """Let `python -m unittest` run this module's pytest-style functions."""
    import inspect
    import tempfile
    import unittest

    suite = unittest.TestSuite()
    for name, function in sorted(globals().items()):
        if not name.startswith("test_") or not callable(function):
            continue
        if "tmp_path" in inspect.signature(function).parameters:
            def run(function=function):
                with tempfile.TemporaryDirectory() as directory:
                    function(Path(directory))
        else:
            run = function
        suite.addTest(unittest.FunctionTestCase(run, description=name))
    return suite
```

`unittest` calls a module's `load_tests` function when it loads the module;
pytest ignores it, so the file keeps working under both runners.

**Verify** (in `pipeline/`): `$PY -B -m unittest test_body_maps` → `Ran 12 tests` and `OK`

### Step 2: Add the same hook to `pipeline/test_ephemeris_kit.py`

Append the identical function. (`Path` is already imported at the top of
that file; confirm with `grep -n "^from pathlib import Path" pipeline/test_ephemeris_kit.py`.)

**Verify** (in `pipeline/`): `$PY -B -m unittest test_ephemeris_kit` → `Ran 5 tests` and `OK`

### Step 3: Run all five modules in CI

In `.github/workflows/ci.yml` change

```yaml
        run: python -m unittest -v test_data_pipeline
```

to

```yaml
        run: python -m unittest -v test_data_pipeline test_body_maps test_ephemeris_kit test_moon_kit test_saturn_rings
```

**Verify** (in `pipeline/`): `$PY -B -m unittest test_data_pipeline test_body_maps test_ephemeris_kit test_moon_kit test_saturn_rings 2>&1 | tail -3` → `Ran 91 tests` … `OK`

### Step 4: Keep `tools/check` in step (only if it exists)

Run `test -f tools/check && grep -n "unittest" tools/check`. If the file
exists and runs `-m unittest test_data_pipeline`, extend that command with the
same four extra module names. If the file does not exist, skip this step.

**Verify**: `test ! -f tools/check || grep -c "test_saturn_rings" tools/check` → prints `1` (or nothing if the file is absent)

## Test plan

This plan adds no new test cases; it makes 17 existing ones run and puts 24
existing ones (17 + 5 + 2) into CI. The proof is the count: 91 tests in one
run, where 67 ran before.

## Done criteria

- [ ] In `pipeline/`: `$PY -B -m unittest test_body_maps` reports `Ran 12 tests` and `OK`
- [ ] In `pipeline/`: `$PY -B -m unittest test_ephemeris_kit` reports `Ran 5 tests` and `OK`
- [ ] In `pipeline/`: the five-module command reports `Ran 91 tests` and `OK`
- [ ] `grep -c "test_body_maps test_ephemeris_kit test_moon_kit test_saturn_rings" .github/workflows/ci.yml` prints `1`
- [ ] `git diff --stat` shows only the in-scope files, and the two test files show insertions only (no deletions)
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- Any of the 17 tests **fails** once it runs. That is a real finding about
  `body_maps.py` or `ephemeris_kit.py`; report the failing test name and its
  output. Do not edit the test or the code under test to make it pass.
- The total is not 91 (some other module's count changed): report the
  per-module counts.
- `$PY` cannot import `numpy` or `PIL`: report it; do not install packages.

## Maintenance notes

- New pipeline test files should use `unittest.TestCase` (as
  `test_moon_kit.py` does) so they need no hook; add their module name to the
  CI line and to `tools/check`.
- CI installs `pipeline/requirements.txt` before this step; `test_body_maps`
  needs only numpy and pillow from it.

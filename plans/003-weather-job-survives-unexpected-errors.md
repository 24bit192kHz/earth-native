# Plan 003: The weather job survives an unexpected error from any one source

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- pipeline/data_pipeline.py pipeline/test_data_pipeline.py`
> If any in-scope file changed since this plan was written, compare the
> "Current state" excerpts against the live code before proceeding; on a
> mismatch, treat it as a STOP condition.

## Status

- **Priority**: P1
- **Effort**: S
- **Risk**: LOW
- **Depends on**: none
- **Category**: bug
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

`pipeline/data_pipeline.py` `weather()` is the hourly job that gives the
wallpaper its live clouds, haze, sea ice, aurora and storms. It is built so
that each source can fail and the rest still update, but only for a fixed
list of exception types (network, OS and value errors). A corrupt file that
makes a reader raise anything else — a `KeyError`, an `IndexError` from h5py,
an eccodes error — escapes every handler. The whole update then fails, the
next older model cycle is never tried, and the wallpaper keeps stale weather
for as long as that input stays bad. This plan makes every optional source
fall back on *any* exception, lets the cycle loop move on to an older cycle,
and removes two smaller traps in the same function.

## Current state

File: `pipeline/data_pipeline.py` (1837 lines). The relevant parts of
`weather()` (starts at line 1571):

- Line 1578-1579, outside every `try`:

  ```python
  existing_path = DATA / "weather" / "current.json"
  existing = json.loads(existing_path.read_text()) if existing_path.exists() else {}
  ```

  A truncated or non-object `current.json` raises here on every run, so the
  job can never repair it.

- The cycle loop tries up to nine GFS cycles, newest first. Its handler
  (line 1741):

  ```python
          except (HTTPError, HTTPException, OSError, ValueError) as error:
              last_error = error
              print(f"GFS {candidate:%Y-%m-%d %H}: {error}", file=sys.stderr, flush=True)
      raise RuntimeError(f"No complete recent GFS cycle; retaining last good data: {last_error}")
  ```

- Inside the loop, four optional sources each have a narrow handler and a
  fallback value:

  ```python
              try:
                  aurora, aurora_utc = aurora_field()
              except (HTTPException, OSError, ValueError, KeyError) as error:
                  print(f"OVATION unavailable, aurora disabled: {error}", file=sys.stderr, flush=True)
                  aurora, aurora_utc = np.zeros((720, 1440), dtype=np.uint8), 0
  ```

  ```python
                  try:
                      aod, angstrom, aerosol_utc = aerosol_field(now)
                      aerosol = (aod, angstrom)
                  except (HTTPError, HTTPException, OSError, ValueError, KeyError) as error:
                      print(f"GEFS-Aerosols unavailable, climatological haze stays: {error}", file=sys.stderr, flush=True)
                      aerosol, aerosol_utc = None, 0
                  try:
                      sea_ice, sea_ice_utc = sea_ice_field(now)
                  except (HTTPError, HTTPException, OSError, ValueError, KeyError) as error:
                      print(f"OSI SAF sea ice unavailable, oceans stay open: {error}", file=sys.stderr, flush=True)
                      sea_ice, sea_ice_utc = None, 0
  ```

  and the cloud block (which contains the two above) ends with:

  ```python
              except (HTTPError, HTTPException, OSError, ValueError, KeyError, ImportError) as error:
                  fallback = "retaining last valid observation" if clouds_meta else "static clouds stay"
                  print(f"GMGSI clouds unavailable, {fallback}: {error}", file=sys.stderr, flush=True)
  ```

- The four *enhancement* blocks later in the same function already do it the
  safe way; this is the pattern to match:

  ```python
                      except Exception as error:  # an enhancement, never a failure
                          print(f"thin cloud veil unavailable, opaque cover only: {error}", file=sys.stderr, flush=True)
  ```

- `_observed_clouds_hour()` (line 84) and the module constant `DATA`
  (line 128) resolve the data directory with two different rules:

  ```python
  def _observed_clouds_hour():
      """Start of the hour the clouds on screen were observed in, or None."""
      data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR") or Path(
          os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")) / "earth-native")
  ```

  ```python
  DATA = Path(os.environ.get("EARTH_NATIVE_DATA_DIR")
              or Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "earth-native")
  ```

  With `XDG_DATA_HOME` set to an empty string the first gives the relative
  path `earth-native`, the second the home directory. `_observed_clouds_hour`
  is defined *above* the `import numpy` line on purpose (the `watch` parent
  process must stay light), so it cannot simply use `DATA`.

Tests: `pipeline/test_data_pipeline.py`, class `DataPipelineTests`
(line 28). Two existing tests are the patterns to copy:

- `_fallback_update(self, failure)` (line 96): makes the newest cycle's
  download raise `failure` and asserts the job falls back to the 06 UTC
  cycle. It is used by `test_truncated_response_falls_back_to_an_older_cycle`:

  ```python
      def test_truncated_response_falls_back_to_an_older_cycle(self):
          # http.client.IncompleteRead is not an OSError.
          self._fallback_update(IncompleteRead(b"partial", 100))
  ```

- `test_cloud_observation_survives_failed_updates_and_generation_cleanup`
  (line 29): patches `pipeline.DATA`, `pipeline.datetime`, `pipeline.download`,
  `aurora_field`, `aerosol_field`, `sea_ice_field` and `live_clouds`, writes a
  `current.json`, calls `pipeline.weather()` and checks the result.

## Commands you will need

Set once: `PY=~/.local/share/earth-native/venv/bin/python` (never
`pip install` into this venv). Run inside `pipeline/`, always with `-B`.

| Purpose | Command | Expected on success |
|---|---|---|
| The module's tests | `$PY -B -m unittest test_data_pipeline` | `Ran 67 tests` (71 after this plan) … `OK` |
| One test | `$PY -B -m unittest test_data_pipeline.DataPipelineTests.<name>` | `OK` |
| Syntax | `$PY -B -c "import ast,sys; ast.parse(open('data_pipeline.py').read())"` | no output |

## Scope

**In scope** (the only files you should modify):
- `pipeline/data_pipeline.py` — only `weather()` and `_observed_clouds_hour()`
- `pipeline/test_data_pipeline.py` — add four tests to `DataPipelineTests`

**Out of scope** (do NOT touch):
- `_gmgsi_newest_hour`, `_watch_in_children`, `prune_generations`,
  `notify_renderer` and everything outside the two functions named above.
- The fallback *values* and the log message texts of the four handlers: only
  the exception lists change.
- `cloud_detail.py`, `cloud_veil.py`, `cloud_wind.py`, `snow_cover.py`.
- The installed copy under `~/.local/share/earth-native/pipeline/`: never
  copy files there. Deploying is the maintainer's step.

## Git workflow

- Branch: `advisor/003-weather-job-resilience`
- One commit, message: `Weather: any error from one source falls back; an older cycle is tried`
- Do NOT push or open a PR.

## Steps

### Step 1: Write the four failing tests first

Add to `class DataPipelineTests` in `pipeline/test_data_pipeline.py`, right
after `test_truncated_response_falls_back_to_an_older_cycle`:

```python
    def test_an_unexpected_error_falls_back_to_an_older_cycle(self):
        # A reader's own error type (KeyError, IndexError, an eccodes error)
        # is none of the network errors the loop expected.
        self._fallback_update(KeyError("unexpected field"))
```

Then add this helper and three tests directly below it. The code was run on
a scratch copy of the pipeline on 2026-11-10: before the fix all four new
tests error, after the fix all pass.

```python
    def _one_update(self, aurora=None, aerosol=None, sea_ice=None, clouds=None, current=None):
        """One weather() run on the 12 UTC cycle with every source faked.
        Each argument is the exception that source raises (default: offline)."""
        from datetime import datetime, timezone, timedelta
        now = datetime(2026, 10, 5, 12, tzinfo=timezone.utc)
        index = "\n".join([
            "1:0:d=x:TCDC:entire atmosphere:anl:", "2:100:d=x:CAPE:surface:anl:",
            "3:400:d=x:PRATE:surface:anl:",
            "4:600:d=x:CWAT:entire atmosphere (considered as a single layer):anl:",
            "5:900:d=x:LCDC:low cloud layer:anl:", "6:1000:d=x:TMP:surface:anl:",
            "7:1200:d=x:TMP:2 m above ground:anl:"])
        aurora_patch = dict(side_effect=aurora) if aurora else dict(return_value=(np.zeros((720, 1440), np.uint8), 0))
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "DATA", Path(directory)), \
                patch.object(pipeline, "CLOUD_SIZE", (4, 2)), patch.object(pipeline, "datetime") as clock, \
                patch.object(pipeline, "download", return_value=index.encode()), \
                patch.object(pipeline, "decode_grib", return_value=np.zeros((720, 1440), np.float64)), \
                patch.object(pipeline, "aurora_field", **aurora_patch), \
                patch.object(pipeline, "aerosol_field", side_effect=aerosol or OSError("offline")), \
                patch.object(pipeline, "sea_ice_field", side_effect=sea_ice or OSError("offline")), \
                patch.object(pipeline, "live_clouds", side_effect=clouds or OSError("offline")):
            root = Path(directory) / "weather"
            old = root / "20261005T12-1791199800"
            fields = pipeline.preview(old, "fields", np.zeros((720, 1440, 3), np.uint8))
            cover = pipeline.preview(old, "clouds", np.ones((2, 4, 3), np.uint8))
            np.save(root / "gfs-low-cloud.npy", np.zeros((720, 1440), np.float16))
            np.save(root / "gfs-skin.npy", np.full((720, 1440), 290.0, np.float32))
            observation = int((now - timedelta(hours=1)).timestamp())
            existing = dict(packing_version=4, valid_unix_utc=int(now.timestamp()),
                            texture=str(old / fields["file"]), sha256=fields["sha256"],
                            clouds_texture=str(old / cover["file"]), clouds_sha256=cover["sha256"],
                            clouds_unix_utc=observation, aerosol_unix_utc=observation - 3600)
            if current is None:
                pipeline.atomic_json(root / "current.json", existing)
            else:
                (root / "current.json").write_text(current)
            clock.now.return_value = now
            result = pipeline.weather()
            reread = json.loads((root / "current.json").read_text())
            return result, existing, now, reread

    def test_a_cloud_reader_error_keeps_the_last_observation(self):
        result, existing, now, _ = self._one_update(clouds=IndexError("corrupt satellite file"))
        self.assertEqual(result["clouds_texture"], existing["clouds_texture"])
        self.assertEqual(result["valid_unix_utc"], int(now.timestamp()))

    def test_optional_sources_fall_back_on_any_error(self):
        result, _, _, _ = self._one_update(aurora=IndexError("x"), aerosol=IndexError("x"), sea_ice=IndexError("x"))
        self.assertEqual(result["aurora_unix_utc"], 0)

    def test_a_corrupt_current_json_is_treated_as_absent(self):
        for broken in ('{"valid_unix', "[]"):
            result, _, now, reread = self._one_update(current=broken)
            self.assertEqual(result["valid_unix_utc"], int(now.timestamp()))
            self.assertIsInstance(reread, dict)
```

**Verify**: `$PY -B -m unittest test_data_pipeline 2>&1 | tail -3` →
`FAILED` with 4 errors or failures (the new tests), and the line
`Ran 71 tests`. If fewer than 4 fail, read the STOP conditions.

### Step 2: Read `current.json` defensively

Replace the single line 1579 with:

```python
    try:
        existing = json.loads(existing_path.read_text()) if existing_path.exists() else {}
        if not isinstance(existing, dict):
            raise ValueError("not a JSON object")
    except (OSError, ValueError) as error:
        print(f"current.json unreadable, starting afresh: {error}", file=sys.stderr, flush=True)
        existing = {}
```

**Verify**: `$PY -B -m unittest test_data_pipeline.DataPipelineTests.test_a_corrupt_current_json_is_treated_as_absent` → `OK`

### Step 3: Let the four optional sources fall back on any exception

In `weather()`, change the exception list of exactly these four handlers to
`except Exception as error:` and append the comment
`  # optional: never a failure` after each (two spaces before `#`):

- the `aurora_field()` handler,
- the `aerosol_field(now)` handler,
- the `sea_ice_field(now)` handler,
- the cloud block's handler (the one printing `GMGSI clouds unavailable`).

Leave the message strings and the fallback assignments exactly as they are.

**Verify**: `grep -c "optional: never a failure" data_pipeline.py` → `4`
**Verify**: `$PY -B -m unittest test_data_pipeline.DataPipelineTests.test_a_cloud_reader_error_keeps_the_last_observation test_data_pipeline.DataPipelineTests.test_optional_sources_fall_back_on_any_error` → `OK`

### Step 4: Let the cycle loop move on after an unexpected error

Directly after the existing handler at the end of the loop
(`except (HTTPError, HTTPException, OSError, ValueError) as error:` and its
two lines), add a second handler at the same indentation:

```python
        except Exception as error:
            # A reader's own error (KeyError, eccodes, h5py): this cycle's
            # files are unusable, an older cycle may not be.
            last_error = error
            print(f"GFS {candidate:%Y-%m-%d %H}: unexpected {type(error).__name__}: {error}", file=sys.stderr, flush=True)
```

Keep the first handler unchanged and in front (its messages stay as today).

**Verify**: `$PY -B -m unittest test_data_pipeline.DataPipelineTests.test_an_unexpected_error_falls_back_to_an_older_cycle` → `OK`

### Step 5: One rule for the data directory

In `_observed_clouds_hour()` change
`os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")` to
`os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share"`.
Do not move the function and do not make it use `DATA`.

**Verify**: `grep -c 'os.environ.get("XDG_DATA_HOME") or Path.home()' data_pipeline.py` → `2`

### Step 6: Whole module

**Verify**: `$PY -B -m unittest test_data_pipeline 2>&1 | tail -3` → `Ran 71 tests` … `OK`

## Test plan

Four new tests in `DataPipelineTests` (Step 1, code given verbatim): an
unexpected error type on the newest cycle; a reader error in the cloud step;
unexpected errors in all three small sources at once; a corrupt and a
non-object `current.json`. The module goes from 67 to 71 tests.

## Done criteria

- [ ] In `pipeline/`: `$PY -B -m unittest test_data_pipeline` reports `Ran 71 tests` and `OK`
- [ ] `grep -c "optional: never a failure" pipeline/data_pipeline.py` prints `4`
- [ ] `grep -c 'os.environ.get("XDG_DATA_HOME", ' pipeline/data_pipeline.py` prints `0`
- [ ] `git diff --stat` lists only `pipeline/data_pipeline.py`, `pipeline/test_data_pipeline.py` and `plans/README.md`
- [ ] Nothing under `~/.local/share/earth-native/` was modified
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- In Step 1 one of the new tests already **passes** before any code change:
  the behaviour is not what this plan describes; report which test.
- The excerpts in "Current state" do not match the file (line numbers may
  shift by a few lines; the text must match).
- Making a test pass seems to need a change outside `weather()` or
  `_observed_clouds_hour()`.
- Any of the 67 existing tests fails after your change.

## Maintenance notes

- After this lands, the maintainer deploys by copying `pipeline/*.py` to
  `~/.local/share/earth-native/pipeline/` and restarting
  `earth-native-weather.service`; the executor must not.
- A programming error inside the cycle loop now costs up to nine attempts
  before the job gives up with `No complete recent GFS cycle`. The log line
  names the exception type so it is still visible in the journal.
- Plans 014 and 015 add code to the same function: land this one first.

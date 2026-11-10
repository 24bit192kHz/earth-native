# Plan 014: Inside the view of the GOES lightning mappers, storms flash where flashes were really seen

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- pipeline/data_pipeline.py pipeline/test_data_pipeline.py`
> Plan 003 changes exception handlers in `weather()` and adds tests; that is
> expected. Compare the "Current state" excerpts with the live code; on a
> mismatch in `steer_storms` or in the two `weather()` lines quoted, STOP.

## Status

- **Priority**: P2
- **Effort**: M
- **Risk**: LOW (an optional source: on any failure the job behaves as today)
- **Depends on**: plan 003 (same function; land it first)
- **Category**: direction
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

The README promises "lightning on the thunderstorms the satellites see", but
the weather job labels its own output `simulated-from-CAPE-and-precipitation`:
storms flash where the forecast model has instability and rain, nudged
toward the coldest cloud tops. Real lightning is observed continuously over
the Americas and the adjacent oceans by the Geostationary Lightning Mappers
on GOES-19 and GOES-18, and NOAA publishes every flash within about a minute,
free, in small files. This plan makes the weather job read one minute of
those flashes per run and put the storms, inside the mappers' view, where
flashes were actually seen. The renderer needs no change: it already flashes
wherever the weather texture marks a storm.

## Current state

- `pipeline/data_pipeline.py`, `steer_storms` (line 1488) — how a "storm"
  reaches the renderer: it raises the three channels of the 720 × 1440
  weather texture (cloud, instability, rain) that drive the lightning:

  ```python
  def steer_storms(packed, convection):
      """Put the model's thunderstorms where the satellites see them. ...
      Nothing accumulates: the
      input is the raw model."""
      if convection is None:
          return packed
      nearby_cape = np.asarray(Image.fromarray(packed[:, :, 1]).filter(ImageFilter.MaxFilter(9)), dtype=np.float32)
      storm = np.clip(convection * smoothstep(5.0, 25.0, nearby_cape), 0, 1)
      nearby_cold = np.asarray(Image.fromarray(np.round(convection * 255).astype(np.uint8))
                               .filter(ImageFilter.MaxFilter(17)), dtype=np.float32) / 255.0
      out = packed.astype(np.float32)
      out[:, :, 2] *= 0.25 + 0.75 * smoothstep(0.05, 0.3, nearby_cold)
      for channel, level in ((0, 0.85), (1, 0.40), (2, 0.55)):
          out[:, :, channel] = np.maximum(out[:, :, channel], storm * level * 255)
      return np.round(out).astype(np.uint8)
  ```

  `packed` is uint8 `(720, 1440, 3)`: cloud, CAPE/4000, log rain.
  `convection` is float32 `(720, 1440)`, 0-1, the observed cold cloud tops
  (or `None`). Rows run from 90 N, columns from 180 W, 0.25 degrees a cell.

- In `weather()` (same file), near the end of the cycle loop:

  ```python
              asset = preview(generation, "fields", steer_storms(packed, convection), alpha=aurora)
              metadata = {"schema_version": 1, "packing_version": 4, "source": "NOAA-GFS", "kind": "model-analysis", "url": base,
                          ...
                          "width": 1440, "height": 720, "lightning": "simulated-from-CAPE-and-precipitation",
  ```

- Optional sources in `weather()` follow one pattern (this one is for snow):

  ```python
                  if not os.environ.get("EARTH_NATIVE_NO_SNOW"):
                      try:
                          import snow_cover
                          snow, _snow_utc = snow_cover.build(now, download, DATA / "weather",
                              log=lambda message: print(message, file=sys.stderr, flush=True))
                          preview(generation, "clouds-snow", snow[:, :, :3], alpha=snow[:, :, 3])
                      except Exception as error:  # an enhancement, never a failure
                          print(f"IMS snow unavailable, the ground keeps its season: {error}", file=sys.stderr, flush=True)
  ```

  `download(url, limit=..., ...)` is the module's bounded downloader; `now`
  is a timezone-aware UTC `datetime`; `DATA / "weather"` is the state directory.

- Tests: `pipeline/test_data_pipeline.py`. Its first lines switch the other
  network sources off for the whole file:

  ```python
  os.environ["EARTH_NATIVE_NO_CLOUD_DETAIL"] = "1"
  os.environ["EARTH_NATIVE_NO_CLOUD_VEIL"] = "1"
  os.environ["EARTH_NATIVE_NO_CLOUD_WIND"] = "1"
  ```

  The existing test of `steer_storms` is
  `test_storms_move_onto_observed_cold_tops_near_model_instability` (line 467).

- The data (checked on 2026-11-10 against the live buckets):
  - Listing: `https://noaa-goes19.s3.amazonaws.com/?list-type=2&prefix=GLM-L2-LCFA/2026/313/12/`
    returns XML with 180 `<Key>` entries for a full hour (one file per 20 s),
    e.g. `GLM-L2-LCFA/2026/313/12/OR_GLM-L2-LCFA_G19_s20263131200000_e20263131200200_c20263131200214.nc`
    (`313` is the day of the year). GOES-18 is the bucket `noaa-goes18`.
  - A file is NetCDF-4 (HDF5), about 0.2 MB. `h5py.File(io.BytesIO(payload), "r")`
    opens it. `flash_lat` and `flash_lon` are float32 degrees (east
    positive); `flash_quality_flag` is int16 with 0 = good. One 20 s file
    held 103 flashes, 95 of them good.
  - The file states the mapper's view as ±57.6° of latitude and about ±64°
    of longitude around the satellite (−75.2° for GOES-19, −137.2° for
    GOES-18). The plan uses a 55° cap around the sub-satellite point.
- `h5py` is already in `pipeline/requirements.txt`.
- The NOAA buckets reset connections now and then (seen on the first live
  try on 2026-11-10); the module therefore retries a request up to three times.
- The whole change below was run on a scratch copy of `pipeline/` on
  2026-11-10: the 67 existing tests still passed and the 6 new ones passed.

## Commands you will need

Set once: `PY=~/.local/share/earth-native/venv/bin/python` (never
`pip install` into it). Run inside `pipeline/`, always with `-B`.

| Purpose | Command | Expected on success |
|---|---|---|
| The module's tests | `$PY -B -m unittest test_data_pipeline` | `Ran 73 tests` if plan 003 has not landed, `Ran 77 tests` if it has … `OK` |
| Only the new ones | `$PY -B -m unittest test_data_pipeline.LightningTests` | `Ran 6 tests` … `OK` |

## Scope

**In scope** (the only files you should modify):
- `pipeline/lightning_glm.py` (create)
- `pipeline/data_pipeline.py` — `steer_storms`, one new constant above it,
  and the two places in `weather()` named in Step 3
- `pipeline/test_data_pipeline.py` — one `os.environ` line and one new class

**Out of scope** (do NOT touch):
- The renderer (`src/`, `shaders/`). Its status line still prints
  `lightning=simulated`; changing that is a follow-up for the maintainer.
- `install.sh`, the systemd units, `pipeline/requirements.txt`.
- The installed copy under `~/.local/share/earth-native/pipeline/` and the
  running `earth-native-weather.service`: never copy there, never restart it.
- Other lightning networks (Europe, Africa and Asia have no free equivalent
  wired in here; there the model keeps deciding).

## Git workflow

- Branch: `advisor/014-observed-lightning`
- Two commits are fine. Message style: `Weather: storms flash where GOES saw flashes`
- Do NOT push or open a PR.

## Steps

### Step 1: The module

Create `pipeline/lightning_glm.py` with exactly this content:

```python
"""Where lightning is, from the satellites that watch it.

The renderer flashes its storms where the weather texture says a storm is
(cloud, instability and rain: data_pipeline.steer_storms). The model places
those only roughly. GOES-19 and GOES-18 each carry a Geostationary Lightning
Mapper that reports every flash over the Americas and the oceans beside them:
NOAA publishes one small file per satellite every 20 seconds
(GLM-L2-LCFA, about 0.2 MB, public S3 buckets).

Each weather job reads the newest FILES_PER_SATELLITE files of both
satellites (one minute of flashes, about 1.2 MB in all) and adds them to a
count per weather-grid cell that halves every HALF_LIFE_MINUTES, kept in
<state dir>/glm-flashes.npz. Inside the mappers' view the storms are then
where flashes were seen; elsewhere the model and the cold cloud tops decide
as before.
"""
from datetime import timedelta
import io
import math
import re
import time
from pathlib import Path
from urllib.error import HTTPError

import numpy as np

SATELLITES = (("noaa-goes19", -75.2), ("noaa-goes18", -137.2))   # bucket, sub-satellite longitude
FILES_PER_SATELLITE = 3          # 20 s each
MAX_CENTRAL_DEG = 55.0           # the mappers see to ~57.6 degrees of latitude and ~64 of longitude
HALF_LIFE_MINUTES = 30.0
HEIGHT, WIDTH = 720, 1440        # the weather grid: rows from 90 N, columns from 180 W
STATE = "glm-flashes.npz"


def latest_keys(listing, count):
    """The newest `count` flash files named in an S3 listing (XML text)."""
    return sorted(re.findall(r"<Key>(GLM-L2-LCFA/[^<]+\.nc)</Key>", listing))[-count:]


def flashes(payload):
    """Latitude and longitude (degrees) of the good-quality flashes in one file."""
    import h5py
    with h5py.File(io.BytesIO(payload), "r") as source:
        lat = np.asarray(source["flash_lat"][:], np.float64)
        lon = np.asarray(source["flash_lon"][:], np.float64)
        good = np.asarray(source["flash_quality_flag"][:]) == 0
    keep = good & np.isfinite(lat) & np.isfinite(lon) & (np.abs(lat) <= 90.0) & (np.abs(lon) <= 180.0)
    return lat[keep], lon[keep]


def flash_grid(lat, lon):
    """Flashes per weather-grid cell."""
    rows = np.clip(((90.0 - np.asarray(lat, np.float64)) * HEIGHT / 180.0).astype(int), 0, HEIGHT - 1)
    cols = ((np.asarray(lon, np.float64) + 180.0) * WIDTH / 360.0).astype(int) % WIDTH
    grid = np.zeros((HEIGHT, WIDTH), np.float32)
    np.add.at(grid, (rows, cols), 1.0)
    return grid


def coverage(sub_lon):
    """1 where a mapper above `sub_lon` on the equator watches, else 0."""
    lat = np.radians(90.0 - (np.arange(HEIGHT) + 0.5) * 180.0 / HEIGHT)[:, None]
    lon = np.radians(-180.0 + (np.arange(WIDTH) + 0.5) * 360.0 / WIDTH - sub_lon)[None, :]
    return (np.cos(lat) * np.cos(lon) >= math.cos(math.radians(MAX_CENTRAL_DEG))).astype(np.float32)


def decayed(density, minutes):
    return density * np.float32(0.5 ** (max(minutes, 0.0) / HALF_LIFE_MINUTES))


def _get(download, url, sleep, tries=3, **kwargs):
    """`download` with retries: the NOAA buckets reset connections now and
    then. A file that is not there (HTTP 4xx) fails at once."""
    for attempt in range(tries):
        try:
            return download(url, **kwargs)
        except HTTPError as error:
            if error.code < 500 or attempt == tries - 1:
                raise
        except OSError:
            if attempt == tries - 1:
                raise
        sleep(1.0 + attempt)


def build(now, download, state_dir, log=lambda message: None, sleep=time.sleep):
    """(flashes per cell, decayed over the last hours; where a mapper
    watched this time). Raises ValueError when neither satellite answered."""
    state = Path(state_dir) / STATE
    density = np.zeros((HEIGHT, WIDTH), np.float32)
    try:
        with np.load(state) as saved:
            if saved["density"].shape == density.shape:
                density = decayed(saved["density"].astype(np.float32), (now.timestamp() - float(saved["unix"])) / 60.0)
    except (OSError, ValueError, KeyError):
        pass
    covered = np.zeros((HEIGHT, WIDTH), np.float32)
    for bucket, sub_lon in SATELLITES:
        try:
            keys = []
            for back in (0, 1):                      # just after the hour its folder is nearly empty
                hour = now - timedelta(hours=back)
                prefix = f"GLM-L2-LCFA/{hour:%Y}/{hour:%j}/{hour:%H}/"
                listing = _get(download, f"https://{bucket}.s3.amazonaws.com/?list-type=2&prefix={prefix}", sleep,
                               limit=2_000_000).decode()
                keys = sorted(set(keys) | set(latest_keys(listing, FILES_PER_SATELLITE)))
                if len(keys) >= FILES_PER_SATELLITE:
                    break
            keys = keys[-FILES_PER_SATELLITE:]
            if not keys:
                raise ValueError("no flash files listed")
            fresh = np.zeros((HEIGHT, WIDTH), np.float32)
            count = 0
            for key in keys:
                lat, lon = flashes(_get(download, f"https://{bucket}.s3.amazonaws.com/{key}", sleep, limit=5_000_000))
                fresh += flash_grid(lat, lon)
                count += lat.size
            density += fresh
            covered = np.maximum(covered, coverage(sub_lon))
            log(f"GLM {bucket}: {count} flashes in {len(keys)} files")
        except Exception as error:  # one satellite missing leaves the other's view
            log(f"GLM {bucket} unavailable: {error}")
    if not covered.any():
        raise ValueError("no lightning mapper answered")
    buffer = io.BytesIO()
    np.savez(buffer, density=density, unix=np.float64(now.timestamp()))
    temporary = state.with_name(state.name + ".tmp")
    state.parent.mkdir(parents=True, exist_ok=True)
    temporary.write_bytes(buffer.getvalue())
    temporary.replace(state)
    return density, covered
```

**Verify** (in `pipeline/`): `$PY -B -c "import lightning_glm as g; print(g.coverage(-75.2).mean().round(3))"` → `0.154`

### Step 2: `steer_storms` takes the flashes

In `pipeline/data_pipeline.py`, directly above `def steer_storms`, add:

```python
LIGHTNING_FULL = 2.0   # flashes in a cell (decayed, lightning_glm.py) that make a full storm
```

Change the signature to `def steer_storms(packed, convection, lightning=None):`,
append this paragraph to its docstring (before the closing `"""`):

```
    `lightning` is (flashes per cell, where a lightning mapper watches), from
    lightning_glm.build: where one watches, the storms are where it saw
    flashes (within ~0.5 degree) and nowhere else; cold tops and the model
    decide only outside its view.
```

and replace the body from `if convection is None:` down to (and including)
the line `out[:, :, 2] *= 0.25 + 0.75 * smoothstep(0.05, 0.3, nearby_cold)` by:

```python
    if convection is None and lightning is None:
        return packed
    out = packed.astype(np.float32)
    storm, keep = 0.0, 1.0
    if convection is not None:
        nearby_cape = np.asarray(Image.fromarray(packed[:, :, 1]).filter(ImageFilter.MaxFilter(9)), dtype=np.float32)
        storm = np.clip(convection * smoothstep(5.0, 25.0, nearby_cape), 0, 1)
        nearby_cold = np.asarray(Image.fromarray(np.round(convection * 255).astype(np.uint8))
                                 .filter(ImageFilter.MaxFilter(17)), dtype=np.float32) / 255.0
        keep = 0.25 + 0.75 * smoothstep(0.05, 0.3, nearby_cold)
    if lightning is not None:
        density, watched = lightning
        seen = Image.fromarray(np.round(np.clip(density / LIGHTNING_FULL, 0, 1) * 255).astype(np.uint8))
        flash_storm = np.asarray(seen.filter(ImageFilter.MaxFilter(5)), dtype=np.float32) / 255.0
        nearby_seen = np.asarray(seen.filter(ImageFilter.MaxFilter(17)), dtype=np.float32) / 255.0
        storm = watched * flash_storm + (1.0 - watched) * storm
        keep = watched * (0.25 + 0.75 * smoothstep(0.05, 0.3, nearby_seen)) + (1.0 - watched) * keep
    out[:, :, 2] *= keep
```

The two lines after it (`for channel, level in ...` and the `return`) stay.

**Verify** (in `pipeline/`): `$PY -B -m unittest test_data_pipeline.DataPipelineTests.test_storms_move_onto_observed_cold_tops_near_model_instability` → `OK` (without flashes the function gives exactly what it gave before)

### Step 3: The weather job reads the flashes

In `weather()`, replace the single line

```python
            asset = preview(generation, "fields", steer_storms(packed, convection), alpha=aurora)
```

by

```python
            # Where the GOES lightning mappers watch, the storms are where
            # they saw flashes in the last hour (lightning_glm.py).
            lightning = None
            if not os.environ.get("EARTH_NATIVE_NO_GLM"):
                try:
                    import lightning_glm
                    lightning = lightning_glm.build(now, download, DATA / "weather",
                        log=lambda message: print(message, file=sys.stderr, flush=True))
                except Exception as error:  # an enhancement, never a failure
                    print(f"observed lightning unavailable, the model's storms stay: {error}", file=sys.stderr, flush=True)
            asset = preview(generation, "fields", steer_storms(packed, convection, lightning), alpha=aurora)
```

and in the `metadata` dictionary just below, replace

```python
"lightning": "simulated-from-CAPE-and-precipitation",
```

by

```python
"lightning": "GOES-GLM-observed+simulated" if lightning is not None else "simulated-from-CAPE-and-precipitation",
```

(keep the rest of that line as it is; breaking the line is fine).

### Step 4: Tests

In `pipeline/test_data_pipeline.py`:

- after the line `os.environ["EARTH_NATIVE_NO_CLOUD_WIND"] = "1"` add
  `os.environ["EARTH_NATIVE_NO_GLM"] = "1"` (the file's tests stay offline);
- append this class at the very end of the file:

```python
class LightningTests(unittest.TestCase):
    def test_flashes_land_on_the_weather_grid(self):
        import lightning_glm as glm
        grid = glm.flash_grid([0.1, 0.1, 89.9, -45.0], [0.1, 0.1, -179.9, 179.9])
        self.assertEqual(grid.shape, (720, 1440))
        self.assertEqual(float(grid.sum()), 4.0)
        self.assertEqual(float(grid[359, 720]), 2.0)        # just north-east of 0, 0
        self.assertEqual(float(grid[0, 0]), 1.0)            # the north-west corner
        self.assertEqual(float(grid[540, 1439]), 1.0)

    def test_a_mapper_watches_a_disc_around_its_longitude(self):
        import lightning_glm as glm
        east = glm.coverage(-75.2)
        column = lambda lon: int((lon + 180.0) * 4)
        row = lambda lat: int((90.0 - lat) * 4)
        self.assertEqual(float(east[row(0.0), column(-75.0)]), 1.0)
        self.assertEqual(float(east[row(40.0), column(-100.0)]), 1.0)     # Kansas
        self.assertEqual(float(east[row(0.0), column(-10.0)]), 0.0)       # beyond its limb
        self.assertEqual(float(east[row(70.0), column(-75.0)]), 0.0)
        self.assertEqual(float(east[row(50.0), column(10.0)]), 0.0)       # Europe: no mapper here
        self.assertAlmostEqual(float(east.mean()), 0.154, delta=0.01)

    def test_old_flashes_fade(self):
        import lightning_glm as glm
        density = np.full((2, 2), 8.0, np.float32)
        np.testing.assert_allclose(glm.decayed(density, glm.HALF_LIFE_MINUTES), 4.0)
        np.testing.assert_allclose(glm.decayed(density, 0.0), 8.0)
        np.testing.assert_allclose(glm.decayed(density, -5.0), 8.0)       # a clock set back fades nothing

    def test_the_newest_files_of_a_listing_are_taken(self):
        import lightning_glm as glm
        names = [f"GLM-L2-LCFA/2026/313/12/OR_GLM-L2-LCFA_G19_s2026313120{n}000_e0_c0.nc" for n in (2, 0, 4, 1)]
        listing = "".join(f"<Contents><Key>{name}</Key><Size>1</Size></Contents>" for name in names)
        self.assertEqual(glm.latest_keys(listing, 2), [names[0], names[2]])
        self.assertEqual(glm.latest_keys("<ListBucketResult></ListBucketResult>", 3), [])

    def test_one_run_reads_both_satellites_and_remembers(self):
        import h5py
        import lightning_glm as glm
        from datetime import datetime, timezone

        def flash_file(lat, lon, quality):
            buffer = io.BytesIO()
            with h5py.File(buffer, "w") as out:
                out["flash_lat"] = np.asarray(lat, np.float32)
                out["flash_lon"] = np.asarray(lon, np.float32)
                out["flash_quality_flag"] = np.asarray(quality, np.int16)
            return buffer.getvalue()

        def download(url, **_):
            if "list-type=2" in url:
                if "noaa-goes18" in url:
                    raise OSError("bucket unreachable")
                return b"<Key>GLM-L2-LCFA/2026/278/12/a.nc</Key><Key>GLM-L2-LCFA/2026/278/12/b.nc</Key>"
            return flash_file([10.0, 10.0, 10.0], [-80.0, -80.0, -80.0], [0, 0, 3])

        def offline(url, **_):
            raise OSError("offline")
        now = datetime(2026, 10, 5, 12, 30, tzinfo=timezone.utc)
        with tempfile.TemporaryDirectory() as directory:
            quiet = lambda seconds: None                                  # no waiting between retries
            density, covered = glm.build(now, download, Path(directory), sleep=quiet)
            cell = (int((90.0 - 10.0) * 4), int((-80.0 + 180.0) * 4))
            self.assertEqual(float(density[cell]), 4.0)                   # two good flashes in each of two files
            self.assertEqual(float(covered[cell]), 1.0)
            self.assertEqual(float(covered[cell[0], int((-170.0 + 180.0) * 4)]), 0.0)   # GOES-18 did not answer
            later = datetime(2026, 10, 5, 13, 0, tzinfo=timezone.utc)
            density, _ = glm.build(later, download, Path(directory), sleep=quiet)
            self.assertAlmostEqual(float(density[cell]), 4.0 * 0.5 + 4.0, places=4)     # half an hour: half, plus the new
            with self.assertRaisesRegex(ValueError, "no lightning mapper"):
                glm.build(later, offline, Path(directory), sleep=quiet)

    def test_watched_storms_are_where_flashes_were_seen(self):
        packed = np.zeros((720, 1440, 3), np.uint8)
        packed[..., 1] = 60                                  # unstable everywhere
        packed[..., 2] = 200                                 # the model rains everywhere
        convection = np.zeros((720, 1440), np.float32)
        convection[300:304, 400:404] = 1.0                   # a cold top the mapper saw no flash in
        convection[300:304, 1000:1004] = 1.0                 # a cold top outside the mapper's view
        density = np.zeros((720, 1440), np.float32)
        density[340, 420] = 5.0                              # flashes away from any cold top
        watched = np.zeros((720, 1440), np.float32)
        watched[:, :720] = 1.0
        plain = pipeline.steer_storms(packed, convection)
        steered = pipeline.steer_storms(packed, convection, (density, watched))
        self.assertGreaterEqual(int(steered[340, 420, 1]), int(0.40 * 255) - 1)        # a storm where it flashed
        self.assertGreaterEqual(int(steered[340, 421, 0]), int(0.85 * 255) - 1)        # and just beside it
        self.assertEqual(int(steered[301, 401, 2]), 50)                                # watched, silent: rain cut, no storm
        np.testing.assert_array_equal(steered[:, 800:], plain[:, 800:])               # unwatched: as without it
        np.testing.assert_array_equal(pipeline.steer_storms(packed, None, (density, watched))[:, 800:], packed[:, 800:])
```

**Verify** (in `pipeline/`): `$PY -B -m unittest test_data_pipeline.LightningTests` → `Ran 6 tests` … `OK`
**Verify** (in `pipeline/`): `$PY -B -m unittest test_data_pipeline 2>&1 | tail -3` → `OK`, with 6 tests more than before your change

### Step 5: One live read (network; no files written outside a temp directory)

```sh
cd pipeline && $PY -B - <<'PYEOF'
import tempfile
from datetime import datetime, timedelta, timezone
from pathlib import Path
import data_pipeline as dp, lightning_glm as glm
now = datetime.now(timezone.utc) - timedelta(minutes=3)
with tempfile.TemporaryDirectory() as directory:
    density, watched = glm.build(now, dp.download, Path(directory), log=print)
    print("cells with flashes", int((density > 0).sum()), "watched share", round(float(watched.mean()), 3))
PYEOF
```

**Verify**: two lines `GLM noaa-goes19: N flashes in 3 files` and
`GLM noaa-goes18: N flashes in 3 files`, then `cells with flashes` above 0
and `watched share 0.255` (both discs; `0.154` if one satellite did not
answer). On 2026-11-10 this printed 420 and 30 flashes. (A network failure
here is not a STOP: report the output and finish the plan.)

## Test plan

Six new tests in `LightningTests` (code given): flashes land in the right
cells; the watched disc is where it should be (Kansas yes, Europe no); old
flashes halve in `HALF_LIFE_MINUTES`; the newest files of a listing are
taken; one run with fake files reads one satellite, survives the other
failing, remembers across runs and raises when nobody answers; and
`steer_storms` puts a storm where it flashed, cuts the rain of a watched but
silent cold top, and leaves everything outside the view exactly as before.

## Done criteria

- [ ] In `pipeline/`: `$PY -B -m unittest test_data_pipeline` reports `OK` with 6 more tests than before
- [ ] `test -f pipeline/lightning_glm.py`
- [ ] `grep -c "EARTH_NATIVE_NO_GLM" pipeline/data_pipeline.py pipeline/test_data_pipeline.py` shows 1 in each
- [ ] `grep -c "GOES-GLM-observed+simulated" pipeline/data_pipeline.py` prints `1`
- [ ] Nothing under `~/.local/share/earth-native/` was modified; no service was restarted
- [ ] `git status --short` lists only the three in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- `steer_storms` differs from the excerpt (someone changed the storm logic).
- The existing storm test fails after Step 2 (the no-flash path must be
  bit-identical).
- `h5py` cannot be imported by `$PY`.
- In Step 5 a file opens but has no `flash_lat` (NOAA changed the product):
  report the variable names you find (`list(h5py.File(...).keys())`).

## Maintenance notes

- Cost per weather run: two listings and six files, about 1.2 MB; with the
  job running every 30 minutes (more often when new cloud imagery appears)
  that is roughly 60-90 MB a day. `FILES_PER_SATELLITE` trades traffic for
  how weak a storm is noticed.
- Deploying is the maintainer's step: copy `pipeline/*.py` to
  `~/.local/share/earth-native/pipeline/` and restart
  `earth-native-weather.service`. `EARTH_NATIVE_NO_GLM=1` switches it off.
- Follow-ups left for the maintainer: the renderer's status line prints the
  literal `lightning=simulated` (`src/vulkan.rs`, in the weather status
  format string) and should show the manifest's value; a before/after check
  against the next minutes' flashes would say how much better the placement is.
- The state file `weather/glm-flashes.npz` is 4 MB at most and is rewritten
  every run; `prune_generations` does not touch it (it only removes
  generation directories).

# Plan 015: The weather job publishes the wind over the sea, so the renderer can later make the sunglint as rough as the real water

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- pipeline/data_pipeline.py pipeline/test_data_pipeline.py`
> Plans 003 and 014 change other parts of `weather()` and add tests; that is
> expected. Compare the "Current state" excerpts with the live code; on a
> mismatch in `select_ranges`, in the lines quoted from `weather()` or in
> `GENERATION_FILES`, STOP.

## Status

- **Priority**: P3
- **Effort**: M
- **Risk**: LOW (an optional field; without it the job and the renderer behave as today)
- **Depends on**: plans 003 and 014 (same function; land them first)
- **Category**: direction
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

The Sun's reflection on the sea (the glint) is drawn with one fixed
roughness everywhere. On the real ocean the glint is a small, sharp, very
bright patch where the air is calm and a broad dim one where it blows, and
calm slicks show as dark or bright streaks inside it. The quantity that
decides this is the wind 10 m above the water, which the forecast model the
weather job already downloads carries in two more fields. This plan makes
the job fetch them (about 2 MB per model cycle, four times a day) and
publish them as a small texture named in the weather manifest. Using it in
the shader is separate work for the maintainer; nothing reads the new
texture yet, so nothing on screen changes.

## Current state

File `pipeline/data_pipeline.py`.

- `select_ranges` (line 652) picks the byte ranges of the wanted fields from
  the model's index file and fails the cycle if one is missing:

  ```python
  def select_ranges(index):
      rows = [line.split(":") for line in index.splitlines() if line]
      wanted = {("TCDC", "entire atmosphere"): "cloud", ("CAPE", "surface"): "cape", ("PRATE", "surface"): "rain"}
      wanted[("CWAT", "entire atmosphere (considered as a single layer)")] = "water"
      wanted[("LCDC", "low cloud layer")] = "low"
      # Skin temperature (the sea surface over open water): bounds the clear
      # infrared reference there (`cloud_cover`).
      wanted[("TMP", "surface")] = "skin"
      found = {}
      for row, following in zip(rows, rows[1:]):
          name = wanted.get(tuple(row[3:5]))
          if name:
              found[name] = (int(row[1]), int(following[1]) - 1)
      if set(found) != set(wanted.values()):
          raise ValueError("GFS cycle is missing a required field")
      return found
  ```

  The live index has the two wind rows (checked 2026-11-10):
  `585:418430347:d=2026110900:UGRD:10 m above ground:anl:` and
  `586:419389606:d=2026110900:VGRD:10 m above ground:anl:` (about 0.96 MB each).

- In `weather()`, a newly downloaded cycle is decoded and cached like this:

  ```python
                  fields = {name: decode_grib(download(base, limit=10_000_000, byte_range=span), candidate) for name, span in ranges.items()}
                  ...
                  atomic_bytes(DATA / "weather" / "gfs-low-cloud.npy", _npy(low_cloud.astype(np.float16)))
                  atomic_bytes(DATA / "weather" / "gfs-skin.npy", _npy(np.clip(fields["skin"], 150, 350).astype(np.float32)))
  ```

  `decode_grib` returns a float array `(720, 1440)`, rows from 90 N, columns
  from 180 W. While the same cycle stays current (up to six hours), later
  runs do not download it again: they read the cached `.npy` files.

- Each run writes a new generation directory:

  ```python
              generation = DATA / "weather" / f"{candidate:%Y%m%dT%H}-{int(now.timestamp())}"
  ```

  and ends with the manifest:

  ```python
              metadata = {"schema_version": 1, "packing_version": 4, "source": "NOAA-GFS", "kind": "model-analysis", "url": base,
                          ...
                          **clouds_meta}
              atomic_json(existing_path, metadata)
  ```

- `preview(directory, name, rgb, color_space="linear", alpha=None)` (line 541)
  writes `<name>.bgra` (bytes in blue, green, red, alpha order) plus its
  `.json` sidecar and returns `{"file", "sha256", "width", "height"}`.
- Old generations are deleted only when they hold nothing but known files:

  ```python
  GENERATION_FILES = {"fields.bgra", "fields.bgra.json", "clouds.bgra", "clouds.bgra.json",
                      "clouds-props.bgra", "clouds-props.bgra.json", "clouds-detail.bc4", "clouds-detail.bc4.json",
                      "clouds-snow.bgra", "clouds-snow.bgra.json"}
  ```

  A generation with an unlisted file would never be pruned.
- The renderer reads the manifest with a struct that ignores keys it does
  not know (`src/weather.rs`, `WeatherState`: no `deny_unknown_fields`), so
  new manifest keys are safe. (Texture **sidecars** are strict; `preview`
  writes the standard one.)
- Tests: `pipeline/test_data_pipeline.py`; `weather()` tests patch
  `pipeline.DATA`, `pipeline.datetime`, `pipeline.download` and the source
  functions (see `_fallback_update`, line 96).
- The whole change below was run on a scratch copy of `pipeline/` on
  2026-11-10: the 67 existing tests still passed and the 4 new ones passed.

## Commands you will need

Set once: `PY=~/.local/share/earth-native/venv/bin/python` (never
`pip install` into it). Run inside `pipeline/`, always with `-B`.

| Purpose | Command | Expected on success |
|---|---|---|
| Only the new tests | `$PY -B -m unittest test_data_pipeline.SurfaceWindTests` | `Ran 4 tests` … `OK` |
| The module's tests | `$PY -B -m unittest test_data_pipeline` | `OK`, 4 tests more than before your change |

## Scope

**In scope** (the only files you should modify):
- `pipeline/data_pipeline.py` — `select_ranges`, two constants and one new
  function below it, three places in `weather()`, `GENERATION_FILES`
- `pipeline/test_data_pipeline.py` — one new class at the end

**Out of scope** (do NOT touch):
- The renderer and shaders (`src/`, `shaders/`): reading the texture and
  changing the glint is the maintainer's work.
- `pipeline/cloud_wind.py` (it fetches wind aloft for cloud motion; a
  different product).
- The installed copy under `~/.local/share/earth-native/pipeline/` and the
  running weather service.

## Git workflow

- Branch: `advisor/015-surface-wind-field`
- One commit, message: `Weather: the 10 m wind is published for the sea's roughness`
- Do NOT push or open a PR.

## Steps

### Step 1: Find the wind fields, without requiring them

In `select_ranges`, replace everything from `found = {}` to the `return` by:

```python
    # Wind 10 m above the surface: how rough the sea is, for the sunglint
    # (`wind_texels`). Optional: a cycle without it is still a cycle.
    optional = {("UGRD", "10 m above ground"): "u10", ("VGRD", "10 m above ground"): "v10"}
    found = {}
    for row, following in zip(rows, rows[1:]):
        name = wanted.get(tuple(row[3:5])) or optional.get(tuple(row[3:5]))
        if name:
            found[name] = (int(row[1]), int(following[1]) - 1)
    if not set(wanted.values()) <= set(found):
        raise ValueError("GFS cycle is missing a required field")
    return found
```

Directly below the function add:

```python
WIND_FULL_SPEED = 30.0   # m/s at 255 in the wind texture's first channel
WIND_COMPONENT_RANGE = 60.0   # u and v: -60..+60 m/s over 0..255


def wind_texels(u, v):
    """The 10 m wind as texture bytes, (720, 1440, 3) uint8: speed / 30 m/s,
    then the eastward and northward components as 0.5 + value / 120 (so 128
    is calm)."""
    u = np.asarray(u, np.float32)
    v = np.asarray(v, np.float32)
    speed = np.clip(np.hypot(u, v) / WIND_FULL_SPEED, 0, 1)
    east = np.clip(0.5 + u / (2 * WIND_COMPONENT_RANGE), 0, 1)
    north = np.clip(0.5 + v / (2 * WIND_COMPONENT_RANGE), 0, 1)
    return np.round(np.stack((speed, east, north), axis=-1) * 255).astype(np.uint8)
```

### Step 2: Cache the wind with the cycle

In `weather()`, directly after the line that writes `gfs-skin.npy`
(quoted in "Current state"), at the same indentation, add:

```python
                if "u10" in fields and "v10" in fields:
                    atomic_bytes(DATA / "weather" / "gfs-wind.npy",
                                 _npy(np.stack((fields["u10"], fields["v10"]), axis=-1).astype(np.float16)))
                else:
                    (DATA / "weather" / "gfs-wind.npy").unlink(missing_ok=True)
```

### Step 3: Write the texture into every generation and name it in the manifest

Directly after the line `generation = DATA / "weather" / f"{candidate:%Y%m%dT%H}-{int(now.timestamp())}"` add:

```python
            # The cycle's 10 m wind, for the renderer's sea roughness
            # (wind.bgra, named in the manifest as wind_texture).
            wind_meta = {}
            try:
                wind = np.load(DATA / "weather" / "gfs-wind.npy").astype(np.float32)
                if wind.shape != (720, 1440, 2):
                    raise ValueError("cached wind malformed")
                wind_asset = preview(generation, "wind", wind_texels(wind[..., 0], wind[..., 1]))
                wind_meta = {"wind_texture": str(generation / wind_asset["file"]), "wind_sha256": wind_asset["sha256"],
                             "wind_unix_utc": int(candidate.timestamp()),
                             "wind_channels": {"r": "10 m wind speed / 30 m/s", "g": "0.5 + eastward wind / 120 m/s",
                                               "b": "0.5 + northward wind / 120 m/s"}}
            except (OSError, ValueError) as error:
                print(f"10 m wind unavailable, the sea keeps one roughness: {error}", file=sys.stderr, flush=True)
```

In the `metadata` dictionary change the last entry `**clouds_meta}` to
`**wind_meta, **clouds_meta}`.

### Step 4: Let generations that hold the wind be pruned

Add `"wind.bgra", "wind.bgra.json"` to the `GENERATION_FILES` set.

**Verify** (in `pipeline/`): `$PY -B -m unittest test_data_pipeline 2>&1 | tail -1` → `OK` (the existing tests: nothing changed for a cycle without wind)

### Step 5: Tests

Append this class at the very end of `pipeline/test_data_pipeline.py`:

```python
class SurfaceWindTests(unittest.TestCase):
    INDEX = "\n".join([
        "1:0:d=x:TCDC:entire atmosphere:anl:", "2:100:d=x:CAPE:surface:anl:",
        "3:400:d=x:PRATE:surface:anl:",
        "4:600:d=x:CWAT:entire atmosphere (considered as a single layer):anl:",
        "5:900:d=x:LCDC:low cloud layer:anl:", "6:1000:d=x:TMP:surface:anl:",
        "7:1200:d=x:UGRD:10 m above ground:anl:", "8:1500:d=x:VGRD:10 m above ground:anl:",
        "9:1800:d=x:TMP:2 m above ground:anl:"])

    def test_the_wind_fields_are_found_but_not_required(self):
        ranges = pipeline.select_ranges(self.INDEX)
        self.assertEqual(ranges["u10"], (1200, 1499))
        self.assertEqual(ranges["v10"], (1500, 1799))
        without = "\n".join(line for line in self.INDEX.splitlines() if "10 m above ground" not in line)
        self.assertNotIn("u10", pipeline.select_ranges(without))
        self.assertIn("skin", pipeline.select_ranges(without))

    def test_wind_bytes_hold_speed_and_direction(self):
        u = np.array([[0.0, 30.0, -60.0, 100.0]], np.float32)
        v = np.array([[0.0, 0.0, 0.0, 0.0]], np.float32)
        texels = pipeline.wind_texels(u, v)
        self.assertEqual(texels.shape, (1, 4, 3))
        self.assertEqual(texels[0, 0].tolist(), [0, 128, 128])      # calm
        self.assertEqual(texels[0, 1].tolist(), [255, 191, 128])    # 30 m/s from the west
        self.assertEqual(texels[0, 2].tolist(), [255, 0, 128])      # speed clamps at 30, direction at 60
        self.assertEqual(texels[0, 3].tolist(), [255, 255, 128])

    def test_a_new_cycle_writes_the_wind_and_names_it_in_the_manifest(self):
        from datetime import datetime, timezone
        now = datetime(2026, 10, 5, 12, 30, tzinfo=timezone.utc)
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "DATA", Path(directory)), \
                patch.object(pipeline, "datetime") as clock, \
                patch.object(pipeline, "download", return_value=self.INDEX.encode()), \
                patch.object(pipeline, "decode_grib", return_value=np.full((720, 1440), 3.0)), \
                patch.object(pipeline, "aurora_field", return_value=(np.zeros((720, 1440), np.uint8), 0)), \
                patch.object(pipeline, "aerosol_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "sea_ice_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "live_clouds", side_effect=OSError("offline")):
            clock.now.return_value = now
            result = pipeline.weather()
            wind = Path(result["wind_texture"])
            self.assertEqual(wind.name, "wind.bgra")
            self.assertEqual(wind.parent, Path(result["texture"]).parent)
            self.assertEqual(result["wind_unix_utc"], result["valid_unix_utc"])
            texels = np.frombuffer(wind.read_bytes(), np.uint8).reshape(720, 1440, 4)
            # u = v = 3 m/s: speed 4.24 / 30, components 0.5 + 3 / 120; stored blue, green, red, alpha.
            self.assertEqual(texels[100, 200].tolist(), [134, 134, 36, 255])
            self.assertTrue((Path(directory) / "weather" / "gfs-wind.npy").is_file())
            # The same cycle again: the cached wind is written into the new generation.
            clock.now.return_value = now.replace(minute=45)
            again = pipeline.weather()
            self.assertNotEqual(again["wind_texture"], result["wind_texture"])
            self.assertTrue(Path(again["wind_texture"]).is_file())

    def test_generations_holding_wind_are_still_pruned(self):
        self.assertTrue({"wind.bgra", "wind.bgra.json"} <= pipeline.GENERATION_FILES)
```

**Verify** (in `pipeline/`): `$PY -B -m unittest test_data_pipeline.SurfaceWindTests` → `Ran 4 tests` … `OK`
**Verify** (in `pipeline/`): `$PY -B -m unittest test_data_pipeline 2>&1 | tail -3` → `OK`, 4 tests more than before your change

## Test plan

Four new tests in `SurfaceWindTests` (code given): the index rows are found
and are optional; the byte encoding of calm, a 30 m/s west wind and the
clamps; a full `weather()` run on a new cycle writes `wind.bgra` with the
expected bytes, names it in the manifest and re-writes it from the cache on
the next run; the two file names are in `GENERATION_FILES`.

## Done criteria

- [ ] In `pipeline/`: `$PY -B -m unittest test_data_pipeline` reports `OK` with 4 more tests than before
- [ ] `grep -c '"wind.bgra", "wind.bgra.json"' pipeline/data_pipeline.py` prints `1`
- [ ] `grep -c "def wind_texels" pipeline/data_pipeline.py` prints `1`
- [ ] Nothing under `~/.local/share/earth-native/` was modified; no service was restarted
- [ ] `git status --short` lists only the two in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- `select_ranges` or `GENERATION_FILES` differ from the excerpts.
- An existing test fails after Step 4 (a cycle without wind must behave
  exactly as before).
- You find the renderer rejecting unknown manifest keys (search
  `src/weather.rs` for `deny_unknown_fields`: it must not be on `WeatherState`).

## Maintenance notes

- Cost: two more byte ranges per new model cycle (about 2 MB, four cycles a
  day) and one 4 MB texture per generation on disk (two generations are kept).
- Until a new cycle is downloaded after deploying, there is no cached wind:
  the job logs `10 m wind unavailable, the sea keeps one roughness` and
  carries on. That is expected for up to six hours.
- For the maintainer's shader work: Cox and Munk's slope variance is about
  `0.003 + 0.00512 × U` for a wind of U m/s, so the red channel alone
  (speed) gives the roughness; green and blue give the direction if an
  anisotropic glint is wanted. The wind is the model's analysis, up to about
  ten hours old when shown.
- Deploying is the maintainer's step (copy `pipeline/*.py` to
  `~/.local/share/earth-native/pipeline/`, restart the weather service).

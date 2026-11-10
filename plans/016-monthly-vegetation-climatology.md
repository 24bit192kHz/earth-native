# Plan 016: A monthly greenness map exists, so the renderer can later give the ground its seasons

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- pipeline/cloud_climatology.py`
> must print nothing (that file is this plan's model). `test ! -e pipeline/vegetation_climatology.py`
> must succeed; if the file exists, STOP.

## Status

- **Priority**: P3
- **Effort**: M
- **Risk**: LOW (a new stand-alone build tool; nothing reads its output yet)
- **Depends on**: none
- **Category**: direction
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

The sharp ground map the renderer streams is a single cloud-free composite.
It has one season: forests are summer green in November, the Sahel never
greens with the rains. (Snow is already live, from NOAA.) The renderer can
pick a different ground file per month, but twelve copies of a 12 GB map are
not practical. A small map of how green each place is in each month lets the
renderer tint the one sharp map by season instead. This plan builds that
map from NASA's monthly vegetation index. Using it in the renderer is
separate work for the maintainer; nothing on screen changes with this plan.

## Current state

- `pipeline/cloud_climatology.py` is the model to follow. It builds
  `<data>/climate/clouds-monthly.u8` (12 × 360 × 720 bytes) from NASA GIBS:
  it downloads a WMS image per date, decodes the layer's colours back to
  values through the layer's published colour map, averages, and writes the
  result with a JSON description. Its conventions: a module docstring that
  says what the file is and its layout; `fetch(url, tries=4)` with retries;
  write to `*.tmp` then `replace`; refuse to overwrite a good file with an
  incomplete one. Its header:

  ```python
  WMS = "https://gibs.earthdata.nasa.gov/wms/epsg4326/best/wms.cgi"
  COLORMAP = "https://gibs.earthdata.nasa.gov/colormaps/v1.3/MODIS_Cloud_Fraction.xml"
  LAYERS = ("MODIS_Terra_Cloud_Fraction_Day", "MODIS_Terra_Cloud_Fraction_Night")
  WIDTH, HEIGHT = 720, 360
  USER_AGENT = "earth-native-climatology/1 (+https://github.com/)"
  ```

- The source for greenness (all checked against the live service on 2026-11-10):
  - Layer `MODIS_Terra_L3_NDVI_Monthly` on the same WMS, one image per
    month from 2000-03 on (`TIME=YYYY-MM-01`). A 1440 × 720 PNG request
    returns HTTP 200; water and unmeasured land are transparent.
  - Its colour map is `https://gibs.earthdata.nasa.gov/colormaps/v1.3/MODIS_L3_NDVI.xml`
    (143 entries). An entry looks like
    `<ColorMapEntry rgb="67,141,0" transparent="false" sourceValue="[5701,5776)" value="[0.5701,0.5776)" ref="99"/>`;
    no-data and transparent entries carry `nodata="true"` or `transparent="true"`.
    All 140 opaque colours of a sample image were in the map.
  - Decoded sample values (January → July 2023): Amazon 0.73 → 0.76, Sahara
    0.09 → 0.09, Germany 0.57 → 0.72, Sahel 0.22 → 0.29, Siberia no data →
    0.79, ocean no data.
- The module and the tests below were run on a scratch copy on 2026-11-10:
  the four tests pass and the decoding gave the sample values above.
- Tests in this repo use `unittest.TestCase` (see `pipeline/test_moon_kit.py`).

## Commands you will need

Set once: `PY=~/.local/share/earth-native/venv/bin/python` (never
`pip install` into it). Run inside `pipeline/`, always with `-B`.

| Purpose | Command | Expected on success |
|---|---|---|
| The new tests | `$PY -B -m unittest test_vegetation_climatology` | `Ran 4 tests` … `OK` |
| A real build into a scratch folder | see Step 3 | `wrote …/ndvi-monthly.u8 (12.4 MB) from 12 frames` |

## Scope

**In scope** (the only files you should modify):
- `pipeline/vegetation_climatology.py` (create)
- `pipeline/test_vegetation_climatology.py` (create)
- `.github/workflows/ci.yml` and `tools/check` — only to add the new test
  module to an existing list of pipeline test modules (Step 4)

**Out of scope** (do NOT touch):
- `pipeline/cloud_climatology.py`, `pipeline/data_pipeline.py`.
- The renderer and shaders.
- The data directory `~/.local/share/earth-native/` — in particular do not
  write into its `climate/` folder. Always pass `--out` (Step 3).

## Git workflow

- Branch: `advisor/016-vegetation-climatology`
- One commit, message: `Climate: the greenness of every month, from MODIS NDVI`
- Do NOT push or open a PR.

## Steps

### Step 1: The builder

Create `pipeline/vegetation_climatology.py` with exactly this content and
make it executable (`chmod +x`), like `cloud_climatology.py`:

```python
#!/usr/bin/env python3
"""How green the land is in each month: the season the ground map lacks.

The sharp ground map is one cloudless composite, so forests are summer green
all year. This builds the typical greenness of every month from NASA GIBS
MODIS Terra monthly NDVI (the normalised difference vegetation index, 0 for
bare ground to about 0.9 for dense green canopy): one frame per month over
several years, averaged. Output, about 12 MB, in <data>/climate/:

  ndvi-monthly.u8    12 x 720 x 1440 bytes, month-major, equirectangular
                     (row 0 = 90N, column 0 = 180W); 0 = no land data,
                     1..255 = NDVI 0..1 (value = 1 + round(NDVI * 254))
  ndvi-monthly.json  its size and provenance

Months in which a place was never measured (polar night, snow) take that
place's nearest measured month. Nothing per frame is kept.

Usage: vegetation_climatology.py [--out DIR] [--years 2021-2023]
"""
import argparse
import io
import json
import os
import sys
import time
import xml.etree.ElementTree as ET
from datetime import date
from pathlib import Path
from urllib.request import Request, urlopen

import numpy as np
from PIL import Image

WMS = "https://gibs.earthdata.nasa.gov/wms/epsg4326/best/wms.cgi"
COLORMAP = "https://gibs.earthdata.nasa.gov/colormaps/v1.3/MODIS_L3_NDVI.xml"
LAYER = "MODIS_Terra_L3_NDVI_Monthly"
WIDTH, HEIGHT = 1440, 720
USER_AGENT = "earth-native-climatology/1 (+https://github.com/)"
FRAME_LIMIT = 20_000_000


def fetch(url, tries=4):
    for attempt in range(tries):
        try:
            with urlopen(Request(url, headers={"User-Agent": USER_AGENT}), timeout=60) as response:
                data = response.read(FRAME_LIMIT + 1)
            if len(data) > FRAME_LIMIT:
                raise ValueError("response exceeds the size limit")
            return data
        except OSError as error:
            if attempt == tries - 1:
                raise
            print(f"  retry after {error}", file=sys.stderr, flush=True)
            time.sleep(2 + 3 * attempt)


def colormap_table(xml_text):
    """RGB -> NDVI (the middle of the entry's range); unknown, transparent
    and no-data colours -> NaN."""
    table = np.full(1 << 24, np.nan, np.float32)
    for entry in ET.fromstring(xml_text).iter("ColorMapEntry"):
        if entry.get("nodata") == "true" or entry.get("transparent") == "true":
            continue
        low, high = (float(v) for v in entry.get("value").strip("[]()").split(","))
        r, g, b = (int(v) for v in entry.get("rgb").split(","))
        table[(r << 16) | (g << 8) | b] = 0.5 * (low + high)
    return table


def decode(rgba, table):
    """NDVI per pixel of an RGBA frame; NaN where the frame has no data."""
    rgba = np.asarray(rgba, np.uint8)
    key = (rgba[..., 0].astype(np.uint32) << 16) | (rgba[..., 1].astype(np.uint32) << 8) | rgba[..., 2]
    value = table[key]
    value[rgba[..., 3] < 128] = np.nan
    return value


def frame(day, table):
    url = (f"{WMS}?SERVICE=WMS&VERSION=1.3.0&REQUEST=GetMap&LAYERS={LAYER}&STYLES=&CRS=EPSG:4326"
           f"&BBOX=-90,-180,90,180&WIDTH={WIDTH}&HEIGHT={HEIGHT}&FORMAT=image/png&TRANSPARENT=TRUE&TIME={day.isoformat()}")
    return decode(Image.open(io.BytesIO(fetch(url))).convert("RGBA"), table)


def fill_months(months):
    """A place's unmeasured months take its nearest measured month (the
    calendar is a circle); places never measured stay NaN."""
    months = np.asarray(months, np.float32)
    out = months.copy()
    for m in range(12):
        holes = ~np.isfinite(out[m])
        for step in range(1, 7):
            if not holes.any():
                break
            for other in ((m - step) % 12, (m + step) % 12):
                take = holes & np.isfinite(months[other])
                out[m][take] = months[other][take]
                holes &= ~take
    return out


def encode(months):
    """Bytes of the output file: 0 = no data, 1..255 = NDVI 0..1."""
    value = 1 + np.round(np.clip(np.nan_to_num(months, nan=0.0), 0.0, 1.0) * 254)
    return np.where(np.isfinite(months), value, 0).astype(np.uint8)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR")
                or Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "earth-native")
    parser.add_argument("--out", type=Path, default=data / "climate")
    parser.add_argument("--years", default="2021-2023")
    args = parser.parse_args()
    first, last = (int(y) for y in args.years.split("-"))
    table = colormap_table(fetch(COLORMAP).decode())
    months = np.full((12, HEIGHT, WIDTH), np.nan, np.float32)
    frames = 0
    for m in range(1, 13):
        total = np.zeros((HEIGHT, WIDTH), np.float64)
        count = np.zeros((HEIGHT, WIDTH), np.int32)
        for y in range(first, last + 1):
            try:
                value = frame(date(y, m, 1), table)
            except (OSError, ValueError) as error:
                print(f"  {y}-{m:02d}: skipped ({error})", file=sys.stderr, flush=True)
                continue
            seen = np.isfinite(value)
            total[seen] += value[seen]
            count[seen] += 1
            frames += 1
        months[m - 1] = np.where(count > 0, total / np.maximum(count, 1), np.nan)
        land = np.isfinite(months[m - 1])
        print(f"month {m:2d}: {land.mean() * 100:.0f} % of the map measured, mean NDVI {np.nanmean(months[m - 1]) if land.any() else float('nan'):.2f}", flush=True)
    # Never replace a good file with a broken one: every month needs frames.
    empty = [m + 1 for m in range(12) if not np.isfinite(months[m]).any()]
    if frames == 0 or empty:
        raise SystemExit(f"climatology incomplete ({frames} frames; months without data: {empty}); {args.out} left as it was")
    payload = encode(fill_months(months))
    args.out.mkdir(parents=True, exist_ok=True)
    tmp = args.out / "ndvi-monthly.u8.tmp"
    tmp.write_bytes(payload.tobytes())
    tmp.replace(args.out / "ndvi-monthly.u8")
    meta = {"width": WIDTH, "height": HEIGHT, "months": 12, "layout": "equirectangular, row 0 = 90N, column 0 = 180W",
            "value": "0 = no data; else 1 + round(NDVI * 254)", "source": f"NASA GIBS {LAYER}",
            "years": [first, last], "frames": frames, "built": date.today().isoformat()}
    tmp_meta = args.out / "ndvi-monthly.json.tmp"
    tmp_meta.write_text(json.dumps(meta, indent=1))
    tmp_meta.replace(args.out / "ndvi-monthly.json")
    print(f"wrote {args.out / 'ndvi-monthly.u8'} ({payload.nbytes / 1e6:.1f} MB) from {frames} frames")


if __name__ == "__main__":
    main()
```

**Verify** (in `pipeline/`): `$PY -B -c "import vegetation_climatology as v; print(v.WIDTH, v.HEIGHT, v.LAYER)"` → `1440 720 MODIS_Terra_L3_NDVI_Monthly`

### Step 2: Its tests

Create `pipeline/test_vegetation_climatology.py` with exactly this content:

```python
"""Tests for the monthly greenness builder (vegetation_climatology.py)."""
import unittest

import numpy as np

import vegetation_climatology as vc

COLORMAP = """<ColorMaps><ColorMap><Entries>
<ColorMapEntry rgb="0,26,105" transparent="true" sourceValue="[-3000,-2000)" value="[-0.3,-0.2)" nodata="true" ref="0"/>
<ColorMapEntry rgb="225,225,225" transparent="true" sourceValue="[-2000,-999)" value="[-0.2000,-0.0999)" ref="1"/>
<ColorMapEntry rgb="200,180,120" transparent="false" sourceValue="[1000,2000)" value="[0.1,0.2)" ref="2"/>
<ColorMapEntry rgb="67,141,0" transparent="false" sourceValue="[5000,7000)" value="[0.5,0.7)" ref="3"/>
</Entries></ColorMap></ColorMaps>"""


class VegetationClimatology(unittest.TestCase):
    def test_colours_decode_to_the_middle_of_their_range(self):
        table = vc.colormap_table(COLORMAP)
        self.assertAlmostEqual(float(table[(200 << 16) | (180 << 8) | 120]), 0.15, places=6)
        self.assertAlmostEqual(float(table[(67 << 16) | (141 << 8) | 0]), 0.6, places=6)
        self.assertTrue(np.isnan(table[(0 << 16) | (26 << 8) | 105]))        # no-data colour
        self.assertTrue(np.isnan(table[(225 << 16) | (225 << 8) | 225]))     # transparent colour
        self.assertTrue(np.isnan(table[0]))                                  # a colour the map lacks
        self.assertEqual(int(np.isfinite(table).sum()), 2)

    def test_a_frame_decodes_and_transparent_pixels_are_no_data(self):
        table = vc.colormap_table(COLORMAP)
        rgba = np.array([[[67, 141, 0, 255], [67, 141, 0, 0], [200, 180, 120, 255], [1, 2, 3, 255]]], np.uint8)
        value = vc.decode(rgba, table)
        self.assertAlmostEqual(float(value[0, 0]), 0.6, places=6)
        self.assertTrue(np.isnan(value[0, 1]))
        self.assertAlmostEqual(float(value[0, 2]), 0.15, places=6)
        self.assertTrue(np.isnan(value[0, 3]))

    def test_unmeasured_months_take_the_nearest_measured_one(self):
        months = np.full((12, 1, 3), np.nan, np.float32)
        months[5, 0, 0] = 0.8                      # only June measured: every month takes it
        months[3, 0, 1], months[9, 0, 1] = 0.2, 0.6   # April and October
        filled = vc.fill_months(months)
        np.testing.assert_allclose(filled[:, 0, 0], 0.8)
        self.assertAlmostEqual(float(filled[4, 0, 1]), 0.2)     # May: April is nearer
        self.assertAlmostEqual(float(filled[8, 0, 1]), 0.6)     # September: October is nearer
        self.assertAlmostEqual(float(filled[0, 0, 1]), 0.6)     # January: October (3 back) before April (3 on)
        self.assertTrue(np.isnan(filled[:, 0, 2]).all())        # never measured: stays empty
        self.assertTrue(np.isnan(months[0, 0, 0]))              # the input is not modified

    def test_bytes_keep_zero_for_no_data(self):
        months = np.array([[[np.nan, 0.0, 0.5, 1.0, -0.1, 1.7]]], np.float32)
        self.assertEqual(vc.encode(months)[0, 0].tolist(), [0, 1, 128, 255, 1, 255])
        self.assertEqual(vc.encode(months).dtype, np.uint8)


if __name__ == "__main__":
    unittest.main()
```

**Verify** (in `pipeline/`): `$PY -B -m unittest test_vegetation_climatology` → `Ran 4 tests` … `OK`

### Step 3: One real build, into a scratch folder

```sh
cd pipeline && out=$(mktemp -d) && $PY -B vegetation_climatology.py --out "$out" --years 2023-2023 && ls -l "$out" && \
$PY -B - "$out" <<'PYEOF'
import json, sys
import numpy as np
out = sys.argv[1]
meta = json.load(open(f"{out}/ndvi-monthly.json"))
data = np.fromfile(f"{out}/ndvi-monthly.u8", np.uint8).reshape(12, meta["height"], meta["width"])
at = lambda month, lat, lon: (int(data[month - 1, int((90 - lat) * 4), int((lon + 180) * 4)]) - 1) / 254
print("land share", round(float((data[6] > 0).mean()), 2))
print("Germany Jan %.2f Jul %.2f" % (at(1, 51, 10), at(7, 51, 10)))
print("Sahara Jul %.2f" % at(7, 23, 10), "ocean byte", int(data[6, 360, 600]))
PYEOF
```

It downloads the colour map and 12 images (about 10 MB) and takes a minute
or two.

**Verify**: the builder's last line is `wrote …/ndvi-monthly.u8 (12.4 MB) from 12 frames`;
the file is 12 441 600 bytes; the check prints `land share` between 0.20 and
0.32, Germany greener in July than in January (about 0.57 and 0.72 in
2023), `Sahara Jul` below 0.15 and `ocean byte 0`.

Delete the scratch folder afterwards (`rm -r "$out"` with the path printed by `mktemp`).

### Step 4: Run the tests with the others

If `.github/workflows/ci.yml` has a pipeline test line that already names
more than one module (plan 002 landed), append ` test_vegetation_climatology`
to it, and do the same in `tools/check` if it exists and lists the modules.
If the CI line still names only `test_data_pipeline`, leave it and say so in
your report.

## Test plan

Four tests (code given): colours decode to the middle of their range and
no-data colours to nothing; a frame decodes, transparent pixels are no data;
unmeasured months take the nearest measured month and the input is left
alone; the output bytes keep 0 for no data. Step 3 is the end-to-end check
against the live service.

## Done criteria

- [ ] In `pipeline/`: `$PY -B -m unittest test_vegetation_climatology` reports `Ran 4 tests` and `OK`
- [ ] Step 3 printed the expected last line and plausible values (quote them in your report)
- [ ] `test -x pipeline/vegetation_climatology.py`
- [ ] `ls ~/.local/share/earth-native/climate/` shows no `ndvi-monthly.*` written by you
- [ ] `git status --short` lists only in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- The colour map URL or the layer no longer answers (HTTP 404 on either):
  NASA renamed them. Report the status and stop; do not guess a new name.
- Step 3 gives values that contradict the samples in "Current state" (for
  example the Sahara above 0.3 or Germany browner in July): the decoding is
  wrong for this layer version.
- The download in Step 3 would exceed 100 MB (the images are about 1 MB each).

## Maintenance notes

- To install the result the maintainer runs
  `pipeline/vegetation_climatology.py` without `--out` (it writes
  `~/.local/share/earth-native/climate/ndvi-monthly.u8`, 12.4 MB, from 36
  frames for 2021-2023).
- For the maintainer's renderer work: greenness changes should move the
  ground's colour only at coarse scale and only on land (byte 0 means "no
  data": leave the pixel as it is). The sharp map's own season is unknown
  per place; comparing each place's colour with its greenest and brownest
  months is one way to find it. Snow stays with the live snow layer.
- The index saturates over dense forest and is noisy over deserts; three
  years of monthly means are smooth enough for a tint, not for analysis.

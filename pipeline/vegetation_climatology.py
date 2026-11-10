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

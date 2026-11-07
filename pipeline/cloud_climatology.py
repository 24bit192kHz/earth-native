#!/usr/bin/env python3
"""Typical cloud cover for every month: the renderer's clouds for a date far
from now (time travel), where no observation is shown.

Built once from NASA GIBS MODIS Terra daily cloud fraction (day pass, the
night pass where the day has none, e.g. polar night): a few days of each
month over several years, averaged. Output, about 3 MB, in
<data>/climate/:

  clouds-monthly.u8  12 x 360 x 720 bytes, month-major, equirectangular
                     (row 0 = 90N, column 0 = 180W), cover * 255
  clouds-monthly.json  its size and provenance

The downloads go to a temporary directory and are deleted afterwards:
nothing per day is kept.

Usage: cloud_climatology.py [--out DIR] [--years 2021-2023] [--days 1,8,15,22]
"""
import argparse
import io
import json
import os
import sys
import tempfile
import time
import warnings
import xml.etree.ElementTree as ET
from datetime import date
from pathlib import Path
from urllib.request import Request, urlopen

import numpy as np
from PIL import Image

WMS = "https://gibs.earthdata.nasa.gov/wms/epsg4326/best/wms.cgi"
COLORMAP = "https://gibs.earthdata.nasa.gov/colormaps/v1.3/MODIS_Cloud_Fraction.xml"
LAYERS = ("MODIS_Terra_Cloud_Fraction_Day", "MODIS_Terra_Cloud_Fraction_Night")
WIDTH, HEIGHT = 720, 360
USER_AGENT = "earth-native-climatology/1 (+https://github.com/)"


def fetch(url, tries=4):
    for attempt in range(tries):
        try:
            with urlopen(Request(url, headers={"User-Agent": USER_AGENT}), timeout=60) as response:
                return response.read()
        except OSError as error:
            if attempt == tries - 1:
                raise
            print(f"  retry after {error}", file=sys.stderr, flush=True)
            time.sleep(2 + 3 * attempt)


def colormap_lookup():
    """RGB -> cloud fraction 0..1 (the layer's 101 colours); unknown -> nodata."""
    root = ET.fromstring(fetch(COLORMAP))
    table = np.full(1 << 24, np.nan, np.float32)
    for entry in root.iter("ColorMapEntry"):
        if entry.get("nodata") == "true" or entry.get("transparent") == "true":
            continue
        r, g, b = (int(v) for v in entry.get("rgb").split(","))
        table[(r << 16) | (g << 8) | b] = float(entry.get("value")) / 100.0
    return table


def frame(layer, day, table):
    url = (f"{WMS}?SERVICE=WMS&VERSION=1.3.0&REQUEST=GetMap&LAYERS={layer}&STYLES=&CRS=EPSG:4326"
           f"&BBOX=-90,-180,90,180&WIDTH={WIDTH}&HEIGHT={HEIGHT}&FORMAT=image/png&TRANSPARENT=TRUE&TIME={day.isoformat()}")
    image = Image.open(io.BytesIO(fetch(url))).convert("RGBA")
    rgba = np.asarray(image, np.uint8)
    key = (rgba[..., 0].astype(np.uint32) << 16) | (rgba[..., 1].astype(np.uint32) << 8) | rgba[..., 2]
    value = table[key]
    value[rgba[..., 3] < 128] = np.nan
    return value


def fill_gaps(month):
    """Pixels no pass ever saw (rare): the mean of their latitude row."""
    out = month.copy()
    if not np.isfinite(month).any():
        return month
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", RuntimeWarning)
        rows = np.nanmean(month, axis=1)
        rows = np.where(np.isfinite(rows), rows, np.nanmean(rows))
    holes = ~np.isfinite(out)
    out[holes] = np.broadcast_to(rows[:, None], out.shape)[holes]
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR",
                Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")) / "earth-native"))
    parser.add_argument("--out", type=Path, default=data / "climate")
    parser.add_argument("--years", default="2021-2023")
    parser.add_argument("--days", default="1,8,15,22")
    args = parser.parse_args()
    first, last = (int(y) for y in args.years.split("-"))
    days = [int(d) for d in args.days.split(",")]
    table = colormap_lookup()
    months = np.zeros((12, HEIGHT, WIDTH), np.float32)
    samples = 0
    with tempfile.TemporaryDirectory(prefix="earth-native-climate-"):
        for m in range(1, 13):
            day_sum = np.zeros((HEIGHT, WIDTH), np.float64)
            day_n = np.zeros((HEIGHT, WIDTH), np.int32)
            night_sum = np.zeros_like(day_sum)
            night_n = np.zeros_like(day_n)
            for y in range(first, last + 1):
                for d in days:
                    when = date(y, m, d)
                    for layer, total, count in ((LAYERS[0], day_sum, day_n), (LAYERS[1], night_sum, night_n)):
                        try:
                            value = frame(layer, when, table)
                        except OSError as error:
                            print(f"  {layer} {when}: skipped ({error})", file=sys.stderr, flush=True)
                            continue
                        seen = np.isfinite(value)
                        total[seen] += value[seen]
                        count[seen] += 1
                        samples += 1
            # The day pass where it has samples, else the night pass.
            day = np.where(day_n > 0, day_sum / np.maximum(day_n, 1), np.nan)
            night = np.where(night_n > 0, night_sum / np.maximum(night_n, 1), np.nan)
            months[m - 1] = fill_gaps(np.where(np.isfinite(day), day, night))
            with warnings.catch_warnings():
                warnings.simplefilter("ignore", RuntimeWarning)
                mean = np.nanmean(months[m - 1])
            print(f"month {m:2d}: mean cover {mean:.2f}, "
                  f"day pixels {np.mean(day_n > 0) * 100:.0f} %", flush=True)
    # A month no frame reached (an instrument outage): its neighbours' mean.
    for m in range(12):
        if not np.isfinite(months[m]).any():
            with warnings.catch_warnings():
                warnings.simplefilter("ignore", RuntimeWarning)
                months[m] = np.nanmean(np.stack([months[(m - 1) % 12], months[(m + 1) % 12]]), axis=0)
    # Never replace a good climatology with a broken one (network down,
    # archive moved): every month must be complete.
    empty = [m + 1 for m in range(12) if not np.isfinite(months[m]).all()]
    if samples == 0 or empty:
        raise SystemExit(f"climatology incomplete ({samples} frames; months without data: {empty}); "
                         f"{args.out} left as it was")
    args.out.mkdir(parents=True, exist_ok=True)
    payload = np.round(np.clip(months, 0.0, 1.0) * 255).astype(np.uint8)
    tmp = args.out / "clouds-monthly.u8.tmp"
    tmp.write_bytes(payload.tobytes())
    tmp.replace(args.out / "clouds-monthly.u8")
    meta = {"width": WIDTH, "height": HEIGHT, "months": 12, "layout": "equirectangular, row 0 = 90N, column 0 = 180W",
            "value": "cloud fraction * 255", "source": "NASA GIBS MODIS Terra cloud fraction (day; night where the day has none)",
            "years": [first, last], "days_of_month": days, "frames": samples, "built": date.today().isoformat()}
    tmp_meta = args.out / "clouds-monthly.json.tmp"
    tmp_meta.write_text(json.dumps(meta, indent=1))
    tmp_meta.replace(args.out / "clouds-monthly.json")
    print(f"wrote {args.out / 'clouds-monthly.u8'} ({payload.nbytes / 1e6:.1f} MB) from {samples} frames")


if __name__ == "__main__":
    main()

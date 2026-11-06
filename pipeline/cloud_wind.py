"""Cloud motion: the observed cover moved on by GFS wind at its cloud tops.

The live cover is an observation that is 50-110 minutes old while the
wallpaper draws it (GMGSI posts ~40 minutes late; the job runs every 30
minutes and each generation is shown until the next). Over a storm track
the clouds have moved on: the running wallpaper's frame of 2026-11-06 08:20
UTC matched MTG-I1's image of its data hour (07:00, high-passed correlation
0.58) but not the one 70 minutes later (0.10).

The weather job therefore writes the cloud textures as they should stand
in the middle of the 30 minutes they will be shown (LEAD_SECONDS after the
job): cover, cloud properties, the observed structure and the storms that
steer the lightning are all carried along the same wind (semi-Lagrangian,
one backward step; bilinear, the structure by nearest texel). The residual age error is then +-15
minutes instead of 50-110. It costs the renderer nothing: a per-pixel
advection in the Earth shader (one wind fetch per pixel, measured
2026-11-06) cost 1.5 % of the Earth pass in an ISS view and 4 % in the
globe view, against the project's flat-cost rule.

The wind is the GFS forecast nearest the observation (f000-f009 of the
cycle in use) at 850, 700, 500 and 300 hPa, interpolated in height to each
cell's cloud top (clouds-props R). Over the western Atlantic on 2026-09-28
this doubled the cover's high-passed correlation with GOES-19 85 minutes
later (0.12 -> 0.24) and 145 minutes later (0.06 -> 0.11); the 850 hPa
wind alone did as well, upper levels alone worse.

The wind is smoothed over ~100 km, weighted by cloud cover, so a cloud moves
as a body with the cloud around it: taken cell by cell, clear cells (whose
"top" is the low default) and cloudy ones moved apart and tore the field at
cloud edges. Motion is capped at MAX_SECONDS: at 3 hours fronts drawn out
by the wind's shear read as streaks.
"""
from datetime import timedelta, timezone
import math
import time
from urllib.error import HTTPError

import numpy as np

LEVELS = (("850 mb", 1.5), ("700 mb", 3.0), ("500 mb", 5.6), ("300 mb", 9.2))   # nominal heights, km
LEAD_SECONDS = 15 * 60           # half the job's 30-minute period
MAX_SECONDS = 2 * 3600
FETCH_BUDGET_SECONDS = 120.0     # all nine requests; normally ~5 s
EARTH_RADIUS_M = 6.371e6


def _fetch(download, url, deadline, tries=4, **kwargs):
    """`download` with retries: the GFS bucket resets connections often
    (2026-11-06: "Connection reset by peer" on one of the nine requests).
    An HTTP error below 500 (a file not posted yet) fails at once, and no
    retry starts past `deadline` (time.monotonic()), so a degraded server
    costs the job at most ~FETCH_BUDGET_SECONDS plus one request."""
    for attempt in range(tries):
        if time.monotonic() > deadline:
            raise TimeoutError("GFS wind download over its time budget")
        try:
            return download(url, **kwargs)
        except HTTPError as error:
            if error.code < 500 or attempt == tries - 1:
                raise
        except OSError:
            if attempt == tries - 1:
                raise
        time.sleep(min(2.0 * 2 ** attempt, max(deadline - time.monotonic(), 0.0)))


def _fields(cycle, when, download, decode_grib):
    """u, v (m/s) per level on the 0.25 degree grid, from the 3-hourly
    forecast of `cycle` nearest `when`."""
    hours = max(0, min(9, int(round((when - cycle).total_seconds() / 10800.0)) * 3))
    valid = cycle + timedelta(hours=hours)
    base = (f"https://noaa-gfs-bdp-pds.s3.amazonaws.com/gfs.{cycle:%Y%m%d}/{cycle:%H}/atmos/"
            f"gfs.t{cycle:%H}z.pgrb2.0p25.f{hours:03d}")
    deadline = time.monotonic() + FETCH_BUDGET_SECONDS
    rows = [line.split(":") for line in _fetch(download, base + ".idx", deadline, limit=400_000).decode().splitlines() if line]
    want = {(var, level) for level, _ in LEVELS for var in ("UGRD", "VGRD")}
    spans = {}
    for row, following in zip(rows, rows[1:]):
        key = tuple(row[3:5])
        if key in want:
            spans[key] = (int(row[1]), int(following[1]) - 1)
    if len(spans) != len(want):
        raise ValueError("GFS file is missing a wind level")
    out = {key: decode_grib(_fetch(download, base, deadline, limit=10_000_000, byte_range=span), valid) for key, span in spans.items()}
    return out, valid


def _smooth(field, weight, sigma):
    """Weighted Gaussian blur, periodic in longitude."""
    r = int(3 * sigma)
    if r < 1:
        return field
    kernel = np.exp(-0.5 * (np.arange(-r, r + 1) / sigma) ** 2)
    kernel /= kernel.sum()
    def blur(x):
        x = np.concatenate([x[:, -r:], x, x[:, :r]], axis=1)
        x = np.apply_along_axis(lambda row: np.convolve(row, kernel, "valid"), 1, x)
        return np.apply_along_axis(lambda col: np.convolve(col, kernel, "same"), 0, x)
    return blur(field * weight) / np.maximum(blur(weight), 1e-6)


def build(cycle, when, top_km, download, decode_grib, cover=None):
    """(u east, v north in m/s on top_km's grid, valid time) or raises.
    `cover` (top_km's shape, 0-1) weights the smoothing; without it every
    cell counts alike."""
    cycle = cycle.astimezone(timezone.utc)
    fields, valid = _fields(cycle, when.astimezone(timezone.utc), download, decode_grib)
    height, width = top_km.shape
    rows = (np.arange(height) * 720 // height)
    cols = (np.arange(width) * 1440 // width)
    u = [fields[("UGRD", level)][rows][:, cols] for level, _ in LEVELS]
    v = [fields[("VGRD", level)][rows][:, cols] for level, _ in LEVELS]
    heights = np.array([h for _, h in LEVELS], np.float32)
    top = np.clip(top_km, heights[0], heights[-1])
    upper = np.clip(np.searchsorted(heights, top, side="right"), 1, len(heights) - 1)
    lower = upper - 1
    w = ((top - heights[lower]) / (heights[upper] - heights[lower])).astype(np.float32)
    def at_top(stack):
        stack = np.stack(stack, axis=0).astype(np.float32)
        lo = np.take_along_axis(stack, lower[None], 0)[0]
        hi = np.take_along_axis(stack, upper[None], 0)[0]
        return lo * (1 - w) + hi * w
    ue, vn = at_top(u), at_top(v)
    weight = np.maximum(np.asarray(cover, np.float32), 0.05) if cover is not None else np.ones_like(ue)
    sigma = 5.0 * width / 2048.0          # ~100 km
    return _smooth(ue, weight, sigma).astype(np.float32), _smooth(vn, weight, sigma).astype(np.float32), valid


def seconds_to_carry(observed_unix, job_unix):
    """How far to move a cover observed at `observed_unix` by a job
    running at `job_unix`: to the middle of the period it is shown."""
    return float(min(max(job_unix + LEAD_SECONDS - observed_unix, 0.0), MAX_SECONDS))


def warp(field, u, v, seconds, linear=True):
    """`field` (equirectangular, north up, any resolution; extra trailing
    axes move along) as it stands `seconds` later, carried by the wind
    (u east, v north, m/s on any equirectangular grid, sampled bilinearly).
    Each texel takes the value upwind, interpolated bilinearly (`linear`:
    continuous fields; on 2026-09-28 it kept the cover's sub-texel motion,
    high-passed correlation with GOES 0.224 against 0.209 for the nearest
    texel at equal blur), or the nearest texel (fields where 0 means "no
    data" and must not blend). Longitude wraps, latitude clamps."""
    if seconds <= 0.0:
        return field
    height, width = field.shape[:2]
    wh, ww = u.shape
    block = max(16, (1 << 21) // width)        # rows per step: ~2 M texels of temporaries
    out = np.empty_like(field)
    cols = np.arange(width, dtype=np.float32)
    # Wind grid coordinates of every field column (periodic in longitude).
    wx = (cols + 0.5) * ww / width - 0.5
    wx0 = np.floor(wx).astype(np.int64)
    wfx = (wx - wx0).astype(np.float32)
    wx0 %= ww
    wx1 = (wx0 + 1) % ww
    for start in range(0, height, block):
        rows = np.arange(start, min(start + block, height), dtype=np.float32)
        wy = np.clip((rows + 0.5) * wh / height - 0.5, 0, wh - 1)
        wy0 = np.floor(wy).astype(np.int64)
        wfy = (wy - wy0).astype(np.float32)[:, None]
        wy1 = np.minimum(wy0 + 1, wh - 1)
        def sample(grid):
            top = grid[wy0][:, wx0] * (1 - wfx) + grid[wy0][:, wx1] * wfx
            bottom = grid[wy1][:, wx0] * (1 - wfx) + grid[wy1][:, wx1] * wfx
            return top * (1 - wfy) + bottom * wfy
        lat = math.pi * (0.5 - (rows + 0.5) / height)
        # Capped poleward of 87 degrees, where one step along a noisy polar
        # wind would turn the cover by tens of degrees of longitude (the
        # cover there is GFS fill: the mosaic ends at 72.7 degrees).
        cos_lat = np.maximum(np.cos(lat), 0.05)[:, None]
        east = sample(u) * seconds / (2 * math.pi * EARTH_RADIUS_M * cos_lat) * width       # texels
        north = sample(v) * seconds / (math.pi * EARTH_RADIUS_M) * height
        src_x = cols[None, :] - east
        src_y = np.clip(rows[:, None] + north, 0, height - 1)
        if not linear:
            out[start:start + len(rows)] = field[np.round(src_y).astype(np.int64),
                                                 np.round(src_x).astype(np.int64) % width]
            continue
        x0 = np.floor(src_x).astype(np.int64)
        y0 = np.floor(src_y).astype(np.int64)
        fx, fy = src_x - x0, src_y - y0
        x0 %= width
        x1, y1 = (x0 + 1) % width, np.minimum(y0 + 1, height - 1)
        if field.ndim == 3:
            fx, fy = fx[..., None], fy[..., None]
        value = ((field[y0, x0] * (1 - fx) + field[y0, x1] * fx) * (1 - fy)
                 + (field[y1, x0] * (1 - fx) + field[y1, x1] * fx) * fy)
        if np.issubdtype(field.dtype, np.integer):
            info = np.iinfo(field.dtype)
            value = np.clip(np.round(value), info.min, info.max)
        out[start:start + len(rows)] = value
    return out

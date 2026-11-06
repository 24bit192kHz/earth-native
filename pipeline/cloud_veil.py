"""Thin cloud the opaque cover leaves out: optical depth from GOES L2.

The live cover is a fraction of opaque cloud, retrieved from how much
brighter than clear ground a ~8 km pixel is. A thin cirrus veil (optical
depth ~0.3-3) brightens the sea by only a few hundredths, under the cover
retrieval's floor, so it came out clear or as a few opaque specks. ISS
photographs show such veils over much of the sea: at the registered pixels
of ISS075-E-200251, 18 % of the view was thin cloud, 75 % of it flagged
cloudy by GOES-19's clear-sky mask at a median optical depth of 1.0, where
the cover read 0.24 on average and 0 in 38 % of them.

Here the hour's GOES-19 and GOES-18 cloud optical depth (ABI-L2-CODF, 640 nm,
4 km, daytime algorithm; NOAA open data on AWS, ~7 MB a full disk) is
regridded to the cloud-properties grid (2048x1024): the mean optical depth of
the thin pixels (tau < 4) in each cell, thick pixels counted as 0 because
the opaque cover already draws them. Each cell takes the satellite that sees
it most squarely. Only pixels with the Sun at least 6 degrees up at the scan
count: CODF also carries a night retrieval (58 % of the night disk in a
06Z scan), which is not what an observer sees as a veil. Elsewhere
(Himawari's and Meteosat's disks, night, the poles) the veil is 0 and the
renderer draws what it drew before.

The renderer reads it from the alpha of `clouds-props`, stored as
255 * (1 - tau / 4) so that properties written before this existed (alpha
255) read as no veil.
"""
import io
import math
import time
from datetime import datetime, timedelta, timezone
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import numpy as np

SATELLITES = (("GOES-19", "noaa-goes19", -75.2), ("GOES-18", "noaa-goes18", -137.2))
TAU_MAX = 4.0
MAX_CENTRAL_DEG = 66.0
MIN_SUN_COS = math.sin(math.radians(6.0))


def _get(url, limit=40_000_000, timeout=60, tries=4):
    """S3 resets connections now and then: retry with a short backoff (but
    not an HTTP 4xx, which will not change)."""
    for attempt in range(tries):
        try:
            with urlopen(Request(url, headers={"User-Agent": "earth-native-weather/1.0"}), timeout=timeout) as response:
                data = response.read(limit + 1)
            break
        except HTTPError as error:
            if error.code < 500 or attempt == tries - 1:
                raise
            time.sleep(2 + 3 * attempt)
        except OSError:
            if attempt == tries - 1:
                raise
            time.sleep(2 + 3 * attempt)
    if len(data) > limit:
        raise ValueError("download exceeds size limit")
    return data


def _scan_key(bucket, when):
    """The CODF full-disk scan that starts closest before `when`, from this
    hour's listing or the one before."""
    keys = []
    for back in (0, 1):
        hour = when - timedelta(hours=back)
        prefix = f"ABI-L2-CODF/{hour:%Y}/{hour.timetuple().tm_yday:03d}/{hour:%H}/"
        listing = _get(f"https://{bucket}.s3.amazonaws.com/?list-type=2&prefix={prefix}", limit=2_000_000).decode()
        for key in listing.split("<Key>")[1:]:
            key = key.split("</Key>")[0]
            stamp = key.split("_s")[-1][:13]          # YYYYDDDHHMMSS
            try:
                start = datetime.strptime(stamp, "%Y%j%H%M%S").replace(tzinfo=timezone.utc)
            except ValueError:
                continue
            if start <= when + timedelta(minutes=5):
                keys.append((start, key))
        if keys:
            break
    if not keys:
        return None, None
    start, key = max(keys)
    return key, start


def fixed_grid_latlon(x, y, origin_lon, a=6378137.0, b=6356752.31414, height=35786023.0):
    """GOES-R ABI fixed grid (scan angles, radians) to geodetic lat/lon in
    degrees; NaN off the disk (GOES-R PUG volume 4, 4.2.8)."""
    H = height + a
    xx, yy = np.meshgrid(x, y)
    sx_, cx_, sy_, cy_ = np.sin(xx), np.cos(xx), np.sin(yy), np.cos(yy)
    qa = sx_ ** 2 + cx_ ** 2 * (cy_ ** 2 + (a * a) / (b * b) * sy_ ** 2)
    qb = -2.0 * H * cx_ * cy_
    qc = H * H - a * a
    disc = qb * qb - 4.0 * qa * qc
    with np.errstate(invalid="ignore"):
        rs = (-qb - np.sqrt(disc)) / (2.0 * qa)
        sx = rs * cx_ * cy_
        sy = -rs * sx_
        sz = rs * cx_ * sy_
        lat = np.degrees(np.arctan((a * a) / (b * b) * sz / np.sqrt((H - sx) ** 2 + sy ** 2)))
        lon = origin_lon - np.degrees(np.arctan(sy / (H - sx)))
    off = ~(disc > 0)
    lat[off] = np.nan
    lon[off] = np.nan
    return lat.astype(np.float32), lon.astype(np.float32)


def _read(payload):
    import h5py
    with h5py.File(io.BytesIO(payload), "r") as f:
        def coord(name):
            v = f[name]
            return v[:].astype(np.float64) * float(v.attrs["scale_factor"][0]) + float(v.attrs["add_offset"][0])
        x, y = coord("x"), coord("y")
        v = f["COD"]
        raw = v[:]
        offset = float(v.attrs["add_offset"][0]) if "add_offset" in v.attrs else 0.0
        cod = np.where(raw == 65535, np.nan, raw * float(v.attrs["scale_factor"][0]) + offset).astype(np.float32)
        origin = float(f["goes_imager_projection"].attrs["longitude_of_projection_origin"][0])
    return x, y, cod, origin


def _sun_cos(when, lat, lon):
    """Cosine of the solar zenith angle (NOAA's low-precision solar position,
    ~0.1 degree), for the daylight gate."""
    day = when.timetuple().tm_yday
    hours = when.hour + when.minute / 60 + when.second / 3600
    g = 2 * math.pi / 365 * (day - 1 + (hours - 12) / 24)
    decl = (0.006918 - 0.399912 * math.cos(g) + 0.070257 * math.sin(g) - 0.006758 * math.cos(2 * g)
            + 0.000907 * math.sin(2 * g) - 0.002697 * math.cos(3 * g) + 0.00148 * math.sin(3 * g))
    eqt = 229.18 * (0.000075 + 0.001868 * math.cos(g) - 0.032077 * math.sin(g) - 0.014615 * math.cos(2 * g)
                    - 0.040849 * math.sin(2 * g))
    hour_angle = np.radians((hours * 60 + eqt + 4 * lon) / 4 - 180)
    phi = np.radians(lat)
    return np.sin(phi) * math.sin(decl) + np.cos(phi) * math.cos(decl) * np.cos(hour_angle)


def build(when, size, log=print, with_mask=False):
    """(veil tau / TAU_MAX on the `size` (width, height) grid, share of the
    map covered by a satellite's daytime retrieval[, when `with_mask` the
    cosine of the central angle to the satellite each cell was taken from,
    -1 where none retrieved])."""
    width, height = size
    when = when.astimezone(timezone.utc)
    best_cos = np.full((height, width), -1.0)
    veil = np.zeros((height, width), np.float32)
    used = []
    for name, bucket, sub_lon in SATELLITES:
        try:
            key, start = _scan_key(bucket, when)
            if key is None:
                log(f"cloud veil: {name} has no CODF scan before {when:%Y-%m-%d %H:%M}Z")
                continue
            x, y, cod, origin = _read(_get(f"https://{bucket}.s3.amazonaws.com/{key}"))
        except Exception as error:   # a satellite missing is not an error for the hour
            log(f"cloud veil: {name} unavailable ({error})")
            continue
        sat_total = np.zeros(width * height); sat_count = np.zeros(width * height)
        # In blocks of rows: the whole 4 km disk at once peaked at 1.4 GB.
        for row in range(0, len(y), 256):
            lat, lon = fixed_grid_latlon(x, y[row:row + 256], origin)
            block = cod[row:row + 256]
            with np.errstate(invalid="ignore"):
                ok = np.isfinite(lat) & np.isfinite(block)
                central = np.degrees(np.arccos(np.clip(np.cos(np.radians(lat)) * np.cos(np.radians(lon - sub_lon)), -1, 1)))
                ok &= (central < MAX_CENTRAL_DEG) & (_sun_cos(start, lat, lon) >= MIN_SUN_COS)
            if not ok.any():
                continue
            thin = np.where(block[ok] < TAU_MAX, block[ok], 0.0)
            r = np.clip(np.floor((90.0 - lat[ok]) / 180.0 * height).astype(np.int64), 0, height - 1)
            # floor, not truncation: GOES-18 sees west of 180 W (lon < -180 here)
            c = np.floor((lon[ok] + 180.0) / 360.0 * width).astype(np.int64) % width
            index = r * width + c
            sat_total += np.bincount(index, weights=thin, minlength=width * height)
            sat_count += np.bincount(index, minlength=width * height)
        sat_total = sat_total.reshape(height, width); sat_count = sat_count.reshape(height, width)
        # view cosine of each cell centre from this satellite
        clat = np.radians(90.0 - (np.arange(height) + 0.5) * 180.0 / height)[:, None]
        clon = np.radians(-180.0 + (np.arange(width) + 0.5) * 360.0 / width)[None, :]
        view = np.cos(clat) * np.cos(clon - math.radians(sub_lon))
        take = (sat_count > 0) & (view > best_cos)
        veil[take] = (sat_total[take] / sat_count[take] / TAU_MAX).astype(np.float32)
        best_cos[take] = view[take]
        used.append(f"{name} {start:%H:%M}Z")
    share = float((best_cos > -1.0).mean())
    log(f"cloud veil: {', '.join(used) or 'no satellite'}; daytime retrieval on {share:.0%} of the map, "
        f"mean thin optical depth there {float(veil[best_cos > -1].mean() * TAU_MAX) if share else 0:.2f}")
    if with_mask:
        return np.clip(veil, 0.0, 1.0), share, best_cos
    return np.clip(veil, 0.0, 1.0), share


def to_alpha(veil):
    """Props alpha: 255 * (1 - tau / TAU_MAX); 255 = no veil."""
    return np.round(255.0 * (1.0 - np.clip(veil, 0.0, 1.0))).astype(np.uint8)

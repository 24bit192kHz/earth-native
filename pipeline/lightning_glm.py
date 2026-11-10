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

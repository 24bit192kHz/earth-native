"""Today's snow on land and ice on lakes and coasts, for the renderer's
ground (binding 14, `<clouds>-snow.bgra`).

The day ground is one snow-free mosaic (Sentinel-2 cloudless 2016), so in
winter Canada, Siberia, Scandinavia and the Alps lay brown and green where
ISS photographs and DSCOVR/EPIC show white. NOAA/NESDIS IMS (Interactive
Multisensor Snow and Ice Mapping System, NSIDC G02156) maps the northern
hemisphere every day at 1 km from satellite imagery, microwave and station
reports: 0 outside, 1 open water, 2 snow-free land, 3 sea or lake ice,
4 snow-covered land, on a north polar stereographic grid (true scale 60 N,
straight-down meridian 80 W, 24576 x 24576, 1 km). Daily files post about a
day late; the newest one within three days is used and cached by day.

Output RGBA (channel order R, G, B, A; preview() writes the BGRA file), SIZE
equirectangular, north up: R = snow share of the land in each cell, G = ice
share of its water, B = 0, A = 255. The southern
hemisphere has no IMS; its ice sheets are in the ground map already.
"""
from datetime import timedelta
import gzip
import io
import math
from pathlib import Path

import numpy as np

URL = "https://noaadata.apps.nsidc.org/NOAA/G02156/GIS/1km/{year}/ims{year}{doy:03d}_1km_GIS_v1.3.tif.gz"
SIZE = (4096, 2048)
N = 24576
CELL_M = 1000.0
ORIGIN = -12288000.0
A_M, B_M = 6378137.0, 6356257.0          # the file's GeoKeys (semi-major, semi-minor)
TRUE_SCALE, LON0 = math.radians(60.0), math.radians(-80.0)
SUB = 3                                   # samples per output cell edge


def _grid(payload):
    """IMS GeoTIFF (uncompressed, one row per strip) -> uint8 (N, N) view."""
    if payload[:4] not in (b"II*\0", b"MM\0*"):
        raise ValueError("IMS file is not a TIFF")
    data = np.frombuffer(payload, np.uint8)
    # Strips are contiguous in the NSIDC files (one row each); check the
    # first strip offset rather than trusting it. Opening reads only tags.
    from PIL import Image
    Image.MAX_IMAGE_PIXELS = None
    image = Image.open(io.BytesIO(payload))
    if image.size != (N, N):
        raise ValueError(f"IMS grid {image.size}, expected {N}x{N}")
    offset = int(image.tag_v2[273][0]) if isinstance(image.tag_v2.get(273), tuple) else int(image.tag_v2[273])
    if image.tag_v2.get(259, 1) != 1 or offset + N * N > len(data):
        raise ValueError("IMS TIFF is compressed or truncated")
    return data[offset:offset + N * N].reshape(N, N)


def _xy(lat, lon):
    """North polar stereographic (ellipsoidal, Snyder 21-33) in metres."""
    e = math.sqrt(1.0 - (B_M / A_M) ** 2)
    def t(phi):
        s = np.sin(phi)
        return np.tan(math.pi / 4 - phi / 2) / ((1 - e * s) / (1 + e * s)) ** (e / 2)
    sc = math.sin(TRUE_SCALE)
    mc = math.cos(TRUE_SCALE) / math.sqrt(1 - e * e * sc * sc)
    rho = A_M * mc * t(lat) / t(np.float64(TRUE_SCALE))
    return rho * np.sin(lon - LON0), -rho * np.cos(lon - LON0)


def from_grid(grid):
    """Snow share of land (R) and ice share of water (G), SIZE, uint8 RGBA."""
    width, height = SIZE
    out = np.zeros((height, width, 4), np.uint8)
    out[..., 3] = 255
    rows = height // 2                                    # northern hemisphere
    offsets = (np.arange(SUB) + 0.5) / SUB
    lon = np.radians(-180.0 + (np.arange(width)[:, None] + offsets[None, :]) * 360.0 / width).ravel()
    for start in range(0, rows, 64):
        r = np.arange(start, min(start + 64, rows))
        lat = np.radians(90.0 - (r[:, None] + offsets[None, :]) * 180.0 / height).ravel()
        x, y = _xy(lat[:, None], lon[None, :])
        col = np.floor((x - ORIGIN) / CELL_M).astype(np.int64)
        row = np.floor((-ORIGIN - y) / CELL_M).astype(np.int64)
        inside = (col >= 0) & (col < N) & (row >= 0) & (row < N)
        v = np.zeros(x.shape, np.uint8)
        v[inside] = grid[row[inside], col[inside]]
        v = v.reshape(len(r), SUB, width, SUB)
        land = ((v == 2) | (v == 4)).sum(axis=(1, 3)); snow = (v == 4).sum(axis=(1, 3))
        water = ((v == 1) | (v == 3)).sum(axis=(1, 3)); ice = (v == 3).sum(axis=(1, 3))
        out[r, :, 0] = np.round(255 * snow / np.maximum(land, 1)).astype(np.uint8)
        out[r, :, 1] = np.round(255 * ice / np.maximum(water, 1)).astype(np.uint8)
    return out


def build(now, download, cache_dir, log=lambda message: None):
    """(RGBA uint8 (H, W, 4): R snow, G ice; the map's day as unix UTC)."""
    cache_dir = Path(cache_dir)
    last_error = None
    for back in range(1, 4):
        day = (now - timedelta(days=back)).date()
        doy = day.timetuple().tm_yday
        cached = cache_dir / f"ims-snow-{day:%Y%m%d}.npy"
        stamp = int(np.datetime64(day, "s").astype(np.int64)) + 43200
        if cached.exists():
            try:
                bgra = np.load(cached)
                if bgra.shape == (SIZE[1], SIZE[0], 4):
                    return bgra, stamp
            except (OSError, ValueError):
                pass
        try:
            payload = gzip.decompress(download(URL.format(year=day.year, doy=doy), limit=20_000_000))
            bgra = from_grid(_grid(payload))
            del payload
            cache_dir.mkdir(parents=True, exist_ok=True)
            tmp = cached.with_suffix(".tmp.npy")
            np.save(tmp, bgra); tmp.replace(cached)
            for old in cache_dir.glob("ims-snow-*.npy"):
                if old != cached and old.stat().st_mtime < cached.stat().st_mtime - 5 * 86400:
                    old.unlink(missing_ok=True)
            log(f"IMS snow {day}: snow share of land cells {bgra[..., 0].mean() / 255:.3f} (whole map)")
            return bgra, stamp
        except Exception as error:      # a missing day: try the one before
            last_error = error
    raise ValueError(f"no IMS snow map in the last three days: {last_error}")

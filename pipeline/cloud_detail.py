"""Observed sub-8 km cloud structure from 1 km geostationary imagery.

GMGSI gives the live cloud cover at ~8 km; below that the renderer drew the
cloud shapes from noise. Here the four geostationary imagers that cover the
world between them (Himawari-9, GOES-19, GOES-18 through NASA GIBS; MTG-I1
through EUMETSAT EUMETView, both public WMS, no key) are fetched for the same
hour as the GMGSI cover: the red visible band by day (1 km), the 10.3-10.5 um
window by night (2 km GIBS, 1 km MTG). Each 2.4 km texel takes the satellite
that sees it most squarely.

The result is not a second cloud mask: it is the imagery's local structure,
standardised over ~7 km (mean 0.5, sd 0.15, as the renderer's noise
channels), so the renderer's cut at the observed cover's quantile keeps the
cover of each ~8 km cell and puts the cloud where the imagery is brightest
(by day) or coldest (by night): the real shapes of cells, streets and edges
down to ~2.4 km. 0 marks texels with no imagery (the poles, twilight gaps,
a satellite that was not available); the renderer keeps its noise there.

16384x8192 BC4 with its mips, ~85 MiB of VRAM.
"""
import concurrent.futures as cf
import io
import math
import time
from datetime import timedelta, timezone
from urllib.parse import urlencode
from urllib.request import Request, urlopen

import numpy as np
from PIL import Image

import bcn

WIDTH, HEIGHT = 16384, 8192
DEG = 360.0 / WIDTH
TILE = 1024                      # pixels per request (22.5 degrees)
MAX_CENTRAL_DEG = 66.0           # view zenith ~76 degrees at the edge
LAT_LIMIT = 72.0
GIBS = "https://gibs.earthdata.nasa.gov/wms/epsg4326/best/wms.cgi"
EUMETVIEW = "https://view.eumetsat.int/geoserver/ows"
# name, sub-satellite longitude, server, visible layer, infrared layer
SATELLITES = (
    ("Himawari-9", 140.7, GIBS, "Himawari_AHI_Band3_Red_Visible_1km", "Himawari_AHI_Band13_Clean_Infrared"),
    ("GOES-19", -75.2, GIBS, "GOES-East_ABI_Band2_Red_Visible_1km", "GOES-East_ABI_Band13_Clean_Infrared"),
    ("GOES-18", -137.2, GIBS, "GOES-West_ABI_Band2_Red_Visible_1km", "GOES-West_ABI_Band13_Clean_Infrared"),
    ("MTG-I1", 0.0, EUMETVIEW, "mtg_fd:vis06_hrfi", "mtg_fd:ir105_hrfi"),
    # Meteosat-9 over the Indian Ocean closes the 66-75 E gap between
    # MTG and Himawari (3 km, used only where it sees most squarely).
    ("Meteosat-9", 45.5, EUMETVIEW, "msg_iodc:vis006", "msg_iodc:ir108"),
)
# Visible imagery is used where the Sun is this high or more; infrared
# below; between them the infrared (it has no terminator).
DAY_MU = math.sin(math.radians(12.0))
STANDARDISE_PX = 3               # ~7 km box (two passes ~ Gaussian)
FLOOR_DN = 3.0                   # flat areas: no structure amplified from noise


def _get(url, timeout=40, tries=3):
    for attempt in range(tries):
        try:
            with urlopen(Request(url, headers={"User-Agent": "earth-native-weather/1.0"}), timeout=timeout) as response:
                return response.headers.get("Content-Type", ""), response.read(40_000_000)
        except Exception:
            if attempt == tries - 1:
                return "", b""
            time.sleep(2 + 3 * attempt)


def _getmap(server, layer, when, lat0, lon0, lat1, lon1, width, height):
    query = {"SERVICE": "WMS", "REQUEST": "GetMap", "VERSION": "1.3.0", "LAYERS": layer, "STYLES": "",
             "CRS": "EPSG:4326", "BBOX": f"{lat0},{lon0},{lat1},{lon1}", "WIDTH": width, "HEIGHT": height,
             "FORMAT": "image/jpeg", "TIME": when.strftime("%Y-%m-%dT%H:%M:%SZ")}
    kind, payload = _get(f"{server}?{urlencode(query)}")
    if not kind.startswith("image/") or len(payload) < 1000:
        return None
    try:
        rgb = np.asarray(Image.open(io.BytesIO(payload)).convert("RGB"), dtype=np.int16)
    except Exception:
        return None
    # GIBS draws the infrared window with an enhanced table: grey (cold =
    # bright) down to ~-30 C, colours for colder tops. Every coloured texel is
    # colder than the grey scale, so it reads as the brightest.
    grey = (rgb.sum(axis=2) // 3).astype(np.uint8)
    coloured = (rgb.max(axis=2) - rgb.min(axis=2)) > 40
    grey[coloured] = 255
    return grey


def _available(server, layer, when, sub_lon, visible=False):
    """Whether the layer has an image at `when` (a small probe with real
    structure, not a blank answer). A visible band is probed where its disk
    is most sunlit: at the sub-satellite point a dawn disk is still dark,
    and Himawari's visible band was skipped at 21Z while its eastern half
    was in daylight (the West Pacific then had only noise)."""
    lat, lon = 0.0, sub_lon
    if visible:
        best = -2.0
        for la in (-40.0, -20.0, 0.0, 20.0, 40.0):
            for dl in (-50.0, -25.0, 0.0, 25.0, 50.0):
                mu = float(_mu_sun(when, np.array(la), np.array(sub_lon + dl)))
                if mu > best:
                    best, lat, lon = mu, la, sub_lon + dl
        if best < DAY_MU:
            return False
    lon = (lon + 180.0) % 360.0 - 180.0
    probe = _getmap(server, layer, when, lat - 10, lon - 10, lat + 10, lon + 10, 64, 64)
    return probe is not None and probe.std() > 2.0


def _mu_sun(when, lat, lon):
    """Cosine of the solar zenith (NOAA low-precision formulae)."""
    day = when.timetuple().tm_yday
    hours = when.hour + when.minute / 60 + when.second / 3600
    gamma = 2 * math.pi / 365 * (day - 1 + (hours - 12) / 24)
    decl = (0.006918 - 0.399912 * math.cos(gamma) + 0.070257 * math.sin(gamma) - 0.006758 * math.cos(2 * gamma)
            + 0.000907 * math.sin(2 * gamma) - 0.002697 * math.cos(3 * gamma) + 0.00148 * math.sin(3 * gamma))
    eq = 229.18 * (0.000075 + 0.001868 * math.cos(gamma) - 0.032077 * math.sin(gamma)
                   - 0.014615 * math.cos(2 * gamma) - 0.040849 * math.sin(2 * gamma))
    sub_lon = math.radians(180.0 - (hours * 60 + eq) / 4)
    la, lo = np.radians(lat), np.radians(lon)
    return np.sin(la) * math.sin(decl) + np.cos(la) * math.cos(decl) * np.cos(lo - sub_lon)


def _central_deg(lat, lon, sub_lon):
    la, dl = np.radians(lat), np.radians(lon - sub_lon)
    return np.degrees(np.arccos(np.clip(np.cos(la) * np.cos(dl), -1, 1)))


def _tiles_for(sub_lon):
    """Tile (row, col) indices whose area the satellite sees."""
    out = []
    rows = HEIGHT // TILE
    cols = WIDTH // TILE
    for r in range(rows):
        lat_top = 90 - r * TILE * DEG
        lat_bottom = lat_top - TILE * DEG
        if lat_bottom >= LAT_LIMIT or lat_top <= -LAT_LIMIT:
            continue
        for c in range(cols):
            lon_left = -180 + c * TILE * DEG
            lats = np.linspace(lat_bottom, lat_top, 5)[:, None]
            lons = np.linspace(lon_left, lon_left + TILE * DEG, 5)[None, :]
            if (_central_deg(lats, lons, sub_lon) < MAX_CENTRAL_DEG).any():
                out.append((r, c))
    return out


MARGIN = 16                      # pixels fetched around each tile for its own standardisation
# A texel's ~7 km neighbourhood must vary by this much (DN sd) to carry
# structure; flatter (open sea, a uniform deck, smooth infrared) is no data,
# and the renderer's noise carries it: standardised, JPEG noise in a uniform
# night deck became a field of random holes.
STRUCTURE_SD = 7.0


def _structure(image):
    """Local z-score of a tile (with its margin) and its local sd."""
    v = image.astype(np.float32)
    s1, s2 = v, v * v
    for _ in range(2):           # two box passes ~ Gaussian
        for axis in (0, 1):
            s1, s2 = _box_clamped(s1, STANDARDISE_PX, axis), _box_clamped(s2, STANDARDISE_PX, axis)
    sd = np.sqrt(np.maximum(s2 - s1 * s1, 0.0))
    return (v - s1) / np.sqrt(sd * sd + FLOOR_DN * FLOOR_DN), sd


def _box_clamped(a, radius, axis):
    pad = [(0, 0), (0, 0)]
    pad[axis] = (radius, radius)
    padded = np.pad(a, pad, mode="edge")
    c = np.cumsum(padded, axis=axis, dtype=np.float64)
    c = np.concatenate([np.zeros_like(c.take([0], axis=axis)), c], axis=axis)
    n = 2 * radius + 1
    return ((c.take(np.arange(n, c.shape[axis]), axis=axis) - c.take(np.arange(0, c.shape[axis] - n), axis=axis)) / n).astype(np.float32)


def _water(water):
    """Open water at the detail grid from the weather's 4096x2048 mask (nearest)."""
    if water is None:
        return None
    ry, rx = HEIGHT // water.shape[0], WIDTH // water.shape[1]
    return water.astype(bool), ry, rx


def fetch_mosaic(when, log=print, water=None):
    """Structure (z-scores coded 0.5 + 0.15 z, uint8; 0 = none) and its
    histogram, from the imagery at `when`. Each tile is standardised on its
    own satellite's image (with a margin) before the mosaic, so the seam
    between two satellites carries no brightness step. By day the visible
    band is used over water only: over land, bright ground (deserts, salt
    lakes) outranked cloud and drew white polygons; the infrared window (it
    sees cloud as colder than the ground) takes land by day and everything
    by night."""
    when = when.astimezone(timezone.utc).replace(second=0, microsecond=0)
    when -= timedelta(minutes=when.minute % 10)
    best = np.full((HEIGHT, WIDTH), 255, np.uint8)        # central angle, degrees
    coded = np.zeros((HEIGHT, WIDTH), np.uint8)
    wet = _water(water)
    jobs, used = [], []
    for name, sub_lon, server, vis, ir in SATELLITES:
        layers = [(kind, layer) for kind, layer in (("vis", vis), ("ir", ir))
                  if _available(server, layer, when, sub_lon, visible=kind == "vis")]
        if not layers:
            log(f"cloud detail: {name} has no imagery at {when:%Y-%m-%d %H:%M}Z")
            continue
        used.append(f"{name} ({'+'.join(k for k, _ in layers)})")
        for r, c in _tiles_for(sub_lon):
            lat_top = 90 - r * TILE * DEG
            lon_left = -180 + c * TILE * DEG
            lats = lat_top - (np.arange(0, TILE, 64) + 32) * DEG
            lons = lon_left + (np.arange(0, TILE, 64) + 32) * DEG
            mu = _mu_sun(when, lats[:, None], lons[None, :])
            for kind, layer in layers:
                # Visible tiles only where some of it is daylit; infrared everywhere
                # (land by day, all by night).
                if kind == "ir" or (mu >= DAY_MU).any():
                    jobs.append((name, sub_lon, server, kind, layer, r, c))

    def one(job):
        name, sub_lon, server, kind, layer, r, c = job
        lat_top = 90 - (r * TILE - MARGIN) * DEG
        lon_left = -180 + (c * TILE - MARGIN) * DEG
        span = (TILE + 2 * MARGIN) * DEG
        image = _getmap(server, layer, when, lat_top - span, lon_left, lat_top, lon_left + span,
                        TILE + 2 * MARGIN, TILE + 2 * MARGIN)
        return job, image

    with cf.ThreadPoolExecutor(6) as pool:
        for job, image in pool.map(one, jobs):
            if image is None or image.shape != (TILE + 2 * MARGIN, TILE + 2 * MARGIN):
                continue
            name, sub_lon, server, kind, layer, r, c = job
            z, sd = _structure(image)
            z, sd, image = (x[MARGIN:-MARGIN, MARGIN:-MARGIN] for x in (z, sd, image))
            y0, x0 = r * TILE, c * TILE
            lat = 90 - (y0 + np.arange(TILE) + 0.5) * DEG
            lon = -180 + (x0 + np.arange(TILE) + 0.5) * DEG
            angle = _central_deg(lat[:, None], lon[None, :], sub_lon)
            mu = _mu_sun(when, lat[:, None], lon[None, :])
            usable = (image > FLOOR_DN) & (angle < MAX_CENTRAL_DEG) & (np.abs(lat[:, None]) < LAT_LIMIT) & (sd > STRUCTURE_SD)
            day = mu >= DAY_MU
            if wet is not None:
                mask, ry, rx = wet
                sea = mask[(y0 + np.arange(TILE)) // ry][:, (x0 + np.arange(TILE)) // rx]
            else:
                sea = np.ones((TILE, TILE), bool)
            usable &= (day & sea) if kind == "vis" else ~(day & sea)
            take = usable & (angle < best[y0:y0 + TILE, x0:x0 + TILE])
            best[y0:y0 + TILE, x0:x0 + TILE][take] = np.minimum(angle[take], 254).astype(np.uint8)
            coded[y0:y0 + TILE, x0:x0 + TILE][take] = np.clip(
                np.round((0.5 + 0.15 * np.clip(z[take], -3.2, 3.2)) * 255), 1, 255).astype(np.uint8)
    log(f"cloud detail: {len(jobs)} tiles at {when:%Y-%m-%d %H:%M}Z from {', '.join(used) or 'no satellite'}; "
        f"structure on {(coded > 0).mean() * 100:.0f} % of the map")
    histogram = np.bincount(coded.ravel(), minlength=256).astype(np.float64)
    # Broken cumulus is skewed (a few bright texels over a darker sea): a cut
    # at a normal quantile then found too few cloudy texels (Coral Sea, 12
    # degree lens: 1.9 % cloud for a 5 % cover). Map the distribution onto
    # the normal one the renderer assumes.
    return gaussianise(coded, histogram)


def gaussianise(coded, histogram):
    from statistics import NormalDist
    if histogram[1:].sum() <= 0:
        return coded
    cdf = np.cumsum(histogram[1:]) / histogram[1:].sum()
    mid = cdf - 0.5 * histogram[1:] / histogram[1:].sum()
    normal = NormalDist()
    z = np.array([normal.inv_cdf(min(max(q, 1e-4), 1 - 1e-4)) for q in mid])
    lut = np.zeros(256, np.uint8)
    lut[1:] = np.clip(np.round((0.5 + 0.15 * np.clip(z, -3.2, 3.2)) * 255), 1, 255).astype(np.uint8)
    return lut[coded]


def mips(level0):
    """Means over the texels that have imagery (0 = none), down to 8 wide.
    A coarse texel is imagery only when all four finer ones are: the
    renderer reads 2.5 levels up to fade the imagery out before its edge,
    where filtering blends the zeros in (with 2 of 4 the coarse edge lay
    outside the fine one and drew dark rings)."""
    levels = [level0]
    current = level0
    while current.shape[1] > 8 and current.shape[0] % 8 == 0 and current.shape[1] % 8 == 0:
        h, w = current.shape[0] // 2, current.shape[1] // 2
        blocks = current.reshape(h, 2, w, 2).astype(np.float32)
        valid = blocks > 0
        count = valid.sum(axis=(1, 3))
        mean = np.where(valid, blocks, 0).sum(axis=(1, 3)) / np.maximum(count, 1)
        current = np.where(count == 4, np.clip(np.round(mean), 1, 255), 0).astype(np.uint8)
        levels.append(current)
    return levels


def write(path, coded, when):
    """BC4 payload with every mip, and its preview sidecar."""
    payload, entries, offset = bytearray(), [], 0
    for level in mips(coded):
        data = bcn.encode_bc4(level)
        entries.append({"byte_offset": offset, "width": level.shape[1], "height": level.shape[0]})
        payload += data
        offset += len(data)
    return bytes(payload), {
        "schema_version": 1, "asset": "earth_native_preview_texture", "width": WIDTH, "height": HEIGHT,
        "row_stride_bytes": (WIDTH // 4) * 8, "payload_bytes": len(payload), "pixel_format": "bc4",
        "color_space": "linear", "origin": "top_left",
        "source_object_path": f"GIBS+EUMETView/geostationary-structure/{when:%Y%m%dT%H%MZ}",
        "source_width": WIDTH, "source_height": HEIGHT, "source_blocks": 1, "filter": "area",
        "layout": "equirectangular", "mips": entries}


def build(when, log=print, water=None, carry=None):
    """(payload, sidecar dict, share of the map with structure) for imagery
    at `when`, moved by `carry` (a function of the coded map, the weather
    job's cloud motion) when given."""
    coded = fetch_mosaic(when, log, water)
    if carry is not None:
        coded = carry(coded)
    payload, meta = write(None, coded, when)
    return payload, meta, float((coded > 0).mean())

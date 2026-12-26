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

The max-realism look keeps none of the weather files. write_white() leaves it
one map of its own beside them, `ground-white.bc4`, replaced once a day: where
the north is white, at 2.8 km, pole included. An old one is still weeks better
than bare ground, so it stays while nothing newer can be had.
"""
from concurrent.futures import ThreadPoolExecutor
from datetime import date, timedelta
import gzip
import io
import json
import math
import mmap
import os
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

# The max look's map: Lambert's equal-area map of the north from over the pole,
# WHITE_SOUTH in the middle of each edge (both also in shaders/unreal_earth.glsl
# and src/vulkan.rs). The cells are 2.8 km across from the tropics to the pole,
# where an equirectangular map of the same size crowds a third of them.
WHITE_SIZE = 5120
WHITE_SOUTH = 22.0
WHITE_FILE = "ground-white.bc4"

# IMS only says snow or not, and calls Tibet and the American West white where
# crews photograph brown valleys between white ranges. How much of the ground
# the snow covers is measured where a satellite sees it: NOAA-20 VIIRS, NDSI
# snow cover (500 m, daily), as NASA GIBS serves it to anyone, in palette
# tiles of 9 degrees at 2 km. A tile's palette index is the value: 0 to 100
# seen, more than that cloud, night, water or no data.
SEEN_URL = ("https://gibs.earthdata.nasa.gov/wmts/epsg4326/best/VIIRS_NOAA20_NDSI_Snow_Cover"
            "/default/{day}/500m/5/{row}/{col}.png")
SEEN_FILE = "ground-seen.npz"
SEEN_TILE, SEEN_PX = 9.0, 512
SEEN_ROWS = range(1, 8)                   # 81 to 18 N
SEEN_COLS = 40
SEEN_DAYS = 6                             # how far back a first run looks
SEEN_BARE = 254                           # a clear view of ground without snow in its day's chart


def _grid(payload):
    """IMS GeoTIFF (_unpacked(); one row per strip) -> uint8 (N, N) view."""
    if payload[:4] not in (b"II*\0", b"MM\0*"):
        raise ValueError("IMS file is not a TIFF")
    data = np.frombuffer(payload, np.uint8)
    # Strips are contiguous in the NSIDC files (one row each); check the
    # first strip offset rather than trusting it. Opening reads only tags.
    from PIL import Image
    Image.MAX_IMAGE_PIXELS = None
    image = Image.open(payload)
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
            bgra = from_grid(_chart(day, download))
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


def white_reach():
    """The map's half width: cos(lat) / sqrt(1 + sin(lat)) at WHITE_SOUTH."""
    south = math.radians(WHITE_SOUTH)
    return math.cos(south) / math.sqrt(1.0 + math.sin(south))


def _around(cells, reach):
    """The sum of `cells` over the square that ends `reach` cells from each."""
    for axis in (0, 1):
        pad = [(0, 0), (0, 0)]
        pad[axis] = (reach + 1, reach)
        run = np.cumsum(np.pad(cells, pad), axis=axis, dtype=np.int32)
        length = run.shape[axis]
        cells = (np.take(run, np.arange(2 * reach + 1, length), axis)
                 - np.take(run, np.arange(length - 2 * reach - 1), axis))
    return cells


def _unpacked(packed):
    """A gzip file's content, in a mapping of its own: gzip.decompress() holds
    it twice at its end, and a chart is 604 MB."""
    content = mmap.mmap(-1, int.from_bytes(packed[-4:], "little"))
    with gzip.open(io.BytesIO(packed)) as stream:
        while part := stream.read(1 << 24):
            content.write(part)
    return content


def _chart(day, download):
    """The IMS chart of `day` (a date): a uint8 (N, N) view."""
    url = URL.format(year=day.year, doy=day.timetuple().tm_yday)
    return _grid(_unpacked(download(url, limit=20_000_000)))


def _tile_cells(row, col, across=SEEN_PX):
    """For `across` by `across` points of a GIBS tile, the chart's cells (flat
    indices, int32). Beyond the chart it is its corner, where it has nothing."""
    offsets = (np.arange(across) + 0.5) / across * SEEN_TILE
    x, y = _xy(np.radians(90.0 - SEEN_TILE * row - offsets)[:, None],
               np.radians(-180.0 + SEEN_TILE * col + offsets)[None, :])
    c, r = ((x - ORIGIN) / CELL_M).astype(np.int32), ((-ORIGIN - y) / CELL_M).astype(np.int32)
    return np.where((c >= 0) & (c < N) & (r >= 0) & (r < N), r * N + c, 0).astype(np.int32)


def _seen_tile(url, download):
    """One tile's values (uint8, above 100 where nothing was seen), or None."""
    from PIL import Image
    try:
        image = Image.open(io.BytesIO(download(url, limit=1_000_000, deadline_seconds=60)))
        values = np.asarray(image)
    except Exception:                   # a tile not made yet, a slow server
        return None
    return values if image.mode == "P" and values.shape == (SEEN_PX, SEEN_PX) else None


def last_seen(grid, day, download, folder, log=lambda message: None):
    """The newest clear view of the ground, as of `day` (a date): its NDSI
    cover in percent where that day's own chart had snow, SEEN_BARE where it
    had none (what was seen bare before a snowfall says nothing about it), 255
    where there is no view; and how many days old the view is (both uint8,
    SEEN_ROWS by SEEN_COLS tiles). Kept in `folder` day by day, so that a day
    costs its own tiles (about 6 MB), only a first run SEEN_DAYS' worth, and
    one that is stopped goes on where it was."""
    path = Path(folder) / SEEN_FILE
    shape = (len(SEEN_ROWS) * SEEN_PX, SEEN_COLS * SEEN_PX)
    try:
        with np.load(path) as held:
            value, age, upto = held["value"], held["age"], int(held["upto"])
        if value.shape != shape or age.shape != shape or upto > day.toordinal():
            raise ValueError("not this map's")
    except Exception:                   # none yet, or whatever ails the file
        value, age, upto = np.full(shape, 255, np.uint8), np.full(shape, 255, np.uint8), 0
    days = range(max(upto, day.toordinal() - SEEN_DAYS) + 1, day.toordinal() + 1)
    tiles = [(row, col) for row in SEEN_ROWS for col in range(SEEN_COLS)
             if (grid.reshape(-1)[_tile_cells(row, col, 24)] == 4).any()] if days else []
    cells, got = {}, 0
    with ThreadPoolExecutor(8) as pool:
        for ordinal in days:
            then = date.fromordinal(ordinal)
            age, upto, before = _older(age, ordinal - upto), ordinal, got
            chart = None                # (not two at a time beside today's)
            try:
                chart = grid if then == day else _chart(then, download)
            except Exception:           # that day has none: today's stands in
                chart = grid
            urls = [SEEN_URL.format(day=then.isoformat(), row=row, col=col) for row, col in tiles]
            for tile, new in zip(tiles, pool.map(lambda url: _seen_tile(url, download), urls)):
                if new is None:
                    continue
                got += 1
                if tile not in cells:
                    cells[tile] = _tile_cells(*tile)
                snowy, clear = chart.reshape(-1)[cells[tile]] == 4, new <= 100
                top, left = (tile[0] - SEEN_ROWS[0]) * SEEN_PX, tile[1] * SEEN_PX
                at = np.s_[top:top + SEEN_PX, left:left + SEEN_PX]
                value[at] = np.where(clear, np.where(snowy, new, SEEN_BARE), value[at])
                age[at] = np.where(clear, 0, age[at])
            if got > before:
                temporary = path.with_name(".incoming-" + path.name)
                with open(temporary, "wb") as stream:
                    np.savez_compressed(stream, value=value, age=age, upto=upto)
                    stream.flush()
                    os.fsync(stream.fileno())
                temporary.replace(path)
    if days:
        log(f"snow seen from orbit: {got} of {len(tiles) * len(days)} tiles of {len(days)} days")
    return value, _older(age, day.toordinal() - upto)


def _older(age, days):
    """Ages (uint8, 255 for no view) `days` later."""
    return np.minimum(age.astype(np.uint16) + min(days, 255), 255).astype(np.uint8)


def seen_share(value, age, snowy):
    """How much of the ground the snow covered when last seen (0 to 1), and
    how far to trust it (whole for three days, not at all from nine), float32.
    The cover is 1.45 NDSI - 0.01 (Salomonson and Appel 2004). `snowy` is
    where today's chart has snow."""
    share = np.clip(value * np.float32(0.0145) - np.float32(0.01), 0.0, 1.0) * (value <= 100)
    trust = np.clip((9.0 - age.astype(np.float32)) / 6.0, 0.0, 1.0)
    return share, trust * ((value <= 100) | ((value == SEEN_BARE) & ~snowy))


def snow_share(share, trust):
    """The cover of every cell from the seen ones': `share` is already times
    `trust`. An unseen cell takes the mean of those within 65 km, or the
    clouds of the last week would lie on the ground cut out in white, and is
    all snow where nothing around it was seen either."""
    near = _around(np.round(trust * 64.0).astype(np.uint8), 24).astype(np.float32)
    mean = _around(np.round(share * 64.0).astype(np.uint8), 24) / np.maximum(near, 1.0)
    known = np.minimum(near / np.float32(0.1 * 64 * 49 * 49), 1.0)
    return share + (1.0 - trust) * (1.0 + (mean - 1.0) * known)


def frayed(snow, land, ice, cover=1.0, whole=4):
    """How white each cell is, 0 to 1, from its samples of snow, of land (with
    the snow's) and of ice, out of `whole`, and the share of the ground that
    its snow covers. On open plains the chart's snow line is one clean curve,
    drawn by hand, where the real one frays over tens of kilometres; between
    mountains and valleys its cells are the truth. So the line is spread over
    30 km where it runs alone, and kept where many meet. Open water next to
    snow counts half, or the shore's land would thaw along it (the ground
    shader takes water for frozen above a half)."""
    near = _around(snow, 5) / np.maximum(_around(land, 5), 1).astype(np.float32)
    line = np.zeros(snow.shape, np.uint8)
    line[:, 1:] = np.abs(np.diff(snow.astype(np.int8), axis=1)) > whole // 4
    line[1:] |= np.abs(np.diff(snow.astype(np.int8), axis=0)) > whole // 4
    lines = np.clip((_around(line, 6) / np.float32(169.0) - 0.15) / 0.2, 0.0, 1.0)
    lines *= lines * (3.0 - 2.0 * lines)
    water = whole - land.astype(np.float32) - ice
    return (ice + (lines * snow + ((1.0 - lines) * land + 0.5 * water) * near) * cover) / whole


def white_map(grid, seen=None, size=None):
    """How white each cell of the north is today: the share of it under snow
    (land; thinned to `seen`, the last_seen() pair), or how close the ice
    around it lies (water, from 128 up; no ice below), uint8
    (size, size). Rows and columns run along the renderer's y and x, whose
    longitude is mirrored: a place at `lat`, `lon` lies at (cos lon, -sin lon)
    * cos lat / sqrt(1 + sin lat) of white_reach()."""
    size = size or WHITE_SIZE
    reach = white_reach()
    # Both maps look down on the same pole, so one is the other turned, and
    # stretched by a factor of the distance from the pole alone.
    lat = np.radians(np.linspace(-10.0, 90.0, 40001))
    squared = 1.0 - np.sin(lat)                      # of the distance here
    stretch = np.hypot(*_xy(lat, 0.0)) / np.sqrt(np.maximum(squared, 1e-18))
    stretch[-1] = stretch[-2]
    at = ((np.arange(2 * size, dtype=np.float32) + 0.5) / size - 1.0) * reach
    turn, lean = math.sin(LON0), math.cos(LON0)
    # Two by two samples a cell: snow, land (snowy or not), ice.
    counts = np.empty((3, size, size), np.uint8)
    share, trust = np.zeros((2, size, size), np.float32)
    for start in range(0, size, 128):
        y = at[2 * start:2 * min(start + 128, size), None]
        x = at[None, :]
        scale = np.interp(x * x + y * y, squared[::-1], stretch[::-1]).astype(np.float32)
        # sin and cos of (lon - LON0) from x = cos lon and y = -sin lon.
        col = ((scale * (-y * lean - x * turn) - ORIGIN) / CELL_M).astype(np.int32)
        row = ((-ORIGIN + scale * (x * lean - y * turn)) / CELL_M).astype(np.int32)
        inside = (col >= 0) & (col < N) & (row >= 0) & (row < N)
        kind = np.where(inside, grid[np.where(inside, row, 0), np.where(inside, col, 0)], 0)
        for count, is_kind in zip(counts, (kind == 4, (kind == 2) | (kind == 4), kind == 3)):
            count[start:start + 128] = is_kind.reshape(-1, 2, size, 2).sum(axis=(1, 3))
        if seen is not None:
            per_px = SEEN_PX / SEEN_TILE
            row = ((90.0 - SEEN_TILE * SEEN_ROWS[0] - np.degrees(np.arcsin(np.maximum(1.0 - x * x - y * y, -1.0)))) * per_px).astype(np.int32)
            col = ((180.0 + np.degrees(np.arctan2(-y, x))) * per_px).astype(np.int32) % seen[0].shape[1]
            known = (row >= 0) & (row < seen[0].shape[0])
            row = np.where(known, row, 0)
            part, sure = seen_share(seen[0][row, col], seen[1][row, col], kind == 4)
            sure *= known
            share[start:start + 128] = (part * sure).reshape(-1, 2, size, 2).mean(axis=(1, 3))
            trust[start:start + 128] = sure.reshape(-1, 2, size, 2).mean(axis=(1, 3))
    # In bands, each with the rows its cells look at (25 at most) around it:
    # the whole map at once took 1.7 GB for a moment.
    white = np.empty((size, size), np.uint8)
    for start in range(0, size, 512):
        end, top = min(start + 512, size), max(start - 32, 0)
        rows = np.s_[top:end + 32]
        snow, land, ice = counts[:, rows]
        soft = np.round(frayed(snow, land, ice, snow_share(share[rows], trust[rows])) * 255.0).astype(np.uint8)
        # The shader's cubic B-spline blurs what it reads: sharpened to match.
        sharp = np.clip(np.round(1.7 * soft - (0.7 / 9.0) * _around(soft, 1)), 0, 255).astype(np.uint8)
        # Water: from a half up, the ice's share of the water within 17 km.
        # The chart ends the pack in one smooth line; the shader draws it out
        # into floes and tongues by this. No ice around: never up to a half.
        water = 4 - land
        floes = _around(ice, 6) / np.maximum(_around(water, 6), 1)
        sea = np.where(floes > 0.0, np.round(127.5 + 127.5 * floes), np.minimum(sharp, 127)).astype(np.uint8)
        sharp = np.where(water > 2, sea, sharp)
        white[start:end] = sharp[start - top:end - top]
    return white


def write_white(now, download, folder, write_bytes, write_json, log=lambda message: None):
    """Bring `folder`/ground-white.bc4 up to the newest daily map. True when it
    changed; False when it is as new as can be had."""
    import bcn
    path = Path(folder) / WHITE_FILE
    sidecar = path.with_name(path.name + ".json")
    try:
        held = json.loads(sidecar.read_text())["source_object_path"].rsplit("/", 1)[1] if path.exists() else ""
    except (OSError, ValueError, KeyError, IndexError, TypeError, AttributeError):
        held = ""
    for back in range(1, 4):
        day = (now - timedelta(days=back)).date()
        if held >= f"{day:%Y%m%d}":
            return False
        try:
            grid = _chart(day, download)
            white = white_map(grid, last_seen(grid, day, download, folder, log))
        except Exception as error:      # a missing day: try the one before
            log(f"IMS map of {day} unavailable: {error}")
            continue
        data, mips = bcn.encode_mipped(white, "bc4", [])
        # The payload keeps its size from day to day, so a reader between the
        # two files sees a valid pair.
        write_bytes(path, data)
        write_json(sidecar, {
            "schema_version": 1, "asset": "earth_native_preview_texture", "width": WHITE_SIZE, "height": WHITE_SIZE,
            "row_stride_bytes": WHITE_SIZE // 4 * 8, "payload_bytes": len(data), "pixel_format": "bc4",
            "color_space": "linear", "origin": "top_left", "source_object_path": f"NOAA-NSIDC-G02156/IMS-1km/{day:%Y%m%d}",
            "source_width": N, "source_height": N, "source_blocks": 1, "filter": "area",
            "layout": "north-polar-equal-area", "mips": mips})
        log(f"snow and ice map for the max look: {day}, {white.mean() / 255:.3f} of the map is white")
        return True
    return False

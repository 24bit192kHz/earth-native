# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11", "numpy>=2", "eccodes>=2.38", "OpenEXR>=3.3", "h5py>=3.11"]
# ///
"""NASA texture preparation and bounded NOAA GFS weather updates.

Downloads are data, never code. Everything is written under the data
directory ($EARTH_NATIVE_DATA_DIR, default $XDG_DATA_HOME/earth-native),
which the renderer discovers on its own.
"""

import argparse
from datetime import datetime, timedelta, timezone
import hashlib
from http.client import HTTPException
import io
import json
import math
import os
import re
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen
import warnings


# A stuck update (a server that keeps a connection open without sending)
# must not stop the feed: the child is killed and the next one tried.
UPDATE_TIMEOUT = 900


# `watch` paces itself by the wall clock. time.sleep counts CLOCK_MONOTONIC,
# which stops while the machine is suspended: after a six-hour suspend the
# loop slept on for up to 30 more minutes with clouds ten hours old, which
# the renderer replaces with the static NASA map once they pass six hours
# (2026-11-05: resumed 00:08, refreshed 00:35). A full update runs at least
# every WATCH_INTERVAL, and sooner once GMGSI has posted an hour newer than
# the clouds on screen (posted ~35-40 min after the hour), so they are an
# hour old instead of up to two and a half.
WATCH_INTERVAL = 1800
WATCH_POLL = 300
WATCH_SLICE = 30
WATCH_MIN_SPACING = 600
# The max-realism look draws none of the feed, while an update costs about ten
# minutes of a core and 4 GB at its peak (2026-12-21: 16 % of a core around
# the clock, unread). Under it the feed only keeps the clouds young enough to
# show at once when live is chosen again (the renderer takes them up to 24 h
# old); the choice itself is seen within WATCH_SLICE.
WATCH_IDLE_INTERVAL = 12 * 3600


def _live_look():
    """Whether the wallpaper draws live clouds (as src/cloud_look.rs reads it)."""
    look = os.environ.get("EARTH_NATIVE_CLOUD_LOOK", "").strip().lower()
    if look in ("live", "realtime", "real-time"):
        return True
    if look in ("unreal", "max", "max-realism", "realism"):
        return False
    try:
        path = os.environ.get("EARTH_NATIVE_CLOUD_LOOK_FILE") or _data_dir() / "cloud-look"
        return Path(path).read_text().strip() != "unreal"
    except (OSError, ValueError):
        return True


def watch_idle_due(now, last_run, observed_hour):
    """`watch_due` while nothing on screen comes from the feed: once the
    clouds on disk are WATCH_IDLE_INTERVAL old, and that long after the last
    attempt (a failing server is not asked every WATCH_SLICE)."""
    return all(then is None or now < then or now - then >= WATCH_IDLE_INTERVAL
               for then in (last_run, observed_hour))


# The max look's snow and ice are a daily chart (snow_cover.py), fetched and
# drawn by a child of their own: half a minute a day, two the first time.
GROUND_TIMEOUT = 600
GROUND_RETRY = 3 * 3600


def ground_due(now, last_try, held_day):
    """Whether a newer chart than the one of `held_day` ('20261224', or '' for
    none) may be had: yesterday's is the newest there can be, and is asked for
    every GROUND_RETRY until it is out."""
    yesterday = time.strftime("%Y%m%d", time.gmtime(now - 86400))
    return held_day < yesterday and (last_try is None or now < last_try or now - last_try >= GROUND_RETRY)


def _ground_day():
    """The day of the chart on disk, or '' without one."""
    try:
        sidecar = _data_dir() / "weather" / "ground-white.bc4.json"
        return json.loads(sidecar.read_text())["source_object_path"].rsplit("/", 1)[1]
    except (OSError, ValueError, KeyError, IndexError, TypeError, AttributeError):
        return ""


def watch_due(now, last_run, newest_hour, observed_hour):
    """Whether `watch` should run an update at wall time `now` (seconds):
    never yet, the clock moved back, the interval elapsed (also after a
    suspend, when the wall clock jumps), or GMGSI has an hour newer than the
    one the clouds were observed in (not more often than WATCH_MIN_SPACING)."""
    if last_run is None or now < last_run or now - last_run >= WATCH_INTERVAL:
        return True
    if newest_hour is None or now - last_run < WATCH_MIN_SPACING:
        return False
    return observed_hour is None or newest_hour > observed_hour


def _network_up():
    """Whether names resolve: the feed's servers may be reachable."""
    try:
        socket.getaddrinfo("noaa-gfs-bdp-pds.s3.amazonaws.com", 443, type=socket.SOCK_STREAM)
        return True
    except OSError:
        return False


def _gmgsi_newest_hour(now):
    """Start (unix seconds) of the newest hour with both GMGSI channels
    posted, or None. One small bucket listing per channel and hour."""
    for back in range(3):
        hour = int(now // 3600 - back) * 3600
        stamp = time.strftime("%Y/%m/%d/%H", time.gmtime(hour))
        try:
            if all(b"<Key>" in urlopen(Request(
                    f"https://noaa-gmgsi-pds.s3.amazonaws.com/?list-type=2&prefix=GMGSI_{product}/{stamp}/",
                    headers={"User-Agent": "earth-native"}), timeout=30).read(200_000)
                   for product in ("VIS", "LW")):
                return hour
        except Exception:
            # Only a hint (the interval still runs updates); a truncated
            # response (http.client.IncompleteRead is not an OSError) must
            # not end the service.
            return None
    return None


def _data_dir():
    return Path(os.environ.get("EARTH_NATIVE_DATA_DIR") or Path(
        os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "earth-native")


def _observed_clouds_hour():
    """Start of the hour the clouds on screen were observed in, or None."""
    try:
        observed = json.loads((_data_dir() / "weather" / "current.json").read_text()).get("clouds_unix_utc")
        return int(observed // 3600) * 3600 if observed else None
    except (OSError, ValueError, TypeError):
        return None


def _watch_in_children():
    """`watch`: run each update in a fresh child process, before numpy and
    the GRIB/HDF5 readers are imported here, so the ~250 MB an update needs
    goes back to the system in between (the resident loop kept it all)."""
    last_run = last_poll = last_ground = None
    newest = None
    while True:
        now = time.time()
        live = _live_look()
        if live and last_run is not None and (last_poll is None or now - last_poll >= WATCH_POLL or now < last_poll):
            newest, last_poll = _gmgsi_newest_hour(now), now
        due = (watch_due(now, last_run, newest, _observed_clouds_hour()) if live
               else watch_idle_due(now, last_run, _observed_clouds_hour()))
        # At boot this runs before the network is up (a user service cannot
        # wait for it). An update then replaced good data with what is left
        # without any source, the aurora and the haze off, and the next one
        # was an interval away. It waits for the next slice instead.
        if due and _network_up():
            last_run = time.time()
            _update_in_child("weather", UPDATE_TIMEOUT)
        if not live and ground_due(now, last_ground, _ground_day()) and _network_up():
            last_ground = time.time()
            _update_in_child("ground", GROUND_TIMEOUT)
        time.sleep(WATCH_SLICE)


def _update_in_child(command, timeout):
    name = command.capitalize()
    try:
        result = subprocess.run([sys.executable, os.path.abspath(__file__), command], timeout=timeout)
        if result.returncode != 0:
            print(f"{name} update failed (exit {result.returncode}); retaining last good data",
                  file=sys.stderr, flush=True)
    except subprocess.TimeoutExpired:
        print(f"{name} update exceeded {timeout} s and was stopped; retaining last good data",
              file=sys.stderr, flush=True)


if __name__ == "__main__" and sys.argv[1:] == ["watch"]:
    _watch_in_children()

import numpy as np
from PIL import Image, ImageFilter

import bcn

ROOT = Path(__file__).resolve().parent
DATA = Path(os.environ.get("EARTH_NATIVE_DATA_DIR")
            or Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "earth-native")
RAW = DATA / "sources"
GITHUB_REV = "11ebb4ee043715aefbba6aeec8a61746fad67fa7"
LIBRARY = f"https://raw.githubusercontent.com/nasa/NASA-3D-Resources/{GITHUB_REV}/Images%20and%20Textures/"
SOURCES = {
    "day": ("https://eoimages.gsfc.nasa.gov/images/imagerecords/73000/73801/world.topo.bathy.200409.3x21600x10800.jpg", "NASA Blue Marble Next Generation, September 2004, topography and bathymetry, 21600x10800; monthly MODIS composite"),
    "night": ("https://eoimages.gsfc.nasa.gov/images/imagerecords/144000/144897/BlackMarble_2016_3km_gray_geo.tif", "NASA Earth Observatory / VIIRS Black Marble 2016, 3 km grayscale lights only; static composite"),
    "height": ("https://eoimages.gsfc.nasa.gov/images/imagerecords/73000/73934/gebco_08_rev_elev_21600x10800.png", "NASA Visible Earth / GEBCO 2008 elevation visualization"),
    "cloud-detail": ("https://eoimages.gsfc.nasa.gov/images/imagerecords/57000/57747/cloud_combined_8192.tif", "NASA Blue Marble cloud composite, 8192x4096; static historical clouds, not live observations"),
    "moon": ("https://svs.gsfc.nasa.gov/vis/a000000/a004700/a004720/lroc_color_16bit_srgb_4k.tif", "NASA SVS CGI Moon Kit, LRO WAC/LOLA, December 2025 version"),
}
SSS = "https://www.solarsystemscope.com/textures/download/"
SSS_CREDIT = "Solar System Scope 8K texture, CC-BY 4.0 (https://creativecommons.org/licenses/by/4.0/); derived from NASA imagery with tuned color"
for key in ["jupiter", "mars", "saturn", "mercury"]:
    SOURCES[key] = (SSS + f"8k_{key}.jpg", f"{SSS_CREDIT} ({key})")
# Venus as seen in visible light is its cloud deck, not the radar surface.
SOURCES["venus"] = (SSS + "4k_venus_atmosphere.jpg", f"{SSS_CREDIT} (Venus cloud tops)")
for key in ["uranus", "neptune"]:
    SOURCES[key] = (SSS + f"2k_{key}.jpg", f"{SSS_CREDIT} ({key}, Voyager 2 derived)")
SOURCES["stars"] = ("https://svs.gsfc.nasa.gov/vis/a000000/a004800/a004851/starmap_2020_16k.exr",
                    "NASA SVS Deep Star Maps 2020 (Hipparcos-2, Tycho-2, Gaia DR2), 16K HDR, J2000 equatorial")
LARGE_SOURCES = {"stars"}
Image.MAX_IMAGE_PIXELS = 250_000_000


def atomic_bytes(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".incoming-", delete=False) as stream:
        temporary = Path(stream.name)
        try:
            stream.write(content)
            stream.flush()
            os.fsync(stream.fileno())
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)


def atomic_json(path, value):
    atomic_bytes(path, (json.dumps(value, indent=2) + "\n").encode())


def _read_until(response, limit, deadline):
    """Read the body in single-receive chunks, so a server that trickles a
    byte per socket timeout cannot hold a download past its deadline (the
    socket timeout bounds each receive, not the whole transfer). Raises
    TimeoutError, an OSError, so callers fall back as for any network error."""
    read = getattr(response, "read1", response.read)
    while True:
        chunk = read(1 << 20 if limit is None else min(1 << 20, limit + 1))
        if not chunk:
            return
        if time.monotonic() > deadline:
            raise TimeoutError("download exceeded its deadline")
        yield chunk
        if limit is not None:
            limit -= len(chunk)
            if limit < 0:
                return


def download(url, limit=100_000_000, byte_range=None, deadline_seconds=300):
    headers = {"User-Agent": "earth-native-nasa-data/1.0"}
    if byte_range:
        headers["Range"] = f"bytes={byte_range[0]}-{byte_range[1]}"
    deadline = time.monotonic() + deadline_seconds
    with urlopen(Request(url, headers=headers), timeout=25) as response:
        if byte_range and (response.status != 206 or response.headers.get("Content-Range", "").split("/")[0] != f"bytes {byte_range[0]}-{byte_range[1]}"):
            raise ValueError("server did not honor the exact GRIB byte range")
        if int(response.headers.get("Content-Length", "0")) > limit:
            raise ValueError("download exceeds size limit")
        content = b"".join(_read_until(response, limit, deadline))
    if len(content) > limit:
        raise ValueError("download exceeds size limit")
    if byte_range and len(content) != byte_range[1] - byte_range[0] + 1:
        raise ValueError("incomplete GRIB byte range")
    return content


def file_sha256(path):
    digest, size = hashlib.sha256(), 0
    with open(path, "rb") as stream:
        while chunk := stream.read(1 << 22):
            digest.update(chunk)
            size += len(chunk)
    return digest.hexdigest(), size


def download_to_file(url, path, limit=2_000_000_000, deadline_seconds=3 * 3600):
    """Stream a large source to disk atomically (no in-memory copy)."""
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(".incoming-" + path.name)
    request = Request(url, headers={"User-Agent": "earth-native-nasa-data/1.0"})
    deadline = time.monotonic() + deadline_seconds
    try:
        with urlopen(request, timeout=60) as response, open(temporary, "wb") as stream:
            total = 0
            for chunk in _read_until(response, None, deadline):
                total += len(chunk)
                if total > limit:
                    raise ValueError("download exceeds size limit")
                stream.write(chunk)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def star_panorama(directory, exr_path):
    """16K HDR star map -> sRGB BC1 with a full mip chain for the star pass.

    Radiance is scaled so the brightest ~0.002 % of texels (the naked-eye
    stars' cores) reach white, then sRGB-encoded: faint Gaia stars and the
    Milky Way keep their relative brightness instead of a pre-clipped JPEG's.
    """
    import OpenEXR
    with OpenEXR.File(str(exr_path)) as exr:
        channels = exr.channels()
        rgb = next((channels[key].pixels for key in ("RGB", "RGBA") if key in channels), None)
        if rgb is None:
            rgb = np.dstack([channels[c].pixels for c in ("R", "G", "B")])
    rgb = np.asarray(rgb, dtype=np.float32)[:, :, :3]
    height, width = rgb.shape[:2]
    luminance = rgb @ np.array([0.2126, 0.7152, 0.0722], dtype=np.float32)
    white = float(np.percentile(luminance[::4, ::4], 99.998))
    srgb = bcn.linear_to_srgb(np.clip(rgb / max(white, 1e-12), 0.0, 1.0))
    image = np.round(srgb * 255).astype(np.uint8)
    del rgb, luminance, srgb
    payload, mips = bcn.encode_full_chain(image, "bc1", [0, 1, 2])
    path = directory / "stars.bc1"
    atomic_bytes(path, payload)
    atomic_json(Path(str(path) + ".json"), {
        "schema_version": 1, "asset": "star_panorama", "width": width, "height": height,
        "row_stride_bytes": ((width + 3) // 4) * 8, "payload_bytes": len(payload),
        "pixel_format": "bc1", "mip_count": len(mips), "color_space": "srgb",
        "projection": "equirectangular", "origin": "top_left",
        "longitude_at_u0_degrees": -180, "latitude_at_v0_degrees": 90})
    return {"file": path.name, "sha256": hashlib.sha256(payload).hexdigest(), "width": width, "height": height}


def fetch():
    for name, (url, credit) in SOURCES.items():
        path = RAW / name
        record = path.with_suffix(".json")
        if path.exists() and record.exists():
            info = json.loads(record.read_text())
            if info["url"] == url and file_sha256(path)[0] == info["sha256"]:
                print(f"{name}: verified cached source", flush=True)
                continue
        if name in LARGE_SOURCES:
            download_to_file(url, path)
            content_hash, size = file_sha256(path)
            atomic_json(record, {"url": url, "credit": credit, "sha256": content_hash,
                                 "downloaded_utc": datetime.now(timezone.utc).isoformat(), "bytes": size})
            print(f"{name}: downloaded {size / 1e6:.1f} MB", flush=True)
            continue
        content = download(url, deadline_seconds=3600)
        with Image.open(io.BytesIO(content)) as source:
            source.verify()
        atomic_bytes(path, content)
        atomic_json(record, {"url": url, "credit": credit, "sha256": hashlib.sha256(content).hexdigest(),
                             "downloaded_utc": datetime.now(timezone.utc).isoformat(), "bytes": len(content)})
        print(f"{name}: downloaded {len(content) / 1e6:.1f} MB", flush=True)


def resize_rgb(image, size):
    """Downsample colour in linear light, alpha/data separately."""
    image = image.convert("RGB")
    if image.size == size:
        return np.asarray(image).copy()
    channels = []
    for channel in image.split():
        srgb = np.asarray(channel, dtype=np.float32) / 255
        linear = np.where(srgb <= 0.04045, srgb / 12.92, ((srgb + 0.055) / 1.055) ** 2.4)
        linear = np.asarray(Image.fromarray(linear).resize(size, Image.Resampling.LANCZOS))
        linear = np.clip(linear, 0, 1)
        srgb = np.where(linear <= 0.0031308, linear * 12.92, 1.055 * linear ** (1 / 2.4) - 0.055)
        channels.append(np.round(srgb * 255).astype(np.uint8))
    return np.stack(channels, axis=-1)



def wrap_seam(rgb, width=8):
    """Cross-fade the antimeridian columns to a common value.

    Wrapped sampling blends column W-1 with column 0; when the source edges
    disagree (e.g. Mercury's 74-mean gap) the step shows as a vertical seam.
    Both edges ramp to their per-row common mean over ``width`` columns, so
    the wraparound join is exact while interior pixels are untouched.
    """
    rgb = rgb.copy()
    left = rgb[:, :width].astype(np.float32)
    right = rgb[:, -width:].astype(np.float32)
    common = ((left + right) / 2).mean(axis=1, keepdims=True)
    ramp = np.linspace(0, 1, width, dtype=np.float32)[None, :, None]
    rgb[:, :width] = np.round(common * (1 - ramp) + left * ramp).astype(np.uint8)
    rgb[:, -width:] = np.round(right * (1 - ramp) + common * ramp).astype(np.uint8)
    return rgb


def polar_resample(image):
    """Low-pass each equirectangular row along longitude by 1/cos(latitude).

    Near a pole the whole row is a tiny circle, so source detail along U
    becomes radial pinwheel streaks. A wrapped box of 1/cos(lat) texels gives
    every row the equator's ground resolution; rows below ~60 deg are untouched.
    """
    out = image.copy()
    height, width = image.shape[:2]
    for y in range(height):
        latitude = np.radians(90.0 - (y + 0.5) * 180.0 / height)
        k = int(round(min(1.0 / max(np.cos(latitude), 1e-6), width / 2)))
        if k < 2:
            continue
        row = image[y].astype(np.float32)
        padded = np.concatenate((row[-(k // 2) - 1:], row, row[:k]), axis=0)
        csum = np.cumsum(padded, axis=0)
        start = np.arange(width)
        out[y] = np.round((csum[start + k] - csum[start]) / k).astype(image.dtype)
    return out


def periodic_noise(size, beta=2.0, seed=80):
    """Tileable fractal noise (1/f^beta spectrum on a torus), uint8 gray.

    Replaces the Unreal-pack tiling noise so the shipped data is free of
    third-party assets; periodic by construction, so REPEAT sampling is seamless.
    """
    rng = np.random.default_rng(seed)
    spectrum = np.fft.fft2(rng.standard_normal((size, size)))
    fy = np.fft.fftfreq(size)[:, None]
    fx = np.fft.fftfreq(size)[None, :]
    radius = np.sqrt(fx * fx + fy * fy)
    radius[0, 0] = 1.0
    field = np.real(np.fft.ifft2(spectrum / radius ** (beta / 2)))
    field = (field - field.min()) / (field.max() - field.min())
    return np.round(field * 255).astype(np.uint8)


def _gaussianize(field, sd=0.15):
    """Rank-map a field onto a normal distribution (mean 0.5, `sd`), so a
    threshold at a quantile of the standard normal cuts exactly that share."""
    from statistics import NormalDist
    order = np.argsort(field, axis=None, kind="stable")
    quantiles = (np.arange(field.size) + 0.5) / field.size
    normal = NormalDist(0.5, sd)
    values = np.array([normal.inv_cdf(q) for q in quantiles], dtype=np.float64)
    out = np.empty(field.size)
    out[order] = values
    return np.clip(out.reshape(field.shape), 0.0, 1.0)


def _periodic_spectrum(size, rng, beta, low=0.0, high=1.0, stretch=1.0):
    """Tileable noise with a 1/f^beta spectrum kept between `low` and `high`
    (cycles per texel); `stretch` > 1 elongates features along x."""
    spectrum = np.fft.fft2(rng.standard_normal((size, size)))
    fy = np.fft.fftfreq(size)[:, None]
    fx = np.fft.fftfreq(size)[None, :] * stretch
    radius = np.sqrt(fx * fx + fy * fy)
    radius[0, 0] = 1.0
    band = (radius >= low) & (radius <= high)
    return np.real(np.fft.ifft2(np.where(band, spectrum / radius ** (beta / 2), 0.0)))


def cumulus_cells(size, rng, r_min=1.5, r_max=14.0, alpha=2.5, coverage=0.9, cluster=20.0):
    """Tileable field of cumulus: domes whose radii follow the power law
    n(R) ~ R^-alpha between `r_min` and `r_max` texels (0.15-1.4 km at the
    renderer's 104 km tile), with heights independent of size, in clusters
    of up to 11 around parents. Cut high, many small cells show, as young
    fair-weather cumulus does; cut lower they merge into clusters with
    lanes. Measured on ISS075-E-200251 (2026-09-28, scattered cumulus off
    the US east coast, registered to the map): puff diameter median 0.34 km
    (quartiles 0.23-0.50); the lognormal cells before (heights grew with
    size, so a high cut showed the broad tops of the biggest) gave 0.71 km
    (0.45-1.17), these 0.39 km (0.28-0.65)."""
    a1 = 1.0 - alpha
    def draw(n):
        u = rng.random(n)
        return (r_min ** a1 + u * (r_max ** a1 - r_min ** a1)) ** (1.0 / a1)
    mean_area = np.pi * np.mean(draw(200000) ** 2)
    cells = int(coverage * size * size / mean_area)
    centres = []
    while len(centres) < cells:
        parent = rng.random(2) * size
        for _ in range(int(rng.integers(1, 12))):
            centres.append((parent + rng.normal(0.0, cluster * 1.2, 2)) % size)
    centres = np.array(centres[:cells])
    radii = draw(cells)
    heights = np.clip(rng.normal(1.0, 0.25, cells), 0.4, 1.8)
    k = 6.0                                   # smooth maximum, as below
    total = np.zeros((size, size))
    for (cx, cy), radius, height in zip(centres, radii, heights):
        reach = int(np.ceil(radius)) + 1
        offsets = np.arange(-reach, reach + 1)
        xs, ys = (int(cx) + offsets) % size, (int(cy) + offsets) % size
        dx, dy = (int(cx) + offsets) - cx, (int(cy) + offsets) - cy
        dome = height * np.sqrt(np.maximum(1.0 - (dy[:, None] ** 2 + dx[None, :] ** 2) / radius ** 2, 0.0))
        total[np.ix_(ys, xs)] += np.where(dome > 0.0, np.exp(k * dome) - 1.0, 0.0)
    field = np.log1p(total) / k
    edge = _periodic_spectrum(size, rng, 2.0, low=0.025, high=0.12)
    return field / field.std() + 0.25 * edge / edge.std()


def lognormal_cells(size, rng, spacing=20.0):
    """Tileable field of convective cells: clustered points `spacing`
    texels apart on average, each a dome whose height and radius grow with
    its own size (lognormal), with lobed detail over everything. Cut high,
    only the largest domes show, as separate rounded puffs; lower, more and
    wider ones merge into clusters with lanes between them, as fair-weather
    cumulus is seen from orbit. (Distance to the nearest point, Worley F1,
    gave every cell the same peak, so a high cut left a dot at every
    centre: salt, not cloud.)"""
    cells = int(round(size * size / (spacing * spacing)))
    centres = []
    while len(centres) < cells:
        # Clusters of a few cells around parents, plus a scatter.
        parent = rng.random(2) * size
        for _ in range(int(rng.integers(1, 6))):
            centres.append((parent + rng.normal(0.0, spacing * 1.2, 2)) % size)
    centres = np.array(centres[:cells])
    sizes = np.clip(np.exp(rng.normal(0.0, 0.35, cells)), 0.4, 2.2)
    radius = 0.5 * spacing
    # Domes join by a smooth maximum (log-sum-exp, sharpness k): a hard
    # maximum creased every join, which the shaded tops drew as thin dark
    # polygons, a cobblestone deck.
    k = 6.0
    total = np.zeros((size, size))
    for (cx, cy), s in zip(centres, sizes):
        reach = int(np.ceil(s * radius)) + 1
        offsets = np.arange(-reach, reach + 1)
        xs, ys = (int(cx) + offsets) % size, (int(cy) + offsets) % size
        dx, dy = (int(cx) + offsets) - cx, (int(cy) + offsets) - cy
        dome = s * np.sqrt(np.maximum(1.0 - (dy[:, None] ** 2 + dx[None, :] ** 2) / (s * radius) ** 2, 0.0))
        block = np.ix_(ys, xs)
        total[block] += np.where(dome > 0.0, np.exp(k * dome) - 1.0, 0.0)
    field = np.log1p(total) / k
    # Lobed, cauliflower edges: detail between ~8 and ~40 texels, weak
    # enough that the domes, not the detail, decide where cloud is; it also
    # orders the clear ground between them.
    edge = _periodic_spectrum(size, rng, 2.0, low=0.025, high=0.12)
    return field / field.std() + 0.25 * edge / edge.std()


def cloud_noise_texture(size=2048, seed=80):
    """The renderer's tiling noise (BGRA, sRGB-encoded RGB). R is the 256
    texel 1/f^2 fractal it always was, upsampled (sampled at the same
    coordinates with mip-correct gradients it reads the same values; ocean
    streaks and the lightning use it). G cumulus cells, B an independent
    1/f^2 fractal (no detail under ~16 texels: shaded cloud tops read
    texel-scale detail as grain) and alpha (linear) fibres stretched 6:1
    for cirrus, over the whole texture so
    their tiles repeat four times less often (a 256 texel tile of cells
    printed a visible grid of dots from orbit). 2048 texels (0.1 km each at
    the renderer's scale, a 208 km tile): at 1024 the 104 km repeat of the
    cells stamped a grid of identical marks over polar cloud and dawn
    cloud seen from the zoomed globe. R is the 1024 field tiled 2x2, which
    the renderer reads at half its coordinates, so the ocean streaks, the
    lightning and the aurora are unchanged. G, B and A are normal with
    mean 0.5 and sd 0.15 after the sampler's decode and independent of each
    other, so the shader's variance-preserving blends stay normal and the
    cloud cover is cut at a normal quantile."""
    # The 256 texel fractal stretched over the larger texture (periodically,
    # bicubic), not tiled: tiled, the same coordinates read a pattern four
    # times finer. Mip 2 is then the old texture.
    small = periodic_noise(256, seed=seed)
    wide = np.asarray(Image.fromarray(np.tile(small, (3, 3))).resize((3 * 1024, 3 * 1024), Image.Resampling.BICUBIC))
    gray = np.tile(wide[1024:2048, 1024:2048], (size // 1024, size // 1024))
    rng = np.random.default_rng(seed + 1)
    # The first cells (lognormal, until 2026-11-06) are still drawn from this
    # stream and dropped, so the fractal and fibres below stay the fields
    # the renderer was tuned on.
    lognormal_cells(size, rng)
    cells = cumulus_cells(size, np.random.default_rng(seed + 1))
    linear = np.stack([_gaussianize(cells),
                       _gaussianize(_periodic_spectrum(size, rng, 2.0, high=0.06)),
                       _gaussianize(_periodic_spectrum(size, rng, 2.6, low=0.001, stretch=6.0))], axis=-1)
    srgb = np.round(bcn.linear_to_srgb(linear[:, :, :2]) * 255).astype(np.uint8)
    rgb = np.dstack([gray, srgb[:, :, 0], srgb[:, :, 1]])
    alpha = np.round(linear[:, :, 2] * 255).astype(np.uint8)
    return rgb, alpha


def ensure_cloud_noise():
    """Write the current cloud noise into the active textures once, when the
    installed one is older: the 256 texel gray texture of early installs, the
    first 1024 texture (R tiled 4x4) or cells older than CUMULUS_VERSION
    (marked in the sidecar). The renderer reads it at its next start; R stays
    the same field, so a renderer still running on the old texture sees no
    change in the ocean or the lightning."""
    try:
        directory = DATA / json.loads((DATA / "active.json").read_text())["textures"]
        meta = json.loads((directory / "tiling-noise.bgra.json").read_text())
        # The renderer's sidecar parser refuses unknown fields: the cell
        # version rides in source_object_path.
        if meta.get("width") == 2048 and meta.get("source_object_path", "").endswith(CUMULUS_VERSION):
            return False
    except (OSError, ValueError, KeyError, TypeError):
        return False
    rgb, alpha = cloud_noise_texture()
    preview(directory, "tiling-noise", rgb, "srgb", alpha)
    meta = json.loads((directory / "tiling-noise.bgra.json").read_text())
    meta["source_object_path"] = f"generated/cloud-noise/{CUMULUS_VERSION}"
    atomic_json(directory / "tiling-noise.bgra.json", meta)
    print(f"Cloud noise texture written: 2048 texels, cells {CUMULUS_VERSION}, fractal and fibre channels", flush=True)
    return True


# Bumped when the cells change, so installed textures are rewritten once.
CUMULUS_VERSION = "power-law-2048-2026-11-07"


def preview(directory, name, rgb, color_space="linear", alpha=None):
    height, width = rgb.shape[:2]
    if rgb.ndim == 2:
        rgb = np.repeat(rgb[:, :, None], 3, axis=2)
    rgba = np.empty((height, width, 4), dtype=np.uint8)
    rgba[:, :, :3] = rgb[:, :, ::-1]
    rgba[:, :, 3] = 255 if alpha is None else alpha
    path = directory / f"{name}.bgra"
    payload = rgba.tobytes()
    atomic_bytes(path, payload)
    metadata = {"schema_version": 1, "asset": "earth_native_preview_texture", "width": width,
                "height": height, "row_stride_bytes": width * 4, "payload_bytes": len(payload),
                "pixel_format": "bgra8", "color_space": color_space, "origin": "top_left",
                "source_object_path": f"NASA/{name}", "source_width": width, "source_height": height,
                "source_blocks": 1, "filter": "lanczos", "rgb_filter": "linear-light-srgb-v1",
                "layout": "equirectangular"}
    atomic_json(Path(str(path) + ".json"), metadata)
    return {"file": path.name, "sha256": hashlib.sha256(payload).hexdigest(), "width": width, "height": height}


def compressed(directory, name, image, pixel_format, color_space="linear", srgb_channels=()):
    """Block-compressed preview with a precomputed mip chain (see bcn.py)."""
    if image.shape[0] % 4 or image.shape[1] % 4:
        rgba = image.ndim == 3 and image.shape[2] == 4
        return preview(directory, name, image[..., :3] if rgba else image, color_space,
                       image[..., 3] if rgba else None)
    payload, mips = bcn.encode_mipped(image, pixel_format, list(srgb_channels))
    path = directory / f"{name}.{pixel_format}"
    atomic_bytes(path, payload)
    height, width = image.shape[:2]
    metadata = {"schema_version": 1, "asset": "earth_native_preview_texture", "width": width,
                "height": height, "row_stride_bytes": (width // 4) * (16 if pixel_format in ("bc3", "bc5") else 8),
                "payload_bytes": len(payload), "pixel_format": pixel_format, "color_space": color_space,
                "origin": "top_left", "source_object_path": f"NASA/{name}", "source_width": width,
                "source_height": height, "source_blocks": 1, "filter": "lanczos",
                "rgb_filter": "linear-light-srgb-v1", "layout": "equirectangular", "mips": mips}
    atomic_json(Path(str(path) + ".json"), metadata)
    return {"file": path.name, "sha256": hashlib.sha256(payload).hexdigest(), "width": width, "height": height}


def build(width):
    fetch()
    size = (width, width // 2)
    directory = Path(tempfile.mkdtemp(prefix=f"textures-{width}-", dir=DATA))
    assets = {}
    with Image.open(RAW / "day") as source:
        day = polar_resample(resize_rgb(source, size))
    # The GEBCO grayscale visualization is suitable for relief, not calibrated DEM metres.
    with Image.open(RAW / "height") as source:
        height_map = np.asarray(source.convert("L").resize(size, Image.Resampling.LANCZOS)).copy()
    # Spectral water classification is derived, not an official shoreline dataset.
    # BMNG bathymetry tints shallow shelves cyan, so the old blue-dominance
    # test alone missed them; GEBCO's zero-elevation ocean catches the rest.
    water = (((day[:, :, 2].astype(np.float32) > day[:, :, 0] * 1.35) &
              (day[:, :, 2].astype(np.float32) > day[:, :, 1] * 1.08)) | (height_map <= 1)).astype(np.uint8) * 255
    for name, part in [("west", slice(0, width // 2)), ("east", slice(width // 2, width))]:
        rgba = np.dstack((day[:, part], water[:, part]))
        assets[f"day-{name}"] = compressed(directory, f"day-{name}", rgba, "bc3", "srgb", (0, 1, 2))
    assets["height"] = compressed(directory, "height", np.asarray(Image.fromarray(height_map).resize((4096, 2048), Image.Resampling.LANCZOS)), "bc4")
    # Unexaggerated angular slopes from the relief visualization; no invented high-frequency mountains.
    h = np.asarray(Image.fromarray(height_map).resize((2048, 1024), Image.Resampling.LANCZOS), dtype=np.float32) / 255
    dx = (np.roll(h, -1, axis=1) - np.roll(h, 1, axis=1)) * 0.4
    dy = np.gradient(h, axis=0) * 0.8
    normals = np.stack((-dx, -dy, np.ones_like(h)), axis=-1)
    normals /= np.linalg.norm(normals, axis=-1, keepdims=True)
    normals = np.round((normals * 0.5 + 0.5) * 255).astype(np.uint8)
    for name, part in [("west", slice(0, 1024)), ("east", slice(1024, 2048))]:
        assets[f"normal-{name}"] = preview(directory, f"normal-{name}", normals[:, part])
    del day, water, normals, h, dx, dy
    # Grayscale Black Marble: lights on true black, no cartographic background
    # to subtract. The renderer colours them from intensity.
    with Image.open(RAW / "night") as source:
        night = polar_resample(resize_rgb(source.convert("L").convert("RGB"), size)[:, :, 0])
    assets["night"] = compressed(directory, "night", night, "bc4", "srgb", (0,))
    del night
    with Image.open(RAW / "cloud-detail") as source:
        clouds = np.asarray(source.convert("L").resize(size, Image.Resampling.LANCZOS)).copy()
    clouds = polar_resample(clouds)
    assets["clouds"] = compressed(directory, "clouds", wrap_seam(np.dstack([clouds] * 3))[:, :, 0], "bc4")
    del clouds
    for name in ["moon", "jupiter", "mercury", "mars", "saturn", "venus", "uranus", "neptune"]:
        with Image.open(RAW / name) as source:
            # Solar System Scope ships Mercury in tuned true color; keep it.
            # Planets may use full 8K width (8192x4096); Moon's 4K source caps itself.
            target_width = min(8192, source.width)
            target_width -= target_width % 2
            colour = wrap_seam(resize_rgb(source, (target_width, target_width // 2)))
        assets[name] = compressed(directory, name, colour, "bc1", "srgb", (0, 1, 2))
    # Ancillary authored control maps are replaced by neutral values in the direct data shader.
    for name, value in [("desert", 255)]:
        assets[name] = preview(directory, name, np.full((4, 4), value, dtype=np.uint8), "srgb" if name == "noise" else "linear")
    noise_rgb, noise_alpha = cloud_noise_texture()
    assets["tiling-noise"] = preview(directory, "tiling-noise", noise_rgb, "srgb", noise_alpha)
    assets["cloud-empty"] = preview(directory, "cloud-empty", np.zeros((4, 4), dtype=np.uint8), alpha=np.zeros((4, 4), dtype=np.uint8))
    # Saturn's rings from the Voyager 2 PPS occultation (saturn_rings.py,
    # NASA PDS), 74 490-140 600 km; the shader's ring span matches it.
    import saturn_rings
    ring_radius, ring_tau = saturn_rings.profile(None)
    _, _, ring_rgb, ring_alpha = saturn_rings.strip(ring_radius, ring_tau)
    assets["saturn-ring"] = preview(directory, "saturn-ring", ring_rgb, "srgb", ring_alpha)
    assets["stars"] = star_panorama(directory, RAW / "stars")
    provenance = {"schema_version": 1, "source": "NASA", "assets": assets,
                  "sources": {name: json.loads((RAW / name).with_suffix(".json").read_text()) for name in SOURCES},
                  "notes": ["Static historical mosaics, not current imagery", "Water mask and terrain normals are derived approximations",
                            "GEBCO visualization is not a calibrated DEM",
                            "Solar System Scope planet maps are CC-BY 4.0 and keep their published colour calibration"]}
    atomic_json(directory / "provenance.json", provenance)
    atomic_json(DATA / "active.json", {"textures": directory.name})
    print(f"NASA textures ready: {directory}")


def select_ranges(index):
    rows = [line.split(":") for line in index.splitlines() if line]
    wanted = {("TCDC", "entire atmosphere"): "cloud", ("CAPE", "surface"): "cape", ("PRATE", "surface"): "rain"}
    wanted[("CWAT", "entire atmosphere (considered as a single layer)")] = "water"
    wanted[("LCDC", "low cloud layer")] = "low"
    # Skin temperature (the sea surface over open water): bounds the clear
    # infrared reference there (`cloud_cover`).
    wanted[("TMP", "surface")] = "skin"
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


def decode_grib(payload, expected_utc=None):
    import eccodes
    handle = eccodes.codes_new_from_message(payload)
    try:
        width = eccodes.codes_get(handle, "Ni")
        height = eccodes.codes_get(handle, "Nj")
        if (width, height) != (1440, 721) or eccodes.codes_get(handle, "gridType") != "regular_ll":
            raise ValueError("unexpected GFS geometry")
        if eccodes.codes_get(handle, "latitudeOfFirstGridPointInDegrees") != 90 or eccodes.codes_get(handle, "longitudeOfFirstGridPointInDegrees") != 0:
            raise ValueError("unexpected GFS origin")
        if eccodes.codes_get(handle, "iScansNegatively") or eccodes.codes_get(handle, "jScansPositively"):
            raise ValueError("unexpected GFS scanning order")
        if expected_utc is not None:
            actual = str(eccodes.codes_get(handle, "validityDate")) + f"{eccodes.codes_get(handle, 'validityTime'):04d}"
            if actual != expected_utc.strftime("%Y%m%d%H%M"):
                raise ValueError("GFS payload timestamp disagrees with cycle")
        values = eccodes.codes_get_values(handle).reshape(height, width)
        if not np.all(np.isfinite(values)) or np.max(np.abs(values)) > 1e9:
            raise ValueError("GFS contains missing or nonfinite values")
        # Nodes at 0/.25 deg -> pixel centres at -179.875/...; periodic longitude.
        values = 0.5 * (values + np.roll(values, -1, axis=1))
        values = 0.5 * (values[:-1] + values[1:])
        return np.roll(values, width // 2, axis=1)
    finally:
        eccodes.codes_release(handle)


def aurora_field():
    url = "https://services.swpc.noaa.gov/json/ovation_aurora_latest.json"
    product = json.loads(download(url, limit=3_000_000))
    coordinates = np.asarray(product["coordinates"], dtype=np.float64)
    if coordinates.shape[1:] != (3,) or len(coordinates) < 64000 or not np.all(np.isfinite(coordinates)):
        raise ValueError("invalid OVATION coordinates")
    lon, lat, probability = coordinates.T
    if np.any((lon < 0) | (lon >= 360) | (lat < -90) | (lat > 90) | (probability < 0) | (probability > 100)):
        raise ValueError("OVATION coordinate out of range")
    keys = (90 - lat) * 360 + lon
    if np.any(lon != np.floor(lon)) or np.any(lat != np.floor(lat)) or len(np.unique(keys)) != len(keys):
        raise ValueError("OVATION coordinates must be unique integer-degree nodes")
    grid = np.zeros((181, 360), dtype=np.float32)
    grid[(90 - lat).astype(int), lon.astype(int)] = probability / 100
    grid = np.roll(grid, 180, axis=1)
    field = np.asarray(Image.fromarray(grid).resize((1440, 720), Image.Resampling.BILINEAR))
    forecast = datetime.fromisoformat(product["Forecast Time"].replace("Z", "+00:00"))
    if forecast.tzinfo is None:
        forecast = forecast.replace(tzinfo=timezone.utc)   # SWPC times are UTC
    forecast = int(forecast.timestamp())
    return np.round(field * 255).astype(np.uint8), forecast


def storm_oval(now, kp):
    """A synthetic auroral oval for previewing a geomagnetic storm of the
    given Kp tonight: OVATION-style probabilities between Feldstein-Starkov
    type boundaries in geomagnetic latitude and magnetic local time (IGRF
    2025 dipole), strongest near magnetic midnight. Not an observation."""
    height, width = 720, 1440
    lat = np.radians(90.0 - (np.arange(height) + 0.5) * 0.25)[:, None]
    lon = np.radians(-180.0 + (np.arange(width) + 0.5) * 0.25)[None, :]
    point = np.stack(np.broadcast_arrays(np.cos(lat) * np.cos(lon), np.cos(lat) * np.sin(lon), np.sin(lat)), axis=-1)
    pole_lat, pole_lon = math.radians(80.8), math.radians(-72.6)
    pole = np.array([math.cos(pole_lat) * math.cos(pole_lon), math.cos(pole_lat) * math.sin(pole_lon), math.sin(pole_lat)])
    day = now.timetuple().tm_yday
    hours = now.hour + now.minute / 60 + now.second / 3600
    gamma = 2 * math.pi / 365 * (day - 1 + (hours - 12) / 24)
    declination = (0.006918 - 0.399912 * math.cos(gamma) + 0.070257 * math.sin(gamma)
                   - 0.006758 * math.cos(2 * gamma) + 0.000907 * math.sin(2 * gamma))
    equation = 229.18 * (0.000075 + 0.001868 * math.cos(gamma) - 0.032077 * math.sin(gamma)
                         - 0.014615 * math.cos(2 * gamma) - 0.040849 * math.sin(2 * gamma))
    sub_lon = math.radians(-15.0 * (hours - 12.0 + equation / 60.0))
    sun = np.array([math.cos(declination) * math.cos(sub_lon), math.cos(declination) * math.sin(sub_lon), math.sin(declination)])
    noon = sun - sun.dot(pole) * pole
    noon /= np.linalg.norm(noon)
    east = np.cross(pole, noon)
    magnetic_lat = np.degrees(np.arcsin(np.clip(point @ pole, -1.0, 1.0)))
    from_midnight = np.arctan2(point @ east, point @ noon) + math.pi   # 0 at magnetic midnight
    night = np.cos(from_midnight)                                          # 1 midnight, -1 noon
    equatorward = 66.0 - 1.8 * kp - 4.0 * night
    poleward = 73.0 - 0.8 * kp - 3.5 * night
    x = (np.abs(magnetic_lat) - equatorward) / np.maximum(poleward - equatorward, 1.0)
    peak = min(0.9, 0.15 + 0.1 * kp)
    probability = peak * (0.55 + 0.45 * night) * np.exp(-((x - 0.45) / 0.32) ** 2)
    return np.round(np.clip(probability, 0.0, 1.0) * 255).astype(np.uint8)


def aurora_preview(kp):
    """Swap tonight's NOAA OVATION oval for a synthetic storm of this Kp in
    the live manifest, labelled as such. The feed's next update (at most 30
    minutes) or `data_pipeline.py weather` restores the observation."""
    now = datetime.now(timezone.utc)
    manifest_path = DATA / "weather" / "current.json"
    manifest = json.loads(manifest_path.read_text())
    fields = np.frombuffer(Path(manifest["texture"]).read_bytes(), np.uint8).reshape(720, 1440, 4)
    rgb = fields[:, :, 2::-1].copy()
    generation = DATA / "weather" / f"preview-kp{kp:g}-{int(now.timestamp())}"
    asset = preview(generation, "fields", rgb, alpha=storm_oval(now, kp))
    manifest.update({"texture": str(generation / asset["file"]), "sha256": asset["sha256"],
                     "aurora_unix_utc": int(now.timestamp()),
                     "aurora_source": f"SYNTHETIC storm preview Kp {kp:g} (not an observation)"})
    atomic_json(manifest_path, manifest)
    print(f"Aurora preview: synthetic Kp {kp:g} oval until the next weather update", flush=True)


def aerosol_field(now):
    """Live aerosol from the NOAA GEFS-Aerosols analysis (GOCART, 0.25 deg):
    total aerosol optical depth at 550 nm and the 440-645 nm Angstrom
    exponent (dust ~0.2, smoke and pollution ~1.5), 1440x720 pixel centres.
    Desert dust is what turns the horizon haze over Arabia and the Sahara
    white; a single global optical depth left it Rayleigh-lavender.
    """
    cycle = now.replace(hour=now.hour // 6 * 6, minute=0, second=0, microsecond=0)
    wanted = {"4.3e-07": "aod440", "5.45e-07": "aod550", "6.2e-07": "aod645"}
    last_error = None
    for offset in range(6):
        candidate = cycle - timedelta(hours=6 * offset)
        base = (f"https://noaa-gefs-pds.s3.amazonaws.com/gefs.{candidate:%Y%m%d}/{candidate:%H}/chem/pgrb2ap25/"
                f"gefs.chem.t{candidate:%H}z.a2d_0p25.f000.grib2")
        try:
            rows = [line.split(":") for line in download(base + ".idx", limit=200_000).decode().splitlines() if line]
            found = {}
            for row, following in zip(rows, rows[1:]):
                if len(row) > 8 and row[3] == "AOTK" and row[6] == "aerosol=Total aerosol":
                    low = row[8].split(",")[0].removeprefix("aerosol_wavelength >=")
                    if low in wanted:
                        found[wanted[low]] = (int(row[1]), int(following[1]) - 1)
            if set(found) != set(wanted.values()):
                raise ValueError("GEFS-Aerosols cycle is missing an optical depth")
            fields = {name: decode_grib(download(base, limit=10_000_000, byte_range=span), candidate)
                      for name, span in found.items()}
        except (HTTPError, HTTPException, OSError, ValueError) as error:
            last_error = error
            continue
        aod = np.clip(fields["aod550"], 0.0, 4.0)
        angstrom = -np.log(np.maximum(fields["aod440"], 1e-4) / np.maximum(fields["aod645"], 1e-4)) / math.log(440 / 645)
        return aod, np.clip(angstrom, -0.5, 2.5), int(candidate.timestamp())
    raise ValueError(f"no recent GEFS-Aerosols analysis: {last_error}")


OSISAF = "https://thredds.met.no/thredds/fileServer/osisaf/met.no/ice/conc"


def _polar_stereographic(lat, lon, proj):
    """Snyder (1987) eq. 21-33/21-34, ellipsoidal polar stereographic in km
    for an OSI SAF proj4 string (matches the files' own lat/lon to 3 m)."""
    p = dict(re.findall(r"\+(\w+)=([-\d.]+)", proj))
    a, b = float(p["a"]) / 1000, float(p["b"]) / 1000
    e = math.sqrt(1 - (b / a) ** 2)
    sign = -1.0 if float(p["lat_0"]) < 0 else 1.0
    phi = np.radians(lat) * sign
    lam = np.radians(lon - float(p["lon_0"])) * sign
    def t_of(q):
        s = np.sin(q)
        return np.tan(np.pi / 4 - q / 2) / ((1 - e * s) / (1 + e * s)) ** (e / 2)
    pc = math.radians(abs(float(p["lat_ts"])))
    mc = math.cos(pc) / math.sqrt(1 - (e * math.sin(pc)) ** 2)
    rho = a * mc * t_of(phi) / t_of(pc)
    return sign * rho * np.sin(lam), -sign * rho * np.cos(lam)


def sea_ice_field(now):
    """Daily sea-ice concentration (EUMETSAT OSI SAF SSMIS, 10 km, both
    hemispheres) on the cloud grid. Blue Marble has no sea ice: its oceans
    are open water all year, so the winter pack (the Weddell Sea at its
    September maximum) rendered as dark sea."""
    import h5py
    width, height = CLOUD_SIZE
    lat = 90.0 - (np.arange(height) + 0.5) * 180.0 / height
    lon = -180.0 + (np.arange(width) + 0.5) * 360.0 / width
    ice = np.zeros((height, width), np.float32)
    newest = None
    for hemisphere, rows in (("nh", lat > 35), ("sh", lat < -35)):
        for back in range(1, 5):
            day = now - timedelta(days=back)
            url = f"{OSISAF}/{day:%Y/%m}/ice_conc_{hemisphere}_polstere-100_multi_{day:%Y%m%d}1200.nc"
            try:
                payload = download(url, limit=30_000_000)
                break
            except (HTTPError, HTTPException, OSError):
                continue
        else:
            raise ValueError(f"no recent OSI SAF {hemisphere} sea ice")
        with h5py.File(io.BytesIO(payload)) as f:
            proj = f["Polar_Stereographic_Grid"].attrs["proj4_string"].decode()
            xc, yc = f["xc"][:], f["yc"][:]
            concentration = f["ice_conc"][0].astype(np.float32)
        concentration = np.where(concentration < 0, np.nan, concentration / 10000.0)
        # Land and coast are unflagged fill: extend the pack a few cells so
        # it meets the shore instead of leaving a ring of open water.
        for _ in range(4):
            padded = np.pad(concentration, 1, constant_values=np.nan)
            neighbours = np.stack([padded[:-2, 1:-1], padded[2:, 1:-1], padded[1:-1, :-2], padded[1:-1, 2:]])
            with np.errstate(invalid="ignore"), warnings.catch_warnings():
                warnings.simplefilter("ignore", RuntimeWarning)
                fill = np.nanmean(neighbours, axis=0)
            concentration = np.where(np.isnan(concentration), fill, concentration)
        concentration = np.nan_to_num(concentration)
        grid_lat, grid_lon = np.meshgrid(lat[rows], lon, indexing="ij")
        x, y = _polar_stereographic(grid_lat, grid_lon, proj)
        i = np.round((x - xc[0]) / (xc[1] - xc[0])).astype(np.int64)
        j = np.round((y - yc[0]) / (yc[1] - yc[0])).astype(np.int64)
        inside = (i >= 0) & (i < len(xc)) & (j >= 0) & (j < len(yc))
        ice[rows] = np.where(inside, concentration[np.clip(j, 0, len(yc) - 1), np.clip(i, 0, len(xc) - 1)], 0.0)
        newest = day if newest is None else min(newest, day)
    return np.clip(ice, 0.0, 1.0), int(newest.replace(hour=12, minute=0, second=0, microsecond=0).timestamp())


GMGSI = "https://noaa-gmgsi-pds.s3.amazonaws.com"
CLOUD_SIZE = (4096, 2048)


def gmgsi_latest(product, now):
    """Newest hourly NOAA GMGSI (Global Mosaic of Geostationary Satellite
    Imagery: GOES-East/West, Meteosat, Himawari) file of a channel."""
    for back in range(8):
        hour = (now - timedelta(hours=back)).replace(minute=0, second=0, microsecond=0)
        listing = download(f"{GMGSI}/?list-type=2&prefix=GMGSI_{product}/{hour:%Y/%m/%d/%H}/", limit=500_000).decode()
        keys = re.findall(r"<Key>([^<]+\.nc)</Key>", listing)
        if keys:
            return f"{GMGSI}/{keys[-1]}", hour
    raise ValueError(f"no recent GMGSI {product} image")


# Counts GMGSI writes where a satellite segment is missing, instead of its
# declared _FillValue (-9999): 255 in the 10.7 um infrared (read as the
# coldest cloud tops, the gap turned into a solid overcast block, e.g. the
# Meteosat sectors on 2026-09-28: 98.7 % exactly 255 over 45-72 N, while no
# real pixel reached 254), 0 in the visible (never a daylight count).
GMGSI_MISSING = {"LW": 255.0, "VIS": 0.0}


def gmgsi_counts(data, product):
    """Raw GMGSI counts with fill values and missing segments as NaN."""
    data = np.asarray(data, dtype=np.float32).copy()
    data[~np.isfinite(data) | (data < 0) | (data > 255)] = np.nan
    missing = GMGSI_MISSING.get(product)
    if missing is not None:
        data[data == missing] = np.nan
    return data


def gmgsi_sector_of(lon):
    """Index into GMGSI_SATELLITES of the satellite each longitude is taken
    from (the nearest one; the mosaic's seams lie midway)."""
    satellites = np.asarray(GMGSI_SATELLITES)
    return np.argmin(np.abs((np.asarray(lon)[:, None] - satellites[None, :] + 180.0) % 360.0 - 180.0), axis=1)


# A file can carry a whole satellite sector of fill. The 10.7 um mosaic of
# 2026-11-03 16 UTC held Himawari as 0 counts (99.9 % north of 15 N, flagged
# in the file's dqf) and Meteosat as 255. Read as the warmest ground ever
# seen, the zeros set the night clear-sky composite over East Asia and the
# west Pacific to 0, from which it relaxes 0.6 counts an hour: two days later
# every pixel there still read as cloud, a white block with straight edges.
# Isolated flagged pixels are real (0 is clear desert hotter than the scale,
# ~330 K); a sector with more than this fraction flagged within 60 degrees
# of the equator is dropped, and the model fills it.
GMGSI_BROKEN_SECTOR = 0.25


def gmgsi_reject_broken_sectors(data, dqf, lat, lon):
    """Infrared `data` (counts, NaN at fills) with every satellite sector
    whose flagged share (dqf nonzero or fill) exceeds GMGSI_BROKEN_SECTOR set
    to NaN. Returns the data and the indices of the dropped sectors."""
    rows = np.abs(lat) < 60.0
    flagged = (dqf != 0) | ~np.isfinite(data)
    owner = gmgsi_sector_of(lon)
    dropped = []
    for sector in range(len(GMGSI_SATELLITES)):
        columns = owner == sector
        block = flagged[np.ix_(rows, columns)]
        if block.size and block.mean() > GMGSI_BROKEN_SECTOR:
            data[:, columns] = np.nan
            dropped.append(sector)
    return data, dropped


def gmgsi_equirect(payload, product, size=CLOUD_SIZE):
    """GMGSI 0-255 counts (Mercator, +-72.7 deg) resampled bilinearly to an
    equirectangular grid; NaN outside the mosaic or where data are missing
    (bilinear taps spread a gap to its edges, so no seam of fill counts).
    Infrared sectors that are mostly fill are dropped whole."""
    import h5py
    with h5py.File(io.BytesIO(payload), "r") as stream:
        data = stream["data"][0]
        dqf = stream["dqf"][0] if "dqf" in stream else np.zeros(data.shape, np.int8)
        lat = stream["lat"][:, 0].astype(np.float64)
        lon = stream["lon"][0, :].astype(np.float64)
    data = gmgsi_counts(data, product)
    lon = np.where(lon > 179.95, lon - 360.0, lon)
    if product == "LW":
        data, dropped = gmgsi_reject_broken_sectors(data, dqf, lat, lon)
        if dropped:
            print("GMGSI infrared sectors mostly fill, model used instead: "
                  + ", ".join(f"{GMGSI_SATELLITES[index]:+.1f}" for index in dropped), file=sys.stderr, flush=True)
    if np.any(np.diff(lon) <= 0) or np.any(np.diff(lat) >= 0):
        raise ValueError("unexpected GMGSI grid ordering")
    width, height = size
    target_lat = 90.0 - (np.arange(height) + 0.5) * 180.0 / height
    target_lon = -180.0 + (np.arange(width) + 0.5) * 360.0 / width
    rows = np.interp(-target_lat, -lat, np.arange(len(lat)), left=np.nan, right=np.nan)
    cols = np.interp(target_lon, lon, np.arange(len(lon)), left=0.0, right=len(lon) - 1.0)
    valid_rows = np.isfinite(rows)
    r = np.where(valid_rows, rows, 0.0)
    r0 = np.clip(np.floor(r).astype(int), 0, len(lat) - 2)
    c0 = np.clip(np.floor(cols).astype(int), 0, len(lon) - 2)
    fr = (r - r0)[:, None]
    fc = (cols - c0)[None, :]
    a = data[r0][:, c0] * (1 - fc) + data[r0][:, c0 + 1] * fc
    b = data[r0 + 1][:, c0] * (1 - fc) + data[r0 + 1][:, c0 + 1] * fc
    out = a * (1 - fr) + b * fr
    out[~valid_rows] = np.nan
    return out


# Sub-satellite longitudes of the five sectors of the GMGSI mosaic: GOES-West,
# GOES-East, Meteosat at 0 and over the Indian Ocean (45.5 E), Himawari. Each
# pixel comes from the nearest satellite, so the sectors meet midway: at
# 178.2 W, 106.1 W, 37.7 W, 22.7 E and 93.1 E (as found in the 2026-10 files).
GMGSI_SATELLITES = (-137.0, -75.2, 0.0, 45.5, 140.7)


def gmgsi_seams(width):
    """Columns of a `width`-pixel equirectangular grid that should start the
    sector east of each seam between the satellites of the mosaic (the cut
    itself can sit a pixel or two off the midpoint: see `_seam_start`)."""
    ordered = sorted(GMGSI_SATELLITES)
    middles = [0.5 * (west + east) for west, east in zip(ordered, ordered[1:] + [ordered[0] + 360.0])]
    return [int(round((middle + 180.0) * width / 360.0)) % width for middle in middles]


def _seam_start(field, nominal, radius=3):
    """The column that really starts the east sector: where, within `radius`
    pixels of the nominal one, neighbouring columns differ most (median over
    the rows; the cut at 93 E sits one pixel east of the midpoint)."""
    width = field.shape[1]
    columns = (nominal + np.arange(-radius, radius + 1)) % width
    jumps = []
    for column in columns:
        difference = np.abs(field[:, column] - field[:, (column - 1) % width])
        difference = difference[np.isfinite(difference)]
        jumps.append(np.median(difference) if difference.size >= 60 else 0.0)
    return int(columns[int(np.argmax(jumps))]) if max(jumps) > 0.0 else nominal


def _row_mean(block, minimum=2):
    """Mean of the finite values of each row, NaN under `minimum` of them."""
    valid = np.isfinite(block)
    count = valid.sum(axis=1)
    return np.where(count >= minimum, np.where(valid, block, 0.0).sum(axis=1) / np.maximum(count, 1), np.nan)


def balance_satellites(field, reach_degrees=20.0, window_degrees=1.6, limit=0.5):
    """Take the step out of a visible-channel field (brightness above clear
    sky) where two satellites of the mosaic meet.

    At a seam both satellites see the same ground under the same Sun from
    opposite sides, and the one looking toward the Sun sees far more light:
    sunglint on the sea and forward-scattered haze. At 10:05 UTC on
    2026-10-02 Himawari read 0.1-0.4 brighter than Meteosat along 93 E, clear
    ocean as 35-90 % cloud, a straight edge down the globe. The offset is
    measured across each seam (median over `window_degrees` of latitude, so
    real cloud, which is the same on both sides, cancels) and removed from the
    brighter side, easing to nothing over `reach_degrees` of longitude. Never
    more than `limit`, and rows with too little data are left alone."""
    height, width = field.shape
    out = field.copy()
    half = max(1, int(round(window_degrees * height / 180.0)))
    reach = max(1, int(round(reach_degrees * width / 360.0)))
    # The strips start two pixels from the seam: the resampling blends it.
    near = 2 + np.arange(4)
    taper = 0.5 * (1.0 + np.cos(np.pi * (np.arange(reach) + 0.5) / reach))
    for seam in (_seam_start(field, nominal) for nominal in gmgsi_seams(width)):
        step = _row_mean(field[:, (seam + near) % width]) - _row_mean(field[:, (seam - 1 - near) % width])
        windows = np.lib.stride_tricks.sliding_window_view(np.pad(step, half, constant_values=np.nan), 2 * half + 1)
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", RuntimeWarning)
            offset = np.nanmedian(windows, axis=1)
        offset = np.where(np.isfinite(windows).sum(axis=1) >= max(3, half), np.clip(offset, -limit, limit), 0.0)
        # A median jumps between neighbouring rows; smoothed, and fading out
        # where the data end, the correction cannot draw lines of its own.
        offset = np.convolve(np.pad(offset, half), np.bartlett(2 * half + 1) / half, mode="valid")
        out[:, (seam + np.arange(reach)) % width] -= np.maximum(offset, 0.0)[:, None] * taper
        out[:, (seam - 1 - np.arange(reach)) % width] -= np.maximum(-offset, 0.0)[:, None] * taper
    return out


def solar_position(when):
    """Solar declination and subsolar longitude, both in radians (NOAA
    low-precision formulae, ~0.1 degree)."""
    day = when.timetuple().tm_yday
    hours = when.hour + when.minute / 60 + when.second / 3600
    gamma = 2 * math.pi / 365 * (day - 1 + (hours - 12) / 24)
    declination = (0.006918 - 0.399912 * math.cos(gamma) + 0.070257 * math.sin(gamma)
                   - 0.006758 * math.cos(2 * gamma) + 0.000907 * math.sin(2 * gamma)
                   - 0.002697 * math.cos(3 * gamma) + 0.00148 * math.sin(3 * gamma))
    equation = 229.18 * (0.000075 + 0.001868 * math.cos(gamma) - 0.032077 * math.sin(gamma)
                         - 0.014615 * math.cos(2 * gamma) - 0.040849 * math.sin(2 * gamma))
    return declination, math.radians(180.0 - (hours * 60 + equation) / 4)


def _grid(size):
    width, height = size
    lat = np.radians(90.0 - (np.arange(height) + 0.5) * 180.0 / height)[:, None]
    lon = np.radians(-180.0 + (np.arange(width) + 0.5) * 360.0 / width)[None, :]
    return lat, lon


def solar_cosine(when, size=CLOUD_SIZE):
    """Cosine of the solar zenith angle on the grid: enough to normalise
    visible brightness."""
    declination, subsolar = solar_position(when)
    lat, lon = _grid(size)
    return np.sin(lat) * math.sin(declination) + np.cos(lat) * math.cos(declination) * np.cos(lon - subsolar)


# Clear ocean in the GMGSI visible channel, as `albedo` (reflectance over the
# solar cosine): the darkest 5 % of ocean pixels in 24 hourly mosaics of
# 2026-10-29..11-05, binned by view and solar cosine (mu_v, mu_s) away from
# sunglint, fit within +-0.02 where the bins are clear enough to trust (sky
# path radiance grows toward the disc edge and a low Sun), plus the glint
# (10th percentile, 0.142 at the specular point, 0.034 by 20 degrees). Clear
# ocean is ~0.03, where the old two-day "darkest recently seen" composite had
# drifted up to 0.19 over the cloudy Southern Ocean and taken persistent
# decks for the sea, and a glint the composite never saw (it moves with the
# hour) for cloud.
OCEAN_PATH = (0.0223, 0.039, 0.0078, 0.0125)
OCEAN_GLINT = (0.108, 9.0)
GEOSTATIONARY_RADII = 42164.0 / 6371.0


def clear_ocean_albedo(when, size=CLOUD_SIZE):
    """Clear-ocean visible albedo and the sunglint tilt (degrees between the
    surface normal and the half vector of Sun and satellite) on the grid,
    each pixel seen by the satellite of its GMGSI sector."""
    declination, subsolar = solar_position(when)
    lat, lon = _grid(size)
    satellite = np.radians(np.asarray(GMGSI_SATELLITES))[gmgsi_sector_of(np.degrees(lon[0]))][None, :]
    k = GEOSTATIONARY_RADII
    cos_lat = np.cos(lat).astype(np.float32)
    cos_sat = (cos_lat * np.cos(lon - satellite)).astype(np.float32)
    distance = np.sqrt(k * k - 2.0 * k * cos_sat + 1.0)
    mu_v = (k * cos_sat - 1.0) / distance
    mu_s = (np.sin(lat) * math.sin(declination) + cos_lat * math.cos(declination) * np.cos(lon - subsolar)).astype(np.float32)
    view_sun = (k * math.cos(declination) * np.cos(satellite - subsolar) - mu_s) / distance
    half = np.clip((mu_v + mu_s) / np.sqrt(np.maximum(2.0 + 2.0 * view_sun, 1e-6)), -1.0, 1.0)
    tilt = np.degrees(np.arccos(half))
    a, b, c, d = OCEAN_PATH
    view, sun = 1.0 / np.clip(mu_v, 0.15, 1.0) - 1.0, 1.0 / np.clip(mu_s, 0.12, 1.0) - 1.0
    albedo = a + b * view + c * sun + d * view * sun + OCEAN_GLINT[0] * np.exp(-(tilt / OCEAN_GLINT[1]) ** 2)
    return np.minimum(albedo, 0.25).astype(np.float32), tilt.astype(np.float32)


def water_mask(size=CLOUD_SIZE):
    """Open water on the grid (bool) from the water alpha of the day texture
    the renderer draws (BC3 alpha, mip 1 of each hemisphere), cached beside
    the weather; None when the textures are not there."""
    cache = DATA / "weather" / f"water-{size[0]}x{size[1]}.npy"
    try:
        mask = np.load(cache)
        if mask.shape == (size[1], size[0]):
            return mask.astype(bool)
    except (OSError, ValueError):
        pass
    try:
        active = json.loads((DATA / "active.json").read_text())["textures"]
        halves = [bcn.bc3_alpha_mip(DATA / active / f"day-{side}.bc3", 1) for side in ("west", "east")]
    except (OSError, ValueError, KeyError, TypeError):
        return None
    mask = np.concatenate(halves, axis=1) > 127
    if mask.shape != (size[1], size[0]):
        mask = np.asarray(Image.fromarray(mask.astype(np.uint8) * 255).resize(size, Image.Resampling.BOX)) > 127
    cache.parent.mkdir(parents=True, exist_ok=True)
    atomic_bytes(cache, _npy(mask.astype(np.uint8)))
    return mask


def brightness_temperature_counts(kelvin):
    """GMGSI 10.7 um counts of a brightness temperature (the McIDAS scale:
    0.5 K a count above 242 K, 1 K below)."""
    kelvin = np.asarray(kelvin, dtype=np.float32)
    return np.where(kelvin >= 242.0, 660.0 - 2.0 * kelvin, 418.0 - kelvin)


# Clear-sky composites (`clearsky.npz`). No clear surface at night is
# warmer than 310 K (40 counts): a lower night value is fill or a broken
# file and is forgotten. The visible composite relaxes 0.1 a day where the
# infrared sees no cloud (snow, a wet season) and a fifth of that under
# cloud, so it keeps the ground it last saw clear instead of becoming the
# deck that sat there for two days.
IR_NIGHT_FLOOR = 40.0
VIS_CLEAR_FLOOR = 0.01
VIS_RELAX_CLEAR, VIS_RELAX_CLOUDY = 0.004, 0.0008


def relax_clear_sky(vis_clear, ir_day, ir_night, hours, albedo, ir, is_day, ir_clear):
    """One composite update: drop implausible values, relax toward brighter
    and colder by `hours` and take what is observed when it is darker or
    warmer."""
    vis_clear = np.where(vis_clear >= VIS_CLEAR_FLOOR, vis_clear, np.nan)
    ir_night = np.where(ir_night >= IR_NIGHT_FLOOR, ir_night, np.nan)
    rate = np.where(ir_clear, VIS_RELAX_CLEAR, VIS_RELAX_CLOUDY)
    vis_clear = np.fmin(vis_clear + rate * hours, np.where(albedo >= VIS_CLEAR_FLOOR, albedo, np.nan))
    ir_day = np.fmin(ir_day + 0.6 * hours, np.where(is_day, ir, np.nan))
    ir_night = np.fmin(ir_night + 0.6 * hours, np.where(~is_day & (ir >= IR_NIGHT_FLOOR), ir, np.nan))
    return vis_clear.astype(np.float32), ir_day.astype(np.float32), ir_night.astype(np.float32)


def smoothstep(edge0, edge1, x):
    t = np.clip((x - edge0) / (edge1 - edge0), 0, 1)
    return t * t * (3 - 2 * t)


def _npy(array):
    stream = io.BytesIO()
    np.save(stream, array)
    return stream.getvalue()


def live_clouds(now, gfs_cloud, gfs_low, aerosol=None, sea_ice=None, gfs_skin=None):
    """Observed global cloud cover for right now from NOAA GMGSI.

    Visible (daytime) and 10.7 um infrared counts are compared with decaying
    clear-sky composites kept on disk (the darkest visible albedo and the
    warmest infrared recently seen at each place), so deserts, snow and ice
    stay clear and clouds are departures from the surface; the visible
    fields of neighbouring satellites are matched at the mosaic's seams.
    Day: visible, backed by cold infrared; night: infrared, plus the GFS
    model's cloud where warm low cloud is invisible to infrared; beyond the
    mosaic (the poles) GFS. Returns RGBA uint8 (R cover; G sea-ice
    concentration when `sea_ice` is given, else cloud-top coldness; B and A
    the aerosol when `aerosol` is given, else observed fraction and 1), the
    observation time, the observed deep convection on the 0.25 degree
    weather grid (`steer_storms`) and what the cloud is (`cloud_properties`).
    `gfs_skin` (K, 0.25 degree), when given, bounds the infrared clear-sky
    reference over open water.
    """
    vis_url, vis_hour = gmgsi_latest("VIS", now)
    ir_url, ir_hour = gmgsi_latest("LW", now)
    vis = gmgsi_equirect(download(vis_url, limit=40_000_000), "VIS")
    ir = gmgsi_equirect(download(ir_url, limit=40_000_000), "LW")
    observed = datetime.fromtimestamp(min(vis_hour.timestamp(), ir_hour.timestamp()), timezone.utc) + timedelta(minutes=5)
    return cloud_cover(now, vis, ir, vis_hour + timedelta(minutes=5), observed, gfs_cloud, gfs_low,
                       aerosol, sea_ice, gfs_skin)


def cloud_fraction(excess):
    """Share of a ~8 km pixel that is cloud, from how much brighter than
    clear ground it is: broken cloud mixes in-cloud albedo (~0.35-0.5 for
    small cumulus) with the clear surface, so the share grows linearly with
    the excess. The old S-curve (smoothstep 0.02-0.45) counted a trade
    cumulus field at 25 % as 9 %, and ISS photos showed broken cloud over
    sea the renderer drew clear."""
    return np.clip((excess - 0.02) / 0.35, 0.0, 1.0)


def _bt(counts):
    return np.where(counts <= 176.0, (660.0 - counts) / 2.0, 418.0 - counts)


PROPS_SIZE = (2048, 1024)
# Thin-cloud veil from the infrared alone (`cloud_properties`, alpha):
# optical depth of the thin cloud a cell holds against how much colder than
# its clear-sky reference the 10.7 um cell is, fitted to the GOES-19/18
# daytime veil (cloud_veil.py) over cells with little opaque cover, |lat| <
# 60 (5 Nov 2026 14-21Z GMGSI replay).
# Open water only: over land the clear reference swings with the day (at
# 7 am the ground still sits at its night composite) and the estimate drew
# an even grey haze over morning Australia (held out: correlation 0.48).
# Mean GOES veil per 2 K bin of 628 k sea cells (14-17Z), less its 0.25
# floor (GOES also reports thin cloud where the infrared is warmer than
# clear sky). Held out (18-21Z): correlation 0.57 with the GOES veil, RMS
# error 0.57 against 0.83 for no veil, the only choice outside GOES before.
# Thin cloud the mosaic calls clear. Over the storm-track oceans, where
# MODIS sees cloud on 90-99 % of days, Sen's live ISS camera (2026-11-07,
# 40-51 S) shows no clear sea anywhere: every gap is grey-blue under thin
# cloud, where the opaque cover left navy holes. There a veil of this
# optical depth fills what the cover leaves clear, faded in over these
# monthly cloud fractions (clear trade seas, ~0.3-0.8, keep their sea).
THIN_FLOOR_TAU = 3.0
THIN_FLOOR_CLIMATOLOGY = (0.82, 0.95)


def climatology_cloud_fraction(now, size):
    """MODIS monthly cloud fraction at `now` (the two nearest months,
    centred mid-month, blended) on a `size` (width, height) grid, from
    <data>/climate (cloud_climatology.py); None without it."""
    folder = DATA / "climate"
    try:
        meta = json.loads((folder / "clouds-monthly.json").read_text())
        months = np.fromfile(folder / "clouds-monthly.u8", np.uint8)
    except (OSError, ValueError):
        return None
    width, height = int(meta.get("width", 720)), int(meta.get("height", 360))
    if months.size != 12 * width * height:
        return None
    months = months.reshape(12, height, width).astype(np.float32) / 255.0
    phase = ((now.timestamp() - 946_684_800.0) / 31_556_952.0) % 1.0 * 12.0 - 0.5
    first = int(np.floor(phase)) % 12
    weight = float(phase - np.floor(phase))
    blend = months[first] * (1.0 - weight) + months[(first + 1) % 12] * weight
    return np.asarray(Image.fromarray(blend).resize(size, Image.Resampling.BILINEAR))


CIRRUS_COLD_K = (-3.0, -1.0, 1.0, 3.0, 5.0, 7.0, 9.0, 11.0, 13.0, 15.0, 17.0)
CIRRUS_TAU = (0.0, 0.13, 0.51, 0.69, 0.73, 0.77, 0.83, 0.91, 0.98, 1.03, 1.05)


def cloud_properties(cover, vis_excess, vis_cloud, vis_surface, ir, ir_cold, day, fill, edge, sea=None, climatology=None):
    """What the cloud in each pixel is, for the renderer (`clouds-props`,
    2048x1024 BGRA): R top height (km / 16), G optical thickness (0 a thin
    veil, 1 an opaque deck), B ice share (high and thin: cirrus), A 1.

    Height is how much colder than the clear surface the 10.7 um top is, at
    6.5 K a km, credited to the cloudy share of the pixel; thin cirrus reads
    low (it lets warmth through), deep convection right. Thickness is the
    in-cloud albedo by day (the excess over clear divided among the cloudy
    share); at night only height speaks for it. Where the model filled the
    observation, a mid-level default.

    Alpha is the thin-cloud veil the opaque cover leaves out, as
    255 * (1 - tau / 4) (cloud_veil.to_alpha): from the infrared by day
    (CIRRUS_COLD_K) over open water (`sea`, boolean; None: nowhere), so the
    seas around Asia, Africa and Europe get the veils GOES measures off the
    Americas; the GOES veil replaces it where GOES saw. Over open water
    where the month's `climatology` (cloud fraction on the properties'
    grid) is high, at least a thin veil (THIN_FLOOR_TAU): the storm tracks'
    clear-looking sea is under thin cloud."""
    cold = np.nan_to_num(_bt(ir_cold) - _bt(ir), nan=0.0)
    share = np.clip(cover, 0.3, 1.0)
    top = np.clip(cold / 6.5 / share, 0.5, 15.0)
    in_cloud = np.clip(np.nan_to_num(vis_surface + np.maximum(vis_excess, 0.0)
                                     / np.maximum(np.nan_to_num(vis_cloud), 0.25), nan=0.0), 0.0, 1.0)
    night_thickness = 0.45 + 0.55 * smoothstep(3.0, 11.0, top)
    thickness = np.where(np.isfinite(vis_excess), day * smoothstep(0.12, 0.7, in_cloud) + (1 - day) * night_thickness,
                         night_thickness)
    ice = smoothstep(5.5, 8.5, top) * (1.0 - smoothstep(0.35, 0.8, thickness))
    model = np.clip(fill + (1.0 - edge), 0.0, 1.0)
    top = model * 3.0 + (1.0 - model) * top
    thickness = model * 0.7 + (1.0 - model) * thickness
    ice = (1.0 - model) * ice
    width, height = PROPS_SIZE
    def shrink(field, weight=None):
        if weight is None:
            return np.asarray(Image.fromarray(np.asarray(field, np.float32)).resize(PROPS_SIZE, Image.Resampling.BOX))
        # Weighted by cover, so clear ground does not pull a cloud's
        # height and thickness down at its edges.
        num = np.asarray(Image.fromarray(np.asarray(field * weight, np.float32)).resize(PROPS_SIZE, Image.Resampling.BOX))
        den = np.asarray(Image.fromarray(np.asarray(weight, np.float32)).resize(PROPS_SIZE, Image.Resampling.BOX))
        return np.where(den > 1e-3, num / np.maximum(den, 1e-3), shrink(field))
    weight = np.clip(cover, 0.02, 1.0).astype(np.float32)
    cell_cover = shrink(cover)
    lat = 90.0 - (np.arange(height) + 0.5) * 180.0 / height
    veil = (np.interp(shrink(cold), CIRRUS_COLD_K, CIRRUS_TAU)
            * (1.0 - smoothstep(0.3, 0.6, cell_cover))          # opaque cover draws itself
            * smoothstep(0.0, 0.2, shrink(day))                 # by day, as the GOES veil
            * (1.0 - shrink(model))                             # not over the model's fill
            * smoothstep(65.0, 55.0, np.abs(lat))[:, None]      # polar inversions fool it
            * (smoothstep(0.5, 1.0, shrink(sea)) if sea is not None else 0.0))
    if climatology is not None and sea is not None:
        floor = THIN_FLOOR_TAU * smoothstep(*THIN_FLOOR_CLIMATOLOGY, climatology) * smoothstep(0.5, 1.0, shrink(sea))
        veil = np.maximum(veil, floor)
    props = np.stack([shrink(top, weight) / 16.0, shrink(thickness, weight), shrink(ice, weight),
                      1.0 - np.clip(veil / 4.0, 0.0, 1.0)], axis=-1)
    return np.round(np.clip(props, 0, 1) * 255).astype(np.uint8)


def _upsample(field):
    return np.asarray(Image.fromarray(np.round(np.clip(field, 0, 1) * 255).astype(np.uint8))
                      .resize(CLOUD_SIZE, Image.Resampling.BICUBIC)) / 255.0


def cloud_cover(now, vis, ir, vis_time, observed, gfs_cloud, gfs_low, aerosol=None, sea_ice=None, gfs_skin=None):
    """`live_clouds` from GMGSI fields already on the grid (visible and
    infrared counts, NaN where missing), updating the clear-sky composites."""
    cosine = solar_cosine(vis_time, CLOUD_SIZE)
    # Counts are ~255 sqrt(reflectance); normalise by the solar cosine.
    albedo = (vis / 255.0) ** 2 / np.maximum(cosine, 0.12)
    albedo[cosine < 0.1] = np.nan
    state = DATA / "weather" / "clearsky.npz"
    nan = np.full(albedo.shape, np.nan, np.float32)
    try:
        stored = np.load(state)
        vis_clear = stored["vis"].astype(np.float32)
        ir_day, ir_night = stored["ir_day"].astype(np.float32), stored["ir_night"].astype(np.float32)
        hours = min(max((now.timestamp() - float(stored["time"])) / 3600, 0), 72)
        if vis_clear.shape != albedo.shape or ir_day.shape != albedo.shape or ir_night.shape != albedo.shape:
            raise ValueError("clear-sky composite of another size")
    except Exception:
        # Only a cache: any unreadable state (a truncated or foreign file
        # raises zipfile.BadZipFile or EOFError, not OSError) starts over
        # instead of stopping every update.
        vis_clear, ir_day, ir_night, hours = nan.copy(), nan.copy(), nan.copy(), 0
    # A composite poisoned by a broken file (see GMGSI_BROKEN_SECTOR) is
    # forgotten before it is used, not only in the stored copy.
    ir_night = np.where(ir_night >= IR_NIGHT_FLOOR, ir_night, np.nan)
    is_day = cosine > 0.1
    lat = 90.0 - (np.arange(CLOUD_SIZE[1]) + 0.5) * 180.0 / CLOUD_SIZE[1]
    ir_fallback = np.broadcast_to((65 + 60 * (np.abs(lat) / 72.0) ** 2)[:, None], albedo.shape)
    water = water_mask(CLOUD_SIZE)
    ocean = np.zeros(albedo.shape, bool) if water is None else water.copy()
    if sea_ice is not None:
        ocean &= sea_ice < 0.15
    # Clear ground is coldest near sunrise and warmest after noon, and where
    # it sits in that cycle varies by region (a dry plateau is still at its
    # night temperature at 10 am). Cloud is what is colder than the night
    # composite; colder only than the afternoon one, it counts where the
    # visible also brightens (thin cirrus at the edge of a deck). Cool morning
    # ground is then never cloud, and no edge follows the terminator, which
    # switching composites at sunrise drew.
    ir_cold = np.where(np.isfinite(ir_night), ir_night, np.where(np.isfinite(ir_day), ir_day, ir_fallback))
    ir_warm = np.where(np.isfinite(ir_day), ir_day, ir_cold)
    if gfs_skin is not None:
        # The composites keep the warmest recently seen, which is a cloud
        # top where cloud sat for two days (the ITCZ, storm tracks). Over
        # open water clear sky is never 10 K colder than the sea surface at
        # 10.7 um (water vapour takes 1-7 K), so the reference may not be
        # colder than that; land skin swings too far within a model step.
        sea = brightness_temperature_counts(np.asarray(Image.fromarray(np.asarray(gfs_skin, np.float32))
                                                       .resize(CLOUD_SIZE, Image.Resampling.BILINEAR)) - 10.0)
        ir_cold = np.where(ocean, np.minimum(ir_cold, sea), ir_cold)
        ir_warm = np.where(ocean, np.minimum(ir_warm, sea), ir_warm)
    # Until a composite exists, fall back to fixed surface guesses.
    vis_surface = np.where(np.isfinite(vis_clear), np.minimum(vis_clear, 0.45), 0.12)
    # Open water is the modelled clear ocean (with its glint), raised by up
    # to 0.08 where the composite says it is consistently brighter (shallow
    # banks, silt). Ice-covered sea keeps the composite.
    ocean_albedo, _ = clear_ocean_albedo(vis_time, CLOUD_SIZE)
    ocean_surface = np.maximum(ocean_albedo, np.fmin(vis_clear, ocean_albedo + 0.08))
    vis_surface = np.where(ocean, ocean_surface, vis_surface)
    # The modelled reference cannot tell a satellite looking toward the Sun
    # (glint, haze) from one looking away any better than the composite
    # did: match the two at every seam of the mosaic.
    vis_excess = balance_satellites(albedo - vis_surface)
    # Dust and smoke brighten the sea too (~0.08 per unit optical depth at
    # these angles), and they are drawn as haze, not cloud.
    if aerosol is not None:
        vis_excess = vis_excess - np.where(ocean, 0.08 * _upsample(aerosol[0] / 4.0) * 4.0, 0.0)
    vis_cloud = cloud_fraction(vis_excess)
    day = smoothstep(0.10, 0.34, cosine)
    brightened = day * np.nan_to_num(smoothstep(0.0, 0.02, vis_excess))
    ir_cloud = np.fmax(smoothstep(16.0, 60.0, ir - ir_cold), brightened * smoothstep(16.0, 60.0, ir - ir_warm))
    # Composites relax upward (brighter / colder) unless re-observed clear,
    # so snowfall or a wet season is followed. Infrared keeps day and night
    # composites: clear deserts are ~30 counts warmer in the afternoon than
    # before dawn.
    ir_clear = ~(np.nan_to_num(ir - ir_cold, nan=0.0) > 8.0)
    vis_clear, ir_day, ir_night = relax_clear_sky(vis_clear, ir_day, ir_night, hours, albedo, ir, is_day, ir_clear)
    state.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=state.parent, prefix=".incoming-", suffix=".npz", delete=False) as stream:
        temporary = Path(stream.name)
        try:
            np.savez_compressed(stream, vis=vis_clear.astype(np.float16), ir_day=ir_day.astype(np.float16),
                                ir_night=ir_night.astype(np.float16), time=now.timestamp())
            stream.flush()
            os.fsync(stream.fileno())
            os.replace(temporary, state)
        finally:
            temporary.unlink(missing_ok=True)
    upsample = _upsample
    # The model's low cloud is 0 or 100 % in whole 0.25 degree cells; drawn
    # at 80 % it made flat plateaus with stepped edges over the night side.
    low_soft = np.asarray(Image.fromarray(np.round(np.clip(gfs_low, 0, 1) * 255).astype(np.uint8))
                          .filter(ImageFilter.GaussianBlur(1.5)), dtype=np.float32) / 255.0
    # Beyond the mosaic (|lat| > 72.7) the cover is the model's alone, and it
    # comes as 0, ~0.5 or 1 in whole 0.25 degree cells; near the pole a cell
    # is 28 x 5 km, so its steps drew rectangular patches and a flat disk
    # over Antarctica. Smoothed like the low layer, to the equator's ground
    # resolution (a longitude box of 1/cos(latitude) cells) and ~40 km.
    gfs_soft = polar_resample(np.round(np.clip(gfs_cloud, 0, 1) * 255).astype(np.uint8))
    gfs_soft = np.asarray(Image.fromarray(np.pad(gfs_soft, ((0, 0), (6, 6)), mode="wrap"))
                          .filter(ImageFilter.GaussianBlur(1.5)), dtype=np.float32)[:, 6:-6] / 255.0
    gfs, low = upsample(gfs_soft), upsample(low_soft)
    # Infrared cannot see warm low cloud: at night the model's low layer
    # stands in for it (never its high cloud, which infrared observes).
    # Where the visible segment is missing by day, the infrared carries it.
    ir_seen = np.nan_to_num(ir_cloud)
    cover = day * np.where(np.isfinite(vis_cloud), np.fmax(vis_cloud, 0.85 * ir_seen), ir_seen) \
        + (1 - day) * np.fmax(ir_seen, 0.8 * low)
    missing = ~np.isfinite(ir)
    # Feather the model fill into the observation over ~2.5 degrees, so a
    # missing satellite segment leaves no straight seam.
    feather = np.asarray(Image.fromarray((missing * 255).astype(np.uint8))
                         .filter(ImageFilter.GaussianBlur(28)), dtype=np.float32) / 255.0
    fill = np.maximum(missing.astype(np.float32), np.clip(2.0 * feather, 0.0, 1.0))
    cover = fill * gfs + (1.0 - fill) * np.nan_to_num(cover)
    height = np.where(missing, 0.3 * gfs, smoothstep(90.0, 215.0, np.nan_to_num(ir)))
    # Blend the mosaic edge (+-72.7 deg) into the model over ~2 degrees.
    edge = smoothstep(72.7, 70.5, np.abs(lat))[:, None]
    cover = edge * cover + (1 - edge) * gfs
    if aerosol is None:
        extra = [1.0 - missing.astype(np.float32), np.ones_like(cover)]
    else:
        aod, angstrom = aerosol
        extra = [upsample((angstrom + 0.5) / 3.0), upsample(np.sqrt(aod / 4.0))]
    rgba = np.stack([cover, height if sea_ice is None else sea_ice, *extra], axis=-1)
    props = cloud_properties(cover, vis_excess, vis_cloud, vis_surface, ir, ir_cold, day, fill, edge, ocean,
                             climatology_cloud_fraction(now, PROPS_SIZE))
    return np.round(np.clip(rgba, 0, 1) * 255).astype(np.uint8), int(observed.timestamp()), \
        deep_convection(ir, ir_cold, lat), props


def deep_convection(ir, ir_cold, lat):
    """Observed thunderstorm tops on the 1440x720 weather grid, 0-1: the
    coldest 1 % of infrared counts between 50 S and 50 N (where thunderstorms
    live) that are also well colder than the clear-sky composite. Relative
    to the day's own distribution, so it needs no count calibration."""
    tropics = (np.abs(lat) < 50.0)[:, None]
    band = np.isfinite(ir) & tropics
    if not band.any():
        return np.zeros((720, 1440), np.float32)
    # Never warmer than mid-level cloud (clear tropical ground is ~65 counts,
    # the coldest tops ~215), so a quiet day has no storms to steer to.
    threshold = max(np.percentile(ir[band], 99.0), 175.0)
    cold = smoothstep(threshold - 8.0, threshold + 4.0, np.nan_to_num(ir)) * tropics \
        * np.nan_to_num(smoothstep(30.0, 60.0, ir - ir_cold))
    image = Image.fromarray(np.round(np.clip(cold, 0, 1) * 255).astype(np.uint8))
    return np.asarray(image.resize((1440, 720), Image.Resampling.BOX), dtype=np.float32) / 255.0


LIGHTNING_FULL = 2.0   # flashes in a cell (decayed, lightning_glm.py) that make a full storm


def steer_storms(packed, convection, lightning=None):
    """Put the model's thunderstorms where the satellites see them. GFS
    places convection only roughly: on 2026-10-08 one in ten of the coldest
    observed tops had a model storm, and a fifth of the flash rate fell on
    clear sky, where the renderer hides it. Where the model has instability
    within ~1 degree, an observed cold top becomes a storm: cloud, CAPE and
    rain (all three drive the renderer's lightning) are raised there. Model
    storms with no observed cold top within ~2 degrees keep a quarter of
    their rain, so storms move rather than multiply (the model's global
    flash rate is already above climatology). Nothing accumulates: the
    input is the raw model.

    `lightning` is (flashes per cell, where a lightning mapper watches), from
    lightning_glm.build: where one watches, the storms are where it saw
    flashes (within ~0.5 degree) and nowhere else; cold tops and the model
    decide only outside its view."""
    if convection is None and lightning is None:
        return packed
    out = packed.astype(np.float32)
    storm, keep = 0.0, 1.0
    if convection is not None:
        nearby_cape = np.asarray(Image.fromarray(packed[:, :, 1]).filter(ImageFilter.MaxFilter(9)), dtype=np.float32)
        storm = np.clip(convection * smoothstep(5.0, 25.0, nearby_cape), 0, 1)
        nearby_cold = np.asarray(Image.fromarray(np.round(convection * 255).astype(np.uint8))
                                 .filter(ImageFilter.MaxFilter(17)), dtype=np.float32) / 255.0
        keep = 0.25 + 0.75 * smoothstep(0.05, 0.3, nearby_cold)
    if lightning is not None:
        density, watched = lightning
        seen = Image.fromarray(np.round(np.clip(density / LIGHTNING_FULL, 0, 1) * 255).astype(np.uint8))
        flash_storm = np.asarray(seen.filter(ImageFilter.MaxFilter(5)), dtype=np.float32) / 255.0
        nearby_seen = np.asarray(seen.filter(ImageFilter.MaxFilter(17)), dtype=np.float32) / 255.0
        storm = watched * flash_storm + (1.0 - watched) * storm
        keep = watched * (0.25 + 0.75 * smoothstep(0.05, 0.3, nearby_seen)) + (1.0 - watched) * keep
    out[:, :, 2] *= keep
    for channel, level in ((0, 0.85), (1, 0.40), (2, 0.55)):
        out[:, :, channel] = np.maximum(out[:, :, channel], storm * level * 255)
    return np.round(out).astype(np.uint8)


RETAIN_CLOUDS_SECONDS = 24 * 3600


def retained_cloud_metadata(existing, now):
    """Keep a verified, still-fresh observation across a temporary fetch failure.

    Preserve observation times: a new GFS generation must not make old clouds,
    aerosols or sea ice appear newer. Match the renderer's one-day cloud limit
    (LIVE_CLOUDS_MAX_AGE_SECONDS in src/weather.rs).
    """
    try:
        if existing.get("packing_version") != 4 or not existing.get("clouds_unix_utc"):
            return {}
        if abs(now.timestamp() - existing["clouds_unix_utc"]) >= RETAIN_CLOUDS_SECONDS:
            return {}
        path = Path(existing["clouds_texture"])
        digest, size = file_sha256(path)
        if size != CLOUD_SIZE[0] * CLOUD_SIZE[1] * 4 or digest != existing["clouds_sha256"]:
            return {}
        if not Path(str(path) + ".json").is_file():
            return {}
    except (OSError, KeyError, TypeError, ValueError):
        return {}
    extra = {"aerosol_unix_utc", "aerosol_source", "sea_ice_unix_utc", "sea_ice_source"}
    return {key: value for key, value in existing.items() if key.startswith("clouds_") or key in extra}


def carry_clouds(clouds, props, props_alpha, convection, cycle, clouds_utc, now, cloud_g=False):
    """The observed cover (R of `clouds`, and G when it holds the cloud-top
    coldness rather than sea ice: `cloud_g`; aerosol stays), its
    properties and veil, and the observed storms, moved on by the GFS wind
    at their cloud tops to the middle of the half hour this job's
    generation is shown (cloud_wind.py). Returns them, the same move for
    the observed structure (None when there is nothing to carry) and the
    seconds carried."""
    import cloud_wind
    seconds = cloud_wind.seconds_to_carry(clouds_utc, now.timestamp())
    if seconds <= 0.0:
        return clouds, props, props_alpha, convection, None, 0.0
    rows, cols = clouds.shape[0] // props.shape[0], clouds.shape[1] // props.shape[1]
    cover_cells = (clouds[:, :, 0].astype(np.float32) / 255.0).reshape(
        props.shape[0], rows, props.shape[1], cols).mean(axis=(1, 3))
    u, v, valid = cloud_wind.build(cycle, datetime.fromtimestamp(clouds_utc, timezone.utc),
                                   props[:, :, 0].astype(np.float32) / 255.0 * 16.0, download, decode_grib,
                                   cover=cover_cells)
    move = lambda field: cloud_wind.warp(field, u, v, seconds)
    clouds = clouds.copy()
    moving = [0, 1] if cloud_g else [0]
    clouds[:, :, moving] = move(clouds[:, :, moving])
    props, props_alpha = move(props), move(np.asarray(props_alpha))
    if convection is not None:
        convection = move(convection)
    # The structure's 0 means "no imagery": nearest texel, never blended.
    carry = lambda field: cloud_wind.warp(field, u, v, seconds, linear=False)
    print(f"clouds carried {seconds / 60:.0f} min along the GFS {valid:%H}Z wind at their tops",
          file=sys.stderr, flush=True)
    return clouds, props, props_alpha, convection, carry, seconds


def weather():
    try:
        ensure_cloud_noise()
    except (OSError, ValueError) as error:
        print(f"Cloud noise texture not upgraded: {error}", file=sys.stderr, flush=True)
    now = datetime.now(timezone.utc)
    cycle = now.replace(hour=now.hour // 6 * 6, minute=0, second=0, microsecond=0)
    existing_path = DATA / "weather" / "current.json"
    try:
        existing = json.loads(existing_path.read_text()) if existing_path.exists() else {}
        if not isinstance(existing, dict):
            raise ValueError("not a JSON object")
    except (OSError, ValueError) as error:
        print(f"current.json unreadable, starting afresh: {error}", file=sys.stderr, flush=True)
        existing = {}
    last_error = None
    for offset in range(9):
        candidate = cycle - timedelta(hours=6 * offset)
        base = f"https://noaa-gfs-bdp-pds.s3.amazonaws.com/gfs.{candidate:%Y%m%d}/{candidate:%H}/atmos/gfs.t{candidate:%H}z.pgrb2.0p25.f000"
        try:
            raw_fields = DATA / "weather" / "gfs-fields.npy"
            cached = existing.get("valid_unix_utc") == int(candidate.timestamp()) and existing.get("packing_version") == 4 and (DATA / "weather" / "gfs-low-cloud.npy").exists() and (DATA / "weather" / "gfs-skin.npy").exists()
            # The cycle already shown needs nothing from the model's server
            # (but its wind, if that was never fetched): a connection reset
            # on its index sent the job back to the cycle before it
            # (2026-11-10: the 00Z fields were replaced by the 18Z ones).
            ranges = None
            if not cached or not (DATA / "weather" / "gfs-wind.npy").exists():
                try:
                    ranges = select_ranges(download(base + ".idx", limit=200_000).decode())
                except Exception:
                    if not cached:
                        raise
            if cached:
                if raw_fields.exists():
                    # The model fields as decoded: the texture holds storms
                    # steered onto the last observation, which must not compound.
                    packed = np.load(raw_fields)
                    if packed.shape != (720, 1440, 3) or packed.dtype != np.uint8:
                        raise ValueError("cached weather fields malformed")
                else:
                    # Written before storms were steered: the raw model.
                    old = Path(existing["texture"]).read_bytes()
                    if hashlib.sha256(old).hexdigest() != existing["sha256"]:
                        raise ValueError("cached weather checksum mismatch")
                    packed = np.frombuffer(old, np.uint8).reshape(720, 1440, 4)[:, :, 2::-1].copy()
                    atomic_bytes(raw_fields, _npy(packed))
                if ranges and "u10" in ranges and "v10" in ranges:
                    # A cycle cached before the wind was fetched: fetch it now.
                    try:
                        u10, v10 = (decode_grib(download(base, limit=10_000_000, byte_range=ranges[name]), candidate) for name in ("u10", "v10"))
                        atomic_bytes(DATA / "weather" / "gfs-wind.npy", _npy(np.stack((u10, v10), axis=-1).astype(np.float16)))
                    except Exception as error:  # optional: never a failure
                        print(f"10 m wind not fetched for the cached cycle: {error}", file=sys.stderr, flush=True)
            else:
                fields = {name: decode_grib(download(base, limit=10_000_000, byte_range=span), candidate) for name, span in ranges.items()}
                # Extinction for a mixed ice/liquid column; do not render thin
                # 100%-coverage cirrus as an opaque white cloud deck.
                cloud = np.clip(fields["cloud"] / 100, 0, 1) * (1 - np.exp(-75 * np.maximum(fields["water"], 0)))
                # Smooth grid-cell boundaries once offline, with periodic longitude.
                padded = np.pad(np.round(cloud * 255).astype(np.uint8), ((0, 0), (3, 3)), mode="wrap")
                cloud = np.asarray(Image.fromarray(padded).filter(ImageFilter.GaussianBlur(0.7)))[:, 3:-3] / 255
                cape = np.clip(fields["cape"] / 4000, 0, 1)
                rain = np.clip(np.log1p(np.maximum(fields["rain"], 0) * 3600) / math.log(51), 0, 1)
                packed = np.round(np.stack((cloud, cape, rain), axis=-1) * 255).astype(np.uint8)
                atomic_bytes(raw_fields, _npy(packed))
                low_cloud = np.clip(fields["low"] / 100, 0, 1)
                atomic_bytes(DATA / "weather" / "gfs-low-cloud.npy", _npy(low_cloud.astype(np.float16)))
                atomic_bytes(DATA / "weather" / "gfs-skin.npy", _npy(np.clip(fields["skin"], 150, 350).astype(np.float32)))
                if "u10" in fields and "v10" in fields:
                    atomic_bytes(DATA / "weather" / "gfs-wind.npy",
                                 _npy(np.stack((fields["u10"], fields["v10"]), axis=-1).astype(np.float16)))
                else:
                    (DATA / "weather" / "gfs-wind.npy").unlink(missing_ok=True)
            try:
                aurora, aurora_utc = aurora_field()
            except Exception as error:  # optional: never a failure
                print(f"OVATION unavailable, aurora disabled: {error}", file=sys.stderr, flush=True)
                aurora, aurora_utc = np.zeros((720, 1440), dtype=np.uint8), 0
            generation = DATA / "weather" / f"{candidate:%Y%m%dT%H}-{int(now.timestamp())}"
            # The cycle's 10 m wind, for the renderer's sea roughness
            # (wind.bgra, named in the manifest as wind_texture).
            wind_meta = {}
            wind = None
            try:
                wind = np.load(DATA / "weather" / "gfs-wind.npy").astype(np.float32)
                if wind.shape != (720, 1440, 2):
                    wind = None
                    raise ValueError("cached wind malformed")
                wind_asset = preview(generation, "wind", wind_texels(wind[..., 0], wind[..., 1]))
                wind_meta = {"wind_texture": str(generation / wind_asset["file"]), "wind_sha256": wind_asset["sha256"],
                             "wind_unix_utc": int(candidate.timestamp()),
                             "wind_channels": {"r": "10 m wind speed / 30 m/s", "g": "0.5 + eastward wind / 120 m/s",
                                               "b": "0.5 + northward wind / 120 m/s"}}
            except (OSError, ValueError) as error:
                print(f"10 m wind unavailable, the sea keeps one roughness: {error}", file=sys.stderr, flush=True)
            clouds_meta = retained_cloud_metadata(existing, now)
            convection = None
            try:
                try:
                    low_cloud = np.load(DATA / "weather" / "gfs-low-cloud.npy").astype(np.float32)
                except (OSError, ValueError):
                    low_cloud = packed[:, :, 0] / 255.0
                try:
                    skin = np.load(DATA / "weather" / "gfs-skin.npy").astype(np.float32)
                    if skin.shape != (720, 1440):
                        raise ValueError("cached skin temperature malformed")
                except (OSError, ValueError):
                    skin = None
                try:
                    aod, angstrom, aerosol_utc = aerosol_field(now)
                    aerosol = (aod, angstrom)
                except Exception as error:  # optional: never a failure
                    print(f"GEFS-Aerosols unavailable, climatological haze stays: {error}", file=sys.stderr, flush=True)
                    aerosol, aerosol_utc = None, 0
                try:
                    sea_ice, sea_ice_utc = sea_ice_field(now)
                except Exception as error:  # optional: never a failure
                    print(f"OSI SAF sea ice unavailable, oceans stay open: {error}", file=sys.stderr, flush=True)
                    sea_ice, sea_ice_utc = None, 0
                clouds, clouds_utc, convection, props = live_clouds(now, packed[:, :, 0] / 255.0, low_cloud, aerosol, sea_ice, skin)
                # Thin cloud the opaque cover leaves out: GOES-19/18 optical
                # depth of the same hour in the properties' alpha
                # (cloud_veil.py; 255 = no veil, as before it existed).
                # Elsewhere the infrared's estimate (cloud_properties).
                props_alpha = props[:, :, 3]
                if os.environ.get("EARTH_NATIVE_NO_CLOUD_VEIL"):
                    props_alpha = np.full_like(props_alpha, 255)
                else:
                    try:
                        import cloud_veil
                        veil, veil_share, view = cloud_veil.build(
                            datetime.fromtimestamp(clouds_utc, timezone.utc), PROPS_SIZE,
                            log=lambda message: print(message, file=sys.stderr, flush=True), with_mask=True)
                        if veil_share > 0.0:
                            # GOES fades into the infrared estimate over the
                            # outer 8 degrees of its disk (no step at 66).
                            near = smoothstep(math.cos(math.radians(cloud_veil.MAX_CENTRAL_DEG)),
                                              math.cos(math.radians(cloud_veil.MAX_CENTRAL_DEG - 8.0)), view)
                            props_alpha = np.round(near * cloud_veil.to_alpha(veil)
                                                   + (1.0 - near) * props_alpha).astype(np.uint8)
                    except Exception as error:  # an enhancement, never a failure
                        print(f"thin cloud veil unavailable, opaque cover only: {error}", file=sys.stderr, flush=True)
                # The observation as it stands in the middle of the half hour
                # it is shown: moved on by the GFS wind at its cloud tops
                # (cloud_wind.py). Without the wind it stays where observed.
                carry, carried = None, 0.0
                if not os.environ.get("EARTH_NATIVE_NO_CLOUD_WIND"):
                    try:
                        clouds, props, props_alpha, convection, carry, carried = carry_clouds(
                            clouds, props, props_alpha, convection, candidate, clouds_utc, now,
                            cloud_g=sea_ice is None)
                    except Exception as error:  # an enhancement, never a failure
                        print(f"cloud wind unavailable, the cover stays where observed: {error}", file=sys.stderr, flush=True)
                clouds_asset = preview(generation, "clouds", clouds[:, :, :3], alpha=clouds[:, :, 3])
                # Read by the renderer beside the clouds (<clouds>-props.bgra).
                preview(generation, "clouds-props", props[:, :, :3], alpha=props_alpha)
                # Where inside the ~8 km cover the cloud is, from the 1 km
                # geostationary imagery of the same hour (<clouds>-detail.bc4,
                # cloud_detail.py); without it the renderer keeps its noise.
                if not os.environ.get("EARTH_NATIVE_NO_CLOUD_DETAIL"):
                    try:
                        import cloud_detail
                        detail, detail_meta, share = cloud_detail.build(
                            datetime.fromtimestamp(clouds_utc, timezone.utc),
                            log=lambda message: print(message, file=sys.stderr, flush=True), water=water_mask(),
                            carry=carry)
                        if share > 0.05:
                            atomic_bytes(generation / "clouds-detail.bc4", detail)
                            atomic_json(generation / "clouds-detail.bc4.json", detail_meta)
                    except Exception as error:  # imagery is an enhancement, never a failure
                        print(f"observed cloud structure unavailable, noise stays: {error}", file=sys.stderr, flush=True)
                # The surface's state today, read by the renderer beside the
                # clouds (<clouds>-snow.bgra): snow on land and ice on lakes
                # (NOAA IMS 1 km, snow_cover.py; without it the ground keeps
                # its season), how fast the wind blows over the sea (without
                # it the sea keeps one roughness) and how much of the summer
                # green is gone (surface_state.py; without the monthly NDVI
                # of vegetation_climatology.py the land stays as mapped).
                surface, known = None, False
                if not os.environ.get("EARTH_NATIVE_NO_SNOW"):
                    try:
                        import snow_cover
                        surface, _snow_utc = snow_cover.build(now, download, DATA / "weather",
                            log=lambda message: print(message, file=sys.stderr, flush=True))
                        surface, known = surface.copy(), True
                    except Exception as error:  # an enhancement, never a failure
                        print(f"IMS snow unavailable, the ground keeps its season: {error}", file=sys.stderr, flush=True)
                if surface is None:
                    surface = np.zeros((CLOUD_SIZE[1], CLOUD_SIZE[0], 4), np.uint8)
                    surface[..., 3] = 255
                if wind is not None:
                    try:
                        import surface_state
                        surface[..., 2] = surface_state.wind_channel(wind[..., 0], wind[..., 1], CLOUD_SIZE)
                        known = True
                    except Exception as error:  # an enhancement, never a failure
                        print(f"sea wind not packed, the sea keeps one roughness: {error}", file=sys.stderr, flush=True)
                try:
                    months = np.fromfile(DATA / "climate" / "ndvi-monthly.u8", np.uint8)
                    if months.size != 12 * 720 * 1440:
                        raise ValueError("ndvi-monthly.u8 is not 12 x 720 x 1440 bytes")
                    import surface_state
                    surface[..., 3] = surface_state.season_channel(months.reshape(12, 720, 1440), now.timetuple().tm_yday, CLOUD_SIZE)
                    known = True
                except FileNotFoundError:
                    pass                        # not built: the land stays as mapped
                except Exception as error:      # an enhancement, never a failure
                    print(f"season not packed, the land stays as mapped: {error}", file=sys.stderr, flush=True)
                if known:
                    preview(generation, "clouds-snow", surface[:, :, :3], alpha=surface[:, :, 3])
                clouds_meta = {"clouds_texture": str(generation / clouds_asset["file"]), "clouds_sha256": clouds_asset["sha256"],
                               "clouds_unix_utc": clouds_utc, "clouds_source": "NOAA-NESDIS-GMGSI-VIS-LW+GFS",
                               "clouds_carried_seconds": int(round(carried)),
                               "clouds_width": CLOUD_SIZE[0], "clouds_height": CLOUD_SIZE[1],
                               "aerosol_unix_utc": aerosol_utc, "aerosol_source": "NOAA-GEFS-Aerosols-analysis",
                               "sea_ice_unix_utc": sea_ice_utc, "sea_ice_source": "EUMETSAT-OSI-SAF-OSI-401",
                               "clouds_channels": {"r": "cloud cover",
                                                   "g": "sea-ice concentration" if sea_ice is not None else "cloud-top coldness",
                                                   "b": "(Angstrom exponent 440-645 nm + 0.5) / 3" if aerosol else "observed fraction",
                                                   "a": "sqrt(aerosol optical depth 550 nm / 4)" if aerosol else "1"}}
            except Exception as error:  # optional: never a failure
                fallback = "retaining last valid observation" if clouds_meta else "static clouds stay"
                print(f"GMGSI clouds unavailable, {fallback}: {error}", file=sys.stderr, flush=True)
            # Where the GOES lightning mappers watch, the storms are where
            # they saw flashes in the last hour (lightning_glm.py).
            lightning = None
            if not os.environ.get("EARTH_NATIVE_NO_GLM"):
                try:
                    import lightning_glm
                    lightning = lightning_glm.build(now, download, DATA / "weather",
                        log=lambda message: print(message, file=sys.stderr, flush=True))
                except Exception as error:  # an enhancement, never a failure
                    print(f"observed lightning unavailable, the model's storms stay: {error}", file=sys.stderr, flush=True)
            asset = preview(generation, "fields", steer_storms(packed, convection, lightning), alpha=aurora)
            metadata = {"schema_version": 1, "packing_version": 4, "source": "NOAA-GFS", "kind": "model-analysis", "url": base,
                        "valid_unix_utc": int(candidate.timestamp()), "downloaded_unix_utc": int(now.timestamp()),
                        "aurora_unix_utc": aurora_utc, "aurora_source": "NOAA-SWPC-OVATION-forecast",
                        "texture": str(generation / asset["file"]), "sha256": asset["sha256"],
                        "width": 1440, "height": 720,
                        "lightning": "GOES-GLM-observed+simulated" if lightning is not None else "simulated-from-CAPE-and-precipitation",
                        "channels": {"r": "cloud fraction * (1-exp(-75 * column cloud water kg/m2))", "g": "CAPE / 4000 J/kg", "b": "log1p(precipitation mm/h) / log(51)", "a": "OVATION aurora probability / 100 percent"},
                        **wind_meta, **clouds_meta}
            atomic_json(existing_path, metadata)
            # Never removed: this generation, the one current.json's fields
            # point at, and a cloud observation retained after fetch failures
            # (it may live in an older generation).
            protected = {generation, Path(metadata["texture"]).parent}
            if clouds_meta:
                protected.add(Path(clouds_meta["clouds_texture"]).parent)
            prune_generations(existing_path.parent, protected)
            print(f"Weather ready: NOAA GFS {candidate.isoformat()}", flush=True)
            return metadata
        except (HTTPError, HTTPException, OSError, ValueError) as error:
            last_error = error
            print(f"GFS {candidate:%Y-%m-%d %H}: {error}", file=sys.stderr, flush=True)
        except Exception as error:
            # A reader's own error (KeyError, eccodes, h5py): this cycle's
            # files are unusable, an older cycle may not be.
            last_error = error
            print(f"GFS {candidate:%Y-%m-%d %H}: unexpected {type(error).__name__}: {error}", file=sys.stderr, flush=True)
    raise RuntimeError(f"No complete recent GFS cycle; retaining last good data: {last_error}")


GENERATION_FILES = {"fields.bgra", "fields.bgra.json", "clouds.bgra", "clouds.bgra.json",
                    "clouds-props.bgra", "clouds-props.bgra.json", "clouds-detail.bc4", "clouds-detail.bc4.json",
                    "clouds-snow.bgra", "clouds-snow.bgra.json", "wind.bgra", "wind.bgra.json"}


def prune_generations(weather_dir, keep, now=None, settle_seconds=3600):
    """Delete superseded weather generations: all but the two newest
    snapshot directories (one covers a reload in progress) and every
    preview, except those in `keep`. Only directories holding nothing but
    the pipeline's own files go, including cloud-only ones a failed run
    left behind (they were kept forever before). An incomplete one touched
    within `settle_seconds` may be a run still writing and is left alone."""
    now = time.time() if now is None else now
    # Oldest first by creation time (the unix suffix), not by name: after a
    # fallback to an older cycle the generation just written sorts before
    # the newer cycle's by name.
    snapshots = sorted((path for path in weather_dir.iterdir()
                        if path.is_dir() and re.fullmatch(r"\d{8}T\d{2}-\d{10}", path.name)),
                       key=lambda path: (int(path.name.rsplit("-", 1)[1]), path.name))
    previews = [path for path in weather_dir.iterdir()
                if path.is_dir() and re.fullmatch(r"preview-kp[\d.]+-\d{10}", path.name)]
    keep = {Path(path).resolve() for path in keep if path is not None}
    removed = []
    for obsolete in snapshots[:-2] + previews:
        if obsolete.resolve() in keep:
            continue
        names = {path.name for path in obsolete.iterdir()}
        complete = {"fields.bgra", "fields.bgra.json"} <= names
        if not complete and now - obsolete.stat().st_mtime < settle_seconds:
            continue
        if names <= GENERATION_FILES:
            for name in names:
                (obsolete / name).unlink()
            obsolete.rmdir()
            removed.append(obsolete.name)
    return removed


def ground_white(now=None):
    """Today's snow and ice for the max-realism look (snow_cover.py), True
    when the map changed. An enhancement: without it the last map stays."""
    if os.environ.get("EARTH_NATIVE_NO_SNOW"):
        return False
    try:
        import snow_cover
        return snow_cover.write_white(now or datetime.now(timezone.utc), download, DATA / "weather",
                                      atomic_bytes, atomic_json,
                                      log=lambda message: print(message, file=sys.stderr, flush=True))
    except Exception as error:
        print(f"snow and ice for the max look unavailable, the last map stays: {error}", file=sys.stderr, flush=True)
        return False


def notify_renderer():
    runtime = os.environ.get("XDG_RUNTIME_DIR") or f"/tmp/earth-native-{os.getuid()}"
    path = Path(runtime) / "earth-native.sock"
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        stream.settimeout(10)
        stream.connect(str(path))
        stream.sendall(b"weather reload\n")
        response = stream.recv(4096).decode().strip()
        if not response.startswith("ok"):
            raise RuntimeError(response)
        print(response, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["fetch", "build", "weather", "ground", "watch", "test", "verify", "aurora-preview"])
    parser.add_argument("--width", type=int, choices=[4096, 8192], default=8192)
    parser.add_argument("--kp", type=float, default=7.0, help="storm strength for aurora-preview (0-9)")
    parser.add_argument("--output", help="output (monitor) whose captures verify checks; default: the first reported")
    args = parser.parse_args()
    if args.command == "verify":
        from weather_verify import verify
        verify(args.output)
    elif args.command == "test":
        import unittest
        suite = unittest.defaultTestLoader.discover(str(ROOT), "test_data_pipeline.py")
        if not unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful():
            raise SystemExit(1)
    elif args.command == "fetch":
        fetch()
    elif args.command == "build":
        build(args.width)
    elif args.command == "weather":
        weather()
        try:
            notify_renderer()
        except OSError as error:
            print(f"Renderer not notified (not running?): {error}", file=sys.stderr, flush=True)
    elif args.command == "ground":
        try:
            if ground_white():
                notify_renderer()
        except OSError as error:
            print(f"Renderer not notified (not running?): {error}", file=sys.stderr, flush=True)
    elif args.command == "aurora-preview":
        aurora_preview(min(max(args.kp, 0.0), 9.0))
        notify_renderer()
    else:
        while True:
            try:
                weather()
                if not _live_look():
                    ground_white()
                notify_renderer()
            except Exception as error:
                print(f"Weather update failed; retaining last good data: {error}", file=sys.stderr, flush=True)
            time.sleep(1800)


if __name__ == "__main__":
    main()

# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11", "numpy>=2"]
# ///
"""The Moon's maps for the renderer from NASA's SVS CGI Moon Kit (LRO).

    moon_kit.py SOURCE_DIR [--out TEXTURE_DIR]

SOURCE_DIR holds two files of https://svs.gsfc.nasa.gov/4720 (downloads are
data, never code; fetch them yourself, the server is slow):

  lroc_color_16bit_srgb_8k.tif  LROC WAC colour, 16-bit sRGB, 8192x4096
  ldem_64_uint.tif              LOLA heights, 64 px/degree (23040x11520),
                                uint16 half-metres over 1727.4 km (+20 000)

and writes, beside the other textures (default: the active texture set):

  moon.bc1         colour, BC1 sRGB 8192x4096 (was the 4K kit map)
  moon-relief.bc5  LOLA unit normals, east and north components as
                   0.5 + 0.5 n, BC5 8192x4096 (1.33 km a texel at the
                   equator, from heights area-averaged off the 64 px/degree grid)
  moon-height.bc4  LOLA heights, (h + 9.5 km) / 21 km, BC4 4096x2048

All are equirectangular, longitude 0 at the centre and east to the right,
as the renderer samples them (shaders/moon_body.glsl). Existing files are
kept as <name>.before-moon-kit.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import struct
import sys

import numpy as np
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
import data_pipeline as dp  # noqa: E402  (compressed(), wrap_seam())

MOON_RADIUS_KM = 1737.4
HEIGHT_BASE_KM = -9.5
HEIGHT_RANGE_KM = 21.0
DEM_WIDTH, DEM_HEIGHT = 23040, 11520


def tiff_strips(path):
    """(width, height, bits, samples, compression, [(offset, count)]) of a
    single-image TIFF, read from its first IFD (little or big endian)."""
    with open(path, "rb") as f:
        head = f.read(8)
        order = "<" if head[:2] == b"II" else ">"
        if struct.unpack(order + "H", head[2:4])[0] != 42:
            raise ValueError(f"{path}: not a classic TIFF")
        f.seek(struct.unpack(order + "I", head[4:8])[0])
        count = struct.unpack(order + "H", f.read(2))[0]
        tags = {}
        sizes = {1: 1, 2: 1, 3: 2, 4: 4, 16: 8}
        codes = {1: "B", 2: "c", 3: "H", 4: "I", 16: "Q"}
        for _ in range(count):
            tag, kind, n, value = struct.unpack(order + "HHI4s", f.read(12))
            size = sizes.get(kind, 4) * n
            raw = value
            if size > 4:
                here = f.tell()
                f.seek(struct.unpack(order + "I", value)[0])
                raw = f.read(size)
                f.seek(here)
            if kind in codes:
                tags[tag] = struct.unpack(order + codes[kind] * n, raw[:sizes[kind] * n])
    get = lambda tag, default=None: tags.get(tag, (default,))
    strips = list(zip(get(273), get(279)))
    return (get(256)[0], get(257)[0], get(258)[0], get(277, 1)[0], get(259, 1)[0], order, strips)


def read_raw_tiff(path, dtype, channels):
    """An uncompressed, chunky TIFF as an (H, W[, C]) array."""
    width, height, bits, samples, compression, order, strips = tiff_strips(path)
    if compression != 1 or samples != channels:
        raise ValueError(f"{path}: compression {compression}, {samples} samples; expected raw with {channels}")
    data = bytearray()
    with open(path, "rb") as f:
        for offset, count in strips:
            f.seek(offset)
            data += f.read(count)
    array = np.frombuffer(bytes(data), dtype=np.dtype(dtype).newbyteorder(order))
    shape = (height, width) if channels == 1 else (height, width, channels)
    return array[: height * width * channels].reshape(shape)


def colour_map(path):
    """The 16-bit sRGB colour map as 8-bit sRGB, 8192x4096."""
    try:
        rgb16 = read_raw_tiff(path, np.uint16, 3)
        rgb = np.round(rgb16.astype(np.float32) * (255.0 / 65535.0)).astype(np.uint8)
    except ValueError:
        # The kit's colour TIFFs are LZW-compressed: Pillow decodes them
        # (to 8 bits a channel, all BC1 keeps).
        Image.MAX_IMAGE_PIXELS = None
        with Image.open(path) as image:
            rgb = np.asarray(image.convert("RGB")).copy()
    if rgb.shape[:2] != (4096, 8192):
        rgb = dp.resize_rgb(Image.fromarray(rgb), (8192, 4096))
    return dp.wrap_seam(rgb)


def heights_km(path, size):
    """LOLA heights (km over 1737.4 km) area-averaged to `size` (w, h)."""
    raw = np.memmap(path, dtype="<u2", mode="r", offset=8, shape=(DEM_HEIGHT, DEM_WIDTH))
    km = (raw.astype(np.float32) - 20000.0) / 2000.0
    return np.asarray(Image.fromarray(km, mode="F").resize(size, Image.Resampling.BOX), dtype=np.float32)


def relief_normals(h, radius_km=MOON_RADIUS_KM):
    """Unit normals (east, north) of an equirectangular height grid (km)."""
    height, width = h.shape
    latitude = np.radians(90.0 - (np.arange(height) + 0.5) * 180.0 / height)
    dx = 2.0 * np.pi * radius_km * np.maximum(np.cos(latitude), 0.05) / width
    dy = np.pi * radius_km / height
    east = (np.roll(h, -1, axis=1) - np.roll(h, 1, axis=1)) / (2.0 * dx[:, None])
    north = np.empty_like(h)
    north[1:-1] = (h[:-2] - h[2:]) / (2.0 * dy)
    north[0], north[-1] = north[1], north[-2]
    n = np.stack((-east, -north, np.ones_like(h)), axis=-1)
    n /= np.linalg.norm(n, axis=-1, keepdims=True)
    return np.round((n[..., :2] * 0.5 + 0.5) * 255.0).astype(np.uint8)


def install(directory, name, extension):
    """Keep the file being replaced as <name>.before-moon-kit (once)."""
    path = directory / f"{name}.{extension}"
    for target in (path, Path(str(path) + ".json")):
        backup = Path(str(target) + ".before-moon-kit")
        if target.exists() and not backup.exists():
            shutil.copy2(target, backup)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("source", type=Path)
    parser.add_argument("--out", type=Path, help="texture directory (default: the active set)")
    args = parser.parse_args()
    out = args.out
    if out is None:
        data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR") or Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")) / "earth-native")
        try:
            active = json.loads((data / "active.json").read_text()).get("textures", "textures")
        except (OSError, ValueError):
            active = "textures"
        out = data / active
    out.mkdir(parents=True, exist_ok=True)

    h8 = heights_km(args.source / "ldem_64_uint.tif", (8192, 4096))
    print(f"heights {h8.min():.2f} .. {h8.max():.2f} km", flush=True)
    if h8.min() < HEIGHT_BASE_KM or h8.max() > HEIGHT_BASE_KM + HEIGHT_RANGE_KM:
        raise SystemExit("heights outside the encoded range")
    normals = relief_normals(h8)
    install(out, "moon-relief", "bc5")
    print(dp.compressed(out, "moon-relief", normals, "bc5"), flush=True)
    del normals
    h4 = np.asarray(Image.fromarray(h8, mode="F").resize((4096, 2048), Image.Resampling.BOX), dtype=np.float32)
    coded = np.round(np.clip((h4 - HEIGHT_BASE_KM) / HEIGHT_RANGE_KM, 0.0, 1.0) * 255.0).astype(np.uint8)
    install(out, "moon-height", "bc4")
    print(dp.compressed(out, "moon-height", coded, "bc4"), flush=True)
    del h8, h4, coded

    colour = colour_map(args.source / "lroc_color_16bit_srgb_8k.tif")
    install(out, "moon", "bc1")
    print(dp.compressed(out, "moon", colour, "bc1", "srgb", (0, 1, 2)), flush=True)


if __name__ == "__main__":
    main()

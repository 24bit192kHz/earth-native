# /// script
# requires-python = ">=3.11"
# dependencies = ["numpy>=2", "pillow>=10"]
# ///
"""Surface maps of the moons, Pluto and the largest asteroids for the
renderer, from NASA and USGS global mosaics.

    body_maps.py [--out TEXTURE_DIR] [--raw DIR] [--only io,europa] [--check]

Each map is reprojected to the renderer's convention (simple cylindrical,
planetocentric, east longitude increasing to the right, 0 degrees in the
middle: what earth.frag samples) by rolling it by the source's centre
longitude (the USGS ISIS labels' CenterLongitude and LongitudeDirection;
for the NASA Photojournal and 3D Resources maps the convention checked by
surveyed features: Herschel on Mimas, Wunda on Umbriel...), resized in linear light (at most 8192 x
4096), block compressed (BC1, sRGB) and written as `<name>.bc1` beside
the planets' maps. Unimaged areas (zero in the source: Voyager 2 saw only
the southern hemispheres of Uranus's moons) take the imaged area's mean,
the honest "unknown" at the body's measured albedo; colour maps keep their
local colour with the mean balanced to the body's measured B-V (body.rs).

Titan has no visible-light surface map on purpose: through its haze it is
a featureless orange disc (the Cassini ISS maps are at 938 nm).
"""

import argparse
import concurrent.futures
import json
import math
import os
from pathlib import Path
import re
import sys
import urllib.request

import numpy as np
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
import data_pipeline as dp  # noqa: E402

Image.MAX_IMAGE_PIXELS = 1_000_000_000
USGS = "https://asc-pds-services.s3.us-west-2.amazonaws.com/mosaic/"
PIA = "https://assets.science.nasa.gov/content/dam/science/psd/photojournal/pia/"
NASA3D = ("https://raw.githubusercontent.com/nasa/NASA-3D-Resources/11ebb4ee043715aefbba6aeec8a61746fad67fa7/"
          "Images%20and%20Textures/")

# name: (url, label url or None, centre east longitude when not labelled,
#        colour (keep the map's colour) or grey, partial (zero = unimaged),
#        credit)
SOURCES = {
    "phobos": (USGS + "Phobos_ME_SRC_Mosaic_Global_16ppd.tif", "label", None, False, False,
               "Mars Express HRSC SRC + Viking global mosaic (USGS Astrogeology, 2009), 12 m/px"),
    "deimos": (NASA3D + "Mars%20-%20Deimos/Mars%20-%20Deimos.tif", None, 0.0, False, False,
               "Viking global map of Deimos (USGS, NASA 3D Resources)"),
    "io": (USGS + "Io_Galileo_SSI_Global_Mosaic_ClrMerge_1km.tif", "label", None, True, False,
           "Galileo SSI + Voyager colour-merge global mosaic (USGS Astrogeology), 1 km/px"),
    "europa": (USGS + "Europa_Voyager_GalileoSSI_global_mosaic_500m.tif", "label", None, False, False,
               "Voyager + Galileo SSI global mosaic (USGS Astrogeology), 500 m/px"),
    "ganymede": (USGS + "Ganymede_Voyager_GalileoSSI_global_mosaic_1km.tif", "label", None, False, False,
                 "Voyager + Galileo SSI global mosaic (USGS Astrogeology), 1 km/px"),
    "callisto": (USGS + "Callisto_Voyager_GalileoSSI_global_mosaic_1km.tif", "label", None, False, False,
                 "Voyager + Galileo SSI global mosaic (USGS Astrogeology), 1 km/px"),
    "mimas": (PIA + "pia17/pia17214/PIA17214.tif", None, 0.0, False, False,
              "Cassini ISS global map of Mimas, June 2017 (NASA/JPL-Caltech/SSI/LPI, PIA17214)"),
    "enceladus": (USGS + "Enceladus_Cassini_mosaic_global_110m.tif", "label", None, False, False,
                  "Cassini ISS global mosaic (USGS Astrogeology), 110 m/px"),
    "tethys": (USGS + "Tethys_Cassini_mosaic_global_293m.tif", "label", None, False, False,
               "Cassini ISS global mosaic (USGS Astrogeology), 293 m/px"),
    "dione": (USGS + "Dione_Cassini_Voyager_mosaic_global_154m.tif", "label", None, False, False,
              "Cassini ISS + Voyager global mosaic (USGS Astrogeology), 154 m/px"),
    "rhea": (USGS + "Rhea_Cassini_Voyager_mosaic_global_417m.tif", "label", None, False, False,
             "Cassini ISS + Voyager global mosaic (USGS Astrogeology), 417 m/px"),
    "iapetus": (USGS + "Iapetus_Cassini_Voyager_mosaic_global_783m.tif", "label", None, False, False,
                "Cassini ISS + Voyager global mosaic (USGS Astrogeology), 783 m/px"),
    "phoebe": (PIA + "pia07/pia07775/PIA07775.tif", None, 0.0, False, True,
               "Cassini ISS map of Phoebe, December 2005 (NASA/JPL/SSI, PIA07775)"),
    # Its "synthesized colour" (Voyager's orange, violet and UV filters, the
    # gaps filled olive) is no true colour: the brightness, tinted by B-V.
    "triton": (USGS + "Triton_Voyager2_ClrMosaic_GlobalFill_600m.tif", "label", None, False, True,
               "Voyager 2 colour global-fill mosaic (USGS Astrogeology), 600 m/px"),
    "miranda": (NASA3D + "Uranus%20-%20Miranda/Uranus%20-%20Miranda.tif", None, 0.0, False, True,
                "Voyager 2 map of Miranda, southern hemisphere (USGS, NASA 3D Resources)"),
    "ariel": (NASA3D + "Uranus%20-%20Ariel/Uranus%20-%20Ariel.tif", None, 0.0, False, True,
              "Voyager 2 map of Ariel, southern hemisphere (USGS, NASA 3D Resources)"),
    "umbriel": (NASA3D + "Uranus%20-%20Umbriel/Uranus%20-%20Umbriel.tif", None, 0.0, False, True,
                "Voyager 2 map of Umbriel, southern hemisphere (USGS, NASA 3D Resources)"),
    "titania": (NASA3D + "Uranus%20-%20Titania/Uranus%20-%20Titania.tif", None, 0.0, False, True,
                "Voyager 2 map of Titania, southern hemisphere (USGS, NASA 3D Resources)"),
    "oberon": (NASA3D + "Uranus%20-%20Oberon/Uranus%20-%20Oberon.tif", None, 0.0, False, True,
               "Voyager 2 map of Oberon, southern hemisphere (USGS, NASA 3D Resources)"),
    "pluto": (USGS + "Pluto_NewHorizons_Global_Mosaic_300m_Jul2017_8bit.tif", "label", None, False, True,
              "New Horizons LORRI/MVIC global mosaic (USGS Astrogeology, 2017), 300 m/px"),
    "charon": (USGS + "Charon_NewHorizons_Global_Mosaic_300m_Jul2017_8bit.tif", "label", None, False, True,
               "New Horizons LORRI/MVIC global mosaic (USGS Astrogeology, 2017), 300 m/px"),
    "ceres": (USGS + "Ceres_Dawn_FC_DLR_global_20ppd_Oct2015.tif", "label", None, False, False,
              "Dawn Framing Camera global mosaic (DLR/USGS, 2015), 400 m/px"),
    "vesta": (USGS + "Vesta_Dawn_FC_HAMO_Mosaic_Global_74ppd.tif", "label", None, False, False,
              "Dawn Framing Camera HAMO global mosaic (DLR/USGS, 2013), 60 m/px"),
}

# Maps published inside a figure: the plot area (x0, y0, x1, y1) in source
# pixels, from the axis ticks (PIA07775: 8 px/degree, 0 degrees at x 1630,
# y 903, west longitude labelled decreasing to the right).
CROP = {"phoebe": (190, 183, 3070, 1623)}

# B-V of the bodies with colour maps (body.rs `b_v`): their mean colour is
# balanced to it.
B_V = {"io": 1.17}
SOLAR_B_V = 0.65


def colour_from_b_v(b_v):
    per_nm = 0.4 * (b_v - SOLAR_B_V) * math.log(10) / 110.0
    rgb = np.array([math.exp(per_nm * 60.0), 1.0, math.exp(-per_nm * 85.0)])
    return rgb / (rgb @ [0.2126, 0.7152, 0.0722])


def fetch(url, path):
    if path.is_file() and path.stat().st_size > 0:
        return path
    temporary = path.with_suffix(path.suffix + ".part")
    request = urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"})
    with urllib.request.urlopen(request, timeout=600) as response, open(temporary, "wb") as handle:
        while chunk := response.read(1 << 20):
            handle.write(chunk)
    temporary.replace(path)
    return path


def label_centre_east(url):
    """CenterLongitude in east longitude from the ISIS label beside a USGS map."""
    label_url = re.sub(r"\.tif$", ".lbl", url)
    text = urllib.request.urlopen(urllib.request.Request(label_url, headers={"User-Agent": "Mozilla/5.0"}), timeout=60).read().decode("latin-1")
    centre = float(re.search(r"CenterLongitude\s*=\s*([-0-9.]+)", text).group(1))
    direction = re.search(r"LongitudeDirection\s*=\s*(\w+)", text)
    west = direction is not None and direction.group(1) == "PositiveWest"
    return -centre if west else centre


def to_linear(srgb):
    srgb = srgb.astype(np.float32) / 255.0
    return np.where(srgb <= 0.04045, srgb / 12.92, ((srgb + 0.055) / 1.055) ** 2.4)


def to_srgb(linear):
    linear = np.clip(linear, 0.0, 1.0)
    return np.round(np.where(linear <= 0.0031308, linear * 12.92, 1.055 * linear ** (1 / 2.4) - 0.055) * 255).astype(np.uint8)


def reproject(name, source_path, centre_east, colour, partial, max_width=8192):
    with Image.open(source_path) as image:
        image.load()
        mode_colour = colour and image.mode in ("RGB", "RGBA")
        image = image.convert("RGB" if mode_colour else "L")
        if name in CROP:
            image = image.crop(CROP[name])
        width = min(max_width, image.width - image.width % 4)
        width -= width % 8
        size = (width, width // 2)
        data = np.asarray(image)
    # Unimaged: exact zero (USGS NoData; NASA 3D Resources' black), or near
    # it in the Photojournal figure's JPEG-softened black.
    floor = 6 if name in CROP else 0
    valid = data > floor if data.ndim == 2 else data.max(axis=2) > floor
    linear = to_linear(data)
    if partial:
        # Unimaged: the imaged area's mean (in linear light).
        mean = linear[valid].mean(axis=0)
        linear[~valid] = mean
    channels = [linear] if linear.ndim == 2 else [linear[:, :, c] for c in range(3)]
    resized = [np.asarray(Image.fromarray(channel.astype(np.float32)).resize(size, Image.Resampling.LANCZOS)) for channel in channels]
    linear = resized[0] if len(resized) == 1 else np.stack(resized, axis=2)
    # Roll so 0 degrees east is in the middle and east increases to the right
    # (every simple cylindrical map has east to the right; only the centre
    # longitude differs).
    shift = round((centre_east / 360.0) * width)
    linear = np.roll(linear, shift, axis=1)
    if linear.ndim == 3 and name in B_V:
        mean = linear.reshape(-1, 3).mean(axis=0)
        target = colour_from_b_v(B_V[name])
        target = target / (target @ [0.2126, 0.7152, 0.0722]) * (mean @ [0.2126, 0.7152, 0.0722])
        linear = linear * (target / np.maximum(mean, 1e-6))
    srgb = to_srgb(linear)
    if srgb.ndim == 2:
        srgb = np.repeat(srgb[:, :, None], 3, axis=2)
    return dp.wrap_seam(dp.polar_resample(srgb))


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path)
    parser.add_argument("--raw", type=Path, default=Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "earth-native" / "body-maps")
    parser.add_argument("--only", help="comma-separated names")
    parser.add_argument("--max-width", type=int, default=8192)
    args = parser.parse_args()
    out = args.out
    if out is None:
        data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR") or Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")) / "earth-native")
        try:
            active = json.loads((data / "active.json").read_text()).get("textures", "textures")
        except (OSError, ValueError):
            active = "textures"
        out = data / active
    args.raw.mkdir(parents=True, exist_ok=True)
    names = args.only.split(",") if args.only else list(SOURCES)
    paths = {}
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        futures = {name: pool.submit(fetch, SOURCES[name][0], args.raw / f"{name}{Path(SOURCES[name][0]).suffix}") for name in names}
        for name, future in futures.items():
            paths[name] = future.result()
            print(f"fetched {name}: {paths[name].stat().st_size / 1e6:.1f} MB", file=sys.stderr, flush=True)
    for name in names:
        url, label, centre, colour, partial, credit = SOURCES[name]
        centre_east = label_centre_east(url) if label == "label" else centre
        srgb = reproject(name, paths[name], centre_east, colour, partial, args.max_width)
        info = dp.compressed(out, name, srgb, "bc1", "srgb", (0, 1, 2))
        print(f"{name}: {info['width']}x{info['height']} centre {centre_east:+.0f}E ({credit})", flush=True)


if __name__ == "__main__":
    main()

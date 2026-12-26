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
for the other maps the convention checked by surveyed features or by
correlation with a labelled mosaic), resized in linear light to a power of
two wide (up to 16384 x 8192, so the mip chain reaches the whole-map mean
the renderer calibrates by), block compressed (BC1, sRGB) and written as
`<name>.bc1` beside the planets' maps. Unimaged areas (zero in the source:
Voyager 2 saw only the southern hemispheres of Uranus's moons) take the
imaged area's mean, the honest "unknown" at the body's measured albedo.

Colour comes from the sharpest real data for it: the map's own (Io, Europa,
Jupiter), or a lower-resolution colour map (COLOUR: New Horizons MVIC for
Pluto and Charon, Galileo/Voyager colour for Ganymede and Callisto, Viking-
and MESSENGER-derived colour for Mars and Mercury)
applied as a chroma ratio over the sharper brightness map. Bodies with no
colour data stay grey and take their measured B-V in the renderer.

Pluto and Charon were imaged sharply on one hemisphere only (235 m/px at
best; about 30 km/px on the far side): the edge where the sharp images stop
(SOFTEN) is eased over ~300 km so it is no line that reads as a terminator,
and the far side is low-passed to its real resolution (FAR_SIDE_SIGMA_KM),
which removes the mosaic's sharpening streaks and seams while keeping its
real features (the ~250 km ring crater at 15N 330E). Nothing is invented.

The New Horizons mosaics of Pluto and Charon store reflectance linearly
(LINEAR_DN), not sRGB: Pluto's DN 13 (Cthulhu) to 163 (Sputnik Planitia)
is the 0.08-1.0 normal-reflectance range of Buratti et al. 2017 and the
6-9x of the MVIC I/F cube; read as sRGB it became 91x. The USGS mosaics of
the other moons do too: between their brightest and darkest tenth lies a
factor 1.7 on Enceladus, 2.0 on Callisto and 2.2 on Triton, about what their
published albedos span, where reading them as sRGB made it 3.0, 3.6 and 5.2.
(Iapetus is the exception: its mosaic evens out the dark and bright halves,
whose real ratio of ten sRGB decoding comes closer to.)

Jupiter's map is linear as well: its spots and belts then have the contrast
the Hubble Space Telescope measured (rms 4-8 %, belt to zone 1.4 in green;
read as sRGB both doubled). Its belts change from year to year, so the
Cassini and Juno map keeps its detail while each latitude takes the colour
and level of Hubble's map of December 2025 (OPAL, planet_kit.py).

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
import time
import urllib.request

import numpy as np
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
import data_pipeline as dp  # noqa: E402

Image.MAX_IMAGE_PIXELS = 3_000_000_000
USGS = "https://asc-pds-services.s3.us-west-2.amazonaws.com/mosaic/"
TPS = "https://planetary.s3.amazonaws.com/"
BJJ = "https://bjj.mmedia.is/data/"
NH = "https://pdssbn.astro.umd.edu/holdings/pds4-nh_derived-v4.0/plutosystem_composition/mosaic/"
SSS = "https://www.solarsystemscope.com/textures/download/"
MAX_WIDTH = 16384
PIA = "https://assets.science.nasa.gov/content/dam/science/psd/photojournal/pia/"
NASA3D = ("https://raw.githubusercontent.com/nasa/NASA-3D-Resources/11ebb4ee043715aefbba6aeec8a61746fad67fa7/"
          "Images%20and%20Textures/")

# name: (url, label url or None, centre east longitude when not labelled,
#        colour (keep the map's colour) or grey, partial (zero = unimaged),
#        credit)
SOURCES = {
    "phobos": (USGS + "Phobos_Viking_Mosaic_40ppd_DLRcontrol.tif", "label", None, False, False,
               "Viking global mosaic, DLR control (USGS Astrogeology), 40 pixels/degree"),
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
    "ceres": (USGS + "Ceres_Dawn_FC_DLR_global_59ppd_Feb2016.cub", None, 0.0, False, True,
              "Dawn Framing Camera global mosaic (DLR/USGS, February 2016), 59 pixels/degree"),
    "vesta": (USGS + "Vesta_Dawn_FC_HAMO_Mosaic_Global_74ppd.tif", "label", None, False, False,
              "Dawn Framing Camera HAMO global mosaic (DLR/USGS, 2013), 60 m/px"),
    "jupiter": (TPS + "assets/images/5-jupiter/2018/jupiter_map_css_plus_juno_bj.png", None, 0.0, True, False,
                "Cassini global map with Juno's poles (Bjorn Jonsson, Planetary Society; NASA/JPL/SwRI/MSSS), 14400 x 7200"),
    # Brightness only: this mosaic's colour turns the dark regions blue once
    # its mean is balanced to Mars's measured B-V.
    "mars": (USGS + "Mars_Viking_ClrMosaic_global_925m.tif", "label", None, False, False,
             "Viking global mosaic brightness (USGS Astrogeology), 925 m/px"),
    "mercury": (USGS + "Mercury_MESSENGER_mosaic_global_250m_2013.tif", "label", None, False, False,
                "MESSENGER MDIS global mosaic (USGS Astrogeology, 2013), 250 m/px"),
}

# Colour from a separate map, as a smooth chroma ratio over the sharper
# brightness map: name -> (url, centre east longitude, kind, credit).
COLOUR = {
    "pluto": (NH + "nh_pluto_color_mosaic.img", 180.0, ("mvic",),
              "New Horizons MVIC global colour mosaic (NASA PDS), 650 m/px"),
    "charon": (NH + "nh_charon_color_mosaic.img", 0.0, ("mvic",),
               "New Horizons MVIC global colour mosaic (NASA PDS)"),
    "europa": (BJJ + "europa/europa.jpg", 180.0, ("rgb",),
               "Galileo and Voyager colour (Bjorn Jonsson; NASA/JPL/PDS)"),
    "ganymede": (BJJ + "ganymede/ganymede.jpg", 180.0, ("rgb",),
                 "Galileo and Voyager colour (Bjorn Jonsson; NASA/JPL/PDS)"),
    "callisto": (BJJ + "callisto/callisto.jpg", 180.0, ("rgb",),
                 "Galileo and Voyager colour (Bjorn Jonsson; NASA/JPL/PDS)"),
    "mars": (SSS + "8k_mars.jpg", 0.0, ("rgb",),
             "Viking-derived colour (Solar System Scope, CC BY 4.0)"),
    "mercury": (SSS + "8k_mercury.jpg", 0.0, ("rgb",),
                "MESSENGER colour (Solar System Scope, CC BY 4.0)"),
}

# How much of a tuned colour map's local chroma to keep. Mars's source swings
# its red/green about 2.4x between bright and dark regions where the surface
# differs by about 1.3x; left alone, the dark regions turn blue once the mean
# is balanced to the measured B-V.
CHROMA_STRENGTH = {"mars": 0.3}

# Bodies imaged sharply on one hemisphere only (New Horizons flew past once):
# the mosaic's fine-detail threshold.
SOFTEN = {"pluto": 0.03, "charon": 0.03}

# Bodies whose far side nobody has photographed (Voyager 2 flew past once): the
# blank part continues the brightness at its edge instead of ending in a line.
EASE = {"triton", "miranda", "ariel", "umbriel", "titania", "oberon"}

# The far side's real resolution: a Gaussian of this sigma (km) over the
# areas without fine detail (Pluto's approach images are 15-30 km/px).
FAR_SIDE_SIGMA_KM = {"pluto": 10.0, "charon": 10.0}

# Mosaics whose 8-bit values are linear in reflectance (see the docstring).
LINEAR_DN = {"pluto", "charon", "io", "europa", "ganymede", "callisto", "mimas", "enceladus", "tethys",
             "dione", "rhea", "triton", "ceres", "vesta", "phobos", "deimos", "phoebe", "miranda", "jupiter"}

# Maps whose rows are planetographic latitude, with the planet's polar over
# equatorial radius: the renderer wants planetocentric, and on Jupiter the two
# differ by up to 3.8 degrees (belts and spots stood that far off).
PLANETOGRAPHIC = {"jupiter": 66854.0 / 71492.0}

# Colour maps whose three channels are not red, green and blue: the filters'
# wavelengths (nm) and the disc's measured reflectance in each (Fanale et al.
# 1974). Galileo's colour of Io is near infrared, green and violet, which
# shown as red, green and blue turns its pale yellow into lime and orange.
FILTERS = {"io": ((756, 560, 413), (0.574, 0.505, 0.267))}

# Equatorial radius (km), for the softening's scale.
RADIUS_KM = {"pluto": 1188.3, "charon": 606.0}

# Maps published inside a figure: the plot area (x0, y0, x1, y1) in source
# pixels, from the axis ticks (PIA07775: 8 px/degree, 0 degrees at x 1630,
# y 903, west longitude labelled decreasing to the right).
CROP = {"phoebe": (190, 183, 3070, 1623)}

# B-V of the bodies with colour maps (body.rs `b_v`; the planets, Mallama):
# their mean colour is balanced to it, local colour kept. (The composites run
# 0.15-0.4 redder than the measured values: Callisto 1.28 against 0.86.
# New Horizons MVIC, measured reflectance, is left alone: Pluto comes out at
# 0.81, Charon at 0.67.)
B_V = {"io": 1.17, "europa": 0.87, "ganymede": 0.83, "callisto": 0.86,
       "mars": 1.36, "jupiter": 0.83, "mercury": 0.93}
SOLAR_B_V = 0.65


def area_mean(linear):
    """Mean colour over the sphere of an equirectangular map, in float64: a
    float32 running sum over a 16K map stops growing and returns a wrong mean."""
    height = linear.shape[0]
    weights = np.cos(np.radians(90.0 - (np.arange(height) + 0.5) * 180.0 / height))
    rows = linear.mean(axis=1, dtype=np.float64)
    return (rows * weights[:, None]).sum(axis=0) / weights.sum()


def colour_from_b_v(b_v):
    per_nm = 0.4 * (b_v - SOLAR_B_V) * math.log(10) / 110.0
    rgb = np.array([math.exp(per_nm * 60.0), 1.0, math.exp(-per_nm * 85.0)])
    return rgb / (rgb @ [0.2126, 0.7152, 0.0722])


METHANE_NM = 619


def observer():
    """Wavelengths (nm) and rows that turn a reflectance spectrum into linear
    sRGB relative to a white surface in sunlight: the CIE 1931 observer
    (Wyman, Sloan & Shirley 2013), a 5772 K Sun, Bradford adaptation."""
    nm = np.arange(380.0, 781.0, 5.0)
    lobe = lambda mean, low, high: np.exp(-0.5 * ((nm - mean) * np.where(nm < mean, low, high)) ** 2)
    x = 1.056 * lobe(599.8, 0.0264, 0.0323) + 0.362 * lobe(442.0, 0.0624, 0.0374) - 0.065 * lobe(501.1, 0.0490, 0.0382)
    y = 0.821 * lobe(568.8, 0.0213, 0.0247) + 0.286 * lobe(530.9, 0.0613, 0.0322)
    z = 1.217 * lobe(437.0, 0.0845, 0.0278) + 0.681 * lobe(459.0, 0.0385, 0.0725)
    sun = 1.0 / (nm ** 5 * (np.exp(1.4388e7 / (nm * 5772.0)) - 1.0))
    xyz = np.stack([x, y, z]) * sun
    white = xyz.sum(axis=1)
    bradford = np.array([[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]])
    d65 = np.array([0.95047, 1.0, 1.08883]) * white[1]
    adapt = np.linalg.inv(bradford) @ np.diag((bradford @ d65) / (bradford @ white)) @ bradford
    to_rgb = np.array([[3.2406, -1.5372, -0.4986], [-0.9689, 1.8758, 0.0415], [0.0557, -0.2040, 1.0570]])
    return nm, to_rgb @ adapt @ xyz / white[1]


def band_matrix(wavelengths):
    """Linear sRGB = matrix @ band reflectances (spectra interpolated
    linearly between the bands, constant beyond the last). The 619 nm band
    is the floor of a methane line some 15 nm wide: the spectrum is back on
    the line between its neighbours 14 nm to either side."""
    nm, rows = observer()
    columns = []
    for band in range(len(wavelengths)):
        value = {w: float(i == band) for i, w in enumerate(wavelengths)}
        if METHANE_NM in value:
            below, above = max(w for w in wavelengths if w < METHANE_NM), min(w for w in wavelengths if w > METHANE_NM)
            for edge in (METHANE_NM - 14, METHANE_NM + 14):
                value[edge] = value[below] + (value[above] - value[below]) * (edge - below) / (above - below)
        points = sorted(value)
        columns.append(rows @ np.interp(nm, points, [value[w] for w in points]))
    return np.stack(columns, axis=1)


FETCH_LIMIT = 4_000_000_000        # the largest source map so far is 0.36 GB
FETCH_DEADLINE_SECONDS = 6 * 3600


def fetch(url, path, limit=FETCH_LIMIT, deadline_seconds=FETCH_DEADLINE_SECONDS):
    if path.is_file() and path.stat().st_size > 0:
        return path
    temporary = path.with_suffix(path.suffix + ".part")
    request = urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"})
    deadline = time.monotonic() + deadline_seconds
    try:
        with urllib.request.urlopen(request, timeout=600) as response, open(temporary, "wb") as handle:
            total = 0
            while chunk := response.read(1 << 20):
                total += len(chunk)
                if total > limit:
                    raise ValueError("download exceeds size limit")
                if time.monotonic() > deadline:
                    raise TimeoutError("download exceeded its deadline")
                handle.write(chunk)
            handle.flush()
            os.fsync(handle.fileno())
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)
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


SRGB_TO_LINEAR = None


def linear_resized(data, size, resample, floor=None, linear_dn=False):
    """An 8-bit map converted to linear light and resized a strip at a time:
    a 2-gigapixel source costs its own bytes and the result's, not the 30 GB
    of converting it whole. Each strip carries the filter's support past its
    edges, so this equals resizing the whole map. With `floor`, values at or
    below it (unimaged) take the imaged area's mean before the filter. With
    `linear_dn` the values are already linear (DN / 255), not sRGB."""
    global SRGB_TO_LINEAR
    if SRGB_TO_LINEAR is None:
        SRGB_TO_LINEAR = to_linear(np.arange(256, dtype=np.uint8)).astype(np.float32)
    lut = np.arange(256, dtype=np.float32) / 255.0 if linear_dn else SRGB_TO_LINEAR
    unknown = lambda part: (part if part.ndim == 2 else part.max(axis=2)) <= floor
    height, width = data.shape[:2]
    fill = None
    if floor is not None:
        total, count = 0.0, 0
        for top in range(0, height, 512):
            part = data[top:top + 512]
            known = ~unknown(part)
            total = total + lut[part[known]].astype(np.float64).sum(axis=0)
            count += int(known.sum())
        fill = (total / max(count, 1)).astype(np.float32)
    target_width, target_height = size
    scale = height / target_height
    margin = math.ceil(3.0 * max(scale, 1.0)) + 2  # Lanczos reaches 3 output pixels
    out = np.empty((target_height, target_width) + data.shape[2:], dtype=np.float32)
    for top in range(0, target_height, 256):
        bottom = min(top + 256, target_height)
        y0, y1 = top * scale, bottom * scale
        first = max(0, math.floor(y0) - margin)
        last = min(height, math.ceil(y1) + margin)
        part = data[first:last]
        strip = lut[part]
        if floor is not None:
            strip[unknown(part)] = fill
        box = (0.0, y0 - first, float(width), y1 - first)
        row_size = (target_width, bottom - top)
        if strip.ndim == 2:
            out[top:bottom] = np.asarray(Image.fromarray(strip).resize(row_size, resample, box=box))
        else:
            for c in range(3):
                out[top:bottom, :, c] = np.asarray(Image.fromarray(strip[:, :, c]).resize(row_size, resample, box=box))
    return out


def to_srgb(linear):
    """8-bit sRGB, a slab at a time (converted whole, a 16K map's temporaries
    alone take 16 GB)."""
    out = np.empty(linear.shape, dtype=np.uint8)
    for top in range(0, linear.shape[0], 512):
        part = np.clip(linear[top:top + 512], 0.0, 1.0)
        out[top:top + 512] = np.round(np.where(part <= 0.0031308, part * 12.92, 1.055 * part ** (1 / 2.4) - 0.055) * 255)
    return out


def read_cube(path):
    """An 8-bit ISIS3 cube (tiled or band sequential) as a 2-D array."""
    with open(path, "rb") as handle:
        header = handle.read(65536).decode("latin-1")
    field = lambda key: re.search(rf"\b{key}\s*=\s*(\S+)", header).group(1)
    samples, lines, start = int(field("Samples")), int(field("Lines")), int(field("StartByte")) - 1
    if field("Type") != "UnsignedByte":
        raise ValueError(f"{path}: only 8-bit cubes are read")
    raw = np.memmap(path, dtype=np.uint8, mode="r", offset=start)
    if field("Format") != "Tile":
        return np.asarray(raw[:samples * lines]).reshape(lines, samples)
    tile_samples, tile_lines = int(field("TileSamples")), int(field("TileLines"))
    # Whole tiles: a partial last row or column still occupies a full tile.
    across = math.ceil(samples / tile_samples)
    down = math.ceil(lines / tile_lines)
    out = np.zeros((lines, samples), dtype=np.uint8)
    for row in range(down):
        for column in range(across):
            tile = np.asarray(raw[(row * across + column) * tile_samples * tile_lines:][:tile_samples * tile_lines]).reshape(tile_lines, tile_samples)
            y, x = row * tile_lines, column * tile_samples
            part = out[y:y + tile_lines, x:x + tile_samples]
            part[:] = tile[:part.shape[0], :part.shape[1]]
    return out


def power_of_two_width(native, max_width=MAX_WIDTH):
    """The texture width for a map `native` pixels wide: the next power of
    two (nothing resolved is lost; the mip chain reaches the 8 x 4 level
    the renderer's whole-map mean reads), at most `max_width`."""
    return min(1 << math.ceil(math.log2(max(native, 8))), max_width)


def _box(a, radius, axis, wrap):
    size = a.shape[axis]
    pad = [(0, 0)] * a.ndim
    pad[axis] = (radius + 1, radius)
    padded = np.pad(a, pad, mode="wrap" if wrap else "edge")
    total = np.cumsum(padded, axis=axis)
    high = np.take(total, range(2 * radius + 1, size + 2 * radius + 1), axis=axis)
    low = np.take(total, range(0, size), axis=axis)
    return (high - low) / (2 * radius + 1)


def gaussian(a, sigma):
    """Three box passes: wraps in longitude, clamps at the poles."""
    radius = max(1, round(sigma * 0.9))
    a = a.astype(np.float64)
    for _ in range(3):
        a = _box(_box(a, radius, 1, True), radius, 0, False)
    return a.astype(np.float32)


def resized(a, size, resample):
    return np.asarray(Image.fromarray(a.astype(np.float32)).resize(size, resample))


def far_side_mask(energy, threshold):
    """The areas without fine detail reached from the map's edges (Sputnik
    Planitia is smooth too, but enclosed by detail: it stays in)."""
    open_area = energy < threshold
    far = np.zeros_like(open_area)
    far[:, 0] = open_area[:, 0]
    far[:, -1] = open_area[:, -1]
    while True:
        grown = far.copy()
        grown[:, 1:] |= far[:, :-1]
        grown[:, :-1] |= far[:, 1:]
        grown[1:] |= far[:-1]
        grown[:-1] |= far[1:]
        grown &= open_area
        if (grown == far).all():
            return far
        far = grown


def soften_unresolved(name, linear, threshold):
    """Ease the edge where the sharp encounter images stop into the distant
    approach images: inside the sharp area, over ~300 km from that edge, it
    fades to the far side's softness; the far side itself is low-passed to
    its real resolution (FAR_SIDE_SIGMA_KM). The rest of the resolved area
    keeps every pixel."""
    height, width = linear.shape
    analysis = resized(linear, (4096, 2048), Image.Resampling.BOX)
    relative = np.abs(analysis - gaussian(analysis, 1.5)) / (gaussian(analysis, 8.0) + 0.02)
    energy = gaussian(relative, 14.0)
    far = far_side_mask(resized(energy, (1024, 512), Image.Resampling.BOX), threshold)
    sharp = (~far).astype(np.float32)
    km_per_analysis_px = 2.0 * math.pi * RADIUS_KM[name] / 1024.0
    eased = np.clip((gaussian(sharp, 180.0 / km_per_analysis_px) - 0.5) * 2.0, 0.0, 1.0)
    # 1 keeps the source pixel: the resolved area away from its edge.
    keep = np.where(far, 0.0, eased * eased * (3.0 - 2.0 * eased))
    keep = resized(keep, (width, height), Image.Resampling.BILINEAR)
    km_per_px = 2.0 * math.pi * RADIUS_KM[name] / width
    return gaussian(linear, FAR_SIDE_SIGMA_KM[name] / km_per_px) * (1.0 - keep) + linear * keep


def ease_unimaged(linear, imaged):
    """Continue a map into its unimaged area: near the edge the brightness of
    the ground beside it, further in an ever wider average, and no detail
    anywhere (there is none to show). The imaged side fades into it over its
    last two degrees or so. `imaged` is boolean, of any size."""
    height, width = linear.shape
    small = (1024, 512)
    mask = resized(imaged, small, Image.Resampling.BOX)
    mask = np.where(mask > 0.999, 1.0, 0.0).astype(np.float32)
    low = resized(linear, small, Image.Resampling.BOX)
    fill = np.full_like(low, (low * mask).sum() / max(mask.sum(), 1.0))
    for sigma in (128, 64, 32, 16, 8):
        weight = gaussian(mask, sigma)
        near = np.clip(weight / 0.25, 0.0, 1.0)
        fill += (gaussian(low * mask, sigma) / np.maximum(weight, 1.0e-4) - fill) * near
    keep = np.clip((gaussian(mask, 4) - 0.5) * 2.0, 0.0, 1.0)
    keep = keep * keep * (3.0 - 2.0 * keep)
    fill, keep = (resized(a, (width, height), Image.Resampling.BILINEAR) for a in (fill, keep))
    # Grain below what shows, or BC1's coarse steps draw contour lines.
    fill = fill * (1.0 + 0.03 * np.random.default_rng(7).standard_normal(fill.shape, dtype=np.float32))
    return fill * (1.0 - keep) + linear * keep


def colour_ratio(rgb, valid, size):
    """Per-channel ratio to luminance, smoothed and resized to `size`;
    unknown areas take the mean ratio."""
    luminance = rgb @ np.array([0.2126, 0.7152, 0.0722], dtype=np.float32)
    good = valid & (luminance > 1.0e-3)
    ratio = rgb / np.maximum(luminance, 1.0e-3)[:, :, None]
    mean = ratio[good].mean(axis=0, dtype=np.float64).astype(np.float32)
    ratio[~good] = mean
    weight = gaussian(good.astype(np.float32), 3.0)
    channels = []
    for c in range(3):
        smooth = (gaussian(ratio[:, :, c] * good, 3.0) + mean[c] * (1.0 - weight)).clip(0.25, 4.0)
        channels.append(resized(smooth, size, Image.Resampling.BILINEAR))
    return np.stack(channels, axis=2)


def compress_chroma(ratio, strength):
    """Colour ratios pulled towards their mean: `strength` 1 keeps them."""
    mean = area_mean(ratio).astype(np.float32)
    for top in range(0, ratio.shape[0], 512):
        ratio[top:top + 512] = mean * (ratio[top:top + 512] / mean) ** strength
    return ratio


def read_colour(path, kind):
    """Linear RGB and its valid mask from a colour source."""
    if kind[0] == "mvic":
        # PDS4 float32 (band, line, sample): CH4, NIR, Red, Blue. Green is
        # interpolated between the two visible bands (475 and 620 nm).
        axes = dict(re.findall(r"<axis_name>(\w+)</axis_name>\s*<elements>(\d+)", path.with_suffix(".lblx").read_text()))
        lines, samples = int(axes["Line"]), int(axes["Sample"])
        cube = np.memmap(path, dtype="<f4", mode="r", shape=(4, lines, samples))
        step = max(1, samples // 4096)
        red = np.array(cube[2, ::step, ::step], dtype=np.float32)
        blue = np.array(cube[3, ::step, ::step], dtype=np.float32)
        valid = np.isfinite(red) & np.isfinite(blue) & (red > 0.001) & (blue > 0.001) & (red < 3.0) & (blue < 3.0)
        red[~valid] = 0.0
        blue[~valid] = 0.0
        return np.stack([red, 0.48 * blue + 0.52 * red, blue], axis=2), valid
    with Image.open(path) as image:
        data = np.asarray(image.convert("RGB"))
    return to_linear(data), data.max(axis=2) > 2


def match_zones(linear, profile, sigma_degrees=1.5):
    """Each latitude's mean colour (relative to the globe's) made that of
    `profile` (rows by rgb, north first), over bands `sigma_degrees` soft."""
    height = linear.shape[0]
    rows = (np.arange(height) + 0.5) / height * len(profile) - 0.5
    wanted = np.stack([np.interp(rows, np.arange(len(profile)), profile[:, c]) for c in range(3)], axis=1)
    weights = np.cos(np.radians(90.0 - (np.arange(height) + 0.5) * 180.0 / height))[:, None]
    present = linear.mean(axis=1, dtype=np.float64)
    offsets = np.arange(-(height // 30), height // 30 + 1)
    kernel = np.exp(-0.5 * (offsets * 180.0 / height / sigma_degrees) ** 2)
    kernel /= kernel.sum()
    soft = lambda a: np.stack([np.convolve(np.pad(a[:, c], len(offsets) // 2, mode="edge"), kernel, mode="valid") for c in range(3)], axis=1)
    ratio = soft(wanted / ((wanted * weights).sum(axis=0) / weights.sum())) / soft(present / ((present * weights).sum(axis=0) / weights.sum()))
    mean = area_mean(linear)
    target = (wanted * weights).sum(axis=0) / weights.sum()
    balance = target / target[1] * mean[1] / mean
    return linear * (ratio.clip(0.6, 1.6) * balance)[:, None, :].astype(np.float32)


# The Great Red Spot on the map: planetocentric latitude, east longitude,
# and half its height and width (degrees).
RED_SPOT = (-20.0, 125.5, 5.8, 9.5)


def match_spot(linear, relative, spot=RED_SPOT):
    """Give an oval the mean colour `relative` (rgb) times its latitudes'
    mean, its structure kept: the Red Spot was paler when Cassini passed in
    2000 than it is now."""
    height, width = linear.shape[:2]
    latitude, longitude, half_height, half_width = spot
    y = (90.0 - (np.arange(height) + 0.5) * 180.0 / height - latitude) / half_height
    x = ((np.arange(width) + 0.5) * 360.0 / width - 180.0 - longitude) / half_width
    rows, columns = np.flatnonzero(np.abs(y) < 1.3), np.flatnonzero(np.abs(x) < 1.3)
    box = np.ix_(rows, columns)
    radius = np.hypot(y[rows][:, None], x[columns][None, :])
    core = linear[rows[np.abs(y[rows]) < 0.4]]
    zone = np.median(core.reshape(-1, 3), axis=0)
    gain = np.asarray(relative) * zone / linear[box][radius < 0.6].mean(axis=0)
    share = np.clip((1.12 - radius) / 0.3, 0.0, 1.0)
    share = share * share * (3.0 - 2.0 * share)
    out = linear.copy()
    out[box] = linear[box] * gain[None, None, :].astype(np.float32) ** share[:, :, None].astype(np.float32)
    return out


def to_planetocentric(linear, polar):
    """Rows of planetographic latitude moved to planetocentric ones."""
    height = linear.shape[0]
    centric = np.radians(90.0 - (np.arange(height) + 0.5) * 180.0 / height)
    graphic = np.degrees(np.arctan(np.tan(centric) / (polar * polar)))
    row = ((90.0 - graphic) * height / 180.0 - 0.5).clip(0.0, height - 1.0)
    low = np.floor(row).astype(int).clip(0, height - 2)
    down = (row - low).astype(np.float32).reshape((-1,) + (1,) * (linear.ndim - 1))
    out = np.empty_like(linear)
    for top in range(0, height, 512):
        part = slice(top, top + 512)
        out[part] = linear[low[part]] * (1.0 - down[part]) + linear[low[part] + 1] * down[part]
    return out


def reproject(name, source_path, centre_east, colour, partial, max_width=MAX_WIDTH, colour_source=None, zonal=None, spots=None):
    zonal, spots = zonal or {}, spots or {}
    if source_path.suffix == ".cub":
        data = read_cube(source_path)
        mode_colour = False
    else:
        with Image.open(source_path) as image:
            image.load()
            mode_colour = colour and image.mode in ("RGB", "RGBA")
            image = image.convert("RGB" if mode_colour else "L")
            if name in CROP:
                image = image.crop(CROP[name])
            data = np.asarray(image)
    width = power_of_two_width(data.shape[1], max_width)
    size = (width, width // 2)
    # Unimaged: exact zero (USGS NoData; NASA 3D Resources' black), or near
    # it in the Photojournal figure's JPEG-softened black.
    floor = 6 if name in ("phoebe",) else 0
    # Unimaged areas take the imaged area's mean (in linear light).
    linear = linear_resized(data, size, Image.Resampling.LANCZOS, floor if partial else None, name in LINEAR_DN)
    if name in EASE:
        linear = ease_unimaged(linear, data > floor)
    del data
    if name in SOFTEN:
        linear = soften_unresolved(name, linear, SOFTEN[name])
    # Roll so 0 degrees east is in the middle and east increases to the right
    # (every simple cylindrical map has east to the right; only the centre
    # longitude differs).
    linear = np.roll(linear, round((centre_east / 360.0) * width), axis=1)
    if colour_source is not None:
        path, centre, kind = colour_source
        rgb, known = read_colour(path, kind)
        ratio = colour_ratio(rgb, known, size)
        ratio = np.roll(ratio, round((centre / 360.0) * width), axis=1)
        if name in CHROMA_STRENGTH:
            ratio = compress_chroma(ratio, CHROMA_STRENGTH[name])
        grey = linear[:, :, 1] if linear.ndim == 3 else linear
        linear = grey[:, :, None] * ratio
    if name in PLANETOGRAPHIC:
        linear = to_planetocentric(linear, PLANETOGRAPHIC[name])
    if name in FILTERS:
        wavelengths, measured = FILTERS[name]
        bands = linear * (np.array(measured) / area_mean(linear)).astype(np.float32)
        linear = (bands @ band_matrix(wavelengths).astype(np.float32).T).clip(0.0, None)
    elif name in zonal:
        linear = match_zones(linear, zonal[name])
        if name in spots:
            linear = match_spot(linear, spots[name])
    elif linear.ndim == 3 and name in B_V:
        mean = area_mean(linear)
        target = colour_from_b_v(B_V[name])
        target = target / (target @ [0.2126, 0.7152, 0.0722]) * (mean @ [0.2126, 0.7152, 0.0722])
        linear *= (target / np.maximum(mean, 1e-6)).astype(np.float32)
    srgb = to_srgb(linear)
    if srgb.ndim == 2:
        srgb = np.repeat(srgb[:, :, None], 3, axis=2)
    return dp.wrap_seam(dp.polar_resample(srgb))


def raw_folder():
    return Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "earth-native" / "body-maps"


def active_textures():
    """The renderer's texture folder."""
    data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR") or Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")) / "earth-native")
    try:
        return data / json.loads((data / "active.json").read_text()).get("textures", "textures")
    except (OSError, ValueError):
        return data / "textures"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, default=active_textures())
    parser.add_argument("--raw", type=Path, default=raw_folder())
    parser.add_argument("--only", help="comma-separated names")
    parser.add_argument("--max-width", type=int, default=MAX_WIDTH)
    args = parser.parse_args()
    out = args.out
    args.raw.mkdir(parents=True, exist_ok=True)
    names = args.only.split(",") if args.only else list(SOURCES)
    paths = {}
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        # Named after the file, so a changed source is never served stale.
        futures = {name: pool.submit(fetch, SOURCES[name][0], args.raw / f"{name}-{Path(SOURCES[name][0]).name}") for name in names}
        for name, future in futures.items():
            paths[name] = future.result()
            print(f"fetched {name}: {paths[name].stat().st_size / 1e6:.1f} MB", file=sys.stderr, flush=True)
    for name in names:
        url, label, centre, colour, partial, credit = SOURCES[name]
        centre_east = label_centre_east(url) if label == "label" else centre
        colour_source = None
        if name in COLOUR:
            colour_url, colour_centre, kind, _ = COLOUR[name]
            colour_path = fetch(colour_url, args.raw / f"{name}-colour-{Path(colour_url).name}")
            if kind[0] == "mvic":
                fetch(colour_url.replace(".img", ".lblx"), colour_path.with_suffix(".lblx"))
            colour_source = (colour_path, colour_centre, kind)
        zonal, spots = {}, {}
        if name == "jupiter":
            import planet_kit  # it builds on this module
            zonal[name] = planet_kit.zones("jupiter", args.raw)
            spots[name] = planet_kit.red_spot(args.raw)
        srgb = reproject(name, paths[name], centre_east, colour, partial, args.max_width, colour_source, zonal, spots)
        info = dp.compressed(out, name, srgb, "bc1", "srgb", (0, 1, 2))
        print(f"{name}: {info['width']}x{info['height']} centre {centre_east:+.0f}E ({credit})", flush=True)


if __name__ == "__main__":
    main()

"""What rides in the two spare channels of the snow texture.

The renderer reads one texture beside the clouds for the state of the
surface today (`<clouds>-snow.bgra`, on the cloud grid): R snow on land and
G ice on lakes (snow_cover.py), and here

  B  how fast the wind blows 10 m over the sea: 0 = not known, else
     1 + round(speed / 30 m/s * 254). The sunglint is wide and dim on a
     rough sea, small and bright on a calm one (Cox and Munk).

  A  how much of the land's summer green is gone today: 255 = none (the
     ground map as it is), else 255 - round(share * 254). The ground map is
     one cloudless composite, green all year; the renderer turns its green
     texels toward the colour of dry grass and bare branches by this share.

Textures written before this module have B = 0 and A = 255, so they read as
"not known" and "the map as it is": the renderer draws what it drew before.
"""
import numpy as np
from PIL import Image

WIND_FULL_SPEED = 30.0   # m/s at 255
# NDVI of ground without green leaves (soil, litter, dry grass) and of a
# closed green canopy: between them the green share of a cell is linear
# (the usual two-endmember reading of NDVI, e.g. Gutman and Ignatov 1998).
NDVI_BARE = 0.15
NDVI_FULL = 0.90
# Below this green share at its best, a place is desert: left alone.
GREEN_AT_ALL = 0.10


def to_grid(field, size):
    """A (720, 1440) equirectangular field (row 0 = 90N, column 0 = 180W) on
    a `size` = (width, height) grid of the same layout, bilinear, with the
    longitude wrapped."""
    field = np.asarray(field, np.float32)
    padded = np.concatenate((field[:, -1:], field, field[:, :1]), axis=1)
    width, height = size
    scale = width / field.shape[1]
    wide = Image.fromarray(padded, "F").resize((int(round(padded.shape[1] * scale)), height), Image.BILINEAR)
    margin = int(round(scale))
    return np.asarray(wide)[:, margin:margin + width]


def wind_channel(u, v, size):
    """10 m wind (east and north, m/s, the GFS fields as decode_grib returns
    them) as the B channel: (height, width) uint8."""
    speed = np.hypot(np.asarray(u, np.float32), np.asarray(v, np.float32))
    speed = to_grid(speed, size)
    return (1 + np.round(np.clip(speed / WIND_FULL_SPEED, 0, 1) * 254)).astype(np.uint8)


def green_share(ndvi):
    """The share of the ground under green leaves, from NDVI (0..1)."""
    return np.clip((np.asarray(ndvi, np.float32) - NDVI_BARE) / (NDVI_FULL - NDVI_BARE), 0, 1)


def ndvi_on(months, day_of_year):
    """NDVI on a day of the year (1..366) from the twelve monthly maps of
    vegetation_climatology.py (uint8, 0 = no data): linear between the
    middles of the months. NaN where there is no data."""
    months = np.asarray(months)
    ndvi = np.where(months > 0, (months.astype(np.float32) - 1) / 254, np.nan)
    position = (day_of_year - 15.2) / 30.4375          # 0 at mid-January
    first = int(np.floor(position)) % 12
    share = float(position - np.floor(position))
    return ndvi[first] * (1 - share) + ndvi[(first + 1) % 12] * share


def season_channel(months, day_of_year, size):
    """The A channel for a day of the year: (height, width) uint8. The share
    of each cell's greenest month that is gone on that day: 1 - green share
    now / green share at its best. Snow lowers NDVI too, and reads here as
    all of the green gone: under the snow the ground is dormant."""
    months = np.asarray(months)
    ndvi = np.where(months > 0, (months.astype(np.float32) - 1) / 254, np.nan)
    with np.errstate(all="ignore"):
        best = green_share(np.nanmax(np.where(np.isnan(ndvi), -1.0, ndvi), axis=0))
    now = np.minimum(green_share(np.nan_to_num(ndvi_on(months, day_of_year), nan=0.0)), best)
    gone = np.where(best >= GREEN_AT_ALL, 1 - now / np.maximum(best, 1e-6), 0.0)
    gone[~(months > 0).any(axis=0)] = 0.0
    gone = np.clip(to_grid(gone, size), 0, 1)
    return (255 - np.round(gone * 254)).astype(np.uint8)

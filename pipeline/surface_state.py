"""What rides in the two spare channels of the snow texture.

The renderer reads one texture beside the clouds for the state of the
surface today (`<clouds>-snow.bgra`, on the cloud grid): R snow on land and
G ice on lakes (snow_cover.py), and here

  B  how fast the wind blows 10 m over the sea: 0 = not known, else
     1 + round(speed / 30 m/s * 254). The sunglint is wide and dim on a
     rough sea, small and bright on a calm one (Cox and Munk).

Textures written before this module have B = 0, so they read as "not known"
and the renderer keeps its one roughness.
"""
import numpy as np
from PIL import Image

WIND_FULL_SPEED = 30.0   # m/s at 255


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

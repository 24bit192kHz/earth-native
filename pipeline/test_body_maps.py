"""Body maps: the longitude roll to 0 degrees east in the middle, the
unimaged fill and the colour balance."""
import sys
from pathlib import Path

import numpy as np
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
import body_maps  # noqa: E402


def test_a_map_centred_on_180_east_is_rolled_half_a_turn(tmp_path):
    # Column 0 of a map centred on 180 E is 0 E: after the roll it must be
    # in the middle. Mark it white on black.
    width, height = 64, 32
    source = np.full((height, width), 40, dtype=np.uint8)
    source[:, 0] = 250
    path = tmp_path / "map.tif"
    Image.fromarray(source).save(path)
    out = body_maps.reproject("test", path, 180.0, False, False, max_width=64)
    column = out[:, :, 0].astype(int).mean(axis=0)
    assert abs(int(np.argmax(column)) - width // 2) <= 1


def test_unimaged_areas_take_the_imaged_mean(tmp_path):
    width, height = 64, 32
    source = np.zeros((height, width), dtype=np.uint8)
    source[height // 2:, :] = 120          # only the south imaged
    path = tmp_path / "half.tif"
    Image.fromarray(source).save(path)
    out = body_maps.reproject("half", path, 0.0, False, True, max_width=64)
    assert abs(int(out[2, 10, 0]) - 120) <= 2   # the north is the mean, not black


def test_colour_from_b_v_matches_the_renderer():
    # body.rs colour_from_b_v: neutral at the Sun's 0.65, Io's 1.17 red.
    assert np.allclose(body_maps.colour_from_b_v(0.65), [1.0, 1.0, 1.0])
    io = body_maps.colour_from_b_v(1.17)
    assert io[0] > 1.2 and io[2] < 0.7

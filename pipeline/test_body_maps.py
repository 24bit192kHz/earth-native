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


def test_textures_are_a_power_of_two_wide():
    # The renderer's whole-map mean reads the 8 x 4 top mip of the chain.
    assert body_maps.power_of_two_width(1440) == 2048
    assert body_maps.power_of_two_width(5760) == 8192
    assert body_maps.power_of_two_width(8192) == 8192
    assert body_maps.power_of_two_width(24888) == 16384
    assert body_maps.power_of_two_width(14400, 8192) == 8192


def test_a_tiled_cube_is_reassembled(tmp_path):
    samples, lines, tile_samples, tile_lines = 5, 3, 2, 2
    header = (f"Samples = {samples}\nLines = {lines}\nStartByte = 1025\nType = UnsignedByte\n"
              f"Format = Tile\nTileSamples = {tile_samples}\nTileLines = {tile_lines}\n").ljust(1024).encode()
    truth = np.arange(samples * lines, dtype=np.uint8).reshape(lines, samples)
    tiles = bytearray()
    for row in range(2):
        for column in range(3):
            tile = np.zeros((tile_lines, tile_samples), np.uint8)
            part = truth[row * tile_lines:(row + 1) * tile_lines, column * tile_samples:(column + 1) * tile_samples]
            tile[:part.shape[0], :part.shape[1]] = part
            tiles += tile.tobytes()
    path = tmp_path / "map.cub"
    path.write_bytes(header + bytes(tiles))
    assert np.array_equal(body_maps.read_cube(path), truth)


def test_the_gaussian_wraps_in_longitude():
    a = np.zeros((16, 32), np.float32)
    a[:, 0] = 1.0
    blurred = body_maps.gaussian(a, 2.0)
    assert blurred[8, 31] > 0.05                # across the antimeridian
    assert abs(blurred[8, 1] - blurred[8, 31]) < 1.0e-5
    assert abs(float(blurred[8].sum()) - 1.0) < 1.0e-3


def test_smooth_enclosed_plains_are_not_far_side():
    # Fine detail in the middle, a smooth plain inside it, smooth to the edges.
    energy = np.zeros((64, 128), np.float32)
    energy[10:54, 30:98] = 1.0
    energy[24:40, 56:72] = 0.0
    far = body_maps.far_side_mask(energy, 0.5)
    assert far[32, 5] and far[32, 120]
    assert not far[32, 64]                      # enclosed: still the sharp side


def test_colour_is_a_ratio_over_the_sharper_brightness():
    rgb = np.full((32, 64, 3), [0.4, 0.3, 0.2], np.float32)
    valid = np.ones((32, 64), bool)
    valid[:16] = False                          # unknown colour: the mean
    ratio = body_maps.colour_ratio(rgb, valid, (128, 64))
    luminance = 0.4 * 0.2126 + 0.3 * 0.7152 + 0.2 * 0.0722
    assert np.allclose(ratio[50, 60], np.array([0.4, 0.3, 0.2]) / luminance, atol=0.01)
    assert np.allclose(ratio[2, 60], ratio[50, 60], atol=0.02)


def test_resizing_in_strips_equals_resizing_the_whole_map():
    rng = np.random.default_rng(3)
    for shape in ((800, 1600), (800, 1600, 3)):
        source = rng.integers(0, 256, shape, dtype=np.uint8)
        size = (512, 256)
        linear = body_maps.to_linear(source).astype(np.float32)
        if linear.ndim == 2:
            whole = body_maps.resized(linear, size, Image.Resampling.LANCZOS)
        else:
            whole = np.stack([body_maps.resized(linear[:, :, c], size, Image.Resampling.LANCZOS) for c in range(3)], axis=2)
        strips = body_maps.linear_resized(source, size, Image.Resampling.LANCZOS)
        assert np.abs(strips - whole).max() < 1e-4


def test_strips_fill_unimaged_areas_with_the_imaged_mean():
    source = np.zeros((512, 1024), dtype=np.uint8)
    source[256:, :] = 120
    out = body_maps.linear_resized(source, (256, 128), Image.Resampling.LANCZOS, floor=0)
    expected = body_maps.to_linear(np.array([120], dtype=np.uint8))[0]
    assert np.abs(out - expected).max() < 1e-4


def test_linear_mosaics_keep_their_reflectance_ratio():
    # Pluto's mosaic stores reflectance linearly: Cthulhu's DN 13 and
    # Sputnik Planitia's 163 must stay 1 : 12.5, not the 1 : 91 an sRGB
    # decode makes of them.
    source = np.zeros((64, 128), dtype=np.uint8)
    source[:, :64] = 13
    source[:, 64:] = 163
    out = body_maps.linear_resized(source, (128, 64), Image.Resampling.BOX, linear_dn=True)
    assert abs(out[32, 10] / out[32, 100] - 13 / 163) < 1e-4
    assert {"pluto", "charon"} <= body_maps.LINEAR_DN


def test_area_mean_weights_by_latitude_and_stays_exact():
    # Pole rows count for almost nothing; the equator counts most.
    height = 1024
    linear = np.zeros((height, 8, 3), dtype=np.float32)
    linear[height // 4:3 * height // 4] = 1.0
    mean = body_maps.area_mean(linear)
    assert abs(mean[0] - np.sin(np.radians(45.0))) < 1e-3
    # A float32 running sum of this many 0.3s is far off; float64 is not.
    huge = np.full((8192, 16384, 3), 0.3, dtype=np.float32)
    assert abs(body_maps.area_mean(huge)[2] - 0.3) < 1e-5


def test_chroma_compression_keeps_the_mean_and_shrinks_the_swing():
    ratio = np.ones((64, 128, 3), dtype=np.float32)
    ratio[:32, :, 0] = 3.0
    ratio[32:, :, 0] = 1.0
    before = ratio[:, :, 0].max() / ratio[:, :, 0].min()
    out = body_maps.compress_chroma(ratio.copy(), 0.5)
    after = out[:, :, 0].max() / out[:, :, 0].min()
    assert abs(after - before ** 0.5) < 1e-3
    assert out[:, :, 1].max() == 1.0


def test_a_white_surface_is_white_and_a_methane_line_is_narrow():
    # Every band 1: white. The 619 nm band alone darkens red by a little,
    # not by the half a straight line to its neighbours would take.
    bands = [467, 547, body_maps.METHANE_NM, 657]
    matrix = body_maps.band_matrix(bands)
    assert np.allclose(matrix @ np.ones(4), 1.0, atol=0.02)
    absorbed = matrix @ np.array([1.0, 1.0, 0.0, 1.0])
    assert 0.65 < absorbed[0] < 0.9 and absorbed[2] > 0.99


def test_planetographic_rows_move_toward_the_equator():
    # A belt at 40 degrees planetographic on Jupiter is at 36.3 centric.
    height = 1800
    rows = 90.0 - (np.arange(height) + 0.5) * 180.0 / height
    source = np.exp(-0.5 * ((rows - 40.0) / 1.0) ** 2)[:, None].repeat(4, axis=1).astype(np.float32)
    polar = body_maps.PLANETOGRAPHIC["jupiter"]
    moved = body_maps.to_planetocentric(source, polar)
    expected = np.degrees(np.arctan(np.tan(np.radians(40.0)) * polar ** 2))
    assert abs(rows[int(np.argmax(moved[:, 0]))] - expected) < 0.15
    assert abs(expected - 36.3) < 0.1


def test_an_unimaged_side_continues_the_ground_beside_it():
    # South imaged: bright on the west half, dark on the east.
    width, height = 2048, 1024
    linear = np.full((height, width), 0.3, dtype=np.float32)
    linear[height // 2:, :width // 2] = 0.4
    linear[height // 2:, width // 2:] = 0.2
    imaged = np.zeros((height, width), dtype=bool)
    imaged[height // 2:] = True
    out = body_maps.ease_unimaged(linear, imaged)
    west, east = out[:, 400:600].mean(axis=1), out[:, 1400:1600].mean(axis=1)
    assert np.abs(np.diff(west)).max() < 0.01 and np.abs(np.diff(east)).max() < 0.01   # no line
    edge = height // 2 - 8
    assert west[edge] > 0.36 and east[edge] < 0.24
    assert np.allclose(out[-300:, 400:600], 0.4)                                       # what was seen stays


def test_a_spot_takes_its_measured_colour_and_nothing_else_changes():
    linear = np.full((360, 720, 3), 0.4, dtype=np.float32)
    linear[200:220, 600:620] *= 1.05
    out = body_maps.match_spot(linear, [1.0, 0.8, 0.5], (-20.0, 125.5, 6.0, 10.0))
    row, column = round((90 + 20) * 2), round((125.5 + 180) * 2)
    core = out[row - 3:row + 3, column - 5:column + 5].mean(axis=(0, 1))
    assert np.allclose(core / 0.4, [1.0, 0.8, 0.5], atol=0.06)
    assert np.array_equal(out[:, :500], linear[:, :500]) and np.array_equal(out[:180], linear[:180])


def load_tests(loader, tests, pattern):
    """Let `python -m unittest` run this module's pytest-style functions."""
    import inspect
    import tempfile
    import unittest

    suite = unittest.TestSuite()
    for name, function in sorted(globals().items()):
        if not name.startswith("test_") or not callable(function):
            continue
        if "tmp_path" in inspect.signature(function).parameters:
            def run(function=function):
                with tempfile.TemporaryDirectory() as directory:
                    function(Path(directory))
        else:
            run = function
        suite.addTest(unittest.FunctionTestCase(run, description=name))
    return suite

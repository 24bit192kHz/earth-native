"""Tests for the Moon map bake (moon_kit.py) and the BC5 encoder."""
import unittest

import numpy as np

import bcn
import moon_kit


class Bc5(unittest.TestCase):
    def test_round_trip_keeps_both_channels(self):
        rng = np.random.default_rng(3)
        rg = rng.integers(0, 256, size=(16, 32, 2), dtype=np.uint8)
        rg[:4, :4] = 200  # a flat block
        payload = bcn.encode_bc5(rg)
        self.assertEqual(len(payload), (16 // 4) * (32 // 4) * 16)
        blocks = np.frombuffer(payload, dtype=np.uint8).reshape(-1, 16)
        red = bcn.decode_bc4(blocks[:, :8].tobytes(), 32, 16)
        green = bcn.decode_bc4(blocks[:, 8:].tobytes(), 32, 16)
        # BC4 holds a block's range in 8 steps: within half a step of 255/7.
        self.assertLessEqual(np.abs(red.astype(int) - rg[..., 0]).max(), 19)
        self.assertLessEqual(np.abs(green.astype(int) - rg[..., 1]).max(), 19)
        self.assertTrue((red[:4, :4] == 200).all() and (green[:4, :4] == 200).all())

    def test_mipped_bc5_has_sixteen_byte_blocks(self):
        payload, mips = bcn.encode_mipped(np.zeros((32, 64, 2), dtype=np.uint8), "bc5", [])
        self.assertEqual(mips[0], {"byte_offset": 0, "width": 64, "height": 32})
        self.assertEqual(mips[1]["byte_offset"], (64 // 4) * (32 // 4) * 16)
        self.assertEqual(len(payload), sum((m["width"] // 4) * (m["height"] // 4) * 16 for m in mips))


class ReliefNormals(unittest.TestCase):
    def test_flat_ground_is_mid_grey(self):
        n = moon_kit.relief_normals(np.zeros((64, 128), dtype=np.float32))
        self.assertTrue((np.abs(n.astype(int) - 128) <= 1).all())

    def test_ground_rising_east_and_north_tilts_the_normal_west_and_south(self):
        h = np.zeros((64, 128), dtype=np.float32)
        columns = np.arange(128, dtype=np.float32)
        h[:] = 20.0 * np.minimum(columns, 127 - columns)  # rises east of column 0, 13 degrees
        n = moon_kit.relief_normals(h)
        row = 32  # the equator
        self.assertLess(n[row, 30, 0], 128, "rising eastward: the normal leans west")
        self.assertGreater(n[row, 100, 0], 128, "falling eastward: it leans east")
        h = np.tile(np.linspace(600.0, 0.0, 64, dtype=np.float32)[:, None], (1, 128))  # higher to the north (row 0)
        n = moon_kit.relief_normals(h)
        self.assertLess(n[32, 64, 1], 128, "rising northward: the normal leans south")

    def test_slope_is_metric(self):
        # 1 km rise per texel eastward at the equator of a 128-wide map
        # (85.3 km a texel): ~0.67 degree, east component -sin.
        h = np.tile(np.arange(128, dtype=np.float32), (64, 1)) * 1.0
        n = moon_kit.relief_normals(h)
        texel_km = 2 * np.pi * moon_kit.MOON_RADIUS_KM / 128
        expected = -np.sin(np.arctan(1.0 / texel_km))
        self.assertAlmostEqual((n[32, 64, 0] / 255 * 2 - 1), expected, delta=2 / 255)


if __name__ == "__main__":
    unittest.main()

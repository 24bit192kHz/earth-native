import unittest

import numpy as np

import surface_state


class SurfaceStateTests(unittest.TestCase):
    def test_wind_speed_is_packed_with_zero_kept_for_not_known(self):
        u = np.zeros((720, 1440), np.float32)
        v = np.zeros((720, 1440), np.float32)
        u[:360] = 6.0
        v[:360] = 8.0            # 10 m/s over the northern half
        u[360:, :720] = 45.0     # beyond full scale in the south-west
        channel = surface_state.wind_channel(u, v, (4096, 2048))
        self.assertEqual(channel.shape, (2048, 4096))
        self.assertEqual(channel.dtype, np.uint8)
        # 0 is "not known": calm reads 1, never 0.
        self.assertEqual(int(channel.min()), 1)
        self.assertEqual(int(channel[1900, 3000]), 1)
        # 10 m/s: 1 + round(10 / 30 * 254) = 86; the shader's decode gives it back.
        self.assertEqual(int(channel[500, 1000]), 86)
        self.assertAlmostEqual((86 - 1) * 30 / 254, 10.0, delta=0.06)
        self.assertEqual(int(channel[1900, 1000]), 255)

    def test_the_grid_keeps_its_layout_and_wraps_in_longitude(self):
        field = np.zeros((720, 1440), np.float32)
        field[:, 0] = 100.0      # the column at 180 W
        field[100, 700] = 50.0
        big = surface_state.to_grid(field, (4096, 2048))
        self.assertEqual(big.shape, (2048, 4096))
        # A feature stays at its place (same share of the width and height).
        row, column = np.unravel_index(np.argmax(big[:, 1000:3000]), big[:, 1000:3000].shape)
        self.assertAlmostEqual((row + 0.5) / 2048, 100.5 / 720, delta=0.002)
        self.assertAlmostEqual((column + 1000 + 0.5) / 4096, 700.5 / 1440, delta=0.001)
        # The first column's value reaches across the date line into the last.
        self.assertGreater(big[1000, 0], 60.0)
        self.assertGreater(big[1000, 4095], 20.0)
        self.assertLess(big[1000, 4090], 1.0)


if __name__ == "__main__":
    unittest.main()

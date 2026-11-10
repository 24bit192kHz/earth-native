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

    @staticmethod
    def months(by_month):
        """Twelve maps holding one NDVI each (None: no data)."""
        months = np.zeros((12, 720, 1440), np.uint8)
        for month, ndvi in enumerate(by_month):
            if ndvi is not None:
                months[month] = 1 + round(ndvi * 254)
        return months

    def test_the_season_is_the_share_of_the_summer_green_that_is_gone(self):
        # A northern field: bare until April, full in July, bare again by November.
        year = [0.15, 0.15, 0.2, 0.3, 0.6, 0.8, 0.9, 0.85, 0.6, 0.3, 0.15, 0.15]
        months = self.months(year)
        size = (4096, 2048)
        july = surface_state.season_channel(months, 198, size)        # the middle of July
        self.assertEqual(july.shape, (2048, 4096))
        self.assertEqual(july.dtype, np.uint8)
        # At its greenest nothing is gone: 255, which is also what textures
        # written before this channel hold.
        self.assertGreaterEqual(int(july.min()), 254)
        december = surface_state.season_channel(months, 349, size)    # 15 December
        self.assertEqual(int(december.max()), 1)                      # all of it gone
        # Mid-October: NDVI 0.3 against 0.9, green share 0.2 of 1: 0.8 gone.
        october = surface_state.season_channel(months, 288, size)
        self.assertAlmostEqual((255 - int(october[1000, 2000])) / 254, 0.8, delta=0.02)
        # Half way from mid-October to mid-November: NDVI 0.225, 0.9 gone.
        later = surface_state.season_channel(months, 303, size)
        self.assertAlmostEqual((255 - int(later[1000, 2000])) / 254, 0.9, delta=0.02)

    def test_deserts_evergreens_and_cells_without_data_keep_the_map(self):
        size = (4096, 2048)
        for year in ([0.12] * 12,                    # desert: never green
                     [0.85] * 12,                    # rainforest: always green
                     [None] * 12):                   # the sea
            channel = surface_state.season_channel(self.months(year), 349, size)
            self.assertEqual(int(channel.min()), 255, year)
        # A cell measured only in summer (polar night in winter) is dormant then.
        year = [None, None, None, 0.2, 0.5, 0.7, 0.7, 0.5, 0.2, None, None, None]
        self.assertEqual(int(surface_state.season_channel(self.months(year), 1, size).max()), 1)

    def test_ndvi_is_read_between_the_middles_of_the_months(self):
        months = self.months([0.1 * (month % 2) for month in range(12)])   # 0, 0.1, 0, 0.1 ...
        self.assertAlmostEqual(float(surface_state.ndvi_on(months, 15.2)[0, 0]), 0.0, delta=0.003)
        self.assertAlmostEqual(float(surface_state.ndvi_on(months, 15.2 + 30.4375)[0, 0]), 0.1, delta=0.003)
        self.assertAlmostEqual(float(surface_state.ndvi_on(months, 15.2 + 15.22)[0, 0]), 0.05, delta=0.003)
        # Early January lies between December and January.
        self.assertAlmostEqual(float(surface_state.ndvi_on(months, 1)[0, 0]), 0.1 * 14.2 / 30.4375, delta=0.004)


if __name__ == "__main__":
    unittest.main()

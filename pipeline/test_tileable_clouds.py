"""Unit tests for pipeline/tileable_clouds.py."""
import unittest

import numpy as np

import tileable_clouds


def _map(width=1024):
    """Clouds as NASA's map has them: none near the poles, and another day on
    each side of 180 degrees."""
    height = width // 2
    rng = np.random.default_rng(4)
    fy, fx = np.fft.fftfreq(height)[:, None] * height, np.fft.rfftfreq(2 * width)[None, :] * width
    noise = np.fft.irfft2(np.exp(2j * np.pi * rng.random((height, width + 1))) / (1.0 + np.hypot(fx, fy) / 6.0) ** 1.8, s=(height, 2 * width))
    noise = noise[:, :width]  # half of its period: its two ends do not meet
    field = np.clip(noise / noise.std(), 0.0, 2.0) * 120.0
    latitude = np.abs(np.linspace(90, -90, height))[:, None]
    return np.where(latitude < 74, field, 0.0).astype(np.uint8)


class TileableClouds(unittest.TestCase):
    def test_no_empty_band_and_no_cut(self):
        source = _map()
        tile = tileable_clouds.tileable(source)
        self.assertEqual((tile.shape, tile.dtype), (source.shape, source.dtype))
        bands = lambda clouds: clouds.reshape(16, -1).mean(1)
        self.assertLess(bands(source).min(), 1.0)
        self.assertGreater(bands(tile).min(), 0.5 * bands(source)[4:12].min())
        f, g = tile.astype(int), source.astype(int)
        inside = np.abs(np.diff(f, axis=1)).mean()
        self.assertGreater(np.abs(g[:, 0] - g[:, -1]).mean(), 3.0 * inside)
        self.assertLess(np.abs(f[:, 0] - f[:, -1]).mean(), 1.5 * inside)
        self.assertLess(np.abs(f[0] - f[-1]).mean(), 1.5 * np.abs(np.diff(f, axis=0)).mean())

    def test_the_kept_rows_are_the_map_itself(self):
        source = _map()
        tile = tileable_clouds.tileable(source)
        self.assertTrue((tile[180:320, 100:-100] == source[180:320, 100:-100]).all())

    def test_the_cheapest_path_goes_round_a_cloud(self):
        cost = np.ones((40, 60))
        cost[:30, 20:40] = 100.0
        path = tileable_clouds._closed_path(cost)
        self.assertTrue((path[20:40] >= 30).all())
        self.assertLessEqual(abs(int(path[0]) - int(path[-1])), 2)


if __name__ == "__main__":
    unittest.main()

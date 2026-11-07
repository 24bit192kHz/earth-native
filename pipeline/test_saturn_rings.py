"""Tests for the Saturn ring bake (saturn_rings.py), on a synthetic profile."""
import unittest

import numpy as np

import saturn_rings


class RingStrip(unittest.TestCase):
    def setUp(self):
        radius = np.arange(72_000.0, 142_501.0, 10.0)
        tau = np.full_like(radius, 0.1)
        tau[(radius > 92_000) & (radius < 117_580)] = 99.0       # B ring, saturated
        tau[(radius > 117_580) & (radius < 122_170)] = 0.05      # Cassini Division
        tau[(radius > 122_170) & (radius < 136_775)] = 0.5       # A ring
        tau[(radius > 133_423) & (radius < 133_745)] = 0.0       # Encke Gap
        self.r, self.tau, self.rgb, self.alpha = saturn_rings.strip(*saturn_rings.profile_from_rows(radius, tau))

    def at(self, km):
        return int(np.argmin(abs(self.r - km)))

    def test_opacity_follows_the_occultation(self):
        self.assertEqual(self.alpha.shape, (1, saturn_rings.WIDTH))
        self.assertGreater(self.alpha[0, self.at(105_000)], 250, "the saturated B ring is opaque")
        self.assertLess(self.alpha[0, self.at(119_900)], 20, "the Cassini Division is nearly clear")
        self.assertLess(self.alpha[0, self.at(133_590)], self.alpha[0, self.at(128_000)] / 4, "the Encke Gap")
        self.assertAlmostEqual(self.alpha[0, self.at(128_000)] / 255, 1 - np.exp(-0.5), delta=0.02)

    def test_particles_are_brighter_in_the_main_rings(self):
        b_ring = self.rgb[0, self.at(105_000)].astype(int).sum()
        c_ring = self.rgb[0, self.at(84_000)].astype(int).sum()
        self.assertGreater(b_ring, c_ring + 60)


if __name__ == "__main__":
    unittest.main()

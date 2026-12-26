"""Planet maps from Hubble's reflectance: the limb law undone and done again,
gaps filled only from what was seen, moons removed."""
import sys
import unittest
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import planet_kit  # noqa: E402


def fits(pixels):
    """A minimal FITS file of a float image."""
    cards = [f"{'SIMPLE':8}= {'T':>20}", f"{'BITPIX':8}= {-32:>20}", f"{'NAXIS':8}= {2:>20}",
             f"{'NAXIS1':8}= {pixels.shape[1]:>20}", f"{'NAXIS2':8}= {pixels.shape[0]:>20}", "END"]
    header = "".join(card.ljust(80) for card in cards)
    return header.ljust(-(-len(header) // 2880) * 2880).encode("ascii") + pixels.astype(">f4").tobytes()


class PlanetKit(unittest.TestCase):
    def test_a_fits_image_is_read(self):
        import tempfile
        pixels = np.arange(12, dtype=np.float32).reshape(3, 4)
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "map.fits"
            path.write_bytes(fits(pixels))
            self.assertTrue(np.array_equal(planet_kit.read_fits(path), pixels))

    def test_the_limb_law_is_the_shaders(self):
        # Minnaert's own away from the limb; one tint beyond it.
        self.assertAlmostEqual(planet_kit.limb_law(0.7, 0.8, 0.9, 0.8), 0.9 ** 0.7 * 0.8 ** -0.3)
        ratio = lambda mu: planet_kit.limb_law(0.7, 0.8, mu, mu) / planet_kit.limb_law(0.8, 0.8, mu, mu)
        self.assertAlmostEqual(ratio(0.1), ratio(0.4))
        self.assertGreater(ratio(0.4), ratio(0.9))
        shader = (Path(__file__).resolve().parent.parent / "shaders/bodies.glsl").read_text()
        self.assertIn("max(mu0, 0.4) * max(mu, 0.4)", shader)

    def test_the_limb_strengths_are_the_renderers(self):
        source = (Path(__file__).resolve().parent.parent / "src/body.rs").read_text()
        for planet, (limb, *_) in planet_kit.PLANETS.items():
            self.assertIn(", ".join(f"{k:.2f}" for k in limb), source, planet)

    def test_gaps_take_the_older_epoch_scaled_then_the_nearest_row(self):
        rows = 10
        new = np.full((rows, 3), 2.0)
        new[4:6] = np.nan
        new[8:] = np.nan
        old = np.full((rows, 3), 1.0)
        old[5] = 1.5
        old[8:] = np.nan
        out = planet_kit.filled(new, old)
        self.assertTrue(np.allclose(out[4], 2.0) and np.allclose(out[5], 3.0))
        self.assertTrue(np.allclose(out[8:], 2.0))

    def test_a_moon_is_not_weather(self):
        rgb = np.full((60, 360, 3), 0.5)
        rgb[30, 100:104] = 1.5                 # a moon
        rgb[20, 200:204] = 0.53                # a cloud
        profile = np.full((60, 3), 0.5)
        found = planet_kit.structure(rgb, profile)
        self.assertLess(np.abs(found[30, 100:104]).max(), 0.01)
        self.assertGreater(found[20, 201], 0.03)


if __name__ == "__main__":
    unittest.main()

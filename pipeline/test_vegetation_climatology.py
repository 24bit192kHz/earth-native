"""Tests for the monthly greenness builder (vegetation_climatology.py)."""
import unittest

import numpy as np

import vegetation_climatology as vc

COLORMAP = """<ColorMaps><ColorMap><Entries>
<ColorMapEntry rgb="0,26,105" transparent="true" sourceValue="[-3000,-2000)" value="[-0.3,-0.2)" nodata="true" ref="0"/>
<ColorMapEntry rgb="225,225,225" transparent="true" sourceValue="[-2000,-999)" value="[-0.2000,-0.0999)" ref="1"/>
<ColorMapEntry rgb="200,180,120" transparent="false" sourceValue="[1000,2000)" value="[0.1,0.2)" ref="2"/>
<ColorMapEntry rgb="67,141,0" transparent="false" sourceValue="[5000,7000)" value="[0.5,0.7)" ref="3"/>
</Entries></ColorMap></ColorMaps>"""


class VegetationClimatology(unittest.TestCase):
    def test_colours_decode_to_the_middle_of_their_range(self):
        table = vc.colormap_table(COLORMAP)
        self.assertAlmostEqual(float(table[(200 << 16) | (180 << 8) | 120]), 0.15, places=6)
        self.assertAlmostEqual(float(table[(67 << 16) | (141 << 8) | 0]), 0.6, places=6)
        self.assertTrue(np.isnan(table[(0 << 16) | (26 << 8) | 105]))        # no-data colour
        self.assertTrue(np.isnan(table[(225 << 16) | (225 << 8) | 225]))     # transparent colour
        self.assertTrue(np.isnan(table[0]))                                  # a colour the map lacks
        self.assertEqual(int(np.isfinite(table).sum()), 2)

    def test_a_frame_decodes_and_transparent_pixels_are_no_data(self):
        table = vc.colormap_table(COLORMAP)
        rgba = np.array([[[67, 141, 0, 255], [67, 141, 0, 0], [200, 180, 120, 255], [1, 2, 3, 255]]], np.uint8)
        value = vc.decode(rgba, table)
        self.assertAlmostEqual(float(value[0, 0]), 0.6, places=6)
        self.assertTrue(np.isnan(value[0, 1]))
        self.assertAlmostEqual(float(value[0, 2]), 0.15, places=6)
        self.assertTrue(np.isnan(value[0, 3]))

    def test_unmeasured_months_take_the_nearest_measured_one(self):
        months = np.full((12, 1, 3), np.nan, np.float32)
        months[5, 0, 0] = 0.8                      # only June measured: every month takes it
        months[3, 0, 1], months[9, 0, 1] = 0.2, 0.6   # April and October
        filled = vc.fill_months(months)
        np.testing.assert_allclose(filled[:, 0, 0], 0.8)
        self.assertAlmostEqual(float(filled[4, 0, 1]), 0.2)     # May: April is nearer
        self.assertAlmostEqual(float(filled[8, 0, 1]), 0.6)     # September: October is nearer
        self.assertAlmostEqual(float(filled[0, 0, 1]), 0.6)     # January: October (3 back) before April (3 on)
        self.assertTrue(np.isnan(filled[:, 0, 2]).all())        # never measured: stays empty
        self.assertTrue(np.isnan(months[0, 0, 0]))              # the input is not modified

    def test_bytes_keep_zero_for_no_data(self):
        months = np.array([[[np.nan, 0.0, 0.5, 1.0, -0.1, 1.7]]], np.float32)
        self.assertEqual(vc.encode(months)[0, 0].tolist(), [0, 1, 128, 255, 1, 255])
        self.assertEqual(vc.encode(months).dtype, np.uint8)


if __name__ == "__main__":
    unittest.main()

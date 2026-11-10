"""Ephemeris kit: element round trip, orbit frames and the binary layout
src/ephemeris.rs reads."""
import math
import struct
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ephemeris_kit as kit  # noqa: E402


def test_equinoctial_round_trip_prograde_and_retrograde():
    mu = 3.79e7
    for r, v in [([1.5e5, 2.0e4, 1.0e3], [-1.0, 14.0, 0.3]), ([-3.0e5, 1.0e5, 2.0e5], [2.0, 3.0, -9.0])]:
        r, v = np.array(r), np.array(v)
        pole = np.cross(r, v)
        frame = kit.orbit_frame(pole)
        elements = kit.equinoctial(frame @ r, frame @ v, mu)
        back = frame.T @ kit.position(*elements)
        assert np.linalg.norm(back - r) < 1e-6 * np.linalg.norm(r)
        # In its own frame an orbit is near-equatorial and prograde.
        assert abs(elements[3]) < 1e-9 and abs(elements[4]) < 1e-9


def test_orbit_frame_is_orthonormal_with_z_the_pole():
    for pole in ([0.1, 0.2, 1.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0]):
        m = kit.orbit_frame(pole)
        assert np.allclose(m @ m.T, np.eye(3), atol=1e-12)
        assert np.allclose(m[2], np.array(pole) / np.linalg.norm(pole))


def test_interpolation_follows_a_circular_orbit():
    mu, a = 4.0e7, 1.0e5
    n = math.sqrt(mu / a**3) * 86400.0
    rows = [(a, 0.0, 0.0, 0.0, 0.0, math.remainder(n * 0.25 * i, 2 * math.pi)) for i in range(9)]
    entry = (601, 699, mu, 2460000.5, 0.25, rows, [0.0, 0.0, 1.0])
    for t in (0.0, 0.1, 0.9, 1.7):
        p = kit.interpolate(entry, 2460000.5 + t)
        assert abs(math.atan2(p[1], p[0]) - math.remainder(n * t, 2 * math.pi)) < 1e-8


def test_pack_layout_matches_the_reader():
    rows = [(1.0e5, 0.01, 0.02, 0.0, 0.0, 0.5), (1.0e5, 0.01, 0.02, 0.0, 0.0, 0.7)]
    blob = kit.pack([(601, 699, 4.0e7, 2460000.5, 0.25, rows, [0.0, 0.0, 1.0])])
    magic, count, _ = struct.unpack_from("<8sII", blob, 0)
    assert magic == b"ENEPHEM2" and count == 1
    naif, centre, mu, jd0, step, n, _, offset, px, py, pz, _ = struct.unpack_from("<iidddIIQdddd", blob, 16)
    assert (naif, centre, n, offset) == (601, 699, 2, 16 + 80)
    assert len(blob) == 16 + 80 + 2 * 32
    a, h, k, p, q, _, lam = struct.unpack_from("<ffffffd", blob, offset + 32)
    assert lam == 0.7 and abs(a - 1.0e5) < 1.0


def test_step_policy():
    assert kit.step_for(401, 0.3187) == 0.25      # Phobos (fly-to)
    assert kit.step_for(616, 0.6159) == 0.25      # a ring moon under a day
    assert kit.step_for(703, 8.71) == 1.0         # Titania
    assert kit.step_for(606, 15.95) == 4.0        # Titan
    assert kit.step_for(9999, 700.0) == 32.0      # an irregular moon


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

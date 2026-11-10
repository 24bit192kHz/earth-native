"""The asset builders' downloads: a size limit, a deadline and no partial
file left behind."""
import io
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import body_maps  # noqa: E402
import gazetteer  # noqa: E402


class FetchBounds(unittest.TestCase):
    def test_gazetteer_refuses_an_oversized_file(self):
        with tempfile.TemporaryDirectory() as directory, \
                patch("gazetteer.urlopen", return_value=io.BytesIO(b"x" * 100)), \
                patch("gazetteer.FETCH_LIMIT", 50):
            with self.assertRaises(ValueError):
                gazetteer.fetch(Path(directory), "countryInfo.txt")
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_gazetteer_writes_the_whole_file(self):
        with tempfile.TemporaryDirectory() as directory, \
                patch("gazetteer.urlopen", return_value=io.BytesIO(b"x" * 100)), \
                patch("gazetteer.FETCH_LIMIT", 1000):
            path = gazetteer.fetch(Path(directory), "countryInfo.txt")
            self.assertEqual(path.read_bytes(), b"x" * 100)
            self.assertFalse(any(p.suffix == ".tmp" for p in Path(directory).iterdir()))

    def test_body_maps_refuses_an_oversized_file(self):
        with tempfile.TemporaryDirectory() as directory, \
                patch("body_maps.urllib.request.urlopen", return_value=io.BytesIO(b"x" * 3_000_000)):
            with self.assertRaises(ValueError):
                body_maps.fetch("https://test.invalid/a.tif", Path(directory) / "a.tif", limit=2_000_000)
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_body_maps_stops_at_its_deadline(self):
        clock = [0.0]

        def tick():
            clock[0] += 100
            return clock[0]

        with tempfile.TemporaryDirectory() as directory, \
                patch("body_maps.urllib.request.urlopen", return_value=io.BytesIO(b"x" * 3_000_000)), \
                patch("body_maps.time.monotonic", side_effect=tick):
            with self.assertRaises(TimeoutError):
                body_maps.fetch("https://test.invalid/a.tif", Path(directory) / "a.tif", deadline_seconds=150)
            self.assertEqual(list(Path(directory).iterdir()), [])


if __name__ == "__main__":
    unittest.main()

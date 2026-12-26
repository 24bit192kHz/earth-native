"""The named places of the other worlds: the Gazetteer's tables as read, and the list that ships."""

import struct
import unittest
from pathlib import Path

import landmarks

LISTED = Path(__file__).parent.parent / "assets" / "landmarks.tsv"


def dbf(fields, rows):
    """A dBASE table of character fields, as the Gazetteer's shapefiles carry."""
    width = 1 + sum(size for _, size in fields)
    header = 32 + 32 * len(fields) + 1
    out = bytearray(struct.pack("<4BIHH20x", 3, 0, 0, 0, len(rows), header, width))
    for name, size in fields:
        out += name.encode().ljust(11, b"\0") + b"C" + bytes(4) + bytes([size]) + bytes(15)
    out += b"\r"
    for deleted, values in rows:
        out += b"*" if deleted else b" "
        for (_, size), value in zip(fields, values):
            out += value.encode()[:size].ljust(size)
    return bytes(out)


class Landmarks(unittest.TestCase):
    fields = [("name", 20), ("type", 30), ("approval", 20), ("center_lat", 12), ("center_lon", 12), ("diameter", 12)]

    def rows(self, *rows):
        return list(landmarks.dbf_rows(dbf(self.fields, rows)))

    def test_a_table_is_read_and_its_deleted_rows_are_not(self):
        rows = self.rows((False, ("Pele", "Eruptive center", "Adopted by IAU", "-18.7", "255.3", "0")),
                         (True, ("Gone", "Mons, montes", "Adopted by IAU", "1", "2", "3")))
        self.assertEqual([row["name"] for row in rows], ["Pele"])

    def test_what_counts_as_a_place(self):
        rows = self.rows((False, ("Tycho", "Crater, craters", "Adopted by IAU", "-43.3", "348.78", "85")),
                         (False, ("Tycho A", "Satellite Feature", "Adopted by IAU", "-40", "348", "31")),
                         (False, ("Once", "Crater, craters", "Dropped", "0", "0", "1")),
                         (False, ("Mare Imbrium", "Mare, maria", "Adopted by IAU", "34.7", "345.1", "1146")))
        places = list(landmarks.places_of("moon", rows))
        self.assertEqual([place[0] for place in places], ["Tycho", "Mare Imbrium"])
        self.assertAlmostEqual(places[0][3], -11.22)
        self.assertEqual(places[1][1], "lava sea")
        self.assertEqual(list(landmarks.places_of("titan", rows))[1][1], "sea")

    def test_the_list_that_ships(self):
        lines = LISTED.read_text(encoding="utf-8").splitlines()
        self.assertEqual(lines[0].split("\t"), ["body", "name", "kind", "lat", "lon", "size_km", "rank"])
        ranked = {}
        for line in lines[1:]:
            body, name, _, lat, lon, size, rank = line.split("\t")
            self.assertLessEqual(abs(float(lat)), 90.0, line)
            self.assertTrue(lon == "*" or -180.0 <= float(lon) <= 180.0, line)
            self.assertGreaterEqual(float(size), 0.0, line)
            if rank != "0":
                ranked.setdefault(body, {})[int(rank)] = name
        for body, places in landmarks.KNOWN.items():
            self.assertEqual(ranked.get(body), dict(enumerate(places, 1)), body)


if __name__ == "__main__":
    unittest.main()

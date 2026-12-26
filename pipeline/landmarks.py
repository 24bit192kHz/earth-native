#!/usr/bin/env python3
"""Named places of the other worlds, for search and for "what is here".

Reads the center-point shapefiles of the Gazetteer of Planetary Nomenclature
(IAU Working Group for Planetary System Nomenclature, kept by the USGS
Astrogeology Science Center) and writes assets/landmarks.tsv, which is
compiled into the program:

    body  name  kind  lat  lon  size_km  rank

lat is planetocentric, lon east from -180 to 180, or * for a cloud belt, which
runs all the way round (its size is then its width). rank orders the
best-known places of a world (1 first); 0 is every other.

The files: BODY_nomenclature_center_pts.zip for each body from
https://asc-planetarynames-data.s3.us-west-2.amazonaws.com/ (USGS), in one
directory:

    python -I pipeline/landmarks.py DIRECTORY assets/landmarks.tsv
"""

import struct
import sys
import zipfile
from pathlib import Path

# The Gazetteer's descriptor terms, in the words of a caption.
KINDS = {
    "Albedo Feature": "marking", "Arcus": "arc", "Astronaut-named features": "landing-site feature", "Catena": "crater chain",
    "Cavus": "hollow", "Chaos": "broken terrain", "Chasma": "canyon", "Collis": "hills", "Collum": "neck", "Corona": "corona",
    "Crater": "crater", "Dorsum": "ridge", "Eruptive center": "volcano", "Facula": "bright spot", "Farrum": "pancake dome",
    "Flexus": "curved ridge", "Fluctus": "lava flow", "Flumen": "river", "Fossa": "trough", "Fretum": "strait", "Insula": "island",
    "Labes": "landslide", "Labyrinthus": "maze of valleys", "Lacuna": "dry lake", "Lacus": "lake", "Large ringed feature": "ringed basin",
    "Linea": "line", "Lingula": "tongue of high ground", "Lobus": "lobe", "Macula": "dark spot", "Mare": "sea", "Mensa": "mesa",
    "Mons": "mountain", "Oceanus": "ocean", "Palus": "marsh", "Patera": "volcanic crater", "Planitia": "plain", "Planum": "plateau",
    "Plume": "plume", "Promontorium": "cape", "Regio": "region", "Rima": "rille", "Rupes": "cliff", "Saxum": "boulder", "Scopulus": "scarp",
    "Serpens": "winding ridge", "Sinus": "bay", "Statio": "landing site", "Sulcus": "grooves", "Terra": "highland", "Tessera": "folded terrain",
    "Tholus": "dome", "Unda": "dunes", "Vallis": "valley", "Vastitas": "lowland", "Virga": "streak",
}
# (On the Moon the seas, bays, lakes and marshes are lava plains.)
LUNAR = {"Mare": "lava sea", "Oceanus": "lava ocean", "Sinus": "lava bay", "Lacus": "lava lake", "Palus": "lava marsh"}

# The best-known places of each world, in the order a list shows them. The
# giants have no surface to name: their storms, belts and poles are where
# they are on the installed maps (body_maps.py).
KNOWN = {
    "moon": ["Tycho", "Copernicus", "Mare Tranquillitatis", "Mare Imbrium", "Mare Orientale", "Aristarchus", "Plato", "Apollo 11",
             "Apollo 17", "Mare Crisium", "Clavius", "Tsiolkovskiy", "Montes Apenninus", "Mare Serenitatis", "Shackleton", "Hertzsprung"],
    "mercury": ["Caloris Planitia", "Rembrandt", "Raditladi", "Kuiper", "Rachmaninoff", "Beethoven", "Debussy", "Hokusai", "Borealis Planitia"],
    "venus": ["Maxwell Montes", "Aphrodite Terra", "Ishtar Terra", "Maat Mons", "Venera 13", "Baltis Vallis", "Artemis Corona", "Mead", "Alpha Regio"],
    "mars": ["Olympus Mons", "Valles Marineris", "Gale", "Jezero", "Hellas Planitia", "Arsia Mons", "Pavonis Mons", "Ascraeus Mons", "Argyre Planitia",
             "Syrtis Major", "Elysium Mons", "Noctis Labyrinthus", "Planum Boreum", "Planum Australe", "Curiosity", "Perseverance"],
    "jupiter": ["Great Red Spot", "Wake of the Great Red Spot", "String of Pearls", "North Equatorial Belt", "Equatorial Zone", "South Equatorial Belt", "North Pole", "South Pole"],
    "saturn": ["Equatorial Zone", "North Pole", "South Pole"],
    "uranus": ["North Pole", "Equator", "South Pole"],
    "neptune": ["Equator", "North Pole", "South Pole"],
    "phobos": ["Stickney", "Kepler Dorsum", "Limtoc"],
    "deimos": ["Voltaire", "Swift"],
    "ceres": ["Occator", "Ahuna Mons", "Cerealia Facula", "Kerwan", "Yalode", "Urvara", "Dantu"],
    "vesta": ["Rheasilvia", "Veneneia", "Divalia Fossae", "Marcia", "Aricia Tholus"],
    "io": ["Pele", "Loki Patera", "Prometheus", "Boösaule Montes", "Tvashtar Paterae", "Pillan Patera", "Amirani", "Ra Patera"],
    "europa": ["Conamara Chaos", "Pwyll", "Thera Macula", "Thrace Macula", "Cadmus Linea", "Minos Linea", "Tyre", "Rhadamanthys Linea"],
    "ganymede": ["Galileo Regio", "Osiris", "Tros", "Uruk Sulcus", "Memphis Facula", "Marius Regio", "Nicholson Regio"],
    "callisto": ["Valhalla", "Asgard", "Gipul Catena", "Lofn", "Doh"],
    "mimas": ["Herschel", "Arthur", "Ossa Chasma"],
    "enceladus": ["Damascus Sulcus", "Baghdad Sulcus", "Cairo Sulcus", "Alexandria Sulcus", "Samarkand Sulci", "Diyar Planitia"],
    "tethys": ["Odysseus", "Ithaca Chasma", "Penelope", "Melanthius"],
    "dione": ["Evander", "Eurotas Chasmata", "Padua Chasmata", "Aeneas", "Dido"],
    "rhea": ["Tirawa", "Inktomi", "Mamaldi", "Yamsi Chasmata"],
    "titan": ["Kraken Mare", "Ligeia Mare", "Xanadu", "Huygens", "Selk", "Ontario Lacus", "Shangri-La", "Punga Mare", "Doom Mons", "Menrva"],
    "iapetus": ["Cassini Regio", "Turgis", "Toledo Montes", "Engelier", "Roncevaux Terra", "Falsaron"],
    "miranda": ["Verona Rupes", "Inverness Corona", "Arden Corona", "Elsinore Corona"],
    "ariel": ["Kachina Chasmata", "Yangoor", "Korrigan Chasma"],
    "umbriel": ["Wunda", "Vuver", "Skynd"],
    "titania": ["Gertrude", "Messina Chasmata", "Rousillon Rupes", "Ursula"],
    "oberon": ["Hamlet", "Mommur Chasma", "Othello", "Macbeth"],
    "triton": ["Bubembe Regio", "Leviathan Patera", "Ruach Planitia", "Slidr Sulci", "Cipango Planum", "Hili", "Mahilani"],
    "pluto": ["Sputnik Planitia", "Tombaugh Regio", "Tenzing Montes", "Hillary Montes", "Wright Mons", "Belton Regio", "Burney", "Tartarus Dorsa"],
    "charon": ["Mandjet Chasma", "Dorothy", "Kubrick Mons", "Caleuche Chasma", "Argo Chasma"],
}

# Places the Gazetteer does not have: landing sites (NASA, ESA and Lunar
# Reconnaissance Orbiter positions) and the giants' weather.
OWN = {
    "moon": [("Apollo 11", "landing site", 0.674, 23.473, 0), ("Apollo 12", "landing site", -3.012, -23.422, 0),
             ("Apollo 14", "landing site", -3.646, -17.471, 0), ("Apollo 15", "landing site", 26.132, 3.634, 0),
             ("Apollo 16", "landing site", -8.973, 15.500, 0), ("Apollo 17", "landing site", 20.191, 30.772, 0)],
    "mars": [("Viking 1", "landing site", 22.27, -47.95, 0), ("Viking 2", "landing site", 47.64, 134.29, 0), ("Pathfinder", "landing site", 19.10, -33.25, 0),
             ("Spirit", "landing site", -14.57, 175.47, 0), ("Opportunity", "landing site", -1.95, -5.53, 0), ("Phoenix", "landing site", 68.22, -125.75, 0),
             ("Curiosity", "landing site", -4.59, 137.44, 0), ("InSight", "landing site", 4.50, 135.62, 0), ("Perseverance", "landing site", 18.44, 77.45, 0),
             ("Zhurong", "landing site", 25.07, 109.93, 0)],
    "venus": [("Venera 13", "landing site", -7.55, -56.31, 0)],
    "titan": [("Huygens", "landing site", -10.26, 167.66, 0)],
    "jupiter": [("Great Red Spot", "storm", -20.0, 126.0, 16000), ("Wake of the Great Red Spot", "turbulent clouds", -15.0, 98.0, 30000),
                ("String of Pearls", "white storms", -36.5, 98.0, 5000),
                ("North Pole", "polar storms", 88.0, 0.0, 30000), ("South Pole", "polar storms", -88.0, 0.0, 30000),
                ("North Temperate Belt", "cloud belt", 27.0, None, 8000), ("North Tropical Zone", "cloud belt", 21.0, None, 7000),
                ("North Equatorial Belt", "cloud belt", 12.0, None, 13000), ("Equatorial Zone", "cloud belt", 0.0, None, 17000),
                ("South Equatorial Belt", "cloud belt", -13.0, None, 15000), ("South Tropical Zone", "cloud belt", -25.0, None, 9000),
                ("South Temperate Belt", "cloud belt", -33.0, None, 9000)],
    "saturn": [("Equatorial Zone", "cloud belt", 0.0, None, 24000), ("North Pole", "pole", 88.0, 0.0, 25000), ("South Pole", "pole", -88.0, 0.0, 25000)],
    "uranus": [("Equator", "cloud belt", 0.0, None, 9000), ("North Pole", "pole", 88.0, 0.0, 15000), ("South Pole", "pole", -88.0, 0.0, 15000)],
    "neptune": [("Equator", "cloud belt", 0.0, None, 9000), ("North Pole", "pole", 88.0, 0.0, 15000), ("South Pole", "pole", -88.0, 0.0, 15000)],
}


def dbf_rows(data):
    """The records of a dBASE table, as dictionaries of stripped strings."""
    count, header, width = struct.unpack("<IHH", data[4:12])
    fields, at = [], 32
    while data[at] != 0x0D:
        fields.append((data[at:at + 11].split(b"\0")[0].decode("ascii"), data[at + 16]))
        at += 32
    for index in range(count):
        record = data[header + index * width:header + (index + 1) * width]
        if len(record) < width or record[:1] == b"*":
            continue
        row, start = {}, 1
        for name, size in fields:
            row[name] = record[start:start + size].decode("utf-8", "replace").strip()
            start += size
        yield row


def places_of(body, rows):
    """(name, kind, lat, lon, size) of the features worth a name in a list."""
    for row in rows:
        term = row["type"].split(",")[0]
        # Lettered craters ("Tycho A") are 7000 of the Moon's 9000 names.
        if term == "Satellite Feature" or row.get("approval") != "Adopted by IAU":
            continue
        kind = (LUNAR.get(term) if body == "moon" else None) or KINDS.get(term, term.lower())
        lat, lon = float(row["center_lat"]), (float(row["center_lon"]) + 180.0) % 360.0 - 180.0
        yield row["name"], kind, lat, lon, float(row["diameter"] or 0.0)


def table(directory):
    lines, worlds = [], {}
    for path in sorted(Path(directory).glob("*_nomenclature_center_pts.zip")):
        body = path.name.split("_")[0].lower()
        with zipfile.ZipFile(path) as archive:
            member = next(name for name in archive.namelist() if name.lower().endswith(".dbf"))
            worlds[body] = list(places_of(body, dbf_rows(archive.read(member))))
    for body, places in OWN.items():
        worlds.setdefault(body, []).extend(places)
    # Only the worlds the program has (body.rs, assets/bodies.csv).
    listed = Path(__file__).parent.parent / "assets" / "bodies.csv"
    ours = {line.split(",")[2].lower() for line in listed.read_text().splitlines()[1:] if line.count(",") > 2}
    ours |= {"moon", "mercury", "venus", "mars", "jupiter", "saturn", "uranus", "neptune", "pluto"}
    for body in sorted(ours & set(worlds)):
        known = KNOWN.get(body, [])
        missing = set(known) - {place[0] for place in worlds[body]}
        if missing:
            print(f"{body}: no place is called {', '.join(sorted(missing))}", file=sys.stderr)
        for name, kind, lat, lon, size in sorted(worlds[body], key=lambda place: (-place[4], place[0])):
            rank = known.index(name) + 1 if name in known else 0
            lines.append(f"{body}\t{name}\t{kind}\t{lat:.3f}\t{'*' if lon is None else f'{lon:.3f}'}\t{size:.4g}\t{rank}")
    return lines


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    lines = table(sys.argv[1])
    Path(sys.argv[2]).write_text("body\tname\tkind\tlat\tlon\tsize_km\trank\n" + "\n".join(lines) + "\n", encoding="utf-8")
    print(f"{len(lines)} places")


if __name__ == "__main__":
    main()

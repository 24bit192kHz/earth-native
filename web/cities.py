#!/usr/bin/env python3
"""Write web/page/cities.js: where the clock's time zones and Saudi towns are.

    web/cities.py CFO_REPORT_JSON [ZONEINFO_DIR]

The towns are those of the National Center for Meteorology
(https://www.ncm.gov.sa/api/meteo/cfo-report); the zones are the tz
database's (public domain).
"""
import json
from pathlib import Path
import re
import sys


def degrees(text):
    """+2438 or +0353133 as degrees."""
    sign, digits = -1 if text[0] == "-" else 1, text[1:]
    whole = 2 if len(digits) in (4, 6) else 3
    parts = [digits[:whole], digits[whole:whole + 2], digits[whole + 2:]]
    return round(sign * (int(parts[0]) + int(parts[1]) / 60 + int(parts[2] or 0) / 3600), 2)


def main():
    towns = json.loads(Path(sys.argv[1]).read_text())["data"]["jsonData"]
    info = Path(sys.argv[2] if len(sys.argv) > 2 else "/usr/share/zoneinfo")
    zones = {}
    for line in (info / "zone.tab").read_text().splitlines():
        if not line.startswith("#"):
            country, place, name = line.split("\t")[:3]
            zones[name] = [name, country, *map(degrees, re.findall(r"[+-]\d+", place))]
    links = [line.split()[1:3] for line in (info / "tzdata.zi").read_text().splitlines() if line.startswith("L ")]
    for target, name in links:
        if target in zones and name not in zones and "/" in name and not name.startswith(("Etc/", "SystemV/")):
            zones[name] = [name, *zones[target][1:]]
    lines = ["// Made by web/cities.py: where the time zones and the Saudi towns are.", "'use strict';", "",
             "/** The tz database's zones: name, country, latitude, longitude. */", "const ZONES = `"]
    lines += [" ".join(map(str, zone)) for _, zone in sorted(zones.items())]
    lines += ["`.trim().split('\\n').map(line => line.split(' '));", "",
              "/** The towns that Saudi Arabia's National Center for Meteorology reports on: its name for each in its addresses, the Arabic name, latitude, longitude. */",
              "const SAUDI_TOWNS = `"]
    lines += ["|".join([town["cityEn"].strip(), " ".join(town["cityAr"].replace("ـ", "").split()), f"{float(town['lat']):.3f}", f"{float(town['lon']):.3f}"]) for town in towns]
    lines += ["`.trim().split('\\n').map(line => line.split('|')).map(([en, ar, lat, lon]) => ({ en, ar, lat: +lat, lon: +lon }));", ""]
    (Path(__file__).resolve().parent / "page/cities.js").write_text("\n".join(lines))


if __name__ == "__main__":
    main()

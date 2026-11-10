#!/usr/bin/env python3
"""The renderer's gazetteer: place search, "what is under the camera" and
local time (src/places.rs reads it; layout in the control SPEC, section 3).

Built once from GeoNames (cities over 15 000 people, admin regions,
countries; CC BY 4.0) and Natural Earth 1:10m (countries, seas, lakes,
physical regions; public domain). Output, about 25 MB, in <data>/places/:

  places.tsv    name ascii alt kind lat lon pop cc country admin1 tz rank view_alt_km
  regions.u16   4096 x 2048 little-endian ids, equirectangular, row 0 = 90N,
                column 0 = 180W, pixel centres; 0 = unknown
  regions.tsv   id kind name cc (kind country, ocean, sea or lake)
  SOURCES.txt   sources, dates and licences

Usage: gazetteer.py [--raw DIR] [--out DIR]
  --raw holds the downloads (fetched there when missing; kept for rebuilds).
"""
import argparse
import io
import json
import math
import os
import sys
import time
import unicodedata
import zipfile
from datetime import date
from pathlib import Path
from urllib.request import Request, urlopen

import numpy as np
from PIL import Image, ImageDraw

GEONAMES = "https://download.geonames.org/export/dump/"
NATURAL_EARTH = "https://raw.githubusercontent.com/nvkelso/natural-earth-vector/master/geojson/"
DOWNLOADS = {
    "cities15000.zip": GEONAMES + "cities15000.zip",
    "admin1CodesASCII.txt": GEONAMES + "admin1CodesASCII.txt",
    "countryInfo.txt": GEONAMES + "countryInfo.txt",
    **{f"{name}.geojson": f"{NATURAL_EARTH}{name}.geojson" for name in (
        "ne_10m_admin_0_countries", "ne_10m_geography_marine_polys", "ne_10m_geography_regions_polys",
        "ne_10m_geography_regions_points", "ne_10m_lakes")},
}
USER_AGENT = "earth-native-gazetteer/1"
FETCH_LIMIT = 500_000_000   # the largest source is tens of megabytes
GRID_W, GRID_H = 4096, 2048
EARTH_KM = 6371.0


def fetch(raw: Path, name: str) -> Path:
    path = raw / name
    if path.exists():
        return path
    raw.mkdir(parents=True, exist_ok=True)
    for attempt in range(4):
        try:
            with urlopen(Request(DOWNLOADS[name], headers={"User-Agent": USER_AGENT}), timeout=120) as response:
                data = response.read(FETCH_LIMIT + 1)
                if len(data) > FETCH_LIMIT:
                    raise ValueError(f"{name} exceeds the download size limit")
            break
        except OSError as error:
            if attempt == 3:
                raise
            print(f"  retry {name}: {error}", file=sys.stderr, flush=True)
            time.sleep(3 + 5 * attempt)
    tmp = path.with_suffix(path.suffix + ".tmp")
    try:
        with open(tmp, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        tmp.replace(path)
    finally:
        tmp.unlink(missing_ok=True)
    return path


def ascii_fold(text: str) -> str:
    return "".join(c for c in unicodedata.normalize("NFKD", text) if not unicodedata.combining(c))


def clean(text) -> str:
    return " ".join(str(text or "").replace("\t", " ").replace("|", "/").split())


def script_of(name: str) -> str:
    for c in name:
        if c.isalpha():
            label = unicodedata.name(c, "")
            return "arabic" if label.startswith("ARABIC") else "latin" if "LATIN" in label else "other"
    return "latin"


def alt_names(primary: str, ascii_name: str, names, cap: int = 24) -> str:
    """Up to `cap` distinct other names: Arabic first, then plain
    ASCII spellings (English exonyms such as "Mecca"), then other scripts,
    then accented Latin, so the cap never drops what people type."""
    seen = {primary.casefold(), ascii_name.casefold()}
    buckets = {"arabic": [], "ascii": [], "other": [], "latin": []}
    for name in names:
        name = clean(name)
        if not name or name.casefold() in seen or len(name) > 60:
            continue
        seen.add(name.casefold())
        script = script_of(name)
        buckets["ascii" if script == "latin" and name.isascii() else script].append(name)
    ordered = buckets["arabic"][:8] + buckets["ascii"][:cap // 2] + buckets["other"] + buckets["latin"]
    return "|".join(ordered[:cap])


def number(props, key, default):
    """A numeric property; 0 is a value (scalerank 0 = most important)."""
    value = props.get(key)
    return default if value is None else float(value)


def proper(props, key, english) -> str:
    """The feature's own name, unless Natural Earth wrote it in capitals
    ("SAHARA"): then its English name, else the name in title case. (Its
    English names drop "North" and "Lake", so they are only a fallback.)"""
    name = clean(props.get(key))
    if name and not name.isupper():
        return name
    return clean(props.get(english)) or name.title()


def pixel(lon: float, lat: float):
    return ((lon + 180.0) / 360.0 * GRID_W, (90.0 - lat) / 180.0 * GRID_H)


def rings(geometry):
    """Outer rings of a (Multi)Polygon as lists of (lon, lat)."""
    if geometry is None:
        return []
    if geometry["type"] == "Polygon":
        return [geometry["coordinates"][0]]
    if geometry["type"] == "MultiPolygon":
        return [polygon[0] for polygon in geometry["coordinates"]]
    return []


def ring_area_centroid(ring):
    """Planar (lon/lat) shoelace area and centroid of one ring."""
    xs = np.array([p[0] for p in ring], np.float64)
    ys = np.array([p[1] for p in ring], np.float64)
    cross = xs[:-1] * ys[1:] - xs[1:] * ys[:-1]
    area = cross.sum() / 2.0
    if abs(area) < 1e-12:
        return 0.0, (float(xs.mean()), float(ys.mean()))
    cx = ((xs[:-1] + xs[1:]) * cross).sum() / (6.0 * area)
    cy = ((ys[:-1] + ys[1:]) * cross).sum() / (6.0 * area)
    return abs(area), (float(cx), float(cy))


def label_point(geometry):
    """Centroid of the largest ring (a camera target, not a cartographic label)."""
    best = None
    for ring in rings(geometry):
        if len(ring) < 4:
            continue
        area, centre = ring_area_centroid(ring)
        if best is None or area > best[0]:
            best = (area, centre)
    return best[1] if best else None


def geometry_area(geometry) -> float:
    return sum(ring_area_centroid(ring)[0] for ring in rings(geometry) if len(ring) >= 4)


def draw(canvas: ImageDraw.ImageDraw, geometry, value: int):
    for ring in rings(geometry):
        if len(ring) >= 3:
            canvas.polygon([pixel(lon, lat) for lon, lat in ring], fill=value)


def interior_point(mask: np.ndarray):
    """The pixel deepest inside a boolean mask (repeated 4-neighbour erosion),
    as (row, col), or None for an empty mask."""
    rows, cols = np.nonzero(mask)
    if rows.size == 0:
        return None
    r0, r1, c0, c1 = rows.min(), rows.max() + 1, cols.min(), cols.max() + 1
    m = mask[r0:r1, c0:c1].copy()
    while True:
        e = m.copy()
        e[1:] &= m[:-1]
        e[:-1] &= m[1:]
        e[:, 1:] &= m[:, :-1]
        e[:, :-1] &= m[:, 1:]
        e[0], e[-1], e[:, 0], e[:, -1] = False, False, False, False
        if not e.any():
            break
        m = e
    rr, cc = np.nonzero(m)
    i = len(rr) // 2
    return int(rr[i] + r0), int(cc[i] + c0)


def grid_latlon(row: int, col: int):
    return 90.0 - (row + 0.5) * 180.0 / GRID_H, -180.0 + (col + 0.5) * 360.0 / GRID_W


def pixel_area_km2():
    lat = np.radians(90.0 - (np.arange(GRID_H) + 0.5) * 180.0 / GRID_H)
    cell = (math.pi / GRID_H) * (2 * math.pi / GRID_W) * EARTH_KM ** 2
    return cell * np.cos(lat)


def view_alt_for_area(area_km2: float, low: float, high: float) -> float:
    # A 60-degree lens frames about its own altitude across.
    return float(np.clip(1.4 * math.sqrt(max(area_km2, 1.0)), low, high))


MARINE_KIND = {"ocean": "ocean", "sea": "sea", "generic": "sea", "gulf": "bay", "bay": "bay", "inlet": "bay",
               "fjord": "bay", "sound": "bay", "lagoon": "bay", "river": "bay", "strait": "strait",
               "channel": "strait", "reef": "region"}
PHYSICAL_KIND = {"desert": "desert", "range/mtn": "range", "island": "island", "island group": "island",
                 "lake": "lake", "pole": "region", "cape": "region", "pen/cape": "region", "waterfall": "region"}


def main():
    data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR",
                Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")) / "earth-native"))
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--raw", type=Path, default=Path.home() / ".cache/earth-native/gazetteer")
    parser.add_argument("--out", type=Path, default=data / "places")
    args = parser.parse_args()
    paths = {name: fetch(args.raw, name) for name in DOWNLOADS}
    geo = {name: json.loads(paths[name].read_text(encoding="utf-8")) for name in paths if name.endswith(".geojson")}

    # ---- countries (GeoNames names and populations, Natural Earth shapes)
    country_info = {}
    for line in paths["countryInfo.txt"].read_text(encoding="utf-8").splitlines():
        if line.startswith("#") or not line.strip():
            continue
        f = line.split("\t")
        country_info[f[0]] = {"name": f[4], "capital": f[5], "area": float(f[6] or 0), "pop": int(f[7] or 0)}
    admin1 = {}
    for line in paths["admin1CodesASCII.txt"].read_text(encoding="utf-8").splitlines():
        f = line.split("\t")
        if len(f) >= 3:
            admin1[f[0]] = (clean(f[1]), clean(f[2]))

    # ---- cities
    with zipfile.ZipFile(paths["cities15000.zip"]) as archive:
        text = archive.read("cities15000.txt").decode("utf-8")
    cities = []
    for line in text.splitlines():
        f = line.split("\t")
        if len(f) < 19:
            continue
        cities.append({"name": clean(f[1]), "ascii": clean(f[2]) or ascii_fold(clean(f[1])), "alt": f[3].split(","),
                       "lat": float(f[4]), "lon": float(f[5]), "code": f[7], "cc": f[8], "admin1": f[10],
                       "pop": int(f[14] or 0), "tz": f[17]})
    capital_tz = {}
    for c in sorted(cities, key=lambda c: c["pop"]):
        if c["code"] == "PPLC" or c["cc"] not in capital_tz:
            capital_tz[c["cc"]] = c["tz"]

    rows = []  # name ascii alt kind lat lon pop cc country admin1 tz rank view_alt_km

    def add(name, ascii_name, alt, kind, lat, lon, pop, cc, country, adm1, tz, rank, view_alt):
        name = clean(name)
        if not name or not (-90 <= lat <= 90) or not (-180 <= lon <= 180):
            return
        rows.append([name, clean(ascii_name) or ascii_fold(name), alt, kind, f"{lat:.4f}", f"{lon:.4f}", str(int(pop)),
                     cc, clean(country), clean(adm1), tz, f"{rank:.3f}", f"{view_alt:.0f}"])

    for c in cities:
        country = country_info.get(c["cc"], {}).get("name", "")
        region = admin1.get(f"{c['cc']}.{c['admin1']}", ("", ""))[0]
        kind = "capital" if c["code"] == "PPLC" else "city" if c["pop"] >= 100_000 else "town"
        rank = float(np.clip((math.log10(max(c["pop"], 1)) - 4.0) / 3.5, 0.0, 1.0)) * 0.85
        if kind == "capital":
            rank = min(1.0, rank + 0.15)
        # Big cities have many exonyms people type ("Mecca"): keep more.
        cap = 64 if rank >= 0.45 else 24
        add(c["name"], c["ascii"], alt_names(c["name"], c["ascii"], c["alt"], cap), kind, c["lat"], c["lon"], c["pop"],
            c["cc"], country, region, c["tz"], rank, 420)

    # ---- admin1 regions: their cities' population-weighted centre
    groups = {}
    for c in cities:
        groups.setdefault(f"{c['cc']}.{c['admin1']}", []).append(c)
    for code, (name, ascii_name) in admin1.items():
        members = groups.get(code)
        if not members:
            continue
        w = np.array([math.sqrt(max(m["pop"], 1)) for m in members])
        lat = float(np.average([m["lat"] for m in members], weights=w))
        lon = float(np.average([m["lon"] for m in members], weights=w))
        spread = math.sqrt(float(np.average([((m["lat"] - lat) * 111.0) ** 2
                                             + ((m["lon"] - lon) * 111.0 * math.cos(math.radians(lat))) ** 2
                                             for m in members], weights=w)))
        cc = code.split(".")[0]
        pop = sum(m["pop"] for m in members)
        rank = 0.25 + 0.35 * float(np.clip((math.log10(max(pop, 1)) - 5.0) / 3.0, 0.0, 1.0))
        tz = max(members, key=lambda m: m["pop"])["tz"]
        add(name, ascii_name, "", "admin1", lat, lon, pop, cc, country_info.get(cc, {}).get("name", ""), "", tz,
            rank, float(np.clip(3.0 * spread, 400, 2500)))

    # ---- the region grid: oceans and seas, then lakes, then countries on top
    grid = Image.new("I", (GRID_W, GRID_H), 0)
    canvas = ImageDraw.Draw(grid)
    regions = []  # (id, kind, name, cc)
    marine = [f for f in geo["ne_10m_geography_marine_polys.geojson"]["features"] if f["properties"].get("name")]
    marine.sort(key=lambda f: -geometry_area(f["geometry"]))
    region_of_feature = {}
    for f in marine:
        p = f["properties"]
        kind = MARINE_KIND.get((p.get("featurecla") or "").lower())
        if kind is None:
            continue
        rid = len(regions) + 1
        regions.append((rid, "ocean" if kind == "ocean" else "sea", proper(p, "name", "name_en"), ""))
        region_of_feature[id(f)] = rid
        draw(canvas, f["geometry"], rid)
    sea_ids = {rid for rid, kind, _, _ in regions}
    countries = [f for f in geo["ne_10m_admin_0_countries.geojson"]["features"]]
    countries.sort(key=lambda f: -geometry_area(f["geometry"]))
    country_rows = []
    for f in countries:
        p = f["properties"]
        cc = p.get("ISO_A2_EH") if p.get("ISO_A2_EH") not in (None, "-99") else p.get("ISO_A2")
        cc = "" if cc in (None, "-99") else cc
        rid = len(regions) + 1
        regions.append((rid, "country", clean(p.get("NAME")), cc))
        draw(canvas, f["geometry"], rid)
        country_rows.append((rid, f, cc))
    lakes = [f for f in geo["ne_10m_lakes.geojson"]["features"]
             if f["properties"].get("name") and number(f["properties"], "scalerank", 99) <= 5]
    lakes.sort(key=lambda f: -geometry_area(f["geometry"]))
    lake_rows = []
    for f in lakes:
        rid = len(regions) + 1
        regions.append((rid, "lake", proper(f["properties"], "name", "name_en"), ""))
        draw(canvas, f["geometry"], rid)
        lake_rows.append((rid, f))
    ids = np.asarray(grid, np.int64)
    if ids.max() >= 65535:
        raise SystemExit("more regions than a u16 holds")
    # Open ocean the marine polygons leave out: the nearest sea region's id.
    sea_lut = np.zeros(len(regions) + 1, bool)
    sea_lut[list(sea_ids)] = True
    for _ in range(400):
        unknown = ids == 0
        if not unknown.any():
            break
        grown = ids.copy()
        for shifted in (np.roll(ids, 1, 1), np.roll(ids, -1, 1), np.pad(ids[1:], ((0, 1), (0, 0))),
                        np.pad(ids[:-1], ((1, 0), (0, 0)))):
            take = unknown & (grown == 0) & sea_lut[shifted]
            grown[take] = shifted[take]
        if (grown == ids).all():
            break
        ids = grown
    area = pixel_area_km2()[:, None] * np.ones((1, GRID_W))
    pixels = {}
    flat = ids.ravel()
    order = np.argsort(flat, kind="stable")
    bounds = np.searchsorted(flat[order], np.arange(len(regions) + 2))
    for rid, *_ in regions:
        pixels[rid] = order[bounds[rid]:bounds[rid + 1]]

    def region_area(rid):
        return float(area.ravel()[pixels[rid]].sum())

    def region_label(rid):
        idx = pixels[rid]
        if idx.size == 0:
            return None
        mask = np.zeros(GRID_W * GRID_H, bool)
        mask[idx] = True
        point = interior_point(mask.reshape(GRID_H, GRID_W))
        return grid_latlon(*point) if point else None

    # ---- country rows
    for rid, f, cc in country_rows:
        p = f["properties"]
        info = country_info.get(cc, {})
        lat, lon = p.get("LABEL_Y"), p.get("LABEL_X")
        if lat is None or lon is None:
            point = region_label(rid)
            if point is None:
                continue
            lat, lon = point
        pop = int(info.get("pop") or p.get("POP_EST") or 0)
        km2 = info.get("area") or region_area(rid)
        names = [p.get(k) for k in ("NAME_LONG", "FORMAL_EN", "NAME_ALT", "ADMIN", "NAME_AR", "NAME_FR", "NAME_ES",
                                    "NAME_DE", "NAME_RU", "NAME_ZH", "NAME_JA", "NAME_HI", "NAME_FA", "NAME_TR",
                                    "NAME_UR", "NAME_PT", "NAME_IT", "NAME_KO", "NAME_HE", "ABBREV")]
        name = clean(info.get("name") or p.get("NAME"))
        rank = 0.6 + 0.4 * float(np.clip((math.log10(max(pop, 1)) - 5.0) / 4.0, 0.0, 1.0))
        add(name, ascii_fold(name), alt_names(name, ascii_fold(name), names + [p.get("NAME")]), "country",
            float(lat), float(lon), pop, cc, name, "", capital_tz.get(cc, ""), rank, view_alt_for_area(km2, 500, 9000))

    # ---- seas, oceans, lakes (label inside the drawn region, else the centroid)
    for f in marine:
        rid = region_of_feature.get(id(f))
        if rid is None:
            continue
        p = f["properties"]
        kind = MARINE_KIND[(p.get("featurecla") or "").lower()]
        point = region_label(rid)
        if point is None:
            centre = label_point(f["geometry"])
            if centre is None:
                continue
            point = (centre[1], centre[0])
        lat, lon = point
        names = [p.get(k) for k in p if k.startswith("name_")] + [p.get("namealt")]
        scalerank = number(p, "scalerank", 6)
        rank = float(np.clip(0.95 - 0.08 * scalerank, 0.1, 0.95))
        view = 6000.0 if kind == "ocean" else view_alt_for_area(region_area(rid), 600, 5000)
        name = proper(p, "name", "name_en")
        add(name, ascii_fold(name), alt_names(name, ascii_fold(name), names + [p.get("name")]),
            kind, lat, lon, 0, "", "", "", "", rank, view)
    for rid, f in lake_rows:
        p = f["properties"]
        point = region_label(rid)
        if point is None:
            centre = label_point(f["geometry"])
            if centre is None:
                continue
            point = (centre[1], centre[0])
        names = [p.get(k) for k in p if k.startswith("name_")] + [p.get("name_alt")]
        rank = float(np.clip(0.8 - 0.1 * number(p, "scalerank", 5), 0.1, 0.8))
        name = proper(p, "name", "name_en")
        add(name, ascii_fold(name), alt_names(name, ascii_fold(name), names + [p.get("name")]),
            "lake", point[0], point[1], 0, "", "", "", "", rank, view_alt_for_area(region_area(rid), 400, 2500))

    # ---- physical regions and points
    for f in geo["ne_10m_geography_regions_polys.geojson"]["features"]:
        p = f["properties"]
        kind = PHYSICAL_KIND.get((p.get("FEATURECLA") or "").lower(), "region")
        if not p.get("NAME") or (p.get("FEATURECLA") or "") == "Dragons-be-here" or kind == "lake":
            continue
        centre = label_point(f["geometry"])
        if centre is None:
            continue
        names = [p.get(k) for k in p if k.startswith("NAME_")] + [p.get("NAMEALT")]
        rank = float(np.clip(0.85 - 0.08 * number(p, "SCALERANK", 6), 0.1, 0.85))
        km2 = geometry_area(f["geometry"]) * 111.0 ** 2 * math.cos(math.radians(centre[1]))
        name = proper(p, "NAME", "NAME_EN")
        add(name, ascii_fold(name), alt_names(name, ascii_fold(name), names + [p.get("NAME")]),
            kind, centre[1], centre[0], 0, "", "", "", "", rank, view_alt_for_area(km2, 300, 6000))
    for f in geo["ne_10m_geography_regions_points.geojson"]["features"]:
        p = f["properties"]
        if not p.get("name"):
            continue
        kind = PHYSICAL_KIND.get((p.get("featurecla") or "").lower(), "region")
        names = [p.get(k) for k in p if k.startswith("name_")]
        rank = float(np.clip(0.7 - 0.06 * number(p, "scalerank", 6), 0.1, 0.7))
        name = proper(p, "name", "name_en")
        add(name, ascii_fold(name), alt_names(name, ascii_fold(name), names + [p.get("name")]),
            kind, float(p["lat_y"]), float(p["long_x"]), 0, "", "", "", "", rank, 420)

    # ---- write atomically
    args.out.mkdir(parents=True, exist_ok=True)
    header = "name\tascii\talt\tkind\tlat\tlon\tpop\tcc\tcountry\tadmin1\ttz\trank\tview_alt_km\n"
    def write(name, payload: bytes):
        tmp = args.out / f".{name}.tmp"
        tmp.write_bytes(payload)
        tmp.replace(args.out / name)
    write("places.tsv", (header + "".join("\t".join(r) + "\n" for r in rows)).encode("utf-8"))
    write("regions.u16", ids.astype("<u2").tobytes())
    write("regions.tsv", ("id\tkind\tname\tcc\n" + "".join(f"{rid}\t{kind}\t{name}\t{cc}\n"
                                                         for rid, kind, name, cc in regions)).encode("utf-8"))
    write("SOURCES.txt", (
        f"earth-native gazetteer, built {date.today().isoformat()} by pipeline/gazetteer.py\n\n"
        "GeoNames (https://www.geonames.org/), CC BY 4.0, attribution required:\n"
        + "".join(f"  {DOWNLOADS[n]}\n" for n in ("cities15000.zip", "admin1CodesASCII.txt", "countryInfo.txt"))
        + "\nNatural Earth 1:10m (https://www.naturalearthdata.com/), public domain, via\n"
        "github.com/nvkelso/natural-earth-vector:\n"
        + "".join(f"  {url}\n" for n, url in DOWNLOADS.items() if n.endswith(".geojson"))
        + "\nLocal times come from the system tz database (IANA), not from these files.\n").encode("utf-8"))
    kinds = {}
    for r in rows:
        kinds[r[3]] = kinds.get(r[3], 0) + 1
    known = float((ids != 0).mean())
    print(f"wrote {len(rows)} places {dict(sorted(kinds.items()))}, {len(regions)} regions "
          f"({known * 100:.1f} % of the grid named) to {args.out}")


if __name__ == "__main__":
    main()

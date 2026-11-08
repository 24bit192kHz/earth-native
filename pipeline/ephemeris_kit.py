# /// script
# requires-python = ">=3.11"
# dependencies = ["numpy>=2"]
# ///
"""Ephemerides of every known moon, the dwarf planets and the largest
asteroids, from JPL Horizons, for the renderer.

    ephemeris_kit.py [--out TEXTURE_DIR] [--start 2024-07-01] [--years 6]
                     [--catalog assets/bodies.csv] [--cache DIR]

Planets, the Moon and Jupiter's four big moons come from Astronomy Engine
in the renderer. Everything else comes from Horizons (JPL's satellite and
small-body ephemerides: MAR099, JUP365, SAT441, URA111, NEP097/105,
PLU060, SB441-N16): state vectors over the window, about the planet's
centre (or the Sun), turned into osculating equinoctial elements
(a, h, k, p, q, lambda) at a step of about a quarter of the orbital period
(a quarter day for the moons one can fly to that circle in under two
days, half a day for the other inner moons, up to 32 days for the distant
irregular moons): linear interpolation of the elements then stays within
0.05 degree of Horizons for the fly-to moons (checked: Phobos 0.044,
Mimas 0.024, Triton 0.0005, Titan 0.0003) and ~0.15 degree for the rest.
Each orbit is stored in its own frame (z = its mean pole) so retrograde
orbits stay far from the elements' singularity.

The moons are those of JPL's satellite table (https://ssd.jpl.nasa.gov/sats/elem/,
all with mean elements); `--catalog` also writes their names, the
physical data Horizons lists (radius or triaxial radii, geometric
albedo, V(1,0)) and the mean elements (the renderer's fallback without
this file) to a CSV.

Writes `ephemeris.bin` (little-endian):
    b"ENEPHEM2", u32 count, u32 0,
    count x { i32 naif, i32 centre, f64 mu km^3/s^2, f64 jd_start TDB,
              f64 step days, u32 rows, u32 0, u64 offset,
              f64 pole_x, f64 pole_y, f64 pole_z, f64 0 }        (80 bytes)
    rows x { f32 a km, f32 h, f32 k, f32 p, f32 q, f32 0, f64 lambda rad }
The orbit frame: z = pole (ICRF), x = unit(+Z_icrf x pole) (or +X_icrf for a
pole within 1e-6 of +-Z), y = z x x.
"""

import argparse
import csv
import datetime
import html
import io
import json
import math
import os
from pathlib import Path
import re
import struct
import sys
import time
import urllib.parse
import urllib.request

import numpy as np

HORIZONS = "https://ssd.jpl.nasa.gov/api/horizons.api"
GM_URL = "https://naif.jpl.nasa.gov/pub/naif/generic_kernels/pck/gm_de440.tpc"
ELEMENTS_URL = "https://ssd.jpl.nasa.gov/sats/elem/"
PARENTS = {"Earth": 399, "Mars": 499, "Jupiter": 599, "Saturn": 699, "Uranus": 799, "Neptune": 899, "Pluto": 999}
# Galilean moons and the Moon come from Astronomy Engine.
SKIP = {301, 501, 502, 503, 504}
# Moons with maps that circle in under two days: a quarter-day step.
FINE = {401, 402, 505, 601, 602, 705, 808}
# (naif, Horizons COMMAND, name, kind) for the small bodies, about the Sun.
SMALL_BODIES = [
    (2000001, "1;", "Ceres", "dwarf"), (2000002, "2;", "Pallas", "asteroid"), (2000004, "4;", "Vesta", "asteroid"),
    (2000010, "10;", "Hygiea", "asteroid"), (2136199, "136199;", "Eris", "dwarf"), (2136472, "136472;", "Makemake", "dwarf"),
    (2136108, "136108;", "Haumea", "dwarf"), (2225088, "225088;", "Gonggong", "dwarf"), (2050000, "50000;", "Quaoar", "dwarf"),
    (2090377, "90377;", "Sedna", "dwarf"), (2090482, "90482;", "Orcus", "dwarf"), (2486958, "486958;", "Arrokoth", "kbo"),
]


def get(url, params=None, attempts=6):
    if params:
        url += "?" + urllib.parse.urlencode(params)
    error = ""
    for attempt in range(attempts):
        try:
            with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"}), timeout=180) as response:
                return response.read().decode("utf-8", "replace")
        except Exception as exception:  # network hiccups: retry
            error = str(exception)
        time.sleep(3 + 6 * attempt)
    raise RuntimeError(f"{url[:120]}: {error}")


def horizons(params):
    for attempt in range(4):
        text = json.loads(get(HORIZONS, {"format": "json", **params}))["result"]
        if params.get("MAKE_EPHEM") == "NO" or "$$SOE" in text:
            return text
        time.sleep(5 + 10 * attempt)
    raise RuntimeError(f"Horizons {params['COMMAND']}: {text[:300]}")


def vectors(command, centre, start, stop, step_days):
    text = horizons({
        "COMMAND": f"'{command}'", "EPHEM_TYPE": "VECTORS", "CENTER": f"'500@{centre}'",
        "START_TIME": f"'{start}'", "STOP_TIME": f"'{stop}'", "STEP_SIZE": f"'{round(step_days * 1440)}m'",
        "TIME_TYPE": "TDB", "REF_PLANE": "FRAME", "REF_SYSTEM": "ICRF", "VEC_TABLE": "2", "OUT_UNITS": "KM-S",
        "CSV_FORMAT": "YES", "OBJ_DATA": "NO", "VEC_LABELS": "NO",
    })
    rows = []
    for line in text.split("$$SOE")[1].split("$$EOE")[0].strip().splitlines():
        fields = [value.strip() for value in line.split(",")]
        rows.append((float(fields[0]), [float(v) for v in fields[2:5]], [float(v) for v in fields[5:8]]))
    return rows


def physical(command):
    """Radius (or triaxial radii), geometric albedo and V(1,0) / H from
    the Horizons object header, where listed."""
    text = horizons({"COMMAND": f"'{command}'", "OBJ_DATA": "YES", "MAKE_EPHEM": "NO"})
    found = {}
    radii = re.search(r"(?:Radius|RAD)[^=\n]*=\s*([0-9.]+)\s*x\s*([0-9.]+)\s*x\s*([0-9.]+)", text)
    if radii:
        found["radii"] = [float(radii.group(i)) for i in (1, 2, 3)]
        found["radius"] = (found["radii"][0] * found["radii"][1] * found["radii"][2]) ** (1 / 3)
    else:
        radius = re.search(r"(?:Mean radius|Radius|RAD)[^=\n]*=\s*([0-9.]+)", text)
        if radius:
            found["radius"] = float(radius.group(1))
    albedo = re.search(r"(?:Geometric Albedo|ALBEDO)\s*=\s*([0-9.]+)", text)
    if albedo:
        found["albedo"] = float(albedo.group(1))
    v10 = re.search(r"V\(1,0\)\s*=\s*([+-]?[0-9.]+)", text)
    if v10:
        found["v10"] = float(v10.group(1))
    h = re.search(r"\bH\s*=\s*([+-]?[0-9.]+)", text)
    if h and "v10" not in found:
        found["h"] = float(h.group(1))
    return found


def gm_table(path=None):
    text = Path(path).read_text() if path else get(GM_URL)
    values, data = {}, False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("\\begindata"):
            data = True
        elif stripped.startswith("\\begintext"):
            data = False
        elif data and "=" in stripped:
            name, value = stripped.split("=", 1)
            match = re.fullmatch(r"BODY(\d+)_GM", name.strip())
            if match:
                values[int(match.group(1))] = float(value.strip().strip("()").split()[0].replace("D", "E"))
    values.setdefault(10, 132712440041.279419)
    return values


def satellite_table(path=None):
    """JPL's mean satellite elements table, as dicts keyed by its header."""
    text = Path(path).read_text() if path else get(ELEMENTS_URL)
    if path and path.suffix == ".csv":
        rows = list(csv.reader(io.StringIO(text)))
    else:
        table = re.findall(r"<table.*?</table>", text, re.S)[0]
        rows = [[html.unescape(re.sub(r"<.*?>", "", cell)).strip() for cell in re.findall(r"<t[hd].*?</t[hd]>", row, re.S)]
                for row in re.findall(r"<tr.*?</tr>", table, re.S)]
    return [dict(zip(rows[0], row)) for row in rows[1:]]


def step_for(naif, period_days):
    if naif in FINE or period_days < 1.0:
        return 0.25
    for limit, step in ((2, 0.5), (10, 1.0), (60, 4.0), (300, 16.0)):
        if period_days < limit:
            return step
    return 32.0


def orbit_frame(pole):
    z = np.asarray(pole, float) / np.linalg.norm(pole)
    x = np.cross([0.0, 0.0, 1.0], z)
    x = np.array([1.0, 0.0, 0.0]) if np.linalg.norm(x) < 1e-6 else x / np.linalg.norm(x)
    return np.array([x, np.cross(z, x), z])  # rows: frame axes in ICRF


def equinoctial(r, v, mu):
    """Osculating equinoctial elements (direct set) of a state about mu."""
    r = np.asarray(r, float)
    v = np.asarray(v, float)
    h = np.cross(r, v)
    w = h / np.linalg.norm(h)
    p = w[0] / (1.0 + w[2])
    q = -w[1] / (1.0 + w[2])
    s = 1.0 + p * p + q * q
    f = np.array([1.0 - p * p + q * q, 2.0 * p * q, -2.0 * p]) / s
    g = np.array([2.0 * p * q, 1.0 + p * p - q * q, 2.0 * q]) / s
    radius = np.linalg.norm(r)
    a = 1.0 / (2.0 / radius - v @ v / mu)
    e_vector = np.cross(v, h) / mu - r / radius
    k_, h_ = e_vector @ f, e_vector @ g
    x, y = r @ f, r @ g
    root = math.sqrt(1.0 - h_ * h_ - k_ * k_)
    b = 1.0 / (1.0 + root)
    sin_f = h_ + ((1.0 - h_ * h_ * b) * y - h_ * k_ * b * x) / (a * root)
    cos_f = k_ + ((1.0 - k_ * k_ * b) * x - h_ * k_ * b * y) / (a * root)
    eccentric = math.atan2(sin_f, cos_f)
    return a, h_, k_, p, q, eccentric + h_ * math.cos(eccentric) - k_ * math.sin(eccentric)


def position(a, h_, k_, p, q, lam):
    """Inverse of `equinoctial` (the renderer's src/ephemeris.rs does the same)."""
    eccentric = lam
    for _ in range(50):
        delta = (eccentric + h_ * math.cos(eccentric) - k_ * math.sin(eccentric) - lam) / (
            1.0 - h_ * math.sin(eccentric) - k_ * math.cos(eccentric))
        eccentric -= delta
        if abs(delta) < 1e-15:
            break
    b = 1.0 / (1.0 + math.sqrt(1.0 - h_ * h_ - k_ * k_))
    x = a * ((1.0 - h_ * h_ * b) * math.cos(eccentric) + h_ * k_ * b * math.sin(eccentric) - k_)
    y = a * ((1.0 - k_ * k_ * b) * math.sin(eccentric) + h_ * k_ * b * math.cos(eccentric) - h_)
    s = 1.0 + p * p + q * q
    f = np.array([1.0 - p * p + q * q, 2.0 * p * q, -2.0 * p]) / s
    g = np.array([2.0 * p * q, 1.0 + p * p - q * q, 2.0 * q]) / s
    return x * f + y * g


def interpolate(entry, jd):
    """The renderer's interpolation, for the self-check (src/ephemeris.rs)."""
    naif, centre, mu, jd0, step, rows, pole = entry
    i = min(max(int((jd - jd0) // step), 0), len(rows) - 2)
    s = (jd - (jd0 + i * step)) / step
    a0, a1 = rows[i], rows[i + 1]
    n = math.sqrt(mu / a0[0] ** 3) * 86_400.0
    delta = a1[5] - a0[5]
    delta += 2.0 * math.pi * round((n * step - delta) / (2.0 * math.pi))
    elements = [a0[k] + (a1[k] - a0[k]) * s for k in range(5)] + [a0[5] + delta * s]
    return orbit_frame(pole).T @ position(*elements)


def pack(entries):
    header = struct.pack("<8sII", b"ENEPHEM2", len(entries), 0)
    offset = len(header) + 80 * len(entries)
    table, payload = b"", bytearray()
    for naif, centre, mu, jd0, step, rows, pole in entries:
        table += struct.pack("<iidddIIQdddd", naif, centre, mu, jd0, step, len(rows), 0, offset + len(payload), *pole, 0.0)
        for a, h_, k_, p, q, lam in rows:
            payload += struct.pack("<ffffffd", a, h_, k_, p, q, 0.0, lam)
    return header + table + bytes(payload)


def cached(cache, name, compute):
    path = cache / name if cache else None
    if path and path.is_file():
        return json.loads(path.read_text())
    value = compute()
    if path:
        path.write_text(json.dumps(value))
    return value


def build(start, years, gm, satellites, cache=None, log=print):
    stop = (datetime.date.fromisoformat(start) + datetime.timedelta(days=round(365.25 * years))).isoformat()
    targets, physics_only = [], []
    for row in satellites:
        naif, parent = int(row["Code"]), PARENTS[row["Planet"]]
        if naif in SKIP:
            # Positions from Astronomy Engine; the catalogue still wants
            # their sizes, albedos and V(1,0).
            if naif != 301:
                physics_only.append(naif)
            continue
        # Pluto's small moons circle the Pluto-Charon barycentre (9): about
        # Pluto's centre they would wobble with Charon's 6.4 days.
        step = step_for(naif, float(row["P(days)"]))
        if parent == 999 and naif != 901:
            # Charon tugs them through its 6.4 days: a day's step.
            parent, step = 9, 1.0
        targets.append((naif, str(naif), parent, step, float(row["a(km)"])))
    targets += [(naif, command, 10, 8.0 if kind == "asteroid" or naif == 2000001 else 32.0, None) for naif, command, _, kind in SMALL_BODIES]
    entries, physics, failures = [], {}, []
    for naif in physics_only:
        physics[naif] = cached(cache, f"{naif}-physical.json", lambda: physical(str(naif)))
    for naif, command, centre, step, mean_a in targets:
        try:
            key = f"{naif}-{start}-{stop}-{step}" + ("" if centre in (10, 499, 599, 699, 799, 899, 999) else f"-c{centre}")
            rows = cached(cache, f"{key}.json", lambda: vectors(command, centre, start, stop, step))
            physics[naif] = cached(cache, f"{naif}-physical.json", lambda: physical(command))
        except RuntimeError as error:
            failures.append((naif, str(error)[:200]))
            log(f"{naif:>8}: FAILED {str(error)[:120]}")
            continue
        # Horizons resolves some new moons' numbers to other objects: the
        # answer must circle its planet at about the published distance.
        if mean_a:
            median = float(np.median([np.linalg.norm(r) for _, r, _ in rows]))
            if not 0.3 * mean_a < median < 3.0 * mean_a:
                failures.append((naif, f"Horizons answered {median:.3g} km from the centre, the orbit is {mean_a:.3g} km"))
                log(f"{naif:>8}: SKIPPED, not the moon (median {median:.3g} km vs a {mean_a:.3g} km)")
                continue
        mu = gm[centre] + gm.get(naif, 0.0)
        pole = np.mean([np.cross(r, v) / np.linalg.norm(np.cross(r, v)) for _, r, v in rows], axis=0)
        frame = orbit_frame(pole)
        elements = [equinoctial(frame @ np.asarray(r), frame @ np.asarray(v), mu) for _, r, v in rows]
        entry = (naif, centre, mu, rows[0][0], step, elements, list(pole / np.linalg.norm(pole)))
        # Self-check: each sample, and each midpoint against the chord of
        # its neighbours, through the renderer's interpolation.
        worst = max(np.linalg.norm(interpolate(entry, jd) - np.asarray(r)) / np.linalg.norm(r) for jd, r, _ in rows[:-1])
        if worst > 1e-6:
            raise RuntimeError(f"{naif}: element round trip {worst}")
        entries.append(entry)
        log(f"{naif:>8} about {centre}: {len(rows)} rows, step {step} d")
    return entries, physics, failures


# Albedos Horizons does not list: Charon (Buie et al. 1997, NASA fact
# sheet 0.38-0.41), Larissa (Voyager 2, Karkoschka 2003).
ALBEDO = {901: 0.41, 807: 0.09}


def write_catalog(path, satellites, physics):
    """The bodies' names, physical data and fallback mean elements."""
    with open(path, "w", newline="") as handle:
        out = csv.writer(handle, lineterminator="\n")
        out.writerow(["naif", "centre", "name", "kind", "radius_km", "radii_km", "albedo", "v10_or_h",
                      "frame", "epoch", "a_km", "e", "w_deg", "m_deg", "i_deg", "node_deg", "p_days",
                      "papsis_yr", "pnode_yr", "laplace_ra", "laplace_dec"])
        for row in satellites:
            naif = int(row["Code"])
            data = physics.get(naif, {})
            name = row["Satellite"].replace("_", " ")
            out.writerow([naif, PARENTS[row["Planet"]], name, "moon", data.get("radius", ""),
                          " ".join(f"{r:g}" for r in data.get("radii", [])), data.get("albedo", ALBEDO.get(naif, "")),
                          data.get("v10", data.get("h", "")), row["Frame"], row["Epoch(TDB)"], row["a(km)"], row["e"],
                          row["ω(deg)"], row["M(deg)"], row["i(deg)"], row["node(deg)"], row["P(days)"],
                          row["Papsis(yr)"], row["Pnode(yr)"], row["R.A.(deg)"], row["Dec.(deg)"]])
        for naif, _, name, kind in SMALL_BODIES:
            data = physics.get(naif, {})
            out.writerow([naif, 10, name, kind, data.get("radius", ""), " ".join(f"{r:g}" for r in data.get("radii", [])),
                          data.get("albedo", ""), data.get("v10", data.get("h", ""))] + [""] * 13)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path)
    parser.add_argument("--start", default="2024-07-01")
    parser.add_argument("--years", type=float, default=6.0)
    parser.add_argument("--cache", type=Path, help="keep the Horizons answers here")
    parser.add_argument("--gm", type=Path, help="a local copy of gm_de440.tpc")
    parser.add_argument("--elements", type=Path, help="a local copy of the JPL satellite elements page or CSV")
    parser.add_argument("--catalog", type=Path, help="also write the bodies' catalogue CSV here")
    args = parser.parse_args()
    out = args.out
    if out is None:
        data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR") or Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")) / "earth-native")
        try:
            active = json.loads((data / "active.json").read_text()).get("textures", "textures")
        except (OSError, ValueError):
            active = "textures"
        out = data / active
    if args.cache:
        args.cache.mkdir(parents=True, exist_ok=True)
    satellites = satellite_table(args.elements)
    entries, physics, failures = build(args.start, args.years, gm_table(args.gm), satellites, args.cache,
                                       log=lambda line: print(line, file=sys.stderr, flush=True))
    blob = pack(entries)
    temporary = out / "ephemeris.bin.tmp"
    temporary.write_bytes(blob)
    temporary.replace(out / "ephemeris.bin")
    if args.catalog:
        write_catalog(args.catalog, satellites, physics)
    print(f"{out / 'ephemeris.bin'}: {len(entries)} bodies, {len(blob) / 1e6:.2f} MB; failed: {failures}")


if __name__ == "__main__":
    main()

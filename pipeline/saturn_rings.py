# /// script
# requires-python = ">=3.11"
# dependencies = ["numpy>=2"]
# ///
"""Saturn's rings for the renderer from the Voyager 2 PPS occultation.

    saturn_rings.py [--out TEXTURE_DIR] [--profile PS1P01.TAB]

Voyager 2's photopolarimeter watched delta Scorpii through the rings on
1981-08-25 (NASA PDS Ring-Moon Systems Node, VG_2801, EASYDATA/KM010:
normal optical depth every 10 km from 72 000 to 142 500 km; saturated
samples in the dense B ring read 99). It writes `saturn-ring.bgra`, a
4096x1 strip from 74 490 km (the C ring's inner edge) to 140 600 km (past
the F ring): alpha the normal opacity 1 - exp(-tau), rgb (sRGB) the ring
particles' single-scattering albedo times their colour, by region from
Cassini (C ring and Cassini Division darker and greyer, ~0.25-0.3; B and A
rings ~0.55-0.6 and tan). The shader (shaders/earth.frag) lights it on
the Sun's side and by diffuse transmission on the other.
"""

import argparse
import json
import os
from pathlib import Path
import sys
from urllib.request import Request, urlopen

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import data_pipeline as dp  # noqa: E402  (preview())

URL = "https://pds-rings.seti.org/holdings/volumes/VG_28xx/VG_2801/EASYDATA/KM010/PS1P01.TAB"
INNER_KM, OUTER_KM, WIDTH = 74_490.0, 140_600.0, 4096
SATURATED_TAU = 5.0

# (outer edge km, single-scattering albedo, linear colour relative to the Sun)
REGIONS = [
    (92_000.0, 0.25, (0.82, 0.78, 0.74)),    # C ring
    (117_580.0, 0.60, (1.00, 0.86, 0.71)),   # B ring
    (122_170.0, 0.30, (0.86, 0.81, 0.76)),   # Cassini Division
    (136_775.0, 0.55, (1.00, 0.89, 0.77)),   # A ring
    (1.0e9, 0.50, (1.00, 0.90, 0.80)),       # F ring and beyond
]


def profile_from_rows(radius, tau):
    """Saturated samples (99) and noise below zero clipped."""
    return radius, np.where(tau >= 98.0, SATURATED_TAU, np.clip(tau, 0.0, SATURATED_TAU))


def profile(path):
    text = path.read_text() if path else urlopen(Request(URL, headers={"User-Agent": "Mozilla/5.0"}), timeout=120).read().decode()
    rows = np.array([[float(v) for v in line.split(",")] for line in text.splitlines() if line.strip()])
    return profile_from_rows(rows[:, 0], rows[:, 3])


def strip(radius, tau):
    r = INNER_KM + (np.arange(WIDTH) + 0.5) / WIDTH * (OUTER_KM - INNER_KM)
    # Area-average tau over each 16 km texel from the 10 km samples.
    edges = INNER_KM + np.arange(WIDTH + 1) / WIDTH * (OUTER_KM - INNER_KM)
    fine = np.interp(np.linspace(INNER_KM, OUTER_KM, WIDTH * 8), radius, tau)
    tau_texel = fine.reshape(WIDTH, 8).mean(axis=1)
    opacity = 1.0 - np.exp(-tau_texel)
    albedo = np.zeros((WIDTH, 3))
    lower = 0.0
    for outer, omega, colour in REGIONS:
        inside = (r >= lower) & (r < outer)
        albedo[inside] = np.array(colour) * omega
        lower = outer
    # Soften region boundaries over ~300 km (the profile carries the edges).
    kernel = np.exp(-0.5 * (np.arange(-40, 41) * (OUTER_KM - INNER_KM) / WIDTH / 120.0) ** 2)
    kernel /= kernel.sum()
    albedo = np.stack([np.convolve(np.pad(albedo[:, c], 40, mode="edge"), kernel, mode="valid") for c in range(3)], axis=1)
    srgb = np.where(albedo <= 0.0031308, albedo * 12.92, 1.055 * np.clip(albedo, 0, 1) ** (1 / 2.4) - 0.055)
    rgb = np.round(np.clip(srgb, 0, 1) * 255).astype(np.uint8)[None, :, :]
    alpha = np.round(np.clip(opacity, 0, 1) * 255).astype(np.uint8)[None, :]
    return r, tau_texel, rgb, alpha


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path)
    parser.add_argument("--profile", type=Path, help="a local copy of PS1P01.TAB")
    args = parser.parse_args()
    out = args.out
    if out is None:
        data = Path(os.environ.get("EARTH_NATIVE_DATA_DIR") or Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")) / "earth-native")
        try:
            active = json.loads((data / "active.json").read_text()).get("textures", "textures")
        except (OSError, ValueError):
            active = "textures"
        out = data / active
    radius, tau = profile(args.profile)
    _, _, rgb, alpha = strip(radius, tau)
    print(dp.preview(out, "saturn-ring", rgb, "srgb", alpha))


if __name__ == "__main__":
    main()

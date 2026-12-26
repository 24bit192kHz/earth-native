# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11", "numpy>=2"]
# ///
"""Saturn, Uranus and Neptune as the Hubble Space Telescope measured them,
and the relief of Mars.

    planet_kit.py [--out TEXTURE_DIR] [--raw DIR] [--only saturn,uranus,neptune,mars]

saturn.bgra, uranus.bgra, neptune.bgra come from the newest global maps of
the OPAL programme (Outer Planet Atmospheres Legacy, PI Amy Simon; NASA/ESA,
https://archive.stsci.edu/hlsp/opal, doi:10.17909/T9G593): calibrated
reflectance (I/F) in four or so narrow bands. The colour is computed, not
chosen: each pixel's spectrum, interpolated between the bands, times
sunlight, through the CIE 1931 observer to linear sRGB, with sunlight as
white (the renderer's convention). The renderer then scales the map to the
planet's measured whole-disc albedo and colour (src/body.rs).

OPAL divides out the limb darkening by Minnaert's law with a strength k for
each band; here that is undone for the geometry of the observation and
done again with the k the renderer uses for red, green and blue (`LIMB` in
src/body.rs), so the picture it draws has the reflectance Hubble saw.

What Hubble could not see is not invented: the latitudes in winter night or
behind Saturn's rings take the zonal mean of the map a year before, or of
the nearest latitude seen. Moons, their shadows and mosaic seams are
removed by keeping only small, faint structure about the zonal mean.

mars-relief.bc5 holds the unit normals (east and north, as moon_kit.py) of
the MOLA topography (Mars Global Surveyor, NASA/PDS, 32 pixels a degree).
"""

import argparse
import concurrent.futures
import json
import os
from pathlib import Path
import sys

import numpy as np
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
import body_maps  # noqa: E402  (fetch(), gaussian(), band_matrix())
import data_pipeline as dp  # noqa: E402
import moon_kit  # noqa: E402  (relief_normals())

OPAL = "https://archive.stsci.edu/hlsps/opal/cycle{cycle}/{planet}/hlsp_opal_hst_wfc3-uvis_{planet}-{epoch}_{band}_v1_globalmap.fits"
MOLA = "https://pds-geosciences.wustl.edu/mgs/mgs-m-mola-5-megdr-l3-v1/mgsl_300x/meg032/megt90n000fb.img"
MARS_RADIUS_KM = 3396.19

# An epoch: cycle, name, sub-Earth and sub-solar planetographic latitude
# (JPL Horizons), and the bands: wavelength (nm), filter, Minnaert k (None:
# not corrected) and I/F per count (the epoch's OPAL readme).
EPOCHS = {
    "saturn": [
        (33, "2026a", -9.96, -9.08, [(395, "f395n", 0.40, 0.00225), (467, "f467m", 0.86, 0.00496),
                                     (502, "f502n", 0.65, 0.00278), (631, "f631n", 0.80, 0.00378)]),
        (32, "2025a", -3.27, -2.09, [(395, "f395n", 0.40, 0.00231), (467, "f467m", 0.86, 0.00507),
                                     (502, "f502n", 0.65, 0.00285), (631, "f631n", 0.80, 0.00362)]),
    ],
    "jupiter": [
        (32, "2025a", 1.56, 1.78, [(395, "f395n", 0.85, 0.00365), (467, "f467m", 0.95, 0.00376),
                                   (502, "f502n", 0.95, 0.00386), (631, "f631n", 0.999, 0.00383)]),
    ],
    "uranus": [
        (34, "2026a", 75.70, 74.14, [(467, "f467m", 0.85, 0.00315), (547, "f547m", 0.80, 0.00280),
                                     (619, "fq619n", None, 0.00170), (657, "f657n", 0.57, 0.00437)]),
    ],
    "neptune": [
        (33, "2026a", -19.27, -19.61, [(467, "f467m", 0.88, 0.00495), (547, "f547m", 0.80, 0.00257),
                                       (619, "fq619n", None, 0.00161), (657, "f657n", 0.50, 0.00413)]),
    ],
}
# Minnaert k for red, green, blue (src/body.rs `limb`), polar over
# equatorial radius, texture width, which way the FITS columns run
# (Uranus's maps have east longitude increasing to the left), and the cosine
# of the slant below which the map is not trusted: Saturn spans some 480 of
# Hubble's pixels, Uranus 93 and Neptune 58, so their limbs blur further in.
PLANETS = {
    "jupiter": ((0.99, 0.97, 0.95), 66854.0 / 71492.0, 4096, 1, 0.22),
    "saturn": ((0.78, 0.70, 0.66), 54364.0 / 60268.0, 2048, 1, 0.22),
    "uranus": ((0.72, 0.80, 0.84), 24973.0 / 25559.0, 1024, -1, 0.35),
    "neptune": ((0.71, 0.80, 0.86), 24341.0 / 24764.0, 1024, 1, 0.42),
}


def read_fits(path):
    """The primary image of a simple FITS file, first row north."""
    data = Path(path).read_bytes()
    cards = {}
    offset = 0
    ended = False
    while not ended:
        block = data[offset:offset + 2880].decode("ascii")
        if len(block) < 2880:
            raise ValueError(f"{path}: no END card")
        offset += 2880
        for start in range(0, 2880, 80):
            card = block[start:start + 80]
            key = card[:8].strip()
            if key == "END":
                ended = True
                break
            if card[8:10] == "= ":
                cards[key] = card[10:].split("/")[0].strip().strip("'").strip()
    if int(cards["NAXIS"]) != 2:
        raise ValueError(f"{path}: not a 2-D image")
    kind = {-32: ">f4", -64: ">f8", 16: ">i2"}[int(cards["BITPIX"])]
    shape = (int(cards["NAXIS2"]), int(cards["NAXIS1"]))
    pixels = np.frombuffer(data, kind, shape[0] * shape[1], offset).reshape(shape).astype(np.float64)
    return pixels * float(cards.get("BSCALE", 1.0)) + float(cards.get("BZERO", 0.0))


def limb_law(k, green, mu0, mu):
    """The renderer's limb darkening (shaders/bodies.glsl `limb_photometry`):
    Minnaert's, the channels alike once the Sun or the eye is low."""
    return mu0 ** green * mu ** (green - 1.0) * (np.maximum(mu0, 0.4) * np.maximum(mu, 0.4)) ** (k - green)


def reflectance(planet, epoch, paths):
    """(rgb, latitudes, trust): the map as the renderer's limb law wants it,
    NaN where Hubble saw nothing, and how far each row is from the limb."""
    limb, _, _, _, slant = PLANETS[planet]
    _, _, sub_earth, sub_solar, bands = epoch
    images = [read_fits(path) for path in paths]
    height = images[0].shape[0]
    latitude = 90.0 - (np.arange(height) + 0.5) * 180.0 / height
    mu = np.clip(np.cos(np.radians(latitude - sub_earth)), 1e-3, 1.0)[:, None]
    mu0 = np.clip(np.cos(np.radians(latitude - sub_solar)), 1e-3, 1.0)[:, None]
    # What the central meridian looked like: OPAL's correction undone.
    seen = np.stack([image * scale * (1.0 if k is None else mu0 ** k * mu ** (k - 1.0))
                     for image, (_, _, k, scale) in zip(images, bands)])
    valid = (seen > 0.004).all(axis=0) & (mu > slant) & (mu0 > slant)
    rgb = np.einsum("cb,bhw->hwc", body_maps.band_matrix([band[0] for band in bands]), seen)
    for channel, k in enumerate(limb):
        rgb[:, :, channel] /= limb_law(k, limb[1], mu0, mu)
    rgb[~valid] = np.nan
    return rgb, latitude, np.clip((mu - slant) / 0.2, 0.0, 1.0)


def zonal_mean(rgb, needed=0.6):
    """Median colour of each latitude; NaN where too little of it was seen."""
    share = np.isfinite(rgb[:, :, 0]).mean(axis=1)
    profile = np.full((rgb.shape[0], 3), np.nan)
    good = share >= needed
    profile[good] = np.nanmedian(rgb[good], axis=1)
    return profile


def trim(profile, rows):
    """Drop `rows` rows beside every gap: the ring's edge and the last rows
    before the limb are partly something else."""
    gap = ~np.isfinite(profile[:, 0])
    grown = gap.copy()
    for shift in range(1, rows + 1):
        grown[shift:] |= gap[:-shift]
        grown[:-shift] |= gap[shift:]
    trimmed = profile.copy()
    trimmed[grown] = np.nan
    return trimmed


def filled(profile, older=None):
    """The gaps from the older epoch, scaled to agree beside each gap; then
    by interpolation, held at the ends."""
    profile = profile.copy()
    rows = np.arange(len(profile))
    if older is not None:
        both = np.isfinite(profile[:, 0]) & np.isfinite(older[:, 0])
        for channel in range(3):
            ratio = np.interp(rows, rows[both], profile[both, channel] / older[both, channel])
            gap = ~np.isfinite(profile[:, channel]) & np.isfinite(older[:, channel])
            profile[gap, channel] = older[gap, channel] * ratio[gap]
    for channel in range(3):
        known = np.isfinite(profile[:, channel])
        profile[:, channel] = np.interp(rows, rows[known], profile[known, channel])
    return profile


def structure(rgb, profile, limit=0.10):
    """Relative brightness about the zonal mean without what is broad in
    longitude (seams between Hubble's visits, leftover limb darkening) and
    without what is too strong for weather (moons and their shadows)."""
    weights = np.array([0.2126, 0.7152, 0.0722])
    relative = (rgb @ weights) / (profile @ weights)[:, None] - 1.0
    known = np.isfinite(relative)
    relative = np.where(known, relative, 0.0)
    width = relative.shape[1]
    broad = np.zeros_like(relative)
    spectrum = np.fft.rfft(relative, axis=1)
    # A Gaussian of 12 degrees in longitude.
    waves = np.arange(spectrum.shape[1])
    broad = np.fft.irfft(spectrum * np.exp(-0.5 * (waves * np.radians(12.0)) ** 2), n=width, axis=1)
    relative = relative - broad
    relative[np.abs(relative) > 2.5 * limit] = 0.0
    relative = np.clip(relative, -limit, limit)
    # Fade to the zonal mean toward what was not seen.
    trust = body_maps.gaussian(known.astype(np.float32), 4.0)
    return relative * np.clip((trust - 0.75) / 0.25, 0.0, 1.0)


def planet_map(planet, epochs):
    """The planet's linear sRGB map, 0 degrees east in the middle, east to
    the right, planetocentric latitude."""
    _, polar, width, direction, _ = PLANETS[planet]
    rgb, latitude, trust = epochs[0]
    margin = max(1, round(1.5 * rgb.shape[0] / 180.0))
    profile = trim(zonal_mean(rgb), margin)
    older = trim(zonal_mean(epochs[1][0]), margin) if len(epochs) > 1 else None
    profile = filled(profile, older)
    detail = structure(rgb, profile) * trust
    height = width // 2
    centric = np.radians(90.0 - (np.arange(height) + 0.5) * 180.0 / height)
    graphic = np.degrees(np.arctan(np.tan(centric) / (polar * polar)))
    row = np.interp(-graphic, -latitude, np.arange(len(latitude)))
    # Columns: the maps start at 0 or 360 degrees; the middle of ours is 0.
    source_width = detail.shape[1]
    east = ((np.arange(width) + 0.5) / width * 360.0 + 180.0) % 360.0
    column = (east if direction > 0 else 360.0 - east) / 360.0 * source_width - 0.5
    low = np.floor(row).astype(int).clip(0, len(latitude) - 1)
    high = (low + 1).clip(0, len(latitude) - 1)
    down = (row - low)[:, None]
    left = np.floor(column).astype(int)
    across = (column - left)[None, :]
    sample = lambda rows: (detail[rows][:, left % source_width] * (1.0 - across)
                           + detail[rows][:, (left + 1) % source_width] * across)
    relief = sample(low) * (1.0 - down) + sample(high) * down
    zone = profile[low] * (1.0 - down) + profile[high] * down
    return np.clip(zone[:, None, :] * (1.0 + relief[:, :, None]), 0.0, None)


def newest(planet, raw):
    """`reflectance` of the newest epoch, fetched into `raw`."""
    epoch = EPOCHS[planet][0]
    urls = [OPAL.format(cycle=epoch[0], planet=planet, epoch=epoch[1], band=band[1]) for band in epoch[4]]
    return reflectance(planet, epoch, [body_maps.fetch(url, raw / Path(url).name) for url in urls])


def red_spot(raw):
    """The Great Red Spot's colour over that of its latitudes' mean, as
    Hubble measured it: the reddest place 5 degrees across at 22 degrees
    south (planetographic)."""
    rgb, latitude, _ = newest("jupiter", raw)
    rows = np.abs(latitude + 22.0) < 2.5
    band = rgb[rows]
    zone = np.nanmedian(band, axis=(0, 1))
    column = np.nanmean(band, axis=0)
    width = round(5.0 / 360.0 * len(column))
    wrapped = np.concatenate([column, column[:width]])
    total = np.cumsum(np.concatenate([np.zeros((1, 3)), np.nan_to_num(wrapped)]), axis=0)
    mean = (total[width:] - total[:-width])[:len(column)] / width
    seen = np.convolve(np.isfinite(wrapped[:, 0]), np.ones(width), mode="valid")[:len(column)] == width
    redness = np.where(seen, mean[:, 0] / np.maximum(mean[:, 2], 1e-6), 0.0)
    return mean[int(np.argmax(redness))] / zone


def zones(planet, raw):
    """The planet's colour by latitude (planetocentric, north first)."""
    rgb, latitude, _ = newest(planet, raw)
    profile = filled(trim(zonal_mean(rgb), max(1, round(1.5 * len(latitude) / 180.0))))
    polar = PLANETS[planet][1]
    centric = np.radians(90.0 - (np.arange(1800) + 0.5) * 0.1)
    graphic = np.degrees(np.arctan(np.tan(centric) / (polar * polar)))
    return np.stack([np.interp(-graphic, -latitude, profile[:, channel]) for channel in range(3)], axis=1)


def write_colour(out, name, linear):
    """8-bit sRGB, its brightest at 90 % (the renderer sets the level), with
    one step of noise so that slow gradients do not band."""
    scaled = linear * (0.787 / np.percentile(linear, 99.95))
    encoded = np.where(scaled <= 0.0031308, scaled * 12.92, 1.055 * np.maximum(scaled, 1e-9) ** (1 / 2.4) - 0.055) * 255.0
    noise = np.random.default_rng(1).triangular(-1.0, 0.0, 1.0, encoded.shape[:2])[:, :, None]
    dp.preview(out, name, np.clip(np.round(encoded + 0.5 * noise), 0, 255).astype(np.uint8), "srgb")
    for extension in ("bc1", "bc1.json"):  # the map this one replaces
        (out / f"{name}.{extension}").unlink(missing_ok=True)


def mars_relief(path):
    """MOLA's areoid heights (m, 0..360 E) as unit normals, 0 E centred."""
    metres = np.memmap(path, dtype=">i2", mode="r", shape=(5760, 11520)).astype(np.float32)
    km = np.asarray(Image.fromarray(metres).resize((8192, 4096), Image.Resampling.BOX)) / 1000.0
    return moon_kit.relief_normals(np.roll(km, 4096, axis=1), MARS_RADIUS_KM)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, default=body_maps.active_textures())
    parser.add_argument("--raw", type=Path, default=body_maps.raw_folder())
    parser.add_argument("--only", default="saturn,uranus,neptune,mars")
    args = parser.parse_args()
    args.raw.mkdir(parents=True, exist_ok=True)
    args.out.mkdir(parents=True, exist_ok=True)
    names = args.only.split(",")
    urls = {name: [[OPAL.format(cycle=cycle, planet=name, epoch=label, band=band[1]) for band in bands]
                   for cycle, label, _, _, bands in EPOCHS[name]] for name in names if name in EPOCHS and name != "jupiter"}
    wanted = [url for epochs in urls.values() for bands in epochs for url in bands] + ([MOLA] if "mars" in names else [])
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        local = dict(zip(wanted, pool.map(lambda url: body_maps.fetch(url, args.raw / Path(url).name), wanted)))
    for name, groups in urls.items():
        epochs = [reflectance(name, epoch, [local[url] for url in group]) for epoch, group in zip(EPOCHS[name], groups)]
        linear = planet_map(name, epochs)
        mean = body_maps.area_mean(linear)
        write_colour(args.out, name, linear)
        print(f"{name}: {linear.shape[1]}x{linear.shape[0]}, red/green {mean[0] / mean[1]:.3f}, blue/green {mean[2] / mean[1]:.3f}", flush=True)
    if "mars" in names:
        info = dp.compressed(args.out, "mars-relief", mars_relief(local[MOLA]), "bc5")
        print(f"mars-relief: {info['width']}x{info['height']}", flush=True)


if __name__ == "__main__":
    main()

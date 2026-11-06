# Texture pack and live data

The renderer reads a texture pack from its data directory (first match):
`$EARTH_NATIVE_DATA_DIR`, `$XDG_DATA_HOME/earth-native`,
`~/.local/share/earth-native`, `<prefix>/share/earth-native`,
`/usr/local/share/earth-native`, `/usr/share/earth-native`.
`active.json` names the texture set inside it; `weather/current.json` is the
live weather manifest written by the feed.

## Contents (8K build, ≈ 250 MB on disk)

| File | Format | Source |
| --- | --- | --- |
| `day-east.bc3`, `day-west.bc3` | BC3 sRGB + water mask, 2×4096² | NASA Blue Marble NG, Sept. 2004, topo + bathymetry |
| `night.bc4` | BC4 (sRGB-coded) 8192×4096 | NASA Black Marble 2016, grayscale lights |
| `clouds.bc4` | BC4 8192×4096 | NASA Blue Marble cloud composite |
| `height.bc4`, `normal-*.bgra` | BC4 / BGRA | GEBCO 2008 via NASA Visible Earth (derived normals) |
| `moon.bc1` | BC1 sRGB 4096×2048 | NASA SVS CGI Moon Kit (LRO) |
| `mercury.bc1` … `neptune.bc1` | BC1 sRGB, 8K/4K/2K | Solar System Scope (CC BY 4.0) |
| `saturn-ring.bgra` | radial strip | NASA/JPL ring boundaries, modelled optical depth |
| `stars.bc1` | BC1 sRGB 16384×8192, full mips | NASA SVS Deep Star Maps 2020 (16K HDR) |
| `tiling-noise.bgra` | 256² periodic fractal noise | generated |
| `provenance.json` | — | every source URL, SHA-256, download time and credit |

All maps are block-compressed offline with precomputed linear-light mip
chains (`pipeline/bcn.py`), so the GPU uploads blocks directly: with the
8K pack the renderer needs about 350 MiB of VRAM (the 500 m set
below ~560 MiB with its static virtual texture, ~2 GB without). Equirectangular rows are low-passed
along longitude by 1/cos(latitude) (`polar_resample`) so the poles do not
pinwheel.

## High-resolution Earth (500 m)

When present, these replace the 8K Earth maps (`src/data_dir.rs` finds them
in the data directory). They are baked offline by `tools/earth-bake`
(Rust, ISPC BC7/BC4/BC5 encoders):

| File | Format | Source |
| --- | --- | --- |
| `vt/earth-day-MM.earthvt` | BC7 virtual texture, 65536×32768, 256 px pages + 4 px gutters, water mask in alpha, ≈ 3 GB per month | NASA Blue Marble NG 500 m monthly "world" (2004, no baked relief), 8 tiles of 21600², water from GEBCO 2026 |
| `vt/earth-day.earthvt` | as above, one file for every month | Sentinel-2 cloudless 2016 (EOX) land, BMNG water mask (wettest month) and ocean (darkest month), BMNG January where Sentinel-2 has no data |
| `textures/night.bc4` | BC4 32768×16384, 13 mips | NASA Black Marble 2016 500 m grayscale |
| `earth-static.earthvt` (night layer) + `night-tail.bc4` | BC4 65536×32768, log2 radiance 0.5-1024 nW cm⁻² sr⁻¹ (11 stops), sidecar `color_space: linear` | Global NPP-VIIRS-like nighttime light, version 2, 2025 (Chen et al., Harvard Dataverse doi:10.7910/DVN/YGIVCD), 15″ annual radiance; `tools/night-viirs-bake` |
| `textures/clouds.bc4` | BC4 32768×16384 | NASA Blue Marble cloud composite (1 km) |
| `textures/relief.bc5` | BC5 normals 32768×16384 | GEBCO 2026 15″ grid |

```sh
cargo build --release --manifest-path tools/earth-bake/Cargo.toml
earth-bake day-vt --bmng DIR --month 200409 --gebco DIR --out earth-day-09.earthvt
earth-bake rgba-vt --raw earth.rgba --out earth-day.earthvt   # any 65536x32768 RGBA, alpha = water
earth-bake gray-bc4 --tiles A1,B1,C1,D1,A2,B2,C2,D2 --grid 4x2 --width 32768 \
    --color-space srgb --name NASA/night --out night.bc4
earth-bake relief-bc5 --gebco DIR --width 32768 --out relief.bc5
```


`--gpu` (day-vt, rgba-vt) runs the same ISPC BC7 kernel as a wgpu compute
shader (the `block_compression` crate) instead of on the CPU cores: equal
quality, about 1.5x faster on an RTX 3080 Ti against 32 CPU threads.

With these, stream the three finest levels of the night lights, cloud map
and relief instead of keeping 1.4 GB of them resident:

```sh
earth-bake static-vt --textures <texture set>   # ~2 s: re-tiles the blocks, no re-encode
```

This writes `earth-static.earthvt` (three layers, 256 px tiles; 1.5 GB on
disk) and `night-tail.bc4`, `clouds-tail.bc4`, `relief-tail.bc5` (the levels
from 4096 px down, 23 MB, always resident). When all four are present the
renderer streams the rest on demand (`EARTH_NATIVE_STATIC_VT_BUDGET_MB`,
default 96) and blends between the two nearest levels; the full-size maps
are no longer loaded (VRAM 2.0 -> 0.85 GB with the 500 m set).

**VIIRS-like night lights.** Black Marble 2016 is an 8-bit display product
that saturates at ~20-30 nW cm⁻² sr⁻¹: every city's urban area is one
plateau (Chicago's 85th and 97th percentiles are equal), so through a long
lens a city was a flat blob. The NPP-VIIRS-like annual composite keeps the
full range (suburbs 10-40, cores, airports and industry 100-400) at 15″:

```sh
# 2025_Version2.zip from doi:10.7910/DVN/YGIVCD (~100 MB; 12.5 GB unzipped)
tools/night-viirs-bake --viirs nppviirs_like_V2_2025.tif \
    --static-vt <texture set>/earth-static.earthvt --out <new set> --work <scratch>
```

It area-averages the radiance onto a 65536×32768 grid (~0.5 km at 45°),
builds the mips in radiance, encodes log2 radiance as BC4 and writes a new
`earth-static.earthvt` (6.1 GB; the NASA cloud map and the GEBCO relief are
carried over, their finest level upsampled 2x) and `night-tail.bc4` (its
sidecar says `color_space: linear`, which selects the decode). ~7 minutes,
~20 GB of scratch. The renderer streams four levels instead of three at
this size (every level finer than the 4096-wide tails).

**Lights on buildings.** The VIIRS-like product is smooth at 0.5 km
(instrument blur and blooming): a farmed valley's villages merge into one lit
strip (along the Nile every texel within ~15 km of the river is above 2 nW)
where ISS night photographs show separate villages between dark fields. The
JRC Global Human Settlement Layer says where the buildings are
(GHS-BUILT-S R2023A, epoch 2020, 3″ WGS84, built-up m² per cell; 348 tiles,
~3 GB, © European Union 2023, CC BY 4.0). `tools/settlement-grid-bake` sums
it onto a 131072×65536 grid as each cell's built-up share (17 GB float16,
~20 minutes); `night-viirs-bake --settlements` then scales each texel's light
by its built-up share over its neighbourhood's (~0.8 km; 15 % of the weight
uniform for roads and yards, 0.5 % counted everywhere for unmapped
buildings) and renormalises to the observed light over ~2.5 km. Only light
below 40-160 nW moves: brighter texels stay as observed, since refinery,
flare and port light is not where the buildings are (in the Rumaila oil
field near Basra one 10 %-built texel among flares had collected their
light, 309 → 2279 nW). Uniform weights change nothing: a city built up
everywhere keeps its streets and cores, and light with no buildings near
(flares, mines, ships) stays as observed. Light with nothing built within
~0.8 km but a town within ~2.5 km (the product's blooming over empty ground)
is carried onto the town's buildings (source fringe light along the Nile 0.84
→ 0.41 of observed). Along the Nile the fields between
villages lose most of their light (texels above 2 nW 21745 → 15393 in
24.5-27.5° N); totals stay within 1 % (Nile 0.990, Basra 0.998, Chicago
1.000). `night-viirs-bake --self-test` checks these properties.
Given a 65536-wide static VT it copies the cloud and relief layers as they
are:

```sh
tools/settlement-grid-bake --tiles <dir of GHS_BUILT_S_..._R*_C*.zip> --out built-131072.f16
tools/night-viirs-bake --radiance <work>/night-mip0.f32 --settlements built-131072.f16 \
    --static-vt <texture set>/earth-static.earthvt --out <new set> --work <scratch>
```

Sources: the Blue Marble NG "world" tiles
(`world.2004MM.3x21600x21600.{A1..D2}.png`, NASA Visible Earth, one record
per month), the Black Marble 2016 gray tiles
(`BlackMarble_2016_{A1..D2}_geo_gray.tif`, Earth Observatory record 144897)
and the GEBCO 2026 grid. None of this is in the release packs: a month is
~1.5-2 GB of PNG in and ~3 GB out.

Put the virtual textures in `<data dir>/vt/` (or the texture set itself) and
the `.bc4`/`.bc5` files, with their `.json` sidecars, in the active texture
set, next to the 8K maps they replace. The renderer loads the current
month's virtual texture, else the nearest baked month; `earth-native status`
reports its page cache as `vt_vram_mb`.

## Rebuilding the pack

```sh
python3 -m venv .venv && . .venv/bin/activate
pip install -r pipeline/requirements.txt
python3 pipeline/data_pipeline.py build          # downloads ~600 MB of sources once
```

Sources are cached in `<data dir>/sources` and re-verified by SHA-256.

## Live weather, clouds, aerosol, sea ice and aurora

`pipeline/data_pipeline.py watch` (the `earth-native-weather` service)
refreshes at least every 30 minutes by the wall clock (so at once after a
suspend, which the monotonic clock does not count), and as soon as GMGSI has
posted an hour newer than the clouds on screen (checked every 5 minutes):

- **NOAA GFS 0.25° analysis** (only the needed GRIB2 messages are fetched by
  byte range): cloud fraction × cloud water, CAPE and precipitation (where
  lightning flashes), low cloud, and skin temperature (the sea surface,
  which bounds the clear-sky infrared reference over open water).
- **NOAA GMGSI** hourly geostationary mosaics (visible and 10.7 µm infrared)
  for observed cloud cover, against clear-sky composites kept in
  `weather/clearsky.npz`. The visible image is stitched from five satellites
  that see the same ground from different sides, so its brightness steps at
  their seams (up to 0.4 in albedo at 93° E, where Himawari looks toward the
  Sun across Meteosat's sea); the step is measured across each seam and
  removed from the brighter side. A missing satellite segment arrives as
  counts of 255 (infrared) or 0 (visible) rather than the declared fill
  value; both are treated as missing, and the gap is filled from the GFS
  cloud field, feathered into the observation over ~2.5° so it leaves no
  seam. An infrared satellite sector more than 25 % flagged in the file's
  `dqf` within 60° of the equator is dropped whole (2026-11-03 16 UTC held
  Himawari as 0 counts, which set the night composite over East Asia to
  "330 K clear ground" for two days); a night composite warmer than 310 K
  is forgotten. Clear open water is a modelled reference (sky path radiance
  by view and solar angle plus each satellite's sunglint), not the
  composite, which drifts into a deck that sits for two days.
- **NOAA GEFS-Aerosols analysis** (GOCART, 0.25°): aerosol optical depth at
  440, 550 and 645 nm.
- **EUMETSAT OSI SAF** daily sea-ice concentration (OSI-401, 10 km polar
  stereographic grids, both hemispheres, via MET Norway THREDDS).
- **NOAA SWPC OVATION** aurora probability, which places the auroral oval.

It writes two checksummed textures and tells the renderer to reload them:
`fields.bgra` (1440×720: R cloud, G CAPE, B precipitation, A aurora) and
`clouds.bgra` (4096×2048: R cloud cover, G sea-ice concentration,
B (Ångström exponent + 0.5)/3, A √(τ₅₅₀/4)), with `clouds-props.bgra` beside
it (2048×1024: R cloud-top height / 16 km, G optical thickness, B ice share).
Each source is optional: without
it the renderer falls back to the NASA cloud map, the climatological haze or
open oceans, and aurora and lightning stay off.

**Observed cloud structure.** Each hour the weather job also writes
`clouds-detail.bc4` beside the cover (`pipeline/cloud_detail.py`, ~2 min,
~20-30 MB of JPEG tiles, ~2 GB of RAM at peak): 16384×8192 BC4 with its
mips (85 MiB of VRAM), the local structure of the 1 km geostationary imagery
for the GMGSI hour, from the public WMS of NASA GIBS (Himawari-9 band 3 and
13, GOES-19 and GOES-18 bands 2 and 13) and EUMETSAT EUMETView (MTG-I1 FCI
vis06/ir105, Meteosat-9 IODC vis006/ir108), visible where the Sun is 12° up
or more and infrared below. 0 marks texels without imagery (beyond 72° of
latitude, outside the disks, a satellite that was down), where the renderer
keeps its noise. `EARTH_NATIVE_NO_CLOUD_DETAIL=1` skips the step.

**Street-lamp mix.** `assets/lamp-mix.bgra` (512×256, 0.7°, compiled into the
binary) holds the share of street lighting that is high-pressure sodium per
country for 2016-2020, the era of the ISS night photographs the look follows.
`tools/lamp-map-bake --countries ne_50m_admin_0_countries.geojson --out
assets/lamp-mix.bgra` rasterises the table in the tool (a few values fitted
to cosma. footage by rendering the same regions and measuring lit pixels per
country, the rest estimated) onto Natural Earth 1:50m borders (public
domain). No global lamp-type survey exists; treat it as an estimate.

**Thin cloud veil.** The same hour's GOES-19 and GOES-18 cloud optical depth
(`ABI-L2-CODF`, 640 nm, 4 km, daytime algorithm; NOAA open data on AWS,
`noaa-goes19` and `noaa-goes18`, ~7 MB a full disk) is regridded by
`pipeline/cloud_veil.py` to the properties grid: the mean optical depth of
the thin pixels (τ < 4) in each 2048×1024 cell, thick pixels counted as 0
because the opaque cover draws them, each cell from the satellite that sees
it most squarely. It goes into the alpha of `clouds-props.bgra` as
255 × (1 − τ/4), so properties written before it read as no veil. Only
pixels with the Sun at least 6° up at the scan count (CODF also carries a
night retrieval, on ~58 % of the night disk). Outside the two GOES disks,
at night and beyond 66° from a sub-satellite point the veil is 0. ~7 s,
~14 MB of downloads and ~340 MB of RAM at peak an hour (measured);
`EARTH_NATIVE_NO_CLOUD_VEIL=1` skips it.

**Cloud motion.** A cover is 50-110 minutes old while it is shown (GMGSI
posts ~40 minutes after its hour; each 30-minute generation stays up until
the next). Before writing the textures the job moves the observation on to
the middle of the half hour it will be shown, by the GFS wind at each cell's
cloud top (`pipeline/cloud_wind.py`): the forecast nearest the observation,
UGRD/VGRD at 850, 700, 500 and 300 hPa (9 byte-range requests, 6.7 MB,
retried, 2 minutes at most), interpolated to the height in `clouds-props` R
and smoothed over ~100 km weighted by cloud cover. The cover (R of
`clouds.bgra`, and G when it holds cloud-top coldness instead of sea ice),
all of `clouds-props.bgra` with its veil, and the observed storms that steer
the lightning take the value upwind, bilinearly; the observed structure
(before BC4 encoding, where 0 means no imagery) the nearest texel (one
semi-Lagrangian step, at most 2 hours). Sea ice and aerosol stay where they
are. The manifest's `clouds_unix_utc` stays the observation time;
`clouds_carried_seconds` records the move. ~10 s and ~440 MB of RAM while it
runs (under the job's 2.9 GB peak). `EARTH_NATIVE_NO_CLOUD_WIND=1` skips it,
and a failed wind download leaves the cover where it was observed.

`data_pipeline.py aurora-preview --kp 7` swaps tonight's OVATION oval for a
synthetic storm of that Kp (Feldstein-Starkov-style boundaries in magnetic
latitude and local time), labelled `SYNTHETIC` in the manifest, to review the
aurora rendering when the real oval is quiet. The next feed update (at most
30 minutes) or `data_pipeline.py weather` restores the observation.

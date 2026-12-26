# Credits and data licenses

The code is MIT licensed (see `LICENSE`). The texture pack shipped with
releases is built by `pipeline/data_pipeline.py` from the sources below; the
exact URLs and SHA-256 of every input are recorded in its `provenance.json`.
NASA does not endorse this project.

| Data | Source | License / terms |
| --- | --- | --- |
| Earth surface | NASA Earth Observatory, Blue Marble Next Generation (2004 monthly composites, 500 m; 8K pack: Sept., topography + bathymetry), Reto Stöckli | NASA imagery, public domain; credit NASA Earth Observatory |
| Earth surface (single-season VT, 0.3 km detail from the zoom-8 tiles) | EOxCloudless https://cloudless.eox.at by EOX IT Services GmbH (Contains modified Copernicus Sentinel data 2016) | CC BY 4.0 |
| Night lights | NASA Earth Observatory / Suomi NPP VIIRS, Black Marble 2016 (grayscale) | Public domain; credit NASA Earth Observatory |
| Night lights (optional 500 m set) | Global NPP-VIIRS-like nighttime light, version 2, 2025 (Chen et al., Harvard Dataverse, https://doi.org/10.7910/DVN/YGIVCD); north of 53° N also NASA Black Marble, NOAA-20 VIIRS, through NASA GIBS | Cite the dataset; NASA data are free and open |
| Clouds | NASA Blue Marble cloud composite (Visible Earth) | Public domain; credit NASA |
| Relief | GEBCO Compilation Group (2026) GEBCO 2026 Grid; 8K pack: NASA Visible Earth, GEBCO 2008 | Public domain, free use with attribution to GEBCO |
| Moon | NASA Goddard SVS, CGI Moon Kit (LRO WAC/LOLA) | Public domain; credit NASA's Scientific Visualization Studio |
| Stars | NASA Goddard SVS, Deep Star Maps 2020 (Hipparcos-2, Tycho-2, Gaia DR2) | Public domain; credit NASA/Goddard SVS; Gaia data ESA/Gaia/DPAC (CC BY-SA 3.0 IGO) |
| Star catalogue | ESA, The Hipparcos Main Catalogue (1997), via CDS VizieR I/239 | Free use with acknowledgement; credit ESA Hipparcos |
| Mercury, Venus, Mars, Jupiter, Saturn, Uranus, Neptune | Solar System Scope textures (based on NASA mission imagery) | CC BY 4.0, https://www.solarsystemscope.com/textures/ |
| Weather | NOAA NCEP GFS 0.25° analysis (AWS Open Data) | Public domain (NOAA) |
| Live clouds | NOAA NESDIS Global Mosaic of Geostationary Satellite Imagery (GMGSI, AWS Open Data) | Public domain (NOAA) |
| Aerosol | NOAA NCEP GEFS-Aerosols analysis (AWS Open Data) | Public domain (NOAA) |
| Snow and lake ice | U.S. National Ice Center, IMS Daily Northern Hemisphere Snow and Ice Analysis at 1 km, Version 1.3 (NSIDC G02156, https://doi.org/10.7265/N52R3PMC) | Public domain (U.S. Government); cite USNIC and NSIDC |
| Snow cover (max-realism look) | NOAA-20 VIIRS NDSI snow cover, daily, from NASA's Global Imagery Browse Services (GIBS), part of the Earth Science Data and Information System (ESDIS) | Free and open; credit NASA GIBS / ESDIS |
| Sea ice | EUMETSAT OSI SAF sea-ice concentration (OSI-401), via MET Norway | Free and open; credit EUMETSAT Ocean and Sea Ice SAF |
| Ozone cross sections | Serdyuchenko, Gorshelev, Weber et al. (2014), IUP Bremen | Published data; cited, coefficients derived offline |
| Aurora | NOAA SWPC OVATION Prime forecast | Public domain (NOAA) |
| ISS orbit | CelesTrak general perturbations elements | Free for non-commercial use |

Software included or linked:

- `third_party/libsgp4` — SGP4 propagator by Daniel Warner, Apache-2.0 (license in that directory).
- Astronomy Engine by Don Cross (via `astronomy-engine-bindings`), MIT.
- Rust crates listed in `Cargo.lock`, under their respective licenses.

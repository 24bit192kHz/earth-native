# Credits and data licenses

The code is MIT licensed (see `LICENSE`). The texture sets that `earth-native data` fetches are made by the scripts in
`pipeline/` and `tools/` from the sources below, reprojected, joined and colour-corrected as [docs/DATA.md](docs/DATA.md)
describes. Nobody named here endorses this project.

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
| City lights on buildings | GHS-BUILT-S R2023A, Global Human Settlement Layer, European Commission JRC (https://doi.org/10.2905/9F06F36F-4B11-47EC-ABB0-4F8B7B1D72EA); used to place the measured light, not shown | CC BY 4.0, © European Union, 2023 |
| Mean cloud cover | NASA MODIS cloud fraction, monthly | Public domain; credit NASA |
| Saturn, Uranus, Neptune; the colours of Jupiter | Hubble Space Telescope, OPAL programme (text below) | Free use with acknowledgement |
| Jupiter | Björn Jónsson, The Planetary Society, from NASA/JPL/SwRI/MSSS images (Cassini, Juno); changed here: planetocentric rows, colours from Hubble | CC BY 3.0, https://www.planetary.org/space-images/merged-cassini-and-juno |
| Saturn's rings | NASA PDS VG_2801, Voyager 2 photopolarimeter occultation | Public domain |
| Mars | USGS Astrogeology, Viking global mosaic; relief: NASA MOLA (Mars Global Surveyor), NASA PDS | Public domain |
| Mercury | USGS Astrogeology, MESSENGER MDIS global mosaic (NASA/JHUAPL/Carnegie Institution) | Public domain |
| Venus; the colour of Mars and Mercury | Solar System Scope textures (based on NASA mission imagery) | CC BY 4.0, https://www.solarsystemscope.com/textures/ |
| Moons, Pluto, Charon, Ceres, Vesta | USGS Astrogeology global mosaics; NASA Photojournal PIA17214 (Mimas) and PIA07775 (Phoebe), NASA/JPL-Caltech/SSI; NASA 3D Resources (Deimos, the moons of Uranus); New Horizons colour from NASA PDS (NASA/JHUAPL/SwRI); Ceres and Vesta: NASA/JPL-Caltech/UCLA/MPS/DLR/IDA | Public domain; credit as named |
| Colour of Europa, Ganymede, Callisto | Planetary maps created by Björn Jónsson (https://bjj.mmedia.is/) from NASA/JPL Galileo and Voyager images | Free use; credit Björn Jónsson |
| Places | GeoNames, https://www.geonames.org; Natural Earth | CC BY 4.0; public domain |
| Places on the other worlds | Gazetteer of Planetary Nomenclature, International Astronomical Union (IAU) Working Group for Planetary System Nomenclature, kept by the USGS Astrogeology Science Center (https://planetarynames.wr.usgs.gov) | Public domain; credit IAU and USGS |
| Positions of moons and small bodies | JPL Horizons; rotation and shapes: NAIF `pck00011.tpc`; masses: NAIF `gm_de440.tpc` | Public domain; credit NASA/JPL |
| Weather | NOAA NCEP GFS 0.25° analysis (AWS Open Data) | Public domain (NOAA) |
| Live clouds | NOAA NESDIS Global Mosaic of Geostationary Satellite Imagery (GMGSI, AWS Open Data) | Public domain (NOAA) |
| Aerosol | NOAA NCEP GEFS-Aerosols analysis (AWS Open Data) | Public domain (NOAA) |
| Snow and lake ice | U.S. National Ice Center, IMS Daily Northern Hemisphere Snow and Ice Analysis at 1 km, Version 1.3 (NSIDC G02156, https://doi.org/10.7265/N52R3PMC) | Public domain (U.S. Government); cite USNIC and NSIDC |
| Snow cover (max-realism look) | NOAA-20 VIIRS NDSI snow cover, daily, from NASA's Global Imagery Browse Services (GIBS), part of the Earth Science Data and Information System (ESDIS) | Free and open; credit NASA GIBS / ESDIS |
| Sea ice | EUMETSAT OSI SAF sea-ice concentration (OSI-401), via MET Norway | Free and open; credit EUMETSAT Ocean and Sea Ice SAF |
| Ozone cross sections | Serdyuchenko, Gorshelev, Weber et al. (2014), IUP Bremen | Published data; cited, coefficients derived offline |
| Aurora | NOAA SWPC OVATION Prime forecast | Public domain (NOAA) |
| ISS orbit | CelesTrak general perturbations elements | Free for non-commercial use |

**Hubble's OPAL programme.** This work used data acquired from the NASA/ESA HST Space Telescope, associated with
OPAL program (PI: Simon, GO13937), and archived by the Space Telescope Science Institute, which is operated by the
Association of Universities for Research in Astronomy, Inc., under NASA contract NAS 5-26555. All maps are available
at http://dx.doi.org/10.17909/T9G593.

Software and type included or linked:

- `third_party/libsgp4` — SGP4 propagator by Daniel Warner, Apache-2.0 (license in that directory).
- Astronomy Engine by Don Cross (via `astronomy-engine-bindings`), MIT.
- The web version's clock (`web/fonts`, made by `web/font.py`): letters of Amiri, © 2010-2022 The Amiri Project Authors,
  and Vazirmatn, © 2015 The Vazirmatn Project Authors, redrawn on a pixel grid; its large digits are our own. SIL Open
  Font License 1.1.
- B612 typeface (`tools/earth-control/fonts`), © 2012 The B612 Project Authors, SIL Open Font License 1.1.
- Rust crates listed in `Cargo.lock`, under their respective licenses.

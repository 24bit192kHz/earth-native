# Physics and verification

earth-native renders analytic spheres/ellipsoids with one fullscreen triangle
per pass (stars, then the body), so the cost is per pixel, not per vertex.
Everything below runs in the fragment shaders `shaders/earth_textured.frag`
(Earth), `shaders/earth.frag` (Moon and planets) and
`shaders/stars_textured.frag` (sky).

## Sky geometry

- **Ephemerides:** Astronomy Engine 2.1.19 (offline VSOP87/ELP) gives the
  Sun, Moon and planet positions, apparent sizes, lunar phase, Greenwich
  apparent sidereal time and the IAU rotation axes of every body.
- **Units:** WGS84 equatorial radius 6378.137 km, AU 149 597 870.7 km (IAU
  2012), solar radius 695 700 km, lunar radius 1737.4 km, NASA/JPL planetary
  radii and polar flattening.
- **Planet frames:** each body uses its IAU pole and prime meridian, so its
  subsolar point moves at its own solar-day rate (checked in tests: Jupiter
  ~36°/h, Uranus ~21°/h, Neptune ~22°/h, Venus and the Moon < 1°/h).
- **ISS:** the Earth camera can follow the ISS, propagated with SGP4 from
  CelesTrak elements. The renderer's Earth is a sphere whose maps are laid
  out by geodetic latitude as the angle and whose local vertical is the
  sphere normal there, the direction the ellipsoid normal really has; the
  ISS is placed at SGP4's geodetic latitude on it. (Until 2026-11-06 it took
  the geocentric angle of its position vector, which put the ground under it
  up to 0.18°, ~20 km, toward the equator.)

Verified against JPL Horizons (2026-09-27 17:58:10 UTC):

| Quantity | earth-native | JPL Horizons |
| --- | --- | --- |
| Subsolar point | 91.82°W, 1.85°S | 91.82°W, 1.85°S (RA − GAST) |
| Sun distance | 149 933 000 km | 149 932 500 km |
| Sublunar point | 99.00°E, 10.64°N | 99.00°E, 10.64°N (geocentric) |
| Moon distance | 375 675 km | 375 683 km |
| Moon illuminated | 98.549 % | 98.550 % |

The Moon's face, checked the same way (2026-09-29 21:56:32 UTC): sub-Earth
point (libration) 2.414°W, 6.573°S against Horizons' 2.416°W, 6.575°S;
position angle of its north pole 343.70° (343.70°); phase angle 41.806°
(41.806°); illuminated 87.270 % (87.270 %); distance 58.113 Earth radii
(58.111).

**The planets and the flights between them** (2026-11-08). Every body
lives in one scene frame, the longitude-mirrored Earth-fixed frame the
camera's right = up x forward is screen-right in. Until then only the Earth
used it: the other planets were drawn east-west reversed (on Mars, Arsia
appeared east of Ascraeus), and the star catalogue and Milky Way, built
for the unmirrored frame, were the mirror image of the sky about the
Greenwich meridian plane even from the Earth: right only when the view lay
near that plane (Regulus 156.7 degrees from the Sun six hours after their
2026-08-23 conjunction, where it is 0.47 degrees away; test
`the_sky_is_not_mirrored_at_any_hour`).

- Places: Astronomy Engine positions for every planet, the Moon and the
  Sun (within 2e-4 of JPL Horizons' ranges), Jupiter's four big moons (E5
  theory). Rotation: IAU (WGCCRE) poles and prime meridians; the sub-Earth
  and sub-solar points of Mercury to Neptune and the Moon agree with
  Horizons to 0.06 degrees once light time is applied as Horizons does
  (the renderer shows each planet as it is, not as delayed light from the
  Earth shows it: Jupiter's features at 45 minutes' light time differ by
  27 degrees of rotation from a telescope's view). Maps: east-positive,
  0 degrees at the centre (checked on Mars: Olympus Mons, Valles
  Marineris, Syrtis Major, Hellas; Mercury: Kuiper, Caloris).
- Light: every body is lit by the sunlight at its own distance (1/r^2:
  Jupiter 1/27, Neptune 1/900), each map scaled to the body's true albedo
  (A = p (2k + 1) / 2 for Minnaert's k, p for Mercury's regolith, from the
  NASA geometric albedos; the maps are display-stretched, Mercury's twice
  too bright). Venus keeps a fifth of its cloud map's contrast (visible
  markings are a percent or two). Jupiter, Saturn, Uranus and Neptune have the
  colours of Hubble's calibrated OPAL maps, seen in sunlight taken as white
  ([DATA.md](DATA.md)); so Neptune is the pale blue of Irwin et al. 2024 and not
  Voyager's stretched deep one. The camera exposes each planet as a photographer would there:
  sunny 16 scaled by the sunlight, up to 1.5 stops more for a dark
  subject (Venus -0.9 EV, Mars +2.2, Jupiter +4.8, Saturn +6.5, Uranus
  +8.6, Neptune +9.8). Stars show at a night exposure only.
- Saturn's rings: normal optical depth from Voyager 2's PPS occultation of
  delta Scorpii (NASA PDS, 10 km), particle albedo by region (C ring and
  Cassini Division ~0.25-0.3, A and B ~0.55-0.6); lit face Lommel-Seeliger
  mu0 / (mu0 + mu), unlit face by diffuse transmission, so the dense B ring
  is dark from the unlit side; planet shadow on the rings, ring shadow on
  the planet.
- The other bodies in view (the planets, Jupiter's moons, from elsewhere
  the Earth and the Moon) are drawn by the star pass: a point holding the
  whole flux of a Lambert sphere of the body's albedo spread over the lens
  blur, or once it spans a pixel a sunlit disc. Jupiter from the Earth
  comes out at magnitude about -2.5, Ganymede about 4.6.
- Flights (`wayland/glide.rs`): every change of view is one move from the
  view that was to the view that will be, along a curve laid out in J2000
  (the scene turns with the Earth; a distant planet sweeps 44 000 km a
  second through it). Both ends are the live views themselves, their own
  motion included, computed anew each frame: the last picture of a move and
  the first after it are the same (tests: under 1e-6 of the distance over 20
  pairs of worlds and four kinds of view). The speed is proportional to the
  distance from the nearer body (an exponential zoom out and in, a quick
  cruise; at most 10 s). The camera turns once to face where it goes and
  once to the attitude it arrives in, at most 1.8 degrees in a sixtieth of a
  second. A whole-globe view is reached on the sunlit side (at least 36
  degrees from the Sun's own direction, so that craters and edges have
  shadows, and over the feature worth seeing where the Sun allows it). The
  nearer body is the drawn one; they trade places mid-cruise, where both are
  a pixel or less, and the camera opens to the stars between 50 and 400
  radii out. Until 2026-12-26 a flight ended in an attitude of its own, and
  the picture jumped to the view.
- Low orbit (`wayland/low_orbit.rs`, `camera orbit`): at any world but the
  Sun, the height that shows as much of it as the ISS sees of the Earth
  (420 km over 6378, 6.6 % of the radius: Mars 224 km, the Moon 114 km),
  higher where that would be inside the air or nearer than the map carries
  (Titan 1000 km, over its haze; Jupiter 11 %; bodies under 120 km across
  their radius 40 %). The orbit is the circle gravity gives it (GM from
  NAIF's `gm_de440.tpc`; mean density for bodies without one), so Jupiter is
  rounded at 40 km/s in 3.5 hours. It starts over the best-known sunlit
  place, tilted to pass over it; about a third of every orbit is night, and
  the night side of a world without lights is black.
- Places (`assets/landmarks.tsv`): the names of the IAU's Gazetteer of
  Planetary Nomenclature, planetocentric like the maps, and the giants'
  storms and belts where they are on the maps installed.

**The Moon as a body** (`shaders/moon_body.glsl`, drawn by the star pass):
a sphere of 1737.4 km at its Astronomy Engine place, ray traced from the
camera wherever it is, so it hides the Earth from beyond it and the Earth
hides it from here (the Earth pass leaves the pixels the Moon covers, with
an anti-aliased limb). The LROC colour map is sampled east-to-the-right in
the IAU body frame; until 2026-11-07 the sky Moon was drawn mirrored
east-west (Crisium on the wrong limb). LOLA relief: unit normals at
1.33 km and heights at 2.67 km a texel, shadows marched toward the Sun's
azimuth near the terminator (14 steps out to 420 km, soft over the Sun's
disc, peaks past the terminator lit), shadowed floors at 6 % of the sunlit
level (bounce from sunlit walls). Photometry: Lunar-Lambert with McEwen's
phase-dependent weight, an albedo fall of 0.008 mag per degree and a 40 %
opposition surge, which integrated over the disc follows Allen's phase
curve within 0.3 stops to 120° (90°: 0.089 of full, Allen 0.091).

Cameras: `camera moon` orbits the Moon in a frame that keeps the Earth in
place; `camera artemis` rides Orion's flown path (JPL Horizons -1024,
Moon-centred ICRF states every 5 minutes, cubic Hermite, within 2 m of
Horizons near the Moon; `assets/artemis2-orion.csv`). Against the crew's
Nikon D5 frames of 2026-04-06 (art002e009284-021278, EXIF times, lenses),
rendered at their time and lens and registered by roll and offset only
(correlation 0.92-0.98): the Earth sits on the limb where it does in the
photos, at 1.773° across (geometric 1.770°; the photos imply the zoom's
"400 mm" is 384 mm at infinity). A Moon over ~1° across is metered by the
CPU over the meter grid and exposed as the crew shot it, 1/1000 s at f/8,
ISO 400 (EV100 14, a stop over sunny 16), at every phase: its 85th
percentile is sRGB 0.289 and 0.271 where the photos read 0.297 and 0.239.
Far from the Earth (20-40 radii) the ISS grade and the night series give
way to the plain exposure, and stars are gated by the exposure, not by
the ground's daylight.

A pixel test at 2024-04-08 18:18 UTC puts the rendered equatorial terminator
within one 0.94° sample of the Horizons prediction, and the total-eclipse
lunar shadow falls over Mexico and Texas as in the DSCOVR/EPIC image of that day.

## Earth

- **Atmosphere:** physically based multiple scattering. `src/sky.rs` bakes
  the Bruneton & Neyret (2008) transmittance table (256×64), Hillaire's
  (2020) multiple-scattering table (32²) and a ground/cloud-top sky
  irradiance table (64×16) at startup; the shader marches every view ray
  through the 100 km shell, lighting each sample by the Sun and (at night)
  the Moon. Air: Rayleigh scattering (Bodhaine et al. 1999 dispersion,
  13.6e-3 km⁻¹ at 550 nm, 8 km scale height). Ozone: Chappuis absorption
  (Serdyuchenko/Gorshelev 2013 cross sections at 223 K) in a 25 km layer of
  ~300 DU. Aerosol: Cornette–Shanks g = 0.68, single-scattering albedo 0.94,
  3.0 km scale height: boundary-layer haze and the free troposphere's. With a
  1.8 km scale height the lower half of the daylit limb was pure Rayleigh
  blue, where ISS footage shows a pale haze layer under the blue (limb R/G at
  half its peak brightness 0.20-0.58 in three videos). Units: a white
  Lambertian surface under a zenith Sun at 1 AU is 1.
- **Light reflected and then scattered forward:** the march's
  transmittance removes everything the air scatters out of a view ray, and
  the multiple-scattering table returns the part that came from the ground
  only as the haze of a grey 0.12 ground. In reality most of the light the
  ground reflects and the air then scatters forward still reaches the camera
  from about the same place, in the ground's colour. The shader adds the
  difference, `(exp(τ_fwd/μ) − 1) × (L_ground − 0.12 E)`, with two-stream
  forward fractions (Rayleigh ½, aerosol 0.91 × its albedo), for the ground
  and, through the air above them, for cloud tops. Against a
  successive-orders radiative-transfer solution of the same atmosphere
  (scalar, plane-parallel, Lambertian ground) the term is within ~5 % near
  nadir and ~10 % at 70°. From DSCOVR's distance the Sahara's blue/green
  went from 1.02 to 0.95 in scene light (the solution gives 0.89) and the
  open sea's brightness relative to cloud from 0.097 to 0.066 (EPIC 0.066).
  EPIC's natural-colour product itself reads the desert at 0.67: fitted
  channel by channel against the render it is a gain plus an offset shaped
  like Rayleigh haze (blue/green 2.2, red/green 0.40), i.e. it removes most of
  the haze, so it is no reference for the desert's colour.
- **Colour bands, not wavelengths:** every coefficient is its spectrum
  averaged over one sRGB colour-matching function (CIE 1931 via the
  Wyman–Sloan–Shirley fit and the sRGB matrix) under a 5778 K Sun, which is
  exact for thin paths. With single wavelengths (650/550/450 nm) ozone
  absorbed green more than red, although the red band spans the 603 nm
  Chappuis peak, and long grazing paths turned magenta. With bands, a ray
  grazing 20 km up transmits blue > green > red (the blue ozone band above the
  orange sunset layer; Hulburt 1953), and the far haze turns from lavender to
  blue. Over the open ocean in the reference ISS video (linear red/green of
  the haze 0.53), the render went from 0.70 to 0.46.
- **Aerosol, live:** the NOAA GEFS-Aerosols analysis (GOCART, 0.25°, every
  6 h) gives the 550 nm optical depth and the 440–645 nm Ångström exponent
  (dust ≈ 0.2, smoke and pollution ≈ 1.5). Each ray takes the load where it
  meets the haze layer (its ground point, or the tangent point at the limb).
  Sunlight at the ground is dimmed and reddened by the local excess over the
  tables' climatology (τ = 0.18, α = 0.5), and what that excess scatters goes
  into the diffuse sky. Without the feed, the climatology is used.
- **Solar eclipses:** the exact area overlap of the solar and lunar discs as
  seen from every surface/cloud point dims direct light and skylight.
- **Seasons:** the sharp ground map is one cloudless composite, green all
  year. With the monthly MODIS NDVI climatology installed
  (`pipeline/vegetation_climatology.py`), the weather job sends, per 0.25°
  cell, the share of the place's summer green that is gone today: the green
  share of the ground is read linearly from NDVI between 0.15 (no green
  leaves) and 0.90 (closed canopy), and the share gone is 1 − today's /
  the greenest month's. The shader turns the map's green texels (by
  (G − R) / (G + R), 0 to 0.2) toward what is left without leaves: dry
  grass and stubble reflect about 3.2, 1.5 and 2.2 times a green field's
  red, green and blue, bare branches and litter 2.2, 1.0 and 1.5 times a
  canopy's (bright texels take the first, dark ones the second). Rock, soil
  and towns keep their colour. Snow lowers NDVI as well and reads as fully
  dormant, which is what lies under it; evergreen conifers are browned with
  the rest there (a known error, mostly under the snow layer). Texels the
  map shows brown (a dry-season mosaic) are not turned green in their wet
  season. The season is today's, also when the scene's clock is moved.
- **Surface:** NASA Blue Marble Next Generation at 500 m, the current
  month's composite (snow and vegetation follow the season; the nearest
  baked month stands in), streamed as a 65536×32768 BC7 virtual texture
  (256 px pages, GPU feedback). Relief is shaded from GEBCO 2026 15″ normals
  (BC5, 32768×16384) and exaggerated with distance (2.5 × 1.3^mip), as the
  eye reads it from orbit. The open ocean uses Case-1 water-leaving
  reflectance averaged over the sRGB colour bands (single wavelengths made
  deep water 1.7x too dark and navy against the footage) plus Cox–Munk
  sunglint and the Fresnel reflection of the sky, brighter toward grazing
  views where the mirrored ray meets the bright sky near the horizon. Calm
  streaks and slicks, from a few km to a few hundred (the clouds' fractal
  stretched 4:1 along the mostly zonal winds, read ~4 km fine), glint up to
  1.45x brighter and rough water down to 0.55x: the texture of ISS sunglint,
  where one 7 m/s everywhere drew a smooth even glow. The glint's width is
  the wind's: the slopes of the sea spread as 0.003 + 0.00512 U (Cox and
  Munk), with U today's 10 m wind from NOAA GFS (0.25°, in the blue channel
  of the snow texture, `pipeline/surface_state.py`; 7 m/s where not known).
  A calm sea mirrors the Sun small and bright, a gale spreads it wide and
  dim. Whitecaps cover 2.95·10⁻⁶ U^3.52 of the water (Monahan and
  O'Muircheartaigh) at a reflectance of 0.22 (Koepke): nothing at 7 m/s,
  +0.01 at 15, +0.025 at 20. Light scattered through a cloud makes no glint, so a
  cloud's shadow takes all of it, and the glint is a quarter desaturated (the
  camera's saturation boost tinted it peach). Blue Marble
  has no sea ice, so the daily EUMETSAT OSI SAF concentration (10 km, both
  poles) lays pack ice over open water (albedo 0.70/0.75/0.80, no glint).
- **Clouds, live:** hourly NOAA GMGSI geostationary mosaics (visible by day,
  10.7 µm infrared by night, ~8 km). Cloud is what is brighter than clear
  ground (visible) or colder than it (infrared). Clear land is a decaying
  composite of the darkest and warmest recently seen there (it relaxes a
  fifth as fast under cloud the infrared sees, so it keeps the ground rather
  than becoming a deck that sat for two days); clear open water is modelled:
  sky path radiance by view and solar cosine plus each satellite's sunglint,
  fit to the darkest 5 % of ocean pixels in 24 hourly mosaics (~0.03 at
  nadir, 0.14 at the specular point). Over the sea the infrared reference may
  not be colder than the GFS sea surface minus 10 K. Infrared sectors that
  are mostly fill are dropped whole, and a night composite warmer than 310 K
  is forgotten. The mosaic joins five satellites along fixed meridians
  (178.2° W, 106.1° W, 37.7° W, 22.7° E, 93.1° E), and the one looking
  toward the Sun reads clear sea and haze up to 0.4 brighter than its
  neighbour: the offset is measured across each seam and taken off the
  brighter side. GFS low cloud (softened over ~40 km) fills in warm low
  cloud at night, and GFS covers the poles beyond the mosaic.
  Cover is the share of each pixel that is cloud, linear in the brightness
  excess (broken cumulus mixes in-cloud albedo ~0.4 with the sea); with it
  come the cloud's top height (how much colder than the surface, 6.5 K a
  km), optical thickness (in-cloud albedo by day, height at night) and ice
  share (high and thin).
  Where inside a pixel the cloud sits comes from noise projected triplanar
  from the sphere (no lat/lon shear), made of channels that are each normal
  (mean 0.5, sd 0.15) and independent: cumulus cells (domes 0.3-2.8 km
  across, a power law n(D) ~ D^-2.5 with heights independent of size,
  clustered and joined by a smooth maximum: at low cover many small
  cells show, as in ISS photos, where lognormal domes whose height grew
  with size showed only the broad tops of the biggest; puff diameter
  median 0.39 km against the registered photo ISS075-E-200251's 0.34,
  was 0.71), a 1/f² fractal with
  nothing finer than 1.6 km, and fibres stretched 6:1. Broken cloud is
  cells grouped by the fractal into clusters with lanes, a deck the
  fractal's rifts with cells as lumps, ice cloud fibres; a fine octave at
  ~280 m frays every edge. Nothing in it is larger than ~25 km, so structure
  at the data's scales is the data's (the static 2002 NASA cloud map is no
  longer mixed in). Where geostationary imagery of the same hour exists
  (`clouds-detail.bc4`, pipeline/cloud_detail.py: the 1 km red visible band
  by day, the 10.4 µm window by night, from Himawari-9, GOES-19, GOES-18 via
  NASA GIBS and MTG-I1 and Meteosat-9 via EUMETView, each 2.4 km texel from
  the satellite that sees it most squarely) the field is that imagery's own
  structure, standardised over ~7 km on each satellite's image before the
  mosaic (no step at the seams) and mapped onto the same normal
  distribution, so the cut keeps the observed cover and puts the cloud where
  the imagery is brightest or coldest: the real cells, streets and edges
  down to 2.4 km (B-spline upsampled), summed with the noise at 0.6 of its
  weight as the lumpy texture below that. The visible band is used over
  water only (over land bright desert and salt lakes outranked cloud), the
  infrared over land and at night, and flat neighbourhoods (open sea, a
  uniform deck: standardised JPEG noise there cut random holes) are left to
  the noise. Against Himawari-9's 1 km image of the Coral Sea at the same
  minute (2026-11-06 01:00 UTC, nadir views from 420 km) the cloud mask's
  overlap went from 0.19 to 0.27 (40° lens) and from 0.06 to 0.19 (12°), the
  correlation of the blurred masks from 0.57 to 0.64 and 0.22 to 0.56.
  Against two ISS photographs registered to the map (ISS075-E-198901 and
  -200251: pitch and roll from the limb, heading and position against
  GOES-19's 1 km image of the same minute; the catalogued nadir of both was
  ~600 km off) the observed structure doubled the correlation of the
  high-passed brightness above a 60 km-shifted baseline on 198901 (0.11 to
  0.24) and left it unchanged on the scattered cumulus of 200251;
  skewed cumulus brightness is mapped through its own distribution first
  (as a plain z-score the cut found 1.9 % cloud for a 5 % cover). The field is cut at the normal quantile of (1 − cover),
  with the sd the pixel's mip leaves (measured per channel), so the cloudy
  area keeps the observed fraction near and far. Edges are a pixel or two
  wide, softer on ice cloud; how far the field rises above the cut is the
  albedo (grey fringes 0.62, white cores 0.93) and, without the fine octave,
  the relief that shades the tops. Thin cloud is drawn translucent
  (opacity down to 0.3, albedo down to 0.65 of thick cloud). Thin cloud the
  opaque cover leaves out (a cirrus veil brightens the sea by only a few
  hundredths, under the cover retrieval's floor) comes from GOES-19/18
  optical depth: reflectance R = (1 − g)τ / (2 + (1 − g)τ) with g ≈ 0.8
  (two-stream, ice), shaped by the imagery's structure and drawn over what
  the cut leaves clear. At the registered photos' pixels, where they show
  thin cloud (18-27 % of the views; GOES-19 flags 75 % of them cloudy at a
  median τ of 1.0, and the cover read 0 in 38 %), it raised our brightness
  above clear sea by 18-20 %. Each cloud sits
  at its observed top height (one parallax step from the mean 5.5 km
  shell), and its shadow falls from there: a 1.5 km cumulus casts it ~3 km
  out at 30° of Sun, not 9.5 km. Thick cloud blocks ~90 % of the direct
  beam. Clouds have sides, so a field of fraction f hides
  1 − (1 − f)^(1 + 0.25 tan θ) of the ground at view zenith angle θ. Once a
  pixel spans more than ~2-10 km the observed cover is shown as the fraction
  it is, textured by the low-passed field. The observation is drawn where
  its clouds are now, not where they were: the weather job carries cover,
  properties, veil and structure along the GFS wind at each cloud's top to
  the middle of the half hour it is shown (pipeline/cloud_wind.py; the
  cover is otherwise 50-110 minutes old, and over a storm track a frame
  matched its data hour at 0.58 but the satellite 70 minutes later at
  0.10). On 2026-09-28 over the western Atlantic it doubled the map's
  high-passed correlation with GOES-19 85 minutes later (0.12 to 0.24); in
  rendered ISS frames, where the sub-grid texture does not move with the
  data, 0.652 to 0.664 (0.661-0.662 at the +-15 min a 30-minute job leaves).
  Doing the same per pixel in this shader (one wind fetch a pixel) cost
  1.5-4 % of the Earth pass, so it is done once a job in the pipeline.
  Without the feed, the NASA composite is shown as it is.
- **Night:** VIIRS-like 2025 annual radiance (Chen et al., version 2) at
  ~0.5 km (stored 65536×32768 as log2 radiance), its light moved onto the
  buildings of the JRC settlement layer (GHSL 2020, 90 m) within ~1.6 km
  (~0.8 km and 15 % left in place until 2026-11-06 left northern India a
  carpet: pixels at 3-10 % of the peak 14 % against "The Blue Pearl III"'s
  9-11 %, now 11 %):
  the product's blur merges a farmed valley's villages into one lit strip,
  where ISS night photographs show villages between dark fields (cities,
  built up everywhere, are unchanged). Black Marble 2016 (an
  8-bit display product, still the fallback) saturates at ~20-30 nW cm⁻²
  sr⁻¹ and drew every city's urban area as one plateau. One unit of
  `CITY_RADIANCE` is 25 nW, Black Marble's saturation level, so suburbs,
  towns and villages keep the brightness calibrated on ISS footage (the
  carpet of villages and roads, lit share of northern India's ground
  ~32-36 % in 2024-26 footage), while cores, airports and industry rise
  4-16× above them as VIIRS measures, and Chicago's mile grid of arterials
  shows through a 40° lens. Black Marble is decoded with a gentler curve
  than sRGB at the faint end (exponent 1.6). Lamp colour follows per-country
  shares of three lamp types for the era of the ISS night photographs the
  look follows (2016-2020; assets/lamp-mix.bgra from tools/lamp-map-bake on
  Natural Earth borders): high-pressure sodium (orange), a cool green-cyan
  lamp (mercury vapour, cool-daylight fluorescent and cool LED, which a
  camera draws with little red) and white LED. They are measured from
  "The Blue Pearl III" by chapter, located by the film's own chapter list
  (an earlier fit had taken Japan and Greece frames for Italy and the
  Pearl River Delta for Korea and Taiwan): the Gulf sodium 0.9; Greece and
  Turkey 0.35; Cyprus, Israel and Palestine 0.35-0.4; Egypt 0.15 (+0.1
  cool); China by province where the film shows it (Guangdong 0.1 with 0.4
  cool, the Yangtze delta 0.68 with 0.12; elsewhere 0.35 with 0.1); Japan 0.5 (+0.45 cool, little white LED); India
  0.06 and Pakistan 0.1, with 0.65 and 0.55 cool. Elsewhere they are
  estimated by country and subregion (one global 15 % sodium share drew
  every city cream). The cool lamp is the footage's own white with red cut
  to ~0.76, alike in India, Japan and the Pearl River Delta (in India
  (0.69, 1, 0.97) and (0.72, 1, 1.14), linear R, G, B); about 20 % of its
  blue is lost on the way up, more through haze. Rendered against the
  footage (linear red/green and blue/green of lit pixels, background
  subtracted, same regions at the same obliquity): India 0.90 / 0.74 against
  0.81-0.92 / 0.95-1.02 (before: 1.71 / 0.38, 66 % of the light orange
  against the footage's 1-7 %); Greece and Turkey 1.28 / 0.62 against
  1.12-1.41 / 0.78-0.93 (1.66 / 0.34); Japan 1.11 / 0.70 against
  1.01-1.09 / 0.56-0.68; the Gulf 1.76 / 0.21 against 1.63-1.86 /
  0.25-0.36. India's blue stays short because the renderer draws the
  day's aerosol (smoke over the Ganges plain in November, optical depth
  ~0.3, Angstrom 1.7) and the footage's India sequence is also graded
  cooler than its other chapters. High-pressure sodium gives a camera little
  blue (bright cores 1 : 0.58 : 0.07), and at night the grade keeps the
  lamps' colours (below). Lamps change by district, not by pixel: each
  ~4.9 km district draws one lamp type with the country's shares as its
  odds (an invented map; only each country's mean is measured), blended
  over a district's width and faded to the mean once a pixel spans a
  district, so mixed countries show the footage's patchwork of orange,
  white and cyan towns and the globe does not shimmer. Through a long lens
  each district subdivides into 0.6 km eighths that mostly keep its lamp
  (Chicago at 12° drew 4.9 km orange and white camouflage where
  ISS075-E-106201 shows orange arterials through white neighbourhoods). Guangdong renders
  0.98 against 0.98-1.10 and Jiangsu/Zhejiang 1.40-1.42 against 1.35-1.49
  (one national value drew them 1.20 and 1.15-1.19). Light diffused by air or cloud (the halo over a city, low cloud
  lit from below) keeps the local lamps' mixed colour. City light
  under a cloud comes through it at the light map's own ~1 km (about the
  cloud's thickness), dimmed by what the cloud reflects back down
  (1 − 0.8 × albedo); blurred over 48 and 176 km, as before 2026-11-06, it
  lit every deck within ~100 km of a town grey, and moonless desert cloud
  near the Nile and over Lake Michigan showed as bright patches where ISS
  night footage (cosma. "The Blue Pearl III", 21:10) is black. Moonlight
  from Allen's lunar phase law and distance, in the Moon's own colour
  (sunlight off a reddish Moon, 1.10 : 1 : 0.78 in R : G : B), as a
  daylight-balanced camera records it: moonlit Arabia renders warm brown as
  in cosma.'s "Orbit" (brightest moonlit surfaces sRGB 0.243, 0.224, 0.188
  against 0.243, 0.208, 0.188); an eye-like blue tint before 2026-11-06
  turned it grey. Airglow is integrated as limb
  columns of four layers: O(¹S) 557.7 nm at 97 km (which a camera records
  teal green), Na D at 91 km, the OH Meinel red at 87 km (the thin amber line
  under the green one) and O(¹D) 630 nm at 250 km, ~60 R at middle latitudes
  and ~300 R within ~18° of the magnetic equator (the red-orange band ISS
  footage shows above the line). The line is shown at 4× its brightness
  under the night exposure (15× until 2026-11-06, which against the city
  lights of the cosma. "Orbit" and "The Blue Pearl III" night sequences was
  ~4.6× brighter than theirs, with a broad olive band under it); seen
  against the ground the column keeps the ground's own exposure, or the
  slant column near the horizon painted the moonless ground olive. A limb ray's far crossing is dimmed by the
  air below its tangent point, so the band fades into the ground as in the
  footage instead of ending in a hard step. Like the stars it is gated by
  the daylight at the camera's nadir and shown as a night series at EV 17
  records it, whatever the camera's exposure.
- **Aurora:** a volumetric march from 90 to 400 km (~25 km steps, 10-40).
  NOAA OVATION probabilities place the oval and set its activity. As in
  DMSP/VIIRS and ISS imagery, a patchy diffuse glow fills the equatorward
  half, and discrete arcs sit on the poleward flank at fixed probability
  contours (4.5-60 %), so quiet ovals show one or two and storms up to six.
  Arcs are 5 km sheets with folds of up to ~100 km, each integrated
  exactly over its march step (the Gaussian box-averaged across the step's
  span, erf as a tanh), so a 25 km step neither misses nor smears them:
  widened by the step, as before, every arc was a 20-30 km haze and the
  curtains of ISS075-E-35551/38251 a soft green blob. Field-aligned rays
  vary along the arc at ~3-10 km (the noise texture's cells, lognormal),
  constant with height, so a sheet crossed side-on shows vertical
  striations and one seen from above beads. The display gain stands for the
  long exposures of moonless aurora photography, which the camera's EV 19
  cap cannot reach: ×150 with no Moon (a storm fills the frame green, as in
  ISS075-E-236701, Kp 7, new Moon), falling with the moonlight at the
  camera's nadir to ×3 under a gibbous Moon 32° up, where ISS075-E-35551
  (Kp 5.7) shows bright moonlit cloud under a green tint ~1/10 of the limb
  band; the full gain buried that cloud under a uniform glow.
  Brightness follows the local activity: diffuse ~1 kR, arcs from ~20 kR
  (IBC II) to ~130 kR (IBC III-IV) in storms, which seen along the limb
  outshine moonlit cloud, as in storm-time ISS footage. Each
  arc folds, breaks into segments and fades on its own, so they are not
  closed rings. Green 557.7 nm (peak ~110 km); red 630 nm peaking near
  235 km and fading slowly above, desaturated toward maroon: a smooth tall
  layer from the whole oval over the limb band (O(¹D) lives ~110 s and
  drifts, so it follows the arcs but hardly their rays; drawn from the rays
  it stood as red pillars), crimson toward the ray tops; N₂⁺ violet along the lower edge of bright arcs and
  in ray tops that stand in sunlight above the Earth's shadow; field-aligned
  rays make curtains at the limb. Seen from above, the diffuse glow lights
  the ground under the oval in contrasted green patches. Emission fades only
  over sunlit ground (the Sun ~1-5° up below it): the footage shows the
  curtains bright up to the dawn terminator.
- **Lightning:** flashes belong to the 1° cells where NOAA GFS reports
  convective energy, precipitation and cloud water, moved onto the storms
  the satellites see: on every hourly update the coldest 1 % of infrared
  cloud tops between 50° S and 50° N become storms where the model has
  instability within ~1°, and model storms with no observed cold top within
  ~2° keep a quarter of their rain (with the GFS field alone, 40 % of the
  coldest tops had a storm and a fifth of the flash rate fell on clear sky;
  steered, 88 % and 7 %). The rate (0.17 flashes per second per full cell
  over ~2.7x the model's storm area) keeps the global rate near the observed
  44-46 per second. It follows
  the storm and waxes and wanes over ~9 s. Every cell keeps its own clock
  and draws a new flash in each 0.8 s slot (a place near its storm core, a
  size, a length, a stroke pattern), so nothing repeats and no two cells
  flash on a common beat. A flash is the intracloud kind: a soft elongated
  glow 5-17 km across (the odd one lights a cloud shield 1.6 times wider,
  where the cell is wide enough to carry it) that spreads over its first
  100 ms and lasts 0.1-0.4 s, with 2-4 return strokes decaying in 20-50 ms
  and a dimmer continuing glow behind them, blue-violet in the deck around
  a small white core that clips (footage halos R/G 0.5-0.8, B/G 1.3-2.4).
  Most are small and dim, a few large and bright. It lights the cloud from
  inside, so it follows the lumps of the cloud top (the tiling fractal read
  at towers a few km across) and its opacity, with a wider halo through
  the thick parts (~10 % of the core out to several core widths, faded
  out by ~10); each return stroke lights the cloud a little further along
  the flash, so the lit part changes from stroke to stroke.
  Strokes are averaged over the last 90 ms, as a camera does, so every
  flash shows in the 8-20 fps frames it falls in; under a pixel the glow
  widens to the pixel and gives up part of its peak. A flash keeps the
  display brightness it has at EV ~17.5 when the camera opens further (EV 19
  from the ISS at night; the whole night side is held there), where it
  would burn out to a flat white blob; at
  EV 16 (3 stops back) flashes peaked at 0.04-0.13 beside city lights at 1,
  where every flash core in the footage clips. It fades out smoothly at the edge of the cells asked
  about it, so no glow is ever cut by a straight edge. A flash is on for its
  whole length or not at all: the cell's chance is read once, at the start
  of its slot (read at the current time, the rate drifted and, in the most
  active storms, one flash in six started or stopped halfway), and the tail
  is faded out over its last 0.2 s instead of being cut while still a few
  percent of the peak.

## Moon and planets

`earth.frag` intersects the true ellipsoid (polar/equatorial ratio per body)
and applies disk-resolved photometry: Lunar-Lambert with McEwen's phase
function for the airless Moon and Mercury, Minnaert limb darkening for Mars
(k = 0.75) and Venus (0.80). The giant planets take a k for red, green and blue
each, as Hubble's OPAL team fitted them band by band: Jupiter 0.99, 0.97, 0.95,
Saturn 0.78, 0.70, 0.66, Uranus 0.72, 0.80, 0.84, Neptune 0.71, 0.80, 0.86 (the ice
giants' spread halved). Those fits stop well short of the rim, so the colour stops
changing where the cosines reach 0.4 and only the brightness falls on. Mars has the
relief measured by MOLA.
Saturn's rings are a plane with NASA/JPL radial boundaries, modelled optical
depths, gaps, and the planet's oblate shadow with a finite-Sun penumbra.
The rings cast their shadow on Saturn's globe (the slant optical depth of
the ring plane toward the Sun).

Every body goes through the same camera as the Earth: radiance in units of
the body's own sunlight (a white Lambertian surface under its zenith Sun is
1), the same metered auto exposure, the same Sun (a limb-darkened disc of
its true apparent size, 68.6' from Mercury to 1.07' from Neptune, with the
lens's glow), the same stars, bloom, film curve, grain and dither. The
photographic grade (contrast, saturation, colour rendering) is left off:
the planet maps are processed photographs already. Saturn, Uranus and Neptune
are almost featureless, and their faint gradients are below what BC1
blocks can carry, so their maps are uncompressed.

### Moons, dwarf planets, asteroids and the Sun

Every body in `assets/bodies.csv` (all 461 moons of JPL's satellite table,
Pluto, the dwarf planets Eris, Makemake, Haumea, Gonggong, Quaoar, Sedna,
Orcus, the asteroids Ceres, Vesta, Pallas, Hygiea and Arrokoth) is placed
from `ephemeris.bin` (`pipeline/ephemeris_kit.py`): JPL Horizons state
vectors over a six-year window turned into osculating equinoctial elements
about the planet (or the Sun; Pluto's small moons about the Pluto-Charon
barycentre) at a quarter of the shortest periods, each orbit in its own
frame. Checked against Horizons (`ephemeris.rs`
`the_installed_file_matches_horizons`): 460 moons at four epochs, median
0.013°, worst 0.25° (Jupiter's innermost ring moons); 45 fly-to bodies at
eight random times, median 0.008°, worst 0.13°. Outside the window the
nearest sample is carried on by two-body motion; without the file, JPL's
mean elements (tens of degrees off for close moons: Mimas' resonance,
Phobos' tidal decay). The Galilean moons and Pluto come from Astronomy
Engine. Orientation: the IAU rotation models of NAIF's `pck00011.tpc`
(parsed, `pck.rs`), nutation and precession terms included; sub-Earth
points against Horizons, median 0.02°, worst 0.9° (Vesta). Moons without
a model are taken as locked. Shapes: NAIF's triaxial radii.

Light: the maps are scaled to each body's geometric albedo as the planets'
(Lunar-Lambert for the airless bodies, Minnaert 0.85 for Titan's haze);
grey mosaics take the body's colour from its B−V index. As points of
light, brightness follows Horizons' laws (`photometry.rs`): the planets'
fitted phase curves (Mallama & Hilton 2018: Mercury, Venus, Jupiter within
0.00 mag of Horizons, Saturn with its rings' opening, Uranus with its
pole's tilt), the moons' V(1,0) with the lunar phase law (Horizons applies
none to most moons; at Phobos' 38° that is a magnitude), the Galilean moons',
Pluto's and Charon's measured linear coefficients, H–G for the small bodies.
From the Earth on 2026-11-06, 40 bodies: median 0.03 mag from Horizons.

A moon's planet is a second textured, lit globe in the star pass (Saturn
with its rings); the drawn body is eclipsed by its planet or a planet by
its big moons (penumbra and annulus against the Sun's disc: Io's shadow on
Jupiter), lit on its night side by its planet (planetshine), and moons
crossing the planet's disc are drawn over it. The Sun is emissive:
1/(R☉/AU)² sunlight units with wavelength-dependent limb darkening (Neckel
& Labs, u = 0.63/0.70/0.79 at ~610/550/465 nm) and granulation once its
~1000 km cells are resolved, exposed as a solar telescope's filter does.
Not modelled: ringshine on Saturn's night side, the moons' volcanic and
plume glows, Titan's detached haze, today's sunspots.

## Stars

Stars are geometry, not an image: every Hipparcos star with V ≤ 8.0
(41 394 stars, `assets/stars/`) is its own quad in a Vulkan draw
(`shaders/stars_points.vert/.frag`), shaded as a Gaussian point-spread
function. Each frame the vertex shader places every star for the current
UTC: Hipparcos proper motion from epoch J1991.25, then one J2000-to-world
matrix from Astronomy Engine (precession, nutation, apparent sidereal time,
the same frame as the Sun and Moon), then annual aberration from Earth's
barycentric velocity. Checked against the 2026-08-23 Sun–Regulus
conjunction: Regulus renders 0.55° from the Sun's centre, the true value.
Brightness steps 1.8× per magnitude (the eye's and a photograph's
compressive response) on a display scale that does not follow the camera
exposure. Over Earth a daylight gate stands in for the exposure: with the
Sun less than 5° below the horizon at the camera's nadir the sky is black,
as in every daylit ISS frame, and the stars are full from 20° below. Stars
seen across the limb take the Rayleigh extinction of their grazing column
(Chapman), so they dim and redden as they set. The PSF widens for bright
stars, and colour follows
B−V through blackbody chromaticities; saturation acts on luminance so hues
survive.

NASA SVS Deep Star Maps 2020 (16K HDR, BC1) supplies only the unresolved
background: a 4-tap minimum filter removes its point stars, and it is shown
as a long night exposure records it at every camera exposure: star clouds at
L ~0.003-0.006 with dark lanes and empty sky black, as in ISS footage (with
a 1.7 power at EV 17, the grade took it to exactly zero between the stars).
A camera records it in colour; the map's H-alpha red is a photographic
stretch, so a third of the map's colour is kept. It is rotated by sidereal time plus precession
in right ascension, within ~0.1° of the catalogue stars.

### Refraction at the limb

Light that grazes the Earth is bent toward it on its way in and out of the
air, so from orbit the Sun, the Moon and the stars are seen lifted off the
limb and squeezed flat against it, and set later than geometry says
(`shaders/refraction.glsl`, `src/sky.rs`). A ray whose closest approach is
h km up bends by (n − 1)·ρ(h)·√(2π(R + h) / (H − (n − 1)Rρ)): the bend of an
exponential layer of scale height H, lengthened by the ray's own curve.
n − 1 = 2.775·10⁻⁴ at sea level; ρ and H are the USSA76 air above. That is
69′ at sea level (twice the 34.5′ a ground observer sees at the horizon),
25′ at 10 km, 1′ at 30 km, and within 4 % of the exact ray integral through
the same air from 0 to 45 km (a test). The sky pass turns each pixel's ray
by the bend before it looks up the Sun, the Moon, the planets and the Milky
Way; the star quads and the lens glare use the inverse (the height whose
bend puts the source there, by bisection). A point star also dims by the
squeeze, as its image is compressed like the discs. From the ISS the Sun's
disc is half as tall when its lower edge is 10 km over the horizon, a red
sliver when it is geometrically 0.75° under the limb, and gone 1.4° under
(for the ISS about 18 s later than without air). The extinction is still taken along the
straight line the camera looks along (its real closest approach is up to
1.8 km lower), and the ground and the air's own glow are not bent: the
horizon would rise by 2 px at most.

## Camera

The scene renders to an HDR (RGBA16F) target, then passes through a model of
a full-frame camera behind an ISS window (`shaders/post.frag`):

- **Point of view:** `camera live` rides the ISS (SGP4 position and velocity,
  level local-horizontal attitude), 78° horizontal lens, pitched so the
  horizon sits ~20 % from the top, 20 fps while riding (the globe animates
  lightning and aurora at 8 fps and otherwise redraws only when it moves).
- **Auto exposure:** metered on two small draws of the Earth (the meter
  grid, ~64 texels wide, at 4×4 samples per texel, box-filtered) in scene
  luminance, with no camera exposure in them: one with the night side at
  its own brightness, one without it, whose ratio is how far each texel is
  sunlit. Ground counts as sunlit until the Sun is ~9° below it (eased over
  7.5-11°), air past the limb while its closest approach clears the Earth's
  shadow, and moonlight never: counted as sunlit all the way, twilight
  closed the camera ~70 s before the footage's night series ends at ISS
  dawn. The camera's image could not be metered: the night side is drawn
  at an exposure of its own, and a texel holding twilight and night light
  at once read up to 8 stops wrong; the lit/night flag that chose between
  them moved with the exposure, which at dusk cycled the camera between
  EV 7.6 and 10 every five frames. The key is the 85th-percentile luminance
  of the lit part of the body (sunlit light under 1/500 of its brightest
  percent is left out, eased over two stops, so a crescent is exposed for
  the crescent; the Earth's night side is kept as a subject, so a thin
  twilight arc over it blooms at the night exposure instead of holding the
  camera down), averaged in stops over the 80th-90th percentiles so it
  slides instead of jumping where that percentile crosses from twilight to
  night, or a highlight rule when bright sunlit sky covers more than 3 %
  of the frame (held ~1.5 stops over the key so it keeps its colours). With
  the Sun on or up to 10° above the limb in view (the sunrise and sunset
  arc), the frame's brightest half percent is held at the key (judged
  against the night side's own key while it holds most of the frame, so a
  sunlit air band over a night limb stays a band): the meter's
  texels average ~30×30 pixels, so this leaves the arc's core a few stops
  over white and its layers coloured, a thin line beside a visible Sun, as
  in the footage. Daylight stays near a "sunny 16"
  exposure: a low Sun or open ocean is lifted by 0.6 of its deficit, at most
  0.9 stops, and beyond 1.5 stops a sunlit key (a low Sun, dusk) opens up by
  half its deficit, as the footage's camera keeps near the day exposure
  while the ground darkens (fully again over the first stop a crescent or
  bright band raises the key: switched at once, the exposure closed ~4
  stops in one frame at dusk); at night the camera opens up for moonlight, city
  lights and aurora and holds 1.6 stops under the meter for a night look. The Sun
  in frame does not cap the exposure, and a frame without the Earth keeps
  the exposure it had. Light
  adaptation is fast (0.12 s, at most 1.5 stops over on the first frames),
  dark adaptation slow (0.9 s). Where the scene itself carries the camera
  into the night or out of it, changes are limited to 0.5 stop/s: crossing
  the terminator from the ISS, the key slides ~8 stops in ~4 s as twilit
  ground enters the frame, then wanders by up to a stop with the clouds
  (live ISS dawn, 2026-10-16). Closing is limited likewise when the target
  exceeds EV 2.4 and no sunrise band or Sun protection is active. While the
  user steers the camera (drag, look or fly keys, zoom) and for 2 s after,
  neither limit applies: the subject itself changed. Daylight and sunrise
  retain fast closing, so panning from the night sky back to the
  daylit Earth does not flash white. A cut to another view is shown at the
  daylight exposure until the new view has been metered (two frames), then
  snaps: a night exposure carried into a daylit view was a white flash.
  The first two seconds after a cut also allow fast closing while delayed
  meter readings settle, so a reading still describing the old view does
  not strand the new one at a high exposure behind the limit.
- **The night side's own exposure:** city lights, moonlit cloud and ground
  (in the Moon's own, slightly warm colour), lightning, airglow and aurora
  are drawn as a night series records them whatever the camera exposure,
  eased in through twilight in stops (none with the Sun up, all of it 14°
  down). They stay visible beside the daylit globe and under a sunrise; at
  a night exposure the factor is one and the scene is physical. The series
  is EV 16 unless the night side's own key (the meter's night-weighted
  85th percentile) needs less: at a fixed EV 16 a city filling a long lens
  was driven 3-4 stops over the camera's own exposure into a flat white
  blob. The meter's night draw also records how much of the light is
  cities' (blue channel): a frame whose key is city light is exposed for
  the lights (no night offset), as a photographer does through a long lens.
  Chicago at 12° (ISS075-E-106201, 170 mm): EV 16 → 13.2. A moonless wide
  frame meters on black ground and opens to EV 19; the night side then keeps
  the brightness it has at EV 16.5 (as lightning always did; EV 17.5 until
  2026-11-06, a stop over "The Blue Pearl III"'s moonless India and Nile:
  India's lit median 0.074 against the video's 0.052, was 0.174, and pixels
  at 3-10 % of the peak 15 % against 9-11 %, was 21 %; the aurora keeps its
  former gain). At EV 19 every
  light sat 3 stops over a moonlit frame's (EV 15.5-17), and the Nile valley's
  4-128 nW all rendered at 0.77-0.82 of white, a solid band 16-37 km wide
  where cosma.'s "The Blue Pearl III" shows a string of villages (lit median
  0.118, ours 0.161 → 0.087). The night side is drawn half a stop under the
  series (×0.7; not when the series follows a city key below night EV 15,
  as through the 170 mm lens): in a view like the ISS camera's (~38° down,
  horizon near the top) cosma.'s "Orbit" shows its moonlit desert at
  0.118-0.125 sRGB green where this drew 0.16-0.17, lit pixels' median
  0.15-0.23 against 0.25-0.43, the ratio of lights to ground already alike;
  the earlier match used a more oblique view, where lit pixels mix with dark
  ground. The aurora is compensated, and airglow and stars keep their own
  gains, so the sky is unchanged. The gain is one per-frame number from the
  CPU (`night_lane`; `status` prints `night_ev`).
- **Local adaptation:** above 0.5 the luminance is compressed toward 1.2
  with the hue kept (after metering), so a twilight arc 2^7 over a night
  exposure keeps its orange, white and blue layers and city lights stay
  golden.
- **The Sun in the sky:** like the Moon, a saturated disc with a soft glow
  of fixed display strength (12 % of its daylight-exposure glare), no
  diffraction rays or ghosts. Behind the limb the disc's stored cap is
  raised by the two-way Rayleigh column, so it reaches the camera still
  saturated and reddened, the brightest thing in the frame as in the
  footage (it had been dimmer than the arc beside it), and its glare keeps
  the reddened hue with most of its strength (visibility^0.3).
- **The Moon in the sky:** Lunar-Lambert photometry (bright to the limb at
  full Moon), the SVS map (stretched to a mean albedo of ~0.5) scaled to the
  real normal albedo of 0.12, and local adaptation: a single night exposure
  would clip the Moon ~13 stops over into a flat white disc, so the disc is
  compressed as the eye or an HDR merge sees it, with the maria readable, and
  its glare is scaled to match.
- **Optics:** bloom from the mip pyramid (`shaders/bloom.frag`: levels 1-2
  at half resolution, 3 and up at one eighth), each level softly compressed above
  16× white (a lit limb 2^10 over a night exposure stays a sharp line with a
  small glow instead of a white fog), an analytic veiling-glare point spread
  for the Sun and the Moon (with a lens-acceptance cut-off off-frame), and
  60 %-corrected vignetting.
- **Colour rendering:** a camera does not record deep blues as
  saturated as the scene's colorimetric colour: the open sea that a
  colorimetric camera would see at blue/green ~2.4 reads 1.85 in the Z 9's
  JPEGs and 1.75 in EPIC. The grade mixes the channels (rows sum to one,
  greys stay grey): red takes 5 % of green and 5 % of blue, green 15 % of
  blue and blue 20 % of green, fitted on rendered frames to raw ISS075
  JPEGs: eastern Pacific sea red/green 0.50, blue/green 1.84 (198901:
  0.50/1.85), Sahara 1.39/0.86 and 1.26/0.88 (31051, 167851: 1.40/0.85
  and 1.26/0.88). The sharing fades out with the night contrast (exposure
  EV 4 to 12): it set a floor under the blue of sodium light (blue gets a
  fifth of green), and ISS night footage keeps the lamps saturated.
- **Development:** log-space contrast around mid-grey, 1.22 by day and by
  night (1.35 at night until 2026-11-06: pivoting at 0.18 it pushed city
  lights into the shoulder and moonlit ground, below the pivot, darker than
  cosma.'s night stills; moonlit Arabia's ground 0.110 → 0.133 sRGB against
  0.15-0.165; at 1.55 the faint lights, the Milky Way and the 630 nm band
  fell into the toe), no extra saturation (the ×1.3 "vivid" style of processed
  Earth-observation frames, then ×1.1, over-saturated sea and land against
  raw camera JPEGs once the haze was right); saturation fades to none
  between 1 and 6× white, so clipped highlights run to white as a sensor's
  do. At night the contrast would lift city cores back over the film
  curve's clip (cores held at ~1.2 rose to ~2.3): they are compressed again
  after it, by their brightest channel (by luminance a sodium core's red,
  1.6× its luminance, ran past white: 8-12 % of the Gulf's lit pixels
  clipped where "Orbit" clips 1 %; now none, and its 90th percentile 0.51
  against 0.44-0.52), so in wide night views the 99th percentile of lit pixels sits at
  0.92-0.95 of white rather than 0.98-0.99 (ISS night footage: 0.68-0.97),
  and the photo-calibrated Chicago view keeps its 97th/85th percentile
  ratio (1.97, photo 2.01); a filmic curve with a long shoulder, gain-dependent sensor grain and
  dithered 8-bit output.

From the ISS, with nobody steering, each monitor shows frames made from a few
full pictures a second on its own refresh clock
([PERFORMANCE.md](PERFORMANCE.md#smooth-motion-from-fewer-full-pictures--2026-12-25)).
Every other view is drawn directly and motion-gated: again only when the scene
moves by at least half a pixel, or while the virtual texture is streaming.

### The max-realism look by day

The offline look started as a copy of an Unreal level. Where that level differed
from photographs taken from the ISS, it follows the photographs:

- **Air:** Rayleigh scattering falls off over the real 8.4 km with the real
  density at the ground. The level's own setting was 14.8 km deep at the Earth's
  size, which doubled the limb and put blue haze over forest and sea. Over the
  ground the air is three fitted layers (`unreal_ground_air`), 1.8 % rms off a
  600-step integral; six even steps were 3.6 % off. The level's extra shell of
  light, 59 km up, is gone: it ended the air in a hard, stepped edge, where
  photographs fade out (20, 30 and 40 km above the bright edge ours has
  17/45/99, 2/11/39 and 0/1/9 of 255, the mean of ISS075-E-200251, -31051 and
  -198901 10/52/94, 3/19/38 and 5/8/15).
- **Ground:** the level doubles its ground map and clips it, so red ran out first
  and the Sahara printed as one flat yellow. The brightest channel is now scaled
  below the clip and the other two follow it, so hue and contrast hold
  (`unreal_ground_albedo`; compared with ISS075-E-31051). Colour and coast come
  from the 0.3 km map alone (the coarse one laid an orange rim along every
  shore), the hue of deserts from 10 km around, where the map has false colour at
  the edges of dark rock. The sky lights the land as well as the Sun, slopes
  come from the GEBCO relief, and the season takes the summer's green away
  (monthly NDVI, `src/ground_today.rs`).
- **Haze over land:** thin over green country, thicker over desert (optical depth
  0.02 and 0.09), as pale as dust. In clean air Arabia and the Sahara turned
  mauve toward the horizon (compared with ISS075-E-31051). A chosen climate,
  not today's dust.
- **Snow and ice:** where they lie today, north of 22 N: NOAA IMS says where, and
  NOAA-20 VIIRS how much of the ground the snow covers
  ([DATA.md](DATA.md#snow-and-ice-for-the-max-realism-look)). Within a map cell
  the snow takes open and north-leaning ground first; forest hides most of it.
  It is lit as this look lights a thick cloud (in iss074e0603570 the two are
  equally white), and the air above takes its brightness but not its blue: the
  sky gives back what a low sunbeam loses, and until 2026-12-26 snow was beige
  beside the clouds. Glaciers, ice sheets and salt that the ground map has of
  itself are lit the same way; they are told from sand by their blue (0.4-1.0
  against 0.07-0.19). Fast ice is one sheet; in the open it drifts in floes,
  from grey and thin to white, whose shapes are the cloud map's and not
  observed.
- **Sea:** a small blue-green return from the water, as the map alone came out
  purple (compared with ISS075-E-198901). The Sun's glint is Cox and Munk's, for
  a wind of 2.5-9 m/s that varies in long streaks; the streaks are plausible,
  not observed.
- **Clouds:** optical depth gain 1.4 (they were too grey), and structure finer
  than the map's 0.6 km texels, cut from the map itself. It is plausible, not
  observed, a little weaker at night, and fades out where a pixel is coarser
  than the map. Past 50 degrees of latitude it is laid flat over the pole, as
  the map's own grid is squeezed there. The map is read along each pixel's
  footprint, up to four taps, at the level of its short side: from the ISS a
  footprint is two or three times as long as wide, and by its long side the
  clouds were blurred sideways by as much.
  Each shadow lies beside its cloud, along the sunbeam from 4 km up; the level's
  lay 50 km away whatever the Sun's height.
- **The Sun:** no disc with an edge but a white core that melts into a warm halo,
  as cameras record it from orbit (iss074e0779393). The Milky Way is hidden
  around it: in late December it stood right behind the Sun, a grey smudge that
  no crew photograph shows.

### The max-realism look's night

The offline look (`earth-native clouds unreal`) keeps one daylight exposure,
where real moonlight (2.5e-6 of sunlight at best) is black. Until 2026-12-19
its only night light was the Unreal level's constant 0.5 lux lamp on the
ground: every phase lit it alike, clouds and air took none of it, and with the
Moon down the Earth was exactly black. Now (`shaders/unreal_night.glsl`):

- **How much light:** Allen's phase law, the Moon's distance and the Earth's
  shadow in a lunar eclipse (`moonlight_share` in `src/vulkan.rs`), times the
  Moon's height over each place. A half Moon gives about a tenth of a full
  one's light. A floor of 0.008 of a full Moon stands for starlight,
  zodiacal light and airglow (~2e-3 lux).
- **How it is shown:** the picture goes as the 0.3 power of that light, near
  the eye's own response (Stevens' law, 0.33), with white ground under a
  full Moon at 0.12 of sunlit white. The gain comes from the light on the smooth
  globe at each place, not from a meter, so nothing lags or pulses.
- **What it lights:** ground and its relief, clouds (their slopes shaded
  toward the Moon once the Sun is 4 degrees down, as softly as by day: thick
  cloud glows through; by the plain cosine every edge had a black rim), the sea's moonglint
  (Cox and Munk, 5 m/s, with wave shadowing), the air, and a halo around the
  Moon itself. The moonlit air is one sample at half the ray's optical depth
  instead of a second march.
- **Colour:** surfaces take the Moon's own warm tint, as in the live look.
  The air keeps the blue the crew's cameras record (NASA iss071e456772). Air
  dims the Moon's beam without reddening it: the look's thick air drew a
  setting Moon's light as orange as a sunset.
- **City lights:** the measured VIIRS radiance, blended between its texels as
  light and not as the logarithms the map stores, in the lamp colours of the
  place, with a soft glow in the clouds over a town. The level's own two masks
  made every town one flat clipped yellow and left villages out.
- **Aurora:** curtains 12 km thick and 190 km apart along the magnetic oval
  (dipole of 2026), without live data. A curtain is a sheet, so a ray's crossing
  with each is solved for instead of sampled (`shaders/unreal_aurora.glsl`): a
  mean of 3 of 255 off a 1200-sample integral in at most 20 steps, where the
  dithered march before was 5 off and dotted. Drawn at half the width and height
  in a pass of its own, only when an oval stands over the horizon at night.
- **Not modelled:** cloud shadows by moonlight.

Daylight is unchanged: the night's share is zero where the Sun is over 3
degrees up, and complete where it is 3 degrees down.

## Remaining approximations

Spherical Earth surface (WGS84 equatorial radius), UTC ≈ UT1 (< 0.9 s),
three colour bands (exact only for thin paths), forward-scattered reflected
light as a two-stream correction (plane-parallel; the haze over clouds is the
climatology), aerosol sampled once per ray
(the Sun's path uses the tables' climatology), a static surface composite
(today's snow and lake ice are drawn from NOAA IMS while the weather feed
runs; vegetation follows a monthly climatology by one scalar per 0.25° cell),
clouds as one 5.5 km shell
(a ray-marched volume only where a pixel is finer than 130 m), cloud relief
as the noise field's slope toward the light with one self-shadow step toward
the Sun (the observed imagery's own slopes are not shaded; no shadows cast
from cloud to cloud or by terrain), refraction of the sky only (the ground
and the air's glow are drawn along straight lines), empirical
aurora structure, and a two-parameter camera colour rendering.

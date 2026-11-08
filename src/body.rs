//! The bodies of the solar system the renderer knows: the Earth (the full
//! production pipeline), the Sun, the planets, the Moon, Pluto, every moon
//! in JPL's satellite table (461, with Horizons positions, ephemeris.rs),
//! the dwarf planets and the largest asteroids. One is drawn as a globe
//! (chosen with `EARTH_NATIVE_BODY`, `earth-native body NAME` or
//! Ctrl+Left/Right); the rest show where they really are, as points of
//! light or discs.
//!
//! The first nine keep their historical ids (the shader selector carried
//! in `sun_direction.w`: 0 Earth, 1 Jupiter, 2 Mercury, 3 Mars, 4 Saturn,
//! 5 Venus, 6 Uranus, 7 Neptune, 8 Moon); the rest follow from
//! assets/bodies.csv (pipeline/ephemeris_kit.py --catalog: names and the
//! radii, geometric albedos and V(1,0) Horizons lists) with NAIF's radii
//! (pck.rs) where it has them.

use std::{env, sync::OnceLock};

const CATALOG: &str = include_str!("../assets/bodies.csv");

/// A body, by index into the table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Body(u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Star,
    Planet,
    Moon,
    DwarfPlanet,
    Asteroid,
}

/// How a surface scatters light (earth.frag `photometry`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Photometry {
    /// Minnaert's law mu0^k mu^(k-1): atmospheres and haze.
    Minnaert(f32),
    /// McEwen's Lunar-Lambert law: airless regolith (the Moon, Mercury,
    /// the icy moons, the asteroids).
    LunarLambert,
}

/// JPL mean orbital elements (https://ssd.jpl.nasa.gov/sats/elem/): only
/// used without the ephemeris file; tens of degrees off for close moons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeanElements {
    pub frame: ElementFrame,
    pub epoch_jd: f64,
    pub a_km: f64,
    pub e: f64,
    pub w_deg: f64,
    pub m_deg: f64,
    pub i_deg: f64,
    pub node_deg: f64,
    pub period_days: f64,
    pub apsis_period_years: Option<f64>,
    pub node_period_years: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ElementFrame {
    Ecliptic,
    /// The parent's equator (its IAU pole, pck.rs).
    Equatorial,
    /// The local Laplace plane, pole (RA, Dec) in degrees.
    Laplace(f64, f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct BodyInfo {
    /// Lowercase, as typed: "io", "s/2003 j 23".
    pub name: String,
    /// As shown: "Io", "S/2003 J 23".
    pub display: String,
    pub naif: i32,
    /// The planet a moon circles (None: about the Sun).
    pub parent: Option<Body>,
    pub kind: Kind,
    /// a, b (equatorial; a toward the prime meridian) and c (polar), km.
    pub radii_km: [f64; 3],
    /// No measured size: estimated from the brightness and a typical albedo.
    pub size_estimated: bool,
    /// Geometric albedo in V.
    pub albedo: f32,
    /// Mean disc colour relative to sunlight (linear RGB, luminance 1).
    pub colour: [f32; 3],
    pub photometry: Photometry,
    pub elements: Option<MeanElements>,
    /// V(1,0) for a moon, H for a small body (Horizons; photometry.rs).
    pub v10: Option<f64>,
}

/// The Sun's B-V colour index; a body's excess over it is its redness.
const SOLAR_B_V: f32 = 0.65;

/// Linear RGB (luminance 1) of a reflectance whose slope gives `b_v`:
/// R(V)/R(B) = 10^(0.4 (B-V - B-V_sun)) between 440 and 550 nm, extended
/// linearly in log reflectance to the primaries (~465, 550, 610 nm).
pub fn colour_from_b_v(b_v: f32) -> [f32; 3] {
    let per_nm = (0.4 * (b_v - SOLAR_B_V) * std::f32::consts::LN_10) / 110.0;
    let rgb = [(per_nm * 60.0).exp(), 1.0, (-per_nm * 85.0).exp()];
    let luminance = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    rgb.map(|c| c / luminance)
}

/// B-V colour indices (Allen's Astrophysical Quantities; NASA fact sheets;
/// JPL SBDB for the asteroids), to +-0.05: the moons and small bodies
/// whose maps are grey (or that have none) take their colour from these.
fn b_v(name: &str) -> f32 {
    match name {
        "io" => 1.17,
        "europa" => 0.87,
        "ganymede" => 0.83,
        "callisto" => 0.86,
        "amalthea" => 1.50,
        "thebe" => 1.30,
        "himalia" => 0.67,
        "elara" => 0.69,
        "mimas" | "enceladus" | "phobos" | "deimos" | "phoebe" => 0.70,
        "tethys" => 0.73,
        "dione" => 0.71,
        "rhea" => 0.78,
        "titan" => 1.28,
        "hyperion" => 0.78,
        "iapetus" => 0.72,
        "miranda" => 0.66,
        "ariel" => 0.65,
        "umbriel" | "oberon" => 0.68,
        "titania" => 0.70,
        "triton" => 0.72,
        "nereid" => 0.65,
        "proteus" => 0.66,
        "pluto" => 0.87,
        "charon" => 0.71,
        "ceres" => 0.713,
        "vesta" => 0.782,
        "pallas" => 0.635,
        "hygiea" => 0.69,
        "eris" => 0.78,
        "makemake" => 0.83,
        "haumea" => 0.64,
        "gonggong" => 1.04,
        "quaoar" => 0.94,
        "sedna" => 1.24,
        "orcus" => 0.68,
        "arrokoth" => 1.10,
        _ => 0.70,
    }
}

/// Sizes, albedos and shapes Horizons does not list for the dwarf planets
/// (radius km or triaxial radii, geometric albedo): Eris (Sicardy 2011),
/// Makemake (Ortiz 2012), Haumea (Ortiz 2017), Gonggong (Kiss 2019),
/// Quaoar (Braga-Ribas 2013), Sedna (Pal 2012), Orcus (Fornasier 2013),
/// Arrokoth (Spencer 2020), Hygiea (Vernazza 2020).
fn small_body_override(name: &str) -> Option<([f64; 3], f32)> {
    Some(match name {
        "eris" => ([1_163.0; 3], 0.96),
        "makemake" => ([715.0, 715.0, 682.0], 0.81),
        "haumea" => ([1_161.0, 852.0, 513.0], 0.51),
        "gonggong" => ([615.0; 3], 0.14),
        "quaoar" => ([555.0; 3], 0.12),
        "sedna" => ([500.0; 3], 0.32),
        "orcus" => ([455.0; 3], 0.23),
        "arrokoth" => ([18.0, 10.0, 5.0], 0.23),
        "hygiea" => ([217.0; 3], 0.07),
        // Iapetus: Horizons gives its bright trailing side's 0.6; the whole
        // globe, half of it coal-dark (0.03-0.05), averages ~0.3.
        "iapetus" => ([745.7, 745.7, 712.1], 0.30),
        "pallas" => ([284.0, 263.0, 224.0], 0.155),
        _ => return None,
    })
}

fn display_name(name: &str) -> String {
    // JPL writes provisional designations "S2003_J_23" / "S2003_J23".
    let spaced = name.replace('_', " ");
    if let Some(rest) = spaced.strip_prefix('S').filter(|r| r.starts_with(char::is_numeric)) {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if let [year, tail @ ..] = parts.as_slice() {
            let tail = tail.join("");
            let (letter, number) = tail.split_at(tail.find(char::is_numeric).unwrap_or(tail.len()));
            return format!("S/{year} {letter} {number}").trim().to_owned();
        }
    }
    spaced
}

fn number(field: &str) -> Option<f64> {
    field.trim().parse::<f64>().ok().filter(|value| value.is_finite())
}

fn epoch_jd(field: &str) -> Option<f64> {
    // "2000-01-01.5": a calendar date with fractional day.
    let mut parts = field.trim().split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: f64 = parts.next()?.parse().ok()?;
    let (y, m) = if month <= 2 { (year - 1, month + 12) } else { (year, month) };
    let a = y.div_euclid(100);
    let b = 2 - a + a.div_euclid(4);
    Some((365.25 * (y + 4716) as f64).floor() + (30.6001 * (m + 1) as f64).floor() + day + b as f64 - 1524.5)
}

fn classic(index: u16) -> BodyInfo {
    // The historical nine: NASA/JPL radii (equatorial, polar), geometric
    // albedos and the disc colours calibrated against true-colour images.
    let (name, display, naif, radii, albedo, colour, photometry) = match index {
        0 => ("earth", "Earth", 399, [6_378.137, 6_378.137, 6_356.752], 0.434, [0.42, 0.53, 0.82], Photometry::Minnaert(0.9)),
        1 => ("jupiter", "Jupiter", 599, [71_492.0, 71_492.0, 66_854.0], 0.538, [0.92, 0.82, 0.68], Photometry::Minnaert(0.9)),
        2 => ("mercury", "Mercury", 199, [2_439.7; 3], 0.142, [0.70, 0.64, 0.58], Photometry::LunarLambert),
        3 => ("mars", "Mars", 499, [3_396.19, 3_396.19, 3_376.2], 0.170, [0.98, 0.56, 0.34], Photometry::Minnaert(0.75)),
        4 => ("saturn", "Saturn", 699, [60_268.0, 60_268.0, 54_364.0], 0.499, [0.94, 0.83, 0.60], Photometry::Minnaert(0.9)),
        5 => ("venus", "Venus", 299, [6_051.8; 3], 0.689, [0.98, 0.93, 0.78], Photometry::Minnaert(0.8)),
        6 => ("uranus", "Uranus", 799, [25_559.0, 25_559.0, 24_973.0], 0.488, [0.62, 0.86, 0.92], Photometry::Minnaert(0.85)),
        7 => ("neptune", "Neptune", 899, [24_764.0, 24_764.0, 24_341.0], 0.442, [0.45, 0.62, 0.98], Photometry::Minnaert(0.85)),
        _ => ("moon", "Moon", 301, [1_737.4; 3], 0.12, [0.68, 0.63, 0.57], Photometry::LunarLambert),
    };
    let luminance = 0.2126 * colour[0] + 0.7152 * colour[1] + 0.0722 * colour[2];
    BodyInfo {
        name: name.to_owned(),
        display: display.to_owned(),
        naif,
        parent: (index == 8).then_some(Body::Earth),
        kind: if index == 8 { Kind::Moon } else { Kind::Planet },
        radii_km: radii,
        size_estimated: false,
        albedo,
        colour: colour.map(|c| c / luminance),
        photometry,
        elements: None,
        v10: None,
    }
}

fn table() -> &'static [BodyInfo] {
    static TABLE: OnceLock<Vec<BodyInfo>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: Vec<BodyInfo> = (0..9).map(classic).collect();
        // The Sun (id 9): photosphere, IAU radius; drawn emissive.
        table.push(BodyInfo {
            name: "sun".to_owned(),
            display: "Sun".to_owned(),
            naif: 10,
            parent: None,
            kind: Kind::Star,
            radii_km: [crate::astronomy::SUN_RADIUS_KM; 3],
            size_estimated: false,
            albedo: 1.0,
            colour: [1.0, 1.0, 1.0],
            photometry: Photometry::Minnaert(1.0),
            elements: None,
            v10: None,
        });
        // Pluto (id 10): Astronomy Engine's orbit, New Horizons' size.
        table.push(BodyInfo {
            name: "pluto".to_owned(),
            display: "Pluto".to_owned(),
            naif: 999,
            parent: None,
            kind: Kind::DwarfPlanet,
            radii_km: [1_188.3; 3],
            size_estimated: false,
            albedo: 0.52,
            colour: colour_from_b_v(b_v("pluto")),
            photometry: Photometry::LunarLambert,
            elements: None,
            // Pluto's V(1,0) (photometry.rs).
            v10: Some(-1.01),
        });
        let parent_of = |naif: i32| -> Option<Body> {
            match naif {
                399 => Some(Body::Earth),
                499 => Some(Body::Mars),
                599 => Some(Body::Jupiter),
                699 => Some(Body::Saturn),
                799 => Some(Body::Uranus),
                899 => Some(Body::Neptune),
                999 => Some(Body::Pluto),
                _ => None,
            }
        };
        let mut lines = CATALOG.lines();
        let header: Vec<&str> = lines.next().unwrap_or("").split(',').collect();
        let column = |name: &str| header.iter().position(|h| *h == name);
        let get = |fields: &[&'static str], name: &str| -> &'static str { column(name).and_then(|i| fields.get(i).copied()).unwrap_or("") };
        for line in lines.filter(|line| !line.trim().is_empty()) {
            let fields: Vec<&'static str> = line.split(',').collect();
            let Some(naif) = number(get(&fields, "naif")).map(|n| n as i32) else { continue };
            if naif == 301 || table.iter().any(|info| info.naif == naif) {
                continue; // the Moon is id 8; JPL lists a few moons twice (two theories)
            }
            let raw_name = get(&fields, "name").trim();
            let display = display_name(raw_name);
            let name = display.to_ascii_lowercase();
            let kind = match get(&fields, "kind") {
                "moon" => Kind::Moon,
                "dwarf" => Kind::DwarfPlanet,
                _ => Kind::Asteroid,
            };
            let override_ = small_body_override(&name);
            let horizons_radii: Option<[f64; 3]> = {
                let r: Vec<f64> = get(&fields, "radii_km").split_whitespace().filter_map(number).collect();
                (r.len() == 3).then(|| [r[0], r[1], r[2]])
            };
            let horizons_radius = number(get(&fields, "radius_km"));
            let naif_for_shape = if kind == Kind::Moon { naif } else { 2_000_000 + naif % 1_000_000 };
            let albedo = override_.map(|o| o.1).or_else(|| number(get(&fields, "albedo")).map(|a| a as f32)).filter(|a| *a > 0.0);
            let magnitude = number(get(&fields, "v10_or_h"));
            let (radii, estimated) = if let Some(r) = crate::pck::radii_km(naif_for_shape).filter(|r| r[0] > 0.0) {
                (r, false)
            } else if let Some((r, _)) = override_ {
                (r, false)
            } else if let Some(r) = horizons_radii {
                (r, false)
            } else if let Some(r) = horizons_radius.filter(|r| *r > 0.0) {
                ([r; 3], false)
            } else {
                // D = 1329 km / sqrt(p) 10^(-H/5): irregular moons are dark
                // (p ~ 0.06); without a magnitude, a 2 km moonlet.
                let p = albedo.unwrap_or(0.06) as f64;
                let r = magnitude.map_or(1.0, |h| 0.5 * 1_329.0 / p.sqrt() * 10f64.powf(-h / 5.0));
                ([r; 3], true)
            };
            let elements = (kind == Kind::Moon).then(|| {
                let frame = match get(&fields, "frame") {
                    "ecliptic" => ElementFrame::Ecliptic,
                    "Laplace" => ElementFrame::Laplace(
                        number(get(&fields, "laplace_ra")).unwrap_or(0.0),
                        number(get(&fields, "laplace_dec")).unwrap_or(90.0),
                    ),
                    _ => ElementFrame::Equatorial,
                };
                Some(MeanElements {
                    frame,
                    epoch_jd: epoch_jd(get(&fields, "epoch"))?,
                    a_km: number(get(&fields, "a_km"))?,
                    e: number(get(&fields, "e"))?,
                    w_deg: number(get(&fields, "w_deg"))?,
                    m_deg: number(get(&fields, "m_deg"))?,
                    i_deg: number(get(&fields, "i_deg"))?,
                    node_deg: number(get(&fields, "node_deg"))?,
                    period_days: number(get(&fields, "p_days"))?,
                    apsis_period_years: number(get(&fields, "papsis_yr")).filter(|p| *p != 0.0),
                    node_period_years: number(get(&fields, "pnode_yr")).filter(|p| *p != 0.0),
                })
            }).flatten();
            let parent = if kind == Kind::Moon { parent_of(number(get(&fields, "centre")).unwrap_or(0.0) as i32) } else { None };
            if kind == Kind::Moon && parent.is_none() {
                continue;
            }
            // Titan's haze limb-darkens like a cloud deck; the rest are
            // airless (Triton and Pluto's thin air does not change it).
            let photometry = if name == "titan" { Photometry::Minnaert(0.85) } else { Photometry::LunarLambert };
            let colour = colour_from_b_v(b_v(&name));
            table.push(BodyInfo {
                display,
                name,
                naif: if kind == Kind::Moon { naif } else { 2_000_000 + naif % 1_000_000 },
                parent,
                kind,
                radii_km: radii,
                size_estimated: estimated,
                albedo: albedo.unwrap_or(0.06),
                colour,
                photometry,
                elements,
                v10: magnitude,
            });
        }
        table
    })
}

#[allow(non_upper_case_globals)]
impl Body {
    pub const Earth: Self = Self(0);
    pub const Jupiter: Self = Self(1);
    pub const Mercury: Self = Self(2);
    pub const Mars: Self = Self(3);
    pub const Saturn: Self = Self(4);
    pub const Venus: Self = Self(5);
    pub const Uranus: Self = Self(6);
    pub const Neptune: Self = Self(7);
    pub const Moon: Self = Self(8);
    pub const Sun: Self = Self(9);
    pub const Pluto: Self = Self(10);

    /// The bodies Astronomy Engine computes in `CelestialState` (planets
    /// and the Moon): ids below this.
    pub const PLANETARY: usize = 9;

    /// Interactive cycling order: outward from the Sun, each planet's
    /// major moons after it.
    pub fn tour() -> &'static [Self] {
        static TOUR: OnceLock<Vec<Body>> = OnceLock::new();
        TOUR.get_or_init(|| {
            [
                "mercury", "venus", "earth", "moon", "mars", "phobos", "deimos", "ceres", "vesta", "jupiter", "io",
                "europa", "ganymede", "callisto", "saturn", "mimas", "enceladus", "tethys", "dione", "rhea", "titan",
                "iapetus", "uranus", "miranda", "ariel", "umbriel", "titania", "oberon", "neptune", "triton", "pluto",
                "charon", "haumea", "makemake", "eris",
            ]
            .into_iter()
            .filter_map(Body::parse)
            .collect()
        })
    }

    pub fn count() -> usize {
        table().len()
    }

    pub fn all() -> impl Iterator<Item = Self> {
        (0..table().len() as u16).map(Self)
    }

    pub fn from_index(index: usize) -> Option<Self> {
        (index < table().len()).then_some(Self(index as u16))
    }

    pub fn index(self) -> usize {
        usize::from(self.0)
    }

    pub fn info(self) -> &'static BodyInfo {
        &table()[self.index().min(table().len() - 1)]
    }

    pub fn from_naif(naif: i32) -> Option<Self> {
        table().iter().position(|info| info.naif == naif).map(|index| Self(index as u16))
    }

    /// Equatorial radius (km), the scale the body pass draws at.
    pub fn equatorial_radius_km(self) -> f64 {
        self.info().radii_km[0].max(self.info().radii_km[1])
    }

    pub fn geometric_albedo(self) -> f32 {
        self.info().albedo
    }

    pub fn colour(self) -> [f32; 3] {
        self.info().colour
    }

    /// The Lambert-equivalent reflectance the maps are scaled to:
    /// A = p (2k + 1) / 2 for Minnaert's k (Lambert: 1.5 p), A = p for the
    /// Lunar-Lambert regoliths.
    pub fn true_albedo(self) -> f32 {
        let info = self.info();
        match info.photometry {
            Photometry::Minnaert(k) => info.albedo * (2.0 * k + 1.0) / 2.0,
            Photometry::LunarLambert => info.albedo,
        }
    }

    pub fn kind(self) -> Kind {
        self.info().kind
    }

    pub fn parent(self) -> Option<Self> {
        self.info().parent
    }

    pub fn naif(self) -> i32 {
        self.info().naif
    }

    /// The other globe the star pass traces textured while this one is
    /// drawn: a moon's planet (not the Earth: its scene has its own Moon
    /// path), Pluto's Charon. None for the rest.
    pub fn companion(self) -> Option<Self> {
        if self == Self::Pluto {
            return Self::parse("charon");
        }
        self.parent().filter(|parent| *parent != Self::Earth)
    }

    /// Parse a name (case-insensitive; "S/2003 J 23", "s2003_j23" and
    /// NAIF ids such as "606" work too).
    pub fn parse(value: &str) -> Option<Self> {
        let wanted = value.trim().to_ascii_lowercase();
        if wanted.is_empty() {
            return None;
        }
        let squash = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>();
        let wanted_squashed = squash(&wanted);
        table()
            .iter()
            .position(|info| info.name == wanted)
            .or_else(|| table().iter().position(|info| squash(&info.name) == wanted_squashed && !wanted_squashed.is_empty()))
            .or_else(|| wanted.parse::<i32>().ok().and_then(|naif| table().iter().position(|info| info.naif == naif)))
            .map(|index| Self(index as u16))
    }

    /// Bodies whose name matches `query` (case-insensitive): exact names
    /// first, then prefixes, then other substrings, the larger first.
    pub fn search(query: &str, limit: usize) -> Vec<Self> {
        let wanted = query.trim().to_ascii_lowercase();
        if wanted.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<(u8, f64, Self)> = Self::all()
            .filter_map(|body| {
                let name = body.name();
                let rank = if name == wanted {
                    0
                } else if name.starts_with(&wanted) {
                    1
                } else if name.contains(&wanted) {
                    2
                } else {
                    return None;
                };
                Some((rank, -body.equatorial_radius_km(), body))
            })
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        found.into_iter().take(limit).map(|(_, _, body)| body).collect()
    }

    /// "moon of Saturn", "dwarf planet", ... for listings.
    pub fn description(self) -> String {
        match (self.kind(), self.parent()) {
            (Kind::Moon, Some(parent)) => format!("moon of {}", parent.display_name()),
            (Kind::Moon, None) => "moon".to_owned(),
            (Kind::Planet, _) => "planet".to_owned(),
            (Kind::DwarfPlanet, _) => "dwarf planet".to_owned(),
            (Kind::Asteroid, _) => "asteroid".to_owned(),
            (Kind::Star, _) => "star".to_owned(),
        }
    }

    /// Canonical CLI/log name.
    pub fn name(self) -> &'static str {
        &self.info().name
    }

    pub fn display_name(self) -> &'static str {
        &self.info().display
    }

    /// Fragment-shader selector, carried in `sun_direction.w` (exact in an
    /// f32 up to 2^24): the index in the table.
    pub fn id(self) -> f32 {
        f32::from(self.0)
    }
}

/// Environment variable selecting the startup body.
pub const BODY_ENV: &str = "EARTH_NATIVE_BODY";

/// Resolve the startup body from `EARTH_NATIVE_BODY`, defaulting to Earth.
pub fn from_environment() -> Body {
    env::var(BODY_ENV)
        .ok()
        .and_then(|value| Body::parse(&value))
        .unwrap_or(Body::Earth)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_is_case_insensitive_and_closed() {
        assert_eq!(Body::parse("earth"), Some(Body::Earth));
        assert_eq!(Body::parse("EARTH"), Some(Body::Earth));
        for body in Body::all() {
            assert_eq!(Body::parse(body.name()), Some(body), "{}", body.name());
        }
        assert_eq!(Body::parse("vulcan"), None);
        assert_eq!(Body::parse(""), None);
        assert_eq!(Body::parse("Titan").map(Body::naif), Some(606));
        assert_eq!(Body::parse("606"), Body::parse("titan"));
    }

    #[test]
    fn the_historical_ids_hold_and_the_tour_is_ordered() {
        for (index, name) in ["earth", "jupiter", "mercury", "mars", "saturn", "venus", "uranus", "neptune", "moon", "sun", "pluto"]
            .into_iter()
            .enumerate()
        {
            let body = Body::parse(name).unwrap();
            assert_eq!(body.id(), index as f32);
            assert_eq!(body.index(), index);
        }
        let tour = Body::tour();
        assert_eq!(tour.first(), Some(&Body::Mercury));
        assert!(tour.contains(&Body::Moon) && tour.contains(&Body::Neptune));
        assert!(tour.iter().any(|body| body.name() == "titan"));
    }

    #[test]
    fn every_known_moon_is_in_the_table() {
        let moons = Body::all().filter(|body| body.kind() == Kind::Moon).count();
        // JPL's satellite table (461 incl. the Moon) less none.
        assert!(moons >= 450, "{moons}");
        let titan = Body::parse("titan").unwrap();
        assert_eq!(titan.parent(), Some(Body::Saturn));
        assert!((titan.equatorial_radius_km() - 2_575.0).abs() < 1.0);
        let phobos = Body::parse("phobos").unwrap();
        assert_eq!(phobos.info().radii_km, [13.0, 11.4, 9.1]);
        assert_eq!(Body::parse("charon").and_then(Body::parent), Some(Body::Pluto));
        assert_eq!(Body::parse("eris").map(Body::kind), Some(Kind::DwarfPlanet));
        assert!(Body::parse("S/2003 J 23").is_some());
    }

    #[test]
    fn search_finds_names_best_first() {
        let titan = Body::search("tit", 5);
        assert_eq!(titan.first().map(|b| b.name()), Some("titan"), "the larger of Titan and Titania first");
        assert!(titan.iter().any(|b| b.name() == "titania"));
        assert_eq!(Body::search("io", 1), vec![Body::parse("io").unwrap()]);
        assert!(Body::search("zzzz", 5).is_empty());
        assert_eq!(Body::parse("charon").unwrap().description(), "moon of Pluto");
    }

    #[test]
    fn redder_bodies_are_redder() {
        let io = colour_from_b_v(1.17);
        let solar = colour_from_b_v(SOLAR_B_V);
        assert!((solar[0] - 1.0).abs() < 1e-6 && (solar[2] - 1.0).abs() < 1e-6);
        assert!(io[0] > 1.2 && io[2] < 0.7, "{io:?}");
    }

    #[test]
    fn the_minnaert_albedos_match_the_shader() {
        // earth.frag's former constants: Jupiter 0.538 x 1.4, Mars 0.170 x
        // 1.25, Venus 0.689 x 1.3, Uranus 0.488 x 1.35, Mercury 0.142.
        assert!((Body::Jupiter.true_albedo() - 0.538 * 1.4).abs() < 1e-6);
        assert!((Body::Mars.true_albedo() - 0.170 * 1.25).abs() < 1e-6);
        assert!((Body::Venus.true_albedo() - 0.689 * 1.3).abs() < 1e-6);
        assert!((Body::Uranus.true_albedo() - 0.488 * 1.35).abs() < 1e-6);
        assert!((Body::Mercury.true_albedo() - 0.142).abs() < 1e-6);
    }
}

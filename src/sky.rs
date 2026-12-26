//! Physically based atmosphere: the lookup tables the Earth shader's view-ray
//! march reads (Bruneton & Neyret 2008 parameterisation, Hillaire 2020
//! multiple-scattering approximation).
//!
//! Everything is in kilometres and relative to a unit solar irradiance at the
//! top of the atmosphere; the shader scales by its own sunlight units. RGB are
//! sRGB bands, not single wavelengths: each coefficient is the spectrum
//! averaged over that channel's colour-matching function (CIE 1931 via the
//! Wyman-Sloan-Shirley fit, times the sRGB matrix) under the 5778 K Sun, which
//! is exact for thin paths. Single lines (650/550/450 nm) missed that the red
//! channel spans the Chappuis ozone peak at 603 nm: they absorbed green over
//! red and tinted long grazing paths magenta, where orbital photographs show
//! the limb and the far haze cyan.
//!
//! Constituents:
//! - air: Rayleigh scattering (Bodhaine et al. 1999 dispersion), vertical
//!   optical depth 0.057/0.110/0.266, stacked as the US Standard Atmosphere
//!   1976 (`air_density`);
//! - ozone: Chappuis-band absorption (Serdyuchenko/Gorshelev 2013 cross
//!   sections at 223 K), a 25 km-peaked layer (tent, 15 km half width) of
//!   ~300 DU column;
//! - aerosol: optical depth 0.18 at 550 nm, Angstrom exponent 0.5, scale
//!   height 3.0 km, single-scattering albedo 0.94, Cornette-Shanks g = 0.68:
//!   a dust/marine mix calibrated so haze brightens toward the horizon as in
//!   ISS Earth-observation footage (the MODIS global mean is 0.12-0.15; the
//!   subtropical dust belts under the orbit are 0.3-0.6).

use std::f64::consts::PI;

pub const GROUND_KM: f64 = 6_378.137;
pub const TOP_KM: f64 = GROUND_KM + 100.0;

/// Sea-level coefficients, for the vertical optical depth the former single
/// 8 km exponential had (7.117/13.745/33.233e-3 per km x 8 km) over the
/// 8.413 km column of `air_density`.
pub const RAYLEIGH_SCATTERING: [f64; 3] = [6.7676e-3, 1.30702e-2, 3.16015e-2];
/// Air density relative to sea level is a piecewise exponential through the
/// US Standard Atmosphere 1976 (within 5 % to 45 km): scale height 9.3 km in
/// the troposphere, 6.4 km through the cold tropopause and stratosphere,
/// 7.9 km above 47 km. One 8 km exponential put twice the real air at
/// 40-60 km, so the limb glow faded over 6.7 km of height where the
/// registered ISS photo ISS075-E-198901 fades over 5.6 km.
pub const AIR_SCALE_KM: [f64; 3] = [9.3, 6.4, 7.9];
pub const AIR_BREAK_KM: [f64; 2] = [11.0, 47.0];

pub fn air_density(h: f64) -> f64 {
    let h = h.max(0.0);
    let [h0, h1, h2] = AIR_SCALE_KM;
    let [b0, b1] = AIR_BREAK_KM;
    (-(h / h0 + (h - b0).max(0.0) * (1.0 / h1 - 1.0 / h0) + (h - b1).max(0.0) * (1.0 / h2 - 1.0 / h1))).exp()
}

/// Column of air above `h` up to the top of the atmosphere, in km of
/// sea-level air (8.413 from the ground).
#[cfg(test)]
pub fn air_column_above(h: f64) -> f64 {
    let h = h.max(0.0);
    let [h0, h1, h2] = AIR_SCALE_KM;
    let [b0, b1] = AIR_BREAK_KM;
    let top = air_density(TOP_KM - GROUND_KM);
    let above_b1 = h2 * (air_density(b1) - top);
    let above_b0 = h1 * (air_density(b0) - air_density(b1)) + above_b1;
    if h < b0 {
        h0 * (air_density(h) - air_density(b0)) + above_b0
    } else if h < b1 {
        h1 * (air_density(h) - air_density(b1)) + above_b1
    } else {
        h2 * (air_density(h) - top)
    }
}
pub const OZONE_ABSORPTION: [f64; 3] = [2.785e-3, 1.779e-3, 0.0];
pub const OZONE_PEAK_KM: f64 = 25.0;
pub const OZONE_HALF_WIDTH_KM: f64 = 15.0;
pub const AEROSOL_OPTICAL_DEPTH_550: f64 = 0.18;
pub const AEROSOL_ANGSTROM: f64 = 0.5;
pub const AEROSOL_SCALE_KM: f64 = 3.0;
pub const AEROSOL_ALBEDO: f64 = 0.94;
pub const AEROSOL_G: f64 = 0.68;
/// Mean reflectance of what lies under the air (ocean ~0.06, land ~0.2,
/// cloud excluded), only for light the ground returns into the sky.
pub const GROUND_ALBEDO: f64 = 0.12;

pub const TRANSMITTANCE_WIDTH: usize = 256;
pub const TRANSMITTANCE_HEIGHT: usize = 64;
pub const MULTISCATTER_SIZE: usize = 32;
pub const IRRADIANCE_WIDTH: usize = 64;
pub const IRRADIANCE_HEIGHT: usize = 16;
/// The irradiance table spans the lowest 16 km (surface, cloud tops).
pub const IRRADIANCE_TOP_KM: f64 = 16.0;

/// Wavelengths at which a power law (the aerosol Angstrom law) takes its
/// sRGB band average, for exponents 0-1.5 to within 0.3 %.
pub const EFFECTIVE_WAVELENGTHS_NM: [f64; 3] = [640.0, 545.0, 440.0];

fn aerosol_scattering() -> [f64; 3] {
    EFFECTIVE_WAVELENGTHS_NM.map(|nm| {
        AEROSOL_OPTICAL_DEPTH_550 / AEROSOL_SCALE_KM * (550.0 / nm).powf(AEROSOL_ANGSTROM) * AEROSOL_ALBEDO
    })
}

fn aerosol_extinction() -> [f64; 3] {
    aerosol_scattering().map(|s| s / AEROSOL_ALBEDO)
}

use crate::unreal_profile::{
    UP_EARTH_MESH_KM, UP_MIE_ABSORPTION_SCALE, UP_MIE_KM, UP_MIE_SCALE, UP_RAYLEIGH_KM,
    UP_RAYLEIGH_SCALE, UP_SKY_BOTTOM_KM, UP_SKY_HEIGHT_KM,
};
pub use crate::unreal_profile::UP_EXPOSURE_FACTOR;

/// IncredibleEarth80K SkyAtmosphere constants scaled to real Earth radii.
pub const UNREAL_SCALE: f64 = UP_SKY_BOTTOM_KM / 6371.0;
pub const UNREAL_RAYLEIGH: [f64; 3] = [
    UP_RAYLEIGH_SCALE * 0.175287 * UNREAL_SCALE,
    UP_RAYLEIGH_SCALE * 0.409607 * UNREAL_SCALE,
    UP_RAYLEIGH_SCALE * UNREAL_SCALE,
];
pub const UNREAL_RAYLEIGH_KM: f64 = UP_RAYLEIGH_KM / UNREAL_SCALE;
pub const UNREAL_MIE_SCATTERING: f64 = UP_MIE_SCALE * UNREAL_SCALE;
pub const UNREAL_MIE_ABSORPTION: [f64; 3] = [
    UP_MIE_ABSORPTION_SCALE * 0.9 * UNREAL_SCALE,
    UP_MIE_ABSORPTION_SCALE * 1.1 * UNREAL_SCALE,
    UP_MIE_ABSORPTION_SCALE * 0.9 * UNREAL_SCALE,
];
pub const UNREAL_MIE_KM: f64 = UP_MIE_KM / UNREAL_SCALE;
pub const UNREAL_GROUND_OFFSET_KM: f64 = (UP_EARTH_MESH_KM - UP_SKY_BOTTOM_KM) / UNREAL_SCALE;
pub const UNREAL_TOP_KM: f64 =
    GROUND_KM + (UP_SKY_BOTTOM_KM + UP_SKY_HEIGHT_KM - UP_EARTH_MESH_KM) / UNREAL_SCALE;
pub const UNREAL_OZONE: [f64; 3] = [
    0.001881 * 0.345561 * UNREAL_SCALE,
    0.001881 * UNREAL_SCALE,
    0.001881 * 0.045189 * UNREAL_SCALE,
];
pub const UNREAL_OZONE_TIP_KM: f64 = 25.0 / UNREAL_SCALE;
pub const UNREAL_OZONE_WIDTH_KM: f64 = 15.0 / UNREAL_SCALE;
/// UE5 FColor(170, 170, 170) sRGB -> linear 0.402.
pub const UNREAL_GROUND_ALBEDO: f64 = 0.402;

#[derive(Clone, Copy)]
enum AtmosphereModel {
    Physical,
    Unreal,
}

impl AtmosphereModel {
    const fn top_km(self) -> f64 {
        match self {
            Self::Physical => TOP_KM,
            Self::Unreal => UNREAL_TOP_KM,
        }
    }

    const fn ground_albedo(self) -> f64 {
        match self {
            Self::Physical => GROUND_ALBEDO,
            Self::Unreal => UNREAL_GROUND_ALBEDO,
        }
    }

    fn medium(self, h: f64) -> Medium {
        let h = h.max(0.0);
        match self {
            Self::Physical => {
                let dr = air_density(h);
                let dm = (-h / AEROSOL_SCALE_KM).exp();
                let dozone = (1.0 - (h - OZONE_PEAK_KM).abs() / OZONE_HALF_WIDTH_KM).max(0.0);
                let (ms, me) = (aerosol_scattering(), aerosol_extinction());
                let rayleigh = RAYLEIGH_SCATTERING.map(|b| b * dr);
                let mie = ms.map(|b| b * dm);
                let extinction =
                    [0, 1, 2].map(|c| rayleigh[c] + me[c] * dm + OZONE_ABSORPTION[c] * dozone);
                Medium { rayleigh, mie, extinction }
            }
            Self::Unreal => {
                let hu = h + UNREAL_GROUND_OFFSET_KM;
                let dr = (-hu / UNREAL_RAYLEIGH_KM).exp();
                let dm = (-hu / UNREAL_MIE_KM).exp();
                let rayleigh = UNREAL_RAYLEIGH.map(|b| b * dr);
                let mie = [UNREAL_MIE_SCATTERING * dm; 3];
                let ozone =
                    (1.0 - (hu - UNREAL_OZONE_TIP_KM).abs() / UNREAL_OZONE_WIDTH_KM).max(0.0);
                let extinction = [0, 1, 2].map(|c| {
                    rayleigh[c] + mie[c] + UNREAL_MIE_ABSORPTION[c] * dm + UNREAL_OZONE[c] * ozone
                });
                Medium { rayleigh, mie, extinction }
            }
        }
    }
}

/// Sea-level-normalised scattering and extinction at altitude `h` km.
#[derive(Clone, Copy)]
struct Medium {
    rayleigh: [f64; 3],
    mie: [f64; 3],
    extinction: [f64; 3],
}

fn medium(h: f64) -> Medium {
    AtmosphereModel::Physical.medium(h)
}

pub fn rayleigh_phase(cosine: f64) -> f64 {
    3.0 / (16.0 * PI) * (1.0 + cosine * cosine)
}

/// Cornette-Shanks, normalised over the sphere.
fn mie_phase(cosine: f64, g: f64) -> f64 {
    let k = 3.0 / (8.0 * PI) * (1.0 - g * g) / (2.0 + g * g);
    k * (1.0 + cosine * cosine) / (1.0 + g * g - 2.0 * g * cosine).powf(1.5)
}

/// Distance from radius `r` along zenith cosine `mu` to the top of the air.
fn distance_to_top(r: f64, mu: f64, model: AtmosphereModel) -> f64 {
    let top = model.top_km();
    (-r * mu + (r * r * (mu * mu - 1.0) + top * top).max(0.0).sqrt()).max(0.0)
}

/// Distance to the ground, or None when the ray misses it.
fn distance_to_ground(r: f64, mu: f64) -> Option<f64> {
    let discriminant = r * r * (mu * mu - 1.0) + GROUND_KM * GROUND_KM;
    (mu < 0.0 && discriminant >= 0.0).then(|| (-r * mu - discriminant.sqrt()).max(0.0))
}

fn exp3(v: [f64; 3]) -> [f64; 3] {
    v.map(|x| (-x).exp())
}

/// Exact (fine midpoint) transmittance from (r, mu) to the top of the air.
#[cfg(test)]
pub fn integrate_transmittance(r: f64, mu: f64) -> [f64; 3] {
    integrate_transmittance_for(r, mu, AtmosphereModel::Physical)
}

fn integrate_transmittance_for(r: f64, mu: f64, model: AtmosphereModel) -> [f64; 3] {
    const STEPS: usize = 256;
    let length = distance_to_top(r, mu, model);
    let dt = length / STEPS as f64;
    let mut depth = [0.0; 3];
    for i in 0..STEPS {
        let t = (i as f64 + 0.5) * dt;
        let ri = (r * r + t * t + 2.0 * r * mu * t).sqrt();
        let m = model.medium(ri - GROUND_KM);
        for (sum, extinction) in depth.iter_mut().zip(m.extinction) {
            *sum += extinction * dt;
        }
    }
    exp3(depth)
}

fn unit_to_texel(x: f64, size: usize) -> f64 {
    0.5 / size as f64 + x * (1.0 - 1.0 / size as f64)
}

fn texel_to_unit(u: f64, size: usize) -> f64 {
    (u - 0.5 / size as f64) / (1.0 - 1.0 / size as f64)
}

/// Bruneton's (r, mu) -> uv, for rays that do not hit the ground.
#[cfg(test)]
pub fn transmittance_uv(r: f64, mu: f64) -> (f64, f64) {
    transmittance_uv_for(r, mu, AtmosphereModel::Physical)
}

fn transmittance_uv_for(r: f64, mu: f64, model: AtmosphereModel) -> (f64, f64) {
    let top = model.top_km();
    let h = (top * top - GROUND_KM * GROUND_KM).sqrt();
    let rho = (r * r - GROUND_KM * GROUND_KM).max(0.0).sqrt();
    let d = distance_to_top(r, mu, model);
    let d_min = top - r;
    let d_max = rho + h;
    let x_mu = ((d - d_min) / (d_max - d_min)).clamp(0.0, 1.0);
    let x_r = (rho / h).clamp(0.0, 1.0);
    (unit_to_texel(x_mu, TRANSMITTANCE_WIDTH), unit_to_texel(x_r, TRANSMITTANCE_HEIGHT))
}

#[cfg(test)]
fn transmittance_r_mu(u: f64, v: f64) -> (f64, f64) {
    transmittance_r_mu_for(u, v, AtmosphereModel::Physical)
}

fn transmittance_r_mu_for(u: f64, v: f64, model: AtmosphereModel) -> (f64, f64) {
    let top = model.top_km();
    let x_mu = texel_to_unit(u, TRANSMITTANCE_WIDTH);
    let x_r = texel_to_unit(v, TRANSMITTANCE_HEIGHT);
    let h = (top * top - GROUND_KM * GROUND_KM).sqrt();
    let rho = h * x_r;
    let r = (rho * rho + GROUND_KM * GROUND_KM).sqrt();
    let d_min = top - r;
    let d_max = rho + h;
    let d = d_min + x_mu * (d_max - d_min);
    let mu = if d == 0.0 { 1.0 } else { ((h * h - rho * rho - d * d) / (2.0 * r * d)).clamp(-1.0, 1.0) };
    (r, mu)
}

/// Transmittance of the air along a straight ray from `origin` (km, Earth
/// centred) in unit direction `dir`; zero when the ray meets the ground.
pub fn ray_transmittance(origin: [f64; 3], dir: [f64; 3]) -> [f64; 3] {
    let b = origin[0] * dir[0] + origin[1] * dir[1] + origin[2] * dir[2];
    let c = origin.iter().map(|v| v * v).sum::<f64>();
    let ground = b * b - (c - GROUND_KM * GROUND_KM);
    if ground > 0.0 && -b - ground.sqrt() > 0.0 {
        return [0.0; 3];
    }
    let top = b * b - (c - TOP_KM * TOP_KM);
    if top <= 0.0 {
        return [1.0; 3];
    }
    let t0 = (-b - top.sqrt()).max(0.0);
    let t1 = -b + top.sqrt();
    if t1 <= t0 {
        return [1.0; 3];
    }
    // Sample densely around the closest approach, where the density peaks.
    const STEPS: usize = 160;
    let closest = (-b).clamp(t0, t1);
    let mut depth = [0.0; 3];
    let mut previous = t0;
    for i in 1..=STEPS {
        let u = i as f64 / STEPS as f64;
        // Piecewise-quadratic map concentrating samples near `closest`.
        let t = if u <= 0.5 {
            let v = u / 0.5;
            closest - (closest - t0) * (1.0 - v) * (1.0 - v)
        } else {
            let v = (u - 0.5) / 0.5;
            closest + (t1 - closest) * v * v
        };
        let mid = 0.5 * (previous + t);
        let dt = t - previous;
        previous = t;
        let p = [origin[0] + dir[0] * mid, origin[1] + dir[1] * mid, origin[2] + dir[2] * mid];
        let r = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        let m = medium(r - GROUND_KM);
        for (sum, extinction) in depth.iter_mut().zip(m.extinction) {
            *sum += extinction * dt;
        }
    }
    exp3(depth)
}

/// Refraction of the sky seen across the limb from above the air
/// (shaders/refraction.glsl carries the same numbers and functions).
/// n - 1 of sea-level air in visible light.
pub const REFRACTIVITY: f64 = 2.775e-4;
/// (n - 1) R at sea level, km: by Bouguer's invariant the straight line a
/// camera looks along runs this much, times the density, above the light's
/// real closest approach.
pub const REFRACTIVITY_KM: f64 = 1.77;
/// No bending is modelled above this height (it is 1e-7 radians there).
pub const REFRACTION_TOP_KM: f64 = 90.0;
/// The tropopause, across which the density's scale height is eased.
pub const REFRACTION_EASE_KM: [f64; 2] = [7.0, 12.5];

fn refraction_scale_km(h: f64) -> f64 {
    let [lo, hi] = REFRACTION_EASE_KM;
    let t = ((h - lo) / (hi - lo)).clamp(0.0, 1.0);
    AIR_SCALE_KM[0] + (AIR_SCALE_KM[1] - AIR_SCALE_KM[0]) * t * t * (3.0 - 2.0 * t)
}

/// Whole bend (radians) of light that passes the Earth `h` km up, in and
/// out of the air: an exponential layer of scale height H bends a grazing
/// ray by (n - 1) sqrt(2 pi r / H), and the ray's own curve keeps it in the
/// dense air as if the Earth were 1 / (1 - k) larger (k: the ray's
/// curvature over the Earth's, 0.19 at sea level). 69 arcminutes at sea
/// level: twice the 34.5 a ground observer sees at the horizon.
pub fn refraction_bend(h: f64) -> f64 {
    let density = air_density(h);
    let scale = refraction_scale_km(h);
    REFRACTIVITY * density * (std::f64::consts::TAU * (GROUND_KM + h) / (scale - REFRACTIVITY_KM * density)).sqrt()
}

/// The angle from the nadir at which a far source truly lies when its light,
/// closest to the Earth at height `h`, reaches a camera `distance` km from
/// the Earth's centre, and the angle the camera sees it at.
fn refraction_true_and_seen_angle(h: f64, distance: f64) -> (f64, f64) {
    let seen = ((GROUND_KM + h + REFRACTIVITY_KM * air_density(h)) / distance).min(1.0).asin();
    (seen - refraction_bend(h), seen)
}

/// Where a camera above the air sees a far source that truly lies along the
/// unit vector `direction`: lifted off the limb by the bend of the light
/// that reaches it. Also the share of a point source's light that still
/// arrives (its image is squeezed toward the limb). `None` when the ground
/// hides the source. Unchanged from inside the air (not modelled).
pub fn apparent_direction(camera_km: [f64; 3], direction: [f64; 3]) -> Option<([f64; 3], f64)> {
    let distance = camera_km.iter().map(|v| v * v).sum::<f64>().sqrt();
    let top = GROUND_KM + REFRACTION_TOP_KM;
    if distance <= top {
        return Some((direction, 1.0));
    }
    let centre = camera_km.map(|v| -v / distance);
    let cosine: f64 = (0..3).map(|i| direction[i] * centre[i]).sum();
    if cosine <= 0.0 {
        return Some((direction, 1.0));
    }
    let sine = (1.0 - cosine * cosine).max(0.0).sqrt();
    if sine * distance >= top {
        return Some((direction, 1.0));
    }
    let angle = cosine.min(1.0).acos();
    if refraction_true_and_seen_angle(0.0, distance).0 > angle {
        return None;
    }
    // The true angle rises with the height of the closest approach: halve
    // the air's depth to the one that gives this source's.
    let (mut low, mut high) = (0.0, REFRACTION_TOP_KM);
    for _ in 0..48 {
        let middle = 0.5 * (low + high);
        if refraction_true_and_seen_angle(middle, distance).0 > angle {
            high = middle;
        } else {
            low = middle;
        }
    }
    let h = 0.5 * (low + high);
    let (truth, seen) = refraction_true_and_seen_angle(h, distance);
    let (truth_above, seen_above) = refraction_true_and_seen_angle(h + 0.05, distance);
    let dilution = ((seen_above - seen) / (truth_above - truth).max(1.0e-15)).clamp(0.0, 1.0);
    let bend = seen - truth;
    let tangent: [f64; 3] = std::array::from_fn(|i| (direction[i] * cosine - centre[i]) / sine.max(1.0e-9));
    Some((std::array::from_fn(|i| direction[i] * bend.cos() + tangent[i] * bend.sin()), dilution))
}

pub struct Tables {
    pub transmittance: Vec<[f32; 3]>,
    pub multiscatter: Vec<[f32; 3]>,
    pub irradiance: Vec<[f32; 3]>,
}

struct TransmittanceTable<'a>(&'a [[f32; 3]], AtmosphereModel);

impl TransmittanceTable<'_> {
    fn sample(&self, r: f64, mu: f64) -> [f64; 3] {
        let (u, v) = transmittance_uv_for(r, mu, self.1);
        bilinear(self.0, TRANSMITTANCE_WIDTH, TRANSMITTANCE_HEIGHT, u, v)
    }

    /// Sunlight reaching radius r with sun zenith cosine mu_s, zero when the
    /// Earth is in the way (no penumbra on the CPU side).
    fn sun(&self, r: f64, mu_s: f64) -> [f64; 3] {
        let horizon = -(1.0 - (GROUND_KM / r).powi(2)).max(0.0).sqrt();
        if mu_s < horizon { [0.0; 3] } else { self.sample(r, mu_s) }
    }
}

fn bilinear(table: &[[f32; 3]], width: usize, height: usize, u: f64, v: f64) -> [f64; 3] {
    let x = (u * width as f64 - 0.5).clamp(0.0, (width - 1) as f64);
    let y = (v * height as f64 - 0.5).clamp(0.0, (height - 1) as f64);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(width - 1), (y0 + 1).min(height - 1));
    let (fx, fy) = (x - x0 as f64, y - y0 as f64);
    let at = |xx: usize, yy: usize| table[yy * width + xx];
    [0, 1, 2].map(|c| {
        let top = at(x0, y0)[c] as f64 * (1.0 - fx) + at(x1, y0)[c] as f64 * fx;
        let bottom = at(x0, y1)[c] as f64 * (1.0 - fx) + at(x1, y1)[c] as f64 * fx;
        top * (1.0 - fy) + bottom * fy
    })
}

fn multiscatter_texel(transmittance: &TransmittanceTable, r: f64, mu_s: f64) -> [f64; 3] {
    multiscatter_texel_albedo(transmittance, r, mu_s, transmittance.1.ground_albedo())
}

fn multiscatter_texel_albedo(transmittance: &TransmittanceTable, r: f64, mu_s: f64, ground_albedo: f64) -> [f64; 3] {
    // Hillaire 2020, section 5.5: second-order isotropic radiance L2 and the
    // transfer factor f_ms from 64 directions; Psi = L2 / (1 - f_ms).
    const SQRT_SAMPLES: usize = 8;
    const STEPS: usize = 32;
    let model = transmittance.1;
    let sun = [(1.0 - mu_s * mu_s).max(0.0).sqrt(), 0.0, mu_s];
    let isotropic = 1.0 / (4.0 * PI);
    let solid_angle = 4.0 * PI / (SQRT_SAMPLES * SQRT_SAMPLES) as f64;
    let mut l2 = [0.0; 3];
    let mut fms = [0.0; 3];
    for i in 0..SQRT_SAMPLES {
        for j in 0..SQRT_SAMPLES {
            let theta = 2.0 * PI * (i as f64 + 0.5) / SQRT_SAMPLES as f64;
            let cos_phi = 1.0 - 2.0 * (j as f64 + 0.5) / SQRT_SAMPLES as f64;
            let sin_phi = (1.0 - cos_phi * cos_phi).sqrt();
            let dir = [theta.cos() * sin_phi, theta.sin() * sin_phi, cos_phi];
            let mu = dir[2];
            let ground = distance_to_ground(r, mu);
            let length = ground.unwrap_or_else(|| distance_to_top(r, mu, model));
            let dt = length / STEPS as f64;
            let mut throughput = [1.0; 3];
            let mut l = [0.0; 3];
            let mut f = [0.0; 3];
            for s in 0..STEPS {
                let t = (s as f64 + 0.5) * dt;
                let p = [dir[0] * t, dir[1] * t, r + dir[2] * t];
                let rp = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
                let m = model.medium(rp - GROUND_KM);
                let mu_sp = (p[0] * sun[0] + p[2] * sun[2]) / rp;
                let sun_t = transmittance.sun(rp, mu_sp);
                for c in 0..3 {
                    let scattering = m.rayleigh[c] + m.mie[c];
                    let step_t = (-m.extinction[c] * dt).exp();
                    let integral = (1.0 - step_t) / m.extinction[c].max(1.0e-12);
                    l[c] += throughput[c] * sun_t[c] * scattering * isotropic * integral;
                    f[c] += throughput[c] * scattering * integral;
                    throughput[c] *= step_t;
                }
            }
            if let Some(tg) = ground {
                let p = [dir[0] * tg, dir[1] * tg, r + dir[2] * tg];
                let rp = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
                let mu_sg = (p[0] * sun[0] + p[2] * sun[2]) / rp;
                let sun_t = transmittance.sun(rp, mu_sg);
                for c in 0..3 {
                    l[c] += throughput[c] * sun_t[c] * mu_sg.max(0.0) * ground_albedo / PI;
                }
            }
            for c in 0..3 {
                l2[c] += l[c] * solid_angle;
                fms[c] += f[c] * solid_angle;
            }
        }
    }
    [0, 1, 2].map(|c| {
        let l2 = l2[c] * isotropic;
        let f = (fms[c] * isotropic).min(0.99);
        l2 / (1.0 - f)
    })
}

fn multiscatter_uv_to_r_mu(u: f64, v: f64, model: AtmosphereModel) -> (f64, f64) {
    let mu_s = texel_to_unit(u, MULTISCATTER_SIZE) * 2.0 - 1.0;
    let r = GROUND_KM + texel_to_unit(v, MULTISCATTER_SIZE) * (model.top_km() - GROUND_KM);
    (r.max(GROUND_KM + 0.01), mu_s)
}

fn sample_multiscatter(table: &[[f32; 3]], r: f64, mu_s: f64, model: AtmosphereModel) -> [f64; 3] {
    let u = unit_to_texel(0.5 + 0.5 * mu_s, MULTISCATTER_SIZE);
    let v = unit_to_texel((r - GROUND_KM) / (model.top_km() - GROUND_KM), MULTISCATTER_SIZE);
    bilinear(table, MULTISCATTER_SIZE, MULTISCATTER_SIZE, u, v)
}

/// Downward sky irradiance on a horizontal surface at radius r (clear sky,
/// relative to unit top-of-atmosphere solar irradiance): single scattering
/// with the full phase functions plus the multiple-scattering term.
fn irradiance_texel(transmittance: &TransmittanceTable, multiscatter: &[[f32; 3]], r: f64, mu_s: f64) -> [f64; 3] {
    const AZIMUTHS: usize = 16;
    const ZENITHS: usize = 8;
    const STEPS: usize = 24;
    let model = transmittance.1;
    let g = match model {
        AtmosphereModel::Physical => AEROSOL_G,
        AtmosphereModel::Unreal => 0.8,
    };
    let sun = [(1.0 - mu_s * mu_s).max(0.0).sqrt(), 0.0, mu_s];
    let mut e = [0.0; 3];
    for a in 0..AZIMUTHS {
        let phi = 2.0 * PI * (a as f64 + 0.5) / AZIMUTHS as f64;
        for z in 0..ZENITHS {
            // Cosine-weighted zenith rings: mu uniform in mu^2.
            let mu = ((z as f64 + 0.5) / ZENITHS as f64).sqrt();
            let sin = (1.0 - mu * mu).sqrt();
            let dir = [phi.cos() * sin, phi.sin() * sin, mu];
            let cosine = dir[0] * sun[0] + dir[2] * sun[2];
            let (pr, pm) = (rayleigh_phase(cosine), mie_phase(cosine, g));
            let length = distance_to_top(r, mu, model);
            let dt = length / STEPS as f64;
            let mut throughput = [1.0; 3];
            let mut l = [0.0; 3];
            for s in 0..STEPS {
                let t = (s as f64 + 0.5) * dt;
                let p = [dir[0] * t, dir[1] * t, r + dir[2] * t];
                let rp = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
                let m = model.medium(rp - GROUND_KM);
                let mu_sp = (p[0] * sun[0] + p[2] * sun[2]) / rp;
                let sun_t = transmittance.sun(rp, mu_sp);
                let psi = sample_multiscatter(multiscatter, rp, mu_sp, model);
                for c in 0..3 {
                    let source = sun_t[c] * (m.rayleigh[c] * pr + m.mie[c] * pm)
                        + psi[c] * (m.rayleigh[c] + m.mie[c]);
                    let step_t = (-m.extinction[c] * dt).exp();
                    l[c] += throughput[c] * source * (1.0 - step_t) / m.extinction[c].max(1.0e-12);
                    throughput[c] *= step_t;
                }
            }
            // Cosine-weighted rings: each sample carries pi / N of E.
            for c in 0..3 {
                e[c] += l[c] * PI / (AZIMUTHS * ZENITHS) as f64;
            }
        }
    }
    e
}

#[cfg(test)]
pub fn irradiance_uv(r: f64, mu_s: f64) -> (f64, f64) {
    (
        unit_to_texel(0.5 + 0.5 * mu_s, IRRADIANCE_WIDTH),
        unit_to_texel(((r - GROUND_KM) / IRRADIANCE_TOP_KM).clamp(0.0, 1.0), IRRADIANCE_HEIGHT),
    )
}

/// `f(0..count)` on all cores in contiguous chunks (texels are
/// independent); the same values as a serial map, in order.
pub(crate) fn parallel_map<T: Send + Default + Clone, F: Fn(usize) -> T + Sync>(count: usize, f: F) -> Vec<T> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(count.max(1));
    if threads == 1 {
        return (0..count).map(f).collect();
    }
    let chunk = count.div_ceil(threads);
    let mut out = vec![T::default(); count];
    std::thread::scope(|scope| {
        for (index, slice) in out.chunks_mut(chunk).enumerate() {
            let f = &f;
            scope.spawn(move || {
                for (offset, value) in slice.iter_mut().enumerate() {
                    *value = f(index * chunk + offset);
                }
            });
        }
    });
    out
}

/// The three tables, each spread over all cores (367 ms serially at
/// startup, the largest share of the time to the first frame).
pub fn bake() -> Tables {
    bake_model(AtmosphereModel::Physical)
}

/// The IncredibleEarth80K SkyAtmosphere tables, stacked under the physical
/// tables in the same LUT textures so switching looks requires no GPU rebuild.
pub fn bake_unreal() -> Tables {
    bake_model(AtmosphereModel::Unreal)
}

fn bake_model(model: AtmosphereModel) -> Tables {
    let transmittance: Vec<[f32; 3]> = parallel_map(TRANSMITTANCE_WIDTH * TRANSMITTANCE_HEIGHT, |index| {
        let (x, y) = (index % TRANSMITTANCE_WIDTH, index / TRANSMITTANCE_WIDTH);
        let (r, mu) = transmittance_r_mu_for(
            (x as f64 + 0.5) / TRANSMITTANCE_WIDTH as f64,
            (y as f64 + 0.5) / TRANSMITTANCE_HEIGHT as f64,
            model,
        );
        integrate_transmittance_for(r, mu, model).map(|v| v as f32)
    });
    let table = TransmittanceTable(&transmittance, model);
    let multiscatter: Vec<[f32; 3]> = parallel_map(MULTISCATTER_SIZE * MULTISCATTER_SIZE, |index| {
        let (x, y) = (index % MULTISCATTER_SIZE, index / MULTISCATTER_SIZE);
        let (r, mu_s) = multiscatter_uv_to_r_mu(
            (x as f64 + 0.5) / MULTISCATTER_SIZE as f64,
            (y as f64 + 0.5) / MULTISCATTER_SIZE as f64,
            model,
        );
        multiscatter_texel(&table, r, mu_s).map(|v| v as f32)
    });
    let irradiance: Vec<[f32; 3]> = parallel_map(IRRADIANCE_WIDTH * IRRADIANCE_HEIGHT, |index| {
        let (x, y) = (index % IRRADIANCE_WIDTH, index / IRRADIANCE_WIDTH);
        let mu_s = texel_to_unit((x as f64 + 0.5) / IRRADIANCE_WIDTH as f64, IRRADIANCE_WIDTH) * 2.0 - 1.0;
        let h = texel_to_unit((y as f64 + 0.5) / IRRADIANCE_HEIGHT as f64, IRRADIANCE_HEIGHT) * IRRADIANCE_TOP_KM;
        irradiance_texel(&table, &multiscatter, GROUND_KM + h.max(0.0), mu_s).map(|v| v as f32)
    });
    Tables { transmittance, multiscatter, irradiance }
}

/// Stack two `width x height` tables vertically with a two-row border seam
/// (repeating the last row of `a` and the first row of `b`) so bilinear
/// hardware sampling near the edge never bleeds across atmosphere models.
pub fn stack_tables(a: &[[f32; 3]], b: &[[f32; 3]], width: usize, height: usize) -> Vec<[f32; 3]> {
    debug_assert_eq!(a.len(), width * height);
    debug_assert_eq!(b.len(), width * height);
    let mut out = Vec::with_capacity(width * (2 * height + 2));
    out.extend_from_slice(a);
    out.extend_from_slice(&a[(height - 1) * width..]);
    out.extend_from_slice(&b[..width]);
    out.extend_from_slice(b);
    out
}

/// IEEE half from f32 (round to nearest even; finite inputs only here).
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xff) as i32;
    let mantissa = bits & 0x007f_ffff;
    if exponent == 0xff {
        return sign | 0x7c00 | if mantissa != 0 { 0x200 } else { 0 };
    }
    let half_exponent = exponent - 127 + 15;
    if half_exponent >= 0x1f {
        return sign | 0x7bff; // clamp to the largest finite half
    }
    if half_exponent <= 0 {
        if half_exponent < -10 {
            return sign;
        }
        let m = mantissa | 0x0080_0000;
        let shift = (14 - half_exponent) as u32;
        let half = m >> shift;
        let remainder = m & ((1 << shift) - 1);
        let halfway = 1 << (shift - 1);
        let round = (remainder > halfway || (remainder == halfway && (half & 1) == 1)) as u32;
        return sign | (half + round) as u16;
    }
    let half = ((half_exponent as u32) << 10) | (mantissa >> 13);
    let remainder = mantissa & 0x1fff;
    let round = (remainder > 0x1000 || (remainder == 0x1000 && (half & 1) == 1)) as u32;
    sign | (half + round) as u16
}

pub fn f16_to_f32(half: u16) -> f32 {
    let sign = ((half as u32) & 0x8000) << 16;
    let exponent = ((half >> 10) & 0x1f) as u32;
    let mantissa = (half & 0x3ff) as u32;
    let bits = match exponent {
        0 if mantissa == 0 => sign,
        0 => {
            // Subnormal: normalise.
            let mut e = 127 - 15 + 1;
            let mut m = mantissa;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | ((m & 0x3ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (mantissa << 13),
        _ => sign | ((exponent + 127 - 15) << 23) | (mantissa << 13),
    };
    f32::from_bits(bits)
}

/// RGBA16F bytes (alpha 1) for an RGB table.
pub fn rgba16f_bytes(table: &[[f32; 3]]) -> Vec<u8> {
    table
        .iter()
        .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 1.0])
        .flat_map(|v| f32_to_f16(v).to_le_bytes())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How much brighter the air's multiple scattering is over a bright deck
    /// (albedo 0.7) than over the table's 0.12 ground:
    /// cargo test --release multiscatter_over_cloud -- --ignored --nocapture
    #[test]
    #[ignore]
    fn multiscatter_over_cloud() {
        let transmittance: Vec<[f32; 3]> = (0..TRANSMITTANCE_WIDTH * TRANSMITTANCE_HEIGHT).map(|index| {
            let (x, y) = (index % TRANSMITTANCE_WIDTH, index / TRANSMITTANCE_WIDTH);
            let (r, mu) = transmittance_r_mu((x as f64 + 0.5) / TRANSMITTANCE_WIDTH as f64, (y as f64 + 0.5) / TRANSMITTANCE_HEIGHT as f64);
            integrate_transmittance(r, mu).map(|v| v as f32)
        }).collect();
        let table = TransmittanceTable(&transmittance, AtmosphereModel::Physical);
        for h in [0.5, 3.0, 8.0, 15.0] {
            for mu_s in [0.2, 0.5, 0.8] {
                let a = multiscatter_texel_albedo(&table, GROUND_KM + h, mu_s, GROUND_ALBEDO);
                let b = multiscatter_texel_albedo(&table, GROUND_KM + h, mu_s, 0.7);
                println!("h {h:4.1} km mu_s {mu_s:.1}: ratio R {:.2} G {:.2} B {:.2}", b[0] / a[0], b[1] / a[1], b[2] / a[2]);
            }
        }
    }

    #[test]
    fn vertical_optical_depths_match_the_published_constituents() {
        let t = integrate_transmittance(GROUND_KM, 1.0);
        let tau = t.map(|v| -v.ln());
        // Rayleigh (0.057/0.110/0.266) + aerosol + ozone (~0.04/0.03/0).
        let aerosol = aerosol_extinction().map(|b| b * AEROSOL_SCALE_KM);
        for c in 0..3 {
            let rayleigh = RAYLEIGH_SCATTERING[c] * air_column_above(0.0);
            let ozone = OZONE_ABSORPTION[c] * OZONE_HALF_WIDTH_KM;
            let expected = rayleigh + aerosol[c] + ozone;
            assert!((tau[c] / expected - 1.0).abs() < 0.01, "channel {c}: {} vs {expected}", tau[c]);
        }
        // The green band's effective wavelength is 545 nm.
        assert!((aerosol[1] / AEROSOL_OPTICAL_DEPTH_550 - 1.0).abs() < 0.005);
    }

    #[test]
    fn air_follows_the_standard_atmosphere() {
        // US Standard Atmosphere 1976, density over sea level.
        for &(h, rho) in &[(5.0, 0.6012), (10.0, 0.3376), (15.0, 0.1590), (20.0, 0.07258), (25.0, 0.03261),
                           (30.0, 0.01503), (40.0, 0.003228), (50.0, 8.36e-4)] {
            let tolerance = if h < 45.0 { 0.06 } else { 0.2 };
            assert!((air_density(h) / rho - 1.0).abs() < tolerance, "{h} km: {} vs {rho}", air_density(h));
        }
        assert!((air_column_above(0.0) - 8.413).abs() < 0.005, "{}", air_column_above(0.0));
        // The vertical optical depth is the former 8 km exponential's.
        assert!((RAYLEIGH_SCATTERING[1] * air_column_above(0.0) / (13.745e-3 * 8.0) - 1.0).abs() < 1e-4);
        // The column above matches a direct sum.
        for &h in &[0.0, 3.0, 11.0, 20.0, 47.0, 60.0] {
            let steps = 20_000;
            let dz = (TOP_KM - GROUND_KM - h) / steps as f64;
            let sum: f64 = (0..steps).map(|i| air_density(h + (i as f64 + 0.5) * dz) * dz).sum();
            assert!((air_column_above(h) / sum - 1.0).abs() < 1e-4, "{h}: {} vs {sum}", air_column_above(h));
        }
    }

    #[test]
    fn ray_transmittance_matches_the_table_integrator() {
        // From just above the air straight down to the ground is blocked;
        // a ray leaving the surface upward equals the zenith column.
        assert_eq!(ray_transmittance([0.0, 0.0, TOP_KM + 300.0], [0.0, 0.0, -1.0]), [0.0; 3]);
        let up = ray_transmittance([0.0, 0.0, GROUND_KM + 0.001], [0.0, 0.0, 1.0]);
        let reference = integrate_transmittance(GROUND_KM + 0.001, 1.0);
        for c in 0..3 {
            assert!((up[c] / reference[c] - 1.0).abs() < 2e-3, "{up:?} vs {reference:?}");
        }
        // Grazing sunlight through the troposphere reddens (the orange
        // sunset layer), but 20 km up the Chappuis band, which the red
        // channel spans, takes red and green and leaves blue: the blue band
        // above it in orbital photographs (Hulburt 1953).
        let low = ray_transmittance([-3000.0, 0.0, GROUND_KM + 5.0], [1.0, 0.0, 0.0]);
        assert!(low[0] > low[1] && low[1] > low[2], "{low:?}");
        let limb = ray_transmittance([-3000.0, 0.0, GROUND_KM + 20.0], [1.0, 0.0, 0.0]);
        assert!(limb[2] > limb[1] && limb[1] > limb[0] && limb[2] < 0.5, "{limb:?}");
    }

    #[test]
    fn transmittance_mapping_round_trips() {
        for &(r, mu) in &[(GROUND_KM, 1.0), (GROUND_KM + 5.0, 0.3), (GROUND_KM + 60.0, -0.1), (TOP_KM - 0.5, 0.9)] {
            let (u, v) = transmittance_uv(r, mu);
            let (r2, mu2) = transmittance_r_mu(u, v);
            assert!((r2 - r).abs() < 1e-6, "r {r} -> {r2}");
            assert!((mu2 - mu).abs() < 1e-6, "mu {mu} -> {mu2}");
        }
    }

    #[test]
    fn the_earth_shader_uses_these_constants() {
        let shader = include_str!("../shaders/earth_textured.frag");
        let vec3 = |v: [f64; 3]| format!("vec3({:.6e}, {:.6e}, {:.6e})", v[0], v[1], v[2]);
        assert!(shader.contains(&format!("RAYLEIGH_SCATTERING = {};", vec3(RAYLEIGH_SCATTERING))), "Rayleigh");
        let [h0, h1, h2] = AIR_SCALE_KM;
        let [b0, b1] = AIR_BREAK_KM;
        assert!(shader.contains(&format!("exp(-(h * (1.0 / {h0:?}) + max(h - {b0:?}, 0.0) * (1.0 / {h1:?} - 1.0 / {h0:?}) + max(h - {b1:?}, 0.0) * (1.0 / {h2:?} - 1.0 / {h1:?})))")), "air density");
        assert!(shader.contains(&format!("AIR_COLUMN = {:.6};", air_column_above(0.0))), "air column {:.6}", air_column_above(0.0));
        assert!(shader.contains(&format!("{h0:?} * (d - {:.6}) + {:.6}", air_density(b0), air_column_above(b0))), "column above {:.6} {:.6}", air_density(b0), air_column_above(b0));
        assert!(shader.contains(&format!("{h1:?} * (d - {:.9}) + {:.8}", air_density(b1), air_column_above(b1))), "column above b1 {:.9} {:.8}", air_density(b1), air_column_above(b1));
        assert!(shader.contains(&format!("OZONE_ABSORPTION = {};", vec3(OZONE_ABSORPTION))), "ozone");
        assert!(shader.contains(&format!("AEROSOL_EXTINCTION = {};", vec3(aerosol_extinction()))), "aerosol {}", vec3(aerosol_extinction()));
        assert!(shader.contains(&format!("AEROSOL_ALBEDO = {AEROSOL_ALBEDO:?};")), "albedo");
        assert!(shader.contains(&format!("AEROSOL_SCALE = {AEROSOL_SCALE_KM:?};")), "scale");
        assert!(shader.contains(&format!("AEROSOL_G = {AEROSOL_G:?};")), "g");
        assert!(shader.contains(&format!("GROUND_HAZE_ALBEDO = {GROUND_ALBEDO:?};")), "multiple-scattering ground albedo");
    }

    /// The cloud pre-pass repeats the Earth shader's air (constants and
    /// phase functions): the copies must stay equal.
    #[test]
    fn the_cloud_shader_carries_the_same_air() {
        let earth = include_str!("../shaders/earth_textured.frag");
        let cloud = include_str!("../shaders/cloud_layer.frag");
        let vec3 = |v: [f64; 3]| format!("vec3({:.6e}, {:.6e}, {:.6e})", v[0], v[1], v[2]);
        assert!(cloud.contains(&format!("RAYLEIGH_SCATTERING = {};", vec3(RAYLEIGH_SCATTERING))), "Rayleigh");
        assert!(cloud.contains(&format!("AEROSOL_EXTINCTION = {};", vec3(aerosol_extinction()))), "aerosol");
        assert!(cloud.contains(&format!("AEROSOL_ALBEDO = {AEROSOL_ALBEDO:?};")), "albedo");
        assert!(cloud.contains(&format!("AEROSOL_SCALE = {AEROSOL_SCALE_KM:?};")), "scale");
        assert!(cloud.contains(&format!("AEROSOL_G = {AEROSOL_G:?};")), "g");
        let function = |source: &'static str, signature: &str| -> &'static str {
            let start = source.find(signature).unwrap_or_else(|| panic!("{signature} is missing"));
            let end = start + source[start..].find("\n}\n").expect("the function's end") + 3;
            &source[start..end]
        };
        for signature in ["float rayleigh_phase(float c) {", "float aerosol_phase(float c) {"] {
            assert_eq!(function(earth, signature), function(cloud, signature), "{signature} differs between the shaders");
        }
    }

    /// The closed form against the exact bend of a ray through this air:
    /// 2 x the integral of -dln n/dr * tan z from the closest approach up,
    /// with n r sin z constant along the ray (Bouguer).
    #[test]
    fn the_bend_matches_the_ray_integral() {
        let index = |r: f64| 1.0 + REFRACTIVITY * air_density(r - GROUND_KM);
        let exact = |h0: f64| {
            let r0 = GROUND_KM + h0;
            let invariant = index(r0) * r0;
            const STEPS: usize = 40_000;
            let du = 140.0f64.sqrt() / STEPS as f64;
            // r = r0 + u^2 removes the square-root singularity at r0.
            2.0 * (0..STEPS).map(|i| {
                let u = (i as f64 + 0.5) * du;
                let r = r0 + u * u;
                let slope = (index(r + 1.0e-4).ln() - index(r - 1.0e-4).ln()) / 2.0e-4;
                -slope * invariant / ((index(r) * r).powi(2) - invariant * invariant).max(1.0e-30).sqrt() * 2.0 * u * du
            }).sum::<f64>()
        };
        // Sea level: twice the standard horizontal refraction of 34.5'.
        let sea = exact(0.0).to_degrees() * 60.0;
        assert!((sea - 69.0).abs() < 1.5, "{sea} arcminutes");
        for step in 0..=90 {
            let h = step as f64 * 0.5;
            let ratio = refraction_bend(h) / exact(h);
            assert!((ratio - 1.0).abs() < 0.04, "{h} km: closed form / exact = {ratio}");
        }
        assert!(refraction_bend(REFRACTION_TOP_KM) < 2.0e-7);
    }

    /// The sky shader maps what the camera sees to where it is
    /// (`refract_to_sky`), the star shader and the glare the other way
    /// (`refract_from_sky`, `apparent_direction`): one undoes the other.
    #[test]
    fn apparent_and_true_directions_round_trip() {
        // refract_to_sky of shaders/refraction.glsl, for a direction.
        let to_sky = |camera: [f64; 3], ray: [f64; 3]| -> [f64; 3] {
            let along = -(0..3).map(|i| camera[i] * ray[i]).sum::<f64>();
            let closest: [f64; 3] = std::array::from_fn(|i| camera[i] + ray[i] * along);
            let miss = closest.iter().map(|v| v * v).sum::<f64>().sqrt();
            let h = miss - GROUND_KM;
            if along <= 0.0 || h >= REFRACTION_TOP_KM {
                return ray;
            }
            let mut perigee = h.max(0.0);
            for _ in 0..2 {
                let density = air_density(perigee);
                let curve = REFRACTIVITY_KM * density / refraction_scale_km(perigee);
                perigee = (perigee - (perigee + REFRACTIVITY_KM * density - h) / (1.0 - curve)).max(0.0);
            }
            let bend = refraction_bend(perigee);
            std::array::from_fn(|i| ray[i] * bend.cos() - closest[i] / miss * bend.sin())
        };
        let angle_between = |a: [f64; 3], b: [f64; 3]| (0..3).map(|i| a[i] * b[i]).sum::<f64>().clamp(-1.0, 1.0).acos();
        // The ISS, a geostationary camera and the Moon's distance.
        for distance in [GROUND_KM + 420.0, 42_164.0, 384_400.0] {
            let camera = [0.0, 0.0, distance];
            let limb = (GROUND_KM / distance).asin();
            let mut lifted = 0.0f64;
            let mut hidden = 0;
            let mut previous = None;
            // True directions from 1.3 degrees under the geometric limb to
            // above the air, in the x-z plane (angle from the nadir).
            for step in 0..=400 {
                let angle = limb - 1.3f64.to_radians() + step as f64 * 1.0e-4;
                if angle <= 0.0 {
                    continue;
                }
                let truth = [angle.sin(), 0.0, -angle.cos()];
                let Some((seen, dilution)) = apparent_direction(camera, truth) else {
                    hidden += 1;
                    continue;
                };
                let back = to_sky(camera, seen);
                assert!(angle_between(back, truth) < 3.0e-5, "{distance} km, {angle}: {} rad apart", angle_between(back, truth));
                // Lifted away from the Earth, never by more than the
                // sea-level bend, and in order: the image does not fold.
                let seen_angle = seen[0].atan2(-seen[2]);
                assert!(seen_angle >= angle - 1.0e-12 && seen_angle - angle <= refraction_bend(0.0) + 1.0e-9);
                assert!((0.0..=1.0 + 1.0e-9).contains(&dilution));
                if let Some(previous) = previous {
                    assert!(seen_angle > previous, "{distance} km: the image folds at {angle}");
                }
                previous = Some(seen_angle);
                lifted = lifted.max(seen_angle - angle);
            }
            // From the ISS the Sun still shows when it is a degree under
            // the geometric limb; further under, the ground hides it.
            if distance < 7000.0 {
                assert!(hidden > 0, "nothing is hidden 1.3 degrees under the limb");
                assert!(lifted.to_degrees() > 0.9, "lifted at most {} degrees", lifted.to_degrees());
            }
        }
        // Above the air and looking away from the Earth nothing moves.
        let camera = [0.0, 0.0, GROUND_KM + 420.0];
        assert_eq!(apparent_direction(camera, [0.0, 0.0, 1.0]), Some(([0.0, 0.0, 1.0], 1.0)));
        assert_eq!(apparent_direction(camera, [1.0, 0.0, 0.0]), Some(([1.0, 0.0, 0.0], 1.0)));
    }

    #[test]
    fn the_refraction_shader_uses_these_constants() {
        let shader = include_str!("../shaders/refraction.glsl");
        assert!(shader.contains(&format!("REFRACTIVITY = {REFRACTIVITY:e};")), "refractivity");
        assert!(shader.contains(&format!("REFRACTIVITY_KM = {REFRACTIVITY_KM:?};")), "refractivity km");
        assert!((REFRACTIVITY * GROUND_KM - REFRACTIVITY_KM).abs() < 0.001);
        assert!(shader.contains(&format!("REFRACTION_TOP_KM = {REFRACTION_TOP_KM:?};")), "top");
        assert!(shader.contains(&format!("REFRACTION_GROUND_KM = {GROUND_KM:?};")), "ground");
        let [lo, hi] = REFRACTION_EASE_KM;
        let [h0, h1, h2] = AIR_SCALE_KM;
        let [b0, b1] = AIR_BREAK_KM;
        assert!(shader.contains(&format!("mix({h0:?}, {h1:?}, smoothstep({lo:?}, {hi:?}, h))")), "scale height");
        assert!(shader.contains(&format!("exp(-(h * (1.0 / {h0:?}) + max(h - {b0:?}, 0.0) * (1.0 / {h1:?} - 1.0 / {h0:?}) + max(h - {b1:?}, 0.0) * (1.0 / {h2:?} - 1.0 / {h1:?})))")), "air density");
        assert!(shader.contains("sqrt(6.2831853 * (REFRACTION_GROUND_KM + h) / (scale - REFRACTIVITY_KM * density))"), "bend");
    }

    #[test]
    fn half_floats_round_trip() {
        for &v in &[0.0f32, 1.0, 0.5, 3.1e-5, 1.0e-7, 65000.0, 0.018_75, 0.333] {
            let back = f16_to_f32(f32_to_f16(v));
            assert!((back - v).abs() <= v.abs() * 1.0e-3 + 6.0e-8, "{v} -> {back}");
        }
    }

    #[test]
    fn tables_are_physical() {
        let tables = bake();
        assert_eq!(tables.transmittance.len(), TRANSMITTANCE_WIDTH * TRANSMITTANCE_HEIGHT);
        // Zenith sun at sea level: blue is attenuated most.
        let (u, v) = transmittance_uv(GROUND_KM, 1.0);
        let t = bilinear(&tables.transmittance, TRANSMITTANCE_WIDTH, TRANSMITTANCE_HEIGHT, u, v);
        assert!(t[0] > t[1] && t[1] > t[2] && t[2] > 0.5, "{t:?}");
        // Overhead-sun clear sky irradiance on the ground is ~10-20% of the
        // direct beam and blue-dominated.
        let (u, v) = irradiance_uv(GROUND_KM, 1.0);
        let e = bilinear(&tables.irradiance, IRRADIANCE_WIDTH, IRRADIANCE_HEIGHT, u, v);
        assert!(e[2] > e[0] && e[1] > 0.05 && e[1] < 0.3, "sky irradiance {e:?}");
        assert!(tables.multiscatter.iter().all(|m| m.iter().all(|v| v.is_finite() && *v >= 0.0)));
    }

    #[test]
    fn unreal_tables_are_finite_and_stack_cleanly() {
        let physical = bake();
        let unreal = bake_unreal();
        assert_eq!(unreal.transmittance.len(), TRANSMITTANCE_WIDTH * TRANSMITTANCE_HEIGHT);
        assert!(unreal.transmittance.iter().all(|t| t.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))));
        assert!(unreal.multiscatter.iter().all(|m| m.iter().all(|v| v.is_finite() && *v >= 0.0)));
        let stacked = stack_tables(&physical.transmittance, &unreal.transmittance, TRANSMITTANCE_WIDTH, TRANSMITTANCE_HEIGHT);
        assert_eq!(stacked.len(), TRANSMITTANCE_WIDTH * (2 * TRANSMITTANCE_HEIGHT + 2));
        // Seam rows duplicate the bordering rows of each half.
        let seam_top = &stacked[TRANSMITTANCE_HEIGHT * TRANSMITTANCE_WIDTH..(TRANSMITTANCE_HEIGHT + 1) * TRANSMITTANCE_WIDTH];
        let seam_bot = &stacked[(TRANSMITTANCE_HEIGHT + 1) * TRANSMITTANCE_WIDTH..(TRANSMITTANCE_HEIGHT + 2) * TRANSMITTANCE_WIDTH];
        assert_eq!(seam_top, &physical.transmittance[(TRANSMITTANCE_HEIGHT - 1) * TRANSMITTANCE_WIDTH..]);
        assert_eq!(seam_bot, &unreal.transmittance[..TRANSMITTANCE_WIDTH]);
    }
}

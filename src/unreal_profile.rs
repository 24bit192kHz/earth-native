//! `IncredibleEarth80K.umap` SkyAtmosphere & exposure profile, verified from
//! our live Unreal Engine 5.1.1 PIE dump (`SkyAtmosphere`, `Sun`, `ColorCorrection`).

pub const UP_SKY_BOTTOM_KM: f64 = 1079.5;
pub const UP_SKY_HEIGHT_KM: f64 = 25.0;
/// Not the level's 0.4 and 2.5 km (air 1.75 times too thick at the Earth's
/// size): the real 8.4 km, and the real density at the ground.
pub const UP_RAYLEIGH_SCALE: f64 = 0.95;
pub const UP_RAYLEIGH_KM: f64 = 1.4233;
pub const UP_MIE_SCALE: f64 = 0.003_996_000_159_531_832;
pub const UP_MIE_ABSORPTION_SCALE: f64 = 0.300_000_011_920_928_96;
pub const UP_MIE_KM: f64 = 1.200_000_047_683_715_8;
pub const UP_EARTH_MESH_KM: f64 = 1_081.823_673_040_000_1;
/// Exposure scale relative to the main-map calibration (EV bias 9, Sun 13 lux, f/4).
pub const UP_EXPOSURE_FACTOR: f32 = 1.0;

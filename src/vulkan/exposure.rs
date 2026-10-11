//! Auto-exposure: the adaptive `ExposureController` and the per-frame camera
//! settings derived from it.

use std::time::Instant;

use crate::camera::SCENE_EARTH_RADIUS;

use super::{post, LogicalRect};
use super::frame::{FrameUniforms, ShaderFrame};
use super::post::PostFrame;

/// Camera auto-exposure, like an ISS photographer's: sunlit scenes, even
/// dark ocean, are shot near one "sunny 16" exposure (pre-exposure 1-1.9); night
/// series are long high-ISO exposures that render moonlit cloud nearly as
/// bright as daylight while city lights saturate (Earth Observation night
/// frames are ~15-19 stops above day frames).
pub(super) struct ExposureController {
    pub(super) ev: f32,
    pub(super) target_ev: f32,
    pub(super) last_update: Option<Instant>,
    pub(super) snap_frames: u32,
    /// Frames after a cut whose meter reading still describes the view
    /// before it.
    pub(super) stale_frames: u32,
    pub(super) frame: u32,
}

impl ExposureController {
    pub(super) const DAY_LUMINANCE_LOG2: f32 = -1.32; // 85th percentile of a sunlit scene ~0.4
    pub(super) const ADAPTATION: f32 = 1.0;
    pub(super) const MIN_EV: f32 = -1.5;
    pub(super) const MAX_EV: f32 = 19.0;
    pub(super) const TIME_CONSTANT_S: f32 = 0.9;

    pub(super) fn new() -> Self {
        Self { ev: 0.0, target_ev: 0.0, last_update: None, snap_frames: 4, stale_frames: 0, frame: 0 }
    }

    /// Daylight scenes, even dark ocean, are shot near the "sunny 16"
    /// exposure: within this many stops of the day key the camera opens up
    /// by only part of the deficit (a low Sun or open ocean is lifted as
    /// the footage's auto exposure does, and stays darker than noon desert).
    pub(super) const DAY_LATITUDE_STOPS: f32 = 1.5;
    pub(super) const DAY_COMPENSATION: f32 = 0.6;
    pub(super) const DAY_MAX_LIFT_STOPS: f32 = 0.9;
    /// Beyond that latitude a sunlit key (a low Sun, dusk) opens up by half
    /// its deficit: the footage's camera keeps near the day exposure while
    /// the ground darkens (L 0.12 -> 0.03-0.05 at dusk), where full
    /// compensation lifted a dusk view to daylight (L 0.10 with the Sun 3
    /// degrees up at nadir). A night key still opens fully, and a key
    /// partly raised by a crescent in between (`MeterReading::sunlit`).
    pub(super) const DUSK_COMPENSATION: f32 = 0.5;

    pub(super) fn target_for(log2_luminance: f32, sunlit: f32) -> f32 {
        let delta = log2_luminance - Self::DAY_LUMINANCE_LOG2;
        let ev = if delta < 0.0 {
            let beyond = -Self::ADAPTATION * delta - Self::DAY_LATITUDE_STOPS;
            let beyond = beyond * (1.0 - (1.0 - Self::DUSK_COMPENSATION) * sunlit);
            beyond.max((-Self::DAY_COMPENSATION * delta).min(Self::DAY_MAX_LIFT_STOPS))
        } else {
            -delta
        };
        // Night series keep moonlit land dark (~3 % grey) and let cloud and
        // lights carry the frame: ~1.5 stops below a full "normal" exposure.
        let night = ((ev - 4.0) / 8.0).clamp(0.0, 1.0);
        (ev - 1.6 * night * night * (3.0 - 2.0 * night)).clamp(Self::MIN_EV, Self::MAX_EV)
    }

    /// Log-space contrast of the photographic grade: the processed night
    /// frames are harder than the day ones. At 1.55 the faint lights of
    /// villages and roads fell into the toe (9.8 % of northern India's
    /// ground lit against ~35 % in 2024-26 ISS footage), and the Milky Way
    /// and the 630 nm airglow band with them.
    pub(super) fn contrast(&self) -> f32 {
        let night = ((self.ev - 4.0) / 8.0).clamp(0.0, 1.0);
        1.22 + 0.13 * night * night * (3.0 - 2.0 * night)
    }

    /// Light adaptation (toward a lower exposure) is fast, as for the eye
    /// and a camera's highlight protection; dark adaptation keeps the slow
    /// constant. Symmetric easing left the daylit Earth white for seconds
    /// after a look at the night sky (EV 17 -> 0 at ~1 stop per second).
    pub(super) const LIGHT_TIME_CONSTANT_S: f32 = 0.12;
    pub(super) const MAX_OVEREXPOSURE_STOPS: f32 = 1.5;

    /// A cut to another view. The readings of the next frames were metered
    /// on the old view: a night exposure carried into a daylit view was a
    /// white flash. Until the new view has been metered the cut is shown at
    /// the daylight exposure, where sunlit ground is right or dark and the
    /// night side (which has its own exposure) looks as it will.
    pub(super) fn cut(&mut self) {
        self.snap_frames = 8;
        self.stale_frames = 2;
        self.ev = 0.0;
        self.target_ev = 0.0;
    }

    pub(super) fn update(&mut self, reading: Option<post::MeterReading>, sun_cap: Option<f32>, sunrise_in_view: bool, now: Instant) {
        let reading = if self.stale_frames > 0 {
            self.stale_frames -= 1;
            None
        } else {
            reading
        };
        if let Some(reading) = reading {
            let (log2_luminance, sunlit) = match reading.band_log2 {
                Some(band) if sunrise_in_view => (band, 0.0),
                _ => (reading.log2_luminance, reading.sunlit),
            };
            self.target_ev = Self::target_for(log2_luminance, sunlit);
        }
        // A photographer never shoots a night exposure with the Sun in the
        // frame: its glare (added after metering) would white it out.
        if let Some(cap) = sun_cap {
            self.target_ev = self.target_ev.min(cap.max(Self::MIN_EV));
        }
        let dt = self.last_update.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32());
        self.last_update = Some(now);
        if self.snap_frames > 0 {
            // Readings lag a frame or two behind the cut; keep snapping (and
            // drawing, see `converging`) until they describe the new view.
            self.snap_frames -= 1;
            self.ev = self.target_ev;
        } else if self.target_ev < self.ev {
            self.ev = self.ev.min(self.target_ev + Self::MAX_OVEREXPOSURE_STOPS);
            self.ev += (self.target_ev - self.ev) * (1.0 - (-dt / Self::LIGHT_TIME_CONSTANT_S).exp());
        } else {
            self.ev += (self.target_ev - self.ev) * (1.0 - (-dt / Self::TIME_CONSTANT_S).exp());
        }
        self.frame = self.frame.wrapping_add(1);
    }

    pub(super) fn converging(&self) -> bool {
        self.snap_frames > 0 || (self.target_ev - self.ev).abs() > 0.03
    }
}

/// The Sun on or up to 10 degrees above the Earth's limb (half set counts),
/// in or near the frame: the sunrise and sunset arc, which the meter then
/// exposes for (post.rs `band_log2`). Before sunrise the footage keeps the
/// night exposure, aurora and lights bright beside the blue limb. The uniforms' Sun has the opposite Y
/// sign to the camera vectors (the shader frame mirrors it).
pub(super) fn sunrise_in_view(uniforms: &FrameUniforms) -> bool {
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let p = uniforms.camera_position.map(f64::from);
    let f = uniforms.forward.map(f64::from);
    let s = [uniforms.sun_direction[0], -uniforms.sun_direction[1], uniforms.sun_direction[2]].map(f64::from);
    let (pn, fn_, sn) = (dot(p, p).sqrt(), dot(f, f).sqrt(), dot(s, s).sqrt());
    let radius = f64::from(SCENE_EARTH_RADIUS);
    if pn <= radius || fn_ == 0.0 || sn == 0.0 {
        return false;
    }
    let elevation = (dot(p, s) / (pn * sn)).clamp(-1.0, 1.0).asin();
    let dip = (radius / pn).clamp(-1.0, 1.0).acos();
    let over_limb = (elevation + dip).to_degrees();
    let off_axis = (dot(f, s) / (fn_ * sn)).clamp(-1.0, 1.0).acos();
    let reach = f64::from(uniforms.tan_half_fov_x).atan() + 0.17;
    (-1.0..10.0).contains(&over_limb) && off_axis < reach
}

/// Fraction of a luminous disc's light reaching the camera per channel:
/// nine rays across the disc, each blocked by the ground or dimmed and
/// reddened by the air (the Sun rising through the limb).
pub(super) fn disc_visibility(camera_km: [f64; 3], direction: [f64; 3], angular_radius: f64, air: bool) -> [f64; 3] {
    let d = {
        let length = direction.iter().map(|v| v * v).sum::<f64>().sqrt().max(1.0e-9);
        direction.map(|v| v / length)
    };
    let reference = if d[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
    let cross = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let normalize = |v: [f64; 3]| {
        let length = v.iter().map(|c| c * c).sum::<f64>().sqrt().max(1.0e-12);
        v.map(|c| c / length)
    };
    let u = normalize(cross(reference, d));
    let v = cross(d, u);
    let mut sum = [0.0; 3];
    let mut count = 0.0;
    let mut add = |offset_u: f64, offset_v: f64| {
        let ray = normalize([0, 1, 2].map(|c| d[c] + u[c] * offset_u + v[c] * offset_v));
        let t = if air {
            crate::sky::ray_transmittance(camera_km, ray)
        } else {
            // Another body: only its globe hides the Sun.
            let b = (0..3).map(|c| camera_km[c] * ray[c]).sum::<f64>();
            let c = camera_km.iter().map(|v| v * v).sum::<f64>() - crate::sky::GROUND_KM * crate::sky::GROUND_KM;
            let disc = b * b - c;
            if disc > 0.0 && -b - disc.sqrt() > 0.0 { [0.0; 3] } else { [1.0; 3] }
        };
        for c in 0..3 {
            sum[c] += t[c];
        }
        count += 1.0;
    };
    add(0.0, 0.0);
    for k in 0..8 {
        let a = k as f64 * std::f64::consts::FRAC_PI_4;
        add(0.72 * angular_radius * a.cos(), 0.72 * angular_radius * a.sin());
    }
    sum.map(|value| value / count)
}

/// Per-frame camera state shared by every output.
#[derive(Clone, Copy)]
pub(super) struct CameraSettings {
    pub(super) preexposure: f32,
    pub(super) post: PostFrame,
}

/// Display-relative strength of the Sun's lens glare (see `camera_settings`).
pub(super) const SUN_GLARE: f64 = 0.12;

pub(super) fn camera_settings(uniforms: FrameUniforms, body_selector: f32, exposure: &ExposureController, earth: bool) -> CameraSettings {
    let preexposure = exposure.ev.exp2();
    let frame = ShaderFrame::from_uniforms(uniforms, LogicalRect::default(), body_selector);
    let to_camera = |d: [f32; 4]| {
        let dot = |b: [f32; 3]| d[0] * b[0] + d[1] * b[1] + d[2] * b[2];
        [dot(uniforms.right), dot(uniforms.up), dot(uniforms.forward), d[3]]
    };
    let km_per_unit = crate::sky::GROUND_KM / f64::from(SCENE_EARTH_RADIUS);
    let camera_km = uniforms.camera_position.map(|v| f64::from(v) * km_per_unit);
    let source = |view: [f32; 4], irradiance: f64, glow_through_air: bool| {
        let direction = [0, 1, 2].map(|c| f64::from(view[c]));
        let visible = disc_visibility(camera_km, direction, f64::from(view[3]), earth);
        // Behind the limb the Sun's glare keeps its reddened hue but most of
        // its strength: dimmed with the disc (to 2-30 %), the rising and
        // setting Sun lost its glow, where ISS footage shows it as the
        // brightest thing in the frame.
        let visible = if glow_through_air { visible.map(|v| v.max(0.0).powf(0.3)) } else { visible };
        let scale = f64::from(preexposure) * std::f64::consts::PI * irradiance;
        [visible[0] * scale, visible[1] * scale, visible[2] * scale, 1.0].map(|v| v as f32)
    };
    // Lunar irradiance relative to the Sun: Allen's phase law, mean full
    // Moon 2.5e-6 at 60.27 Earth radii (the shader's moonlight_scale).
    let phase_degrees = f64::from(uniforms.moon_phase_angle_radians).to_degrees();
    let phase_law = 10f64.powf(-0.4 * (0.026 * phase_degrees + 4.0e-9 * phase_degrees.powi(4)));
    let distance_ratio = 60.27 / f64::from(uniforms.moon_distance_earth_radii).max(1.0);
    let moon_irradiance = 2.5e-6 * phase_law * distance_ratio * distance_ratio;
    let solar_au = f64::from(uniforms.sun_distance_earth_radii) * crate::sky::GROUND_KM / 149_597_870.7;
    // Other bodies are in units of their own sunlight (earth.frag).
    let sun_irradiance = if earth { 1.0 / (solar_au * solar_au).max(1.0e-6) } else { 1.0 };
    let moon_irradiance = if earth { moon_irradiance } else { 0.0 };
    let noise = 0.003 + 0.022 * ((exposure.ev - 7.0) / 8.0).clamp(0.0, 1.0);
    CameraSettings {
        preexposure,
        post: PostFrame {
            // y: strength of the photographic grade. The planet maps are
            // processed photographs already; grading them again turned Mars
            // neon orange and Neptune cyan.
            tone: [exposure.contrast(), if earth { 1.0 } else { 0.0 }, (exposure.frame % 4096) as f32, noise],
            sun: to_camera(frame.celestial_sun_view),
            // Like the Moon, the Sun is shown as the adapted eye sees it:
            // the disc saturates (stars_textured.frag) and its glare carries
            // a fixed display-relative energy, a soft glow at any exposure.
            sun_light: source(frame.celestial_sun_view,
                sun_irradiance * (SUN_GLARE / (f64::from(preexposure) * sun_irradiance)).min(1.0), true),
            moon: to_camera(frame.celestial_moon_view),
            // The Moon disc is compressed toward display white like the
            // eye's local adaptation (stars_textured.frag); so is its glare.
            moon_light: source(frame.celestial_moon_view,
                moon_irradiance * (0.35 / (0.12 * f64::from(preexposure) * sun_irradiance)).min(1.0), false),
            ..PostFrame::default()
        },
    }
}

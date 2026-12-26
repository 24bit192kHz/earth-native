//! The orbit model of the web wallpaper: the same interface as `sgp4.rs`, without libsgp4 (C++ with
//! exceptions, which the WebAssembly target cannot build). The step from the orbit to a place on the Earth
//! copies libsgp4 line by line, so both put the station at the same place.

use ::sgp4::{Constants, Elements, MinutesSinceEpoch};
use std::f64::consts::{PI, TAU};

const EARTH_RADIUS_KM: f64 = 6_378.135;
const FLATTENING: f64 = 1.0 / 298.26;
const DAY: f64 = 86_400.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeodeticPosition {
    pub latitude_radians: f64,
    pub longitude_radians: f64,
    pub altitude_kilometres: f64,
}

struct Loaded {
    constants: Constants,
    /// The day of the elements, as days since 1970 and the part of that day.
    epoch: (f64, f64),
}

pub struct IssOrbit {
    loaded: Option<Loaded>,
}

impl IssOrbit {
    pub fn new() -> Result<Self, String> {
        Ok(Self { loaded: None })
    }

    pub fn load_tle(&mut self, name: &str, line_one: &str, line_two: &str) -> Result<(), String> {
        let elements = Elements::from_tle(
            Some(name.to_owned()),
            line_one.trim_end().as_bytes(),
            line_two.trim_end().as_bytes(),
        )
        .map_err(|error| format!("the orbit elements cannot be read: {error}"))?;
        let constants = Constants::from_elements_afspc_compatibility_mode(&elements)
            .map_err(|error| format!("the orbit elements cannot be used: {error}"))?;
        let epoch = elements.datetime.and_utc();
        let seconds = epoch.timestamp();
        let within = seconds.rem_euclid(DAY as i64) as f64 + f64::from(epoch.timestamp_subsec_nanos()) * 1e-9;
        self.loaded = Some(Loaded {
            constants,
            epoch: (seconds.div_euclid(DAY as i64) as f64, within / DAY),
        });
        Ok(())
    }

    pub fn propagate_unix_utc(
        &mut self,
        unix_seconds: i64,
        microseconds: i32,
    ) -> Result<GeodeticPosition, String> {
        let loaded = self.loaded.as_ref().ok_or("no orbit elements are loaded")?;
        let day = unix_seconds.div_euclid(DAY as i64) as f64;
        let part = (unix_seconds.rem_euclid(DAY as i64) as f64 + f64::from(microseconds) * 1e-6) / DAY;
        let minutes = ((day - loaded.epoch.0) + (part - loaded.epoch.1)) * 1_440.0;
        let [x, y, z] = loaded
            .constants
            .propagate_afspc_compatibility_mode(MinutesSinceEpoch(minutes))
            .map_err(|error| format!("the orbit cannot be followed to this time: {error}"))?
            .position;
        let longitude = wrap(y.atan2(x) - sidereal_angle(day, part));
        let around = x.hypot(y);
        let e2 = FLATTENING * (2.0 - FLATTENING);
        let mut latitude = z.atan2(around);
        let mut c = 1.0;
        for _ in 0..10 {
            let before = latitude;
            let sine = before.sin();
            c = 1.0 / (1.0 - e2 * sine * sine).sqrt();
            latitude = (z + EARTH_RADIUS_KM * c * e2 * sine).atan2(around);
            if (latitude - before).abs() < 1e-10 {
                break;
            }
        }
        let altitude = around / latitude.cos() - EARTH_RADIUS_KM * c;
        if !(latitude.is_finite() && longitude.is_finite() && altitude.is_finite()) {
            return Err("the orbit gave no usable position".to_owned());
        }
        Ok(GeodeticPosition {
            latitude_radians: latitude,
            longitude_radians: longitude,
            altitude_kilometres: altitude,
        })
    }
}

/// Greenwich sidereal time as an angle (libsgp4 `DateTime::ToGreenwichSiderealTime`), of a day since 1970
/// and the part of that day.
fn sidereal_angle(day: f64, part: f64) -> f64 {
    let t = (day + 2_440_587.5 - 2_451_545.0) / 36_525.0;
    let seconds = 24_110.548_41
        + t * (8_640_184.812_866 + t * (0.093_104 - t * 6.2e-6))
        + part * 1.002_737_909_35 * DAY;
    (seconds / 240.0).to_radians().rem_euclid(TAU)
}

fn wrap(angle: f64) -> f64 {
    (angle + PI).rem_euclid(TAU) - PI
}

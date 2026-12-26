//! The ground of any world, as the camera code knows the Earth's: latitudes
//! and longitudes of its own map, north and east, heights over its surface.
//!
//! The Earth's scene is fixed to its ground, so a view of the Earth is one
//! of its ground as it stands. Every other world turns in the scene it is
//! drawn in (and the Moon goes round in the Earth's). Here a view is put in
//! that world's own axes, laid out as the Earth's scene is: longitudes
//! mirrored, the equator's radius 0.78 units.

use super::space::*;
use super::travel::{body_j2000_km, camera_j2000_km, radius_km, scene_to_j2000};
#[cfg(test)]
use super::travel::{drawn_for, j2000_to_scene};
use super::ViewSample;
use crate::astronomy::{CelestialState, EARTH_EQUATORIAL_RADIUS_KM};
use crate::body::Body;
use crate::camera::{CameraPose, Vec3, SCENE_EARTH_RADIUS};

pub(super) struct Ground {
    body: Body,
    /// Its x, y and z axes (x at longitude 0, y at 90 degrees east, z north)
    /// in J2000.
    axes: [V; 3],
    /// Its radii along them over the equator's.
    shape: V,
}

const UNIT: f64 = SCENE_EARTH_RADIUS as f64;

impl Ground {
    pub fn of(celestial: &CelestialState, body: Body) -> Self {
        let axes = crate::solar_system::state(celestial, body).map_or([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], |state| state.world_to_fixed.map(|row| {
            // Asset axes to J2000 through the mirrored scene.
            unit(scene_to_j2000(celestial, [f64::from(row[0]), -f64::from(row[1]), f64::from(row[2])]))
        }));
        let radii = body.info().radii_km;
        let round = matches!(body, Body::Earth | Body::Moon);
        Self { body, axes, shape: if round { [1.0; 3] } else { scale(radii, 1.0 / radius_km(body)) } }
    }

    /// The Earth's own scene is its ground.
    fn is_scene(&self) -> bool {
        self.body == Body::Earth
    }

    fn from_j2000(&self, j: V) -> V {
        [dot(self.axes[0], j), -dot(self.axes[1], j), dot(self.axes[2], j)]
    }

    /// From mirrored axes of this ground to J2000.
    pub fn to_j2000(&self, g: V) -> V {
        add(add(scale(self.axes[0], g[0]), scale(self.axes[1], -g[1])), scale(self.axes[2], g[2]))
    }

    /// A view drawn in the scene of `drawn`, over this ground.
    pub fn from_scene(&self, celestial: &CelestialState, drawn: Body, view: &ViewSample) -> ViewSample {
        if self.is_scene() && drawn == Body::Earth {
            return *view;
        }
        let km_per_unit = radius_km(self.body) / UNIT;
        let offset = match view.to_moon {
            Some(to_moon) if self.body == Body::Moon && drawn == Body::Earth =>
                scale(scene_to_j2000(celestial, v(to_moon)), -radius_km(drawn) / UNIT),
            _ => sub(camera_j2000_km(celestial, drawn, view.pose.position), body_j2000_km(celestial, self.body)),
        };
        let turn = |a: Vec3| vec3(self.from_j2000(scene_to_j2000(celestial, v(a))));
        ViewSample {
            pose: CameraPose {
                position: vec3(scale(self.from_j2000(offset), 1.0 / km_per_unit)),
                forward: turn(view.pose.forward),
                right: turn(view.pose.right),
                up: turn(view.pose.up),
            },
            to_moon: None,
            ..*view
        }
    }

    /// A view over this ground, in the scene it is drawn in.
    #[cfg(test)]
    pub fn to_scene(&self, celestial: &CelestialState, view: &ViewSample) -> ViewSample {
        if self.is_scene() {
            return *view;
        }
        let drawn = drawn_for(self.body);
        let turn = |a: V| j2000_to_scene(celestial, self.to_j2000(a));
        let from_centre = scale(turn(v(view.pose.position)), radius_km(self.body) / radius_km(drawn));
        let centre = if drawn == self.body { [0.0; 3] } else {
            j2000_to_scene(celestial, scale(sub(body_j2000_km(celestial, self.body), body_j2000_km(celestial, drawn)), UNIT / radius_km(drawn)))
        };
        ViewSample {
            pose: CameraPose {
                position: vec3(add(centre, from_centre)),
                forward: vec3(turn(v(view.pose.forward))),
                right: vec3(turn(v(view.pose.right))),
                up: vec3(turn(v(view.pose.up))),
            },
            to_moon: (self.body == Body::Moon).then(|| vec3(scale(from_centre, -1.0))),
            ..*view
        }
    }

    /// How far the surface is from the centre in a direction, over the
    /// equator's radius.
    fn surface(&self, direction: V) -> f64 {
        if self.shape == [1.0; 3] {
            return 1.0;
        }
        let d = unit(direction);
        1.0 / (0..3).map(|i| (d[i] / self.shape[i]).powi(2)).sum::<f64>().sqrt()
    }

    /// The latitude and longitude (degrees, longitude east) a camera over
    /// this ground is above, and its height (km).
    pub fn below(&self, position: Vec3) -> (f64, f64, f64) {
        let p = v(position);
        let (lat, lon) = place(p);
        (lat, lon, (length(p) / UNIT - self.surface(p)) * radius_km(self.body))
    }

    /// Where a camera stands `altitude_km` over a place.
    pub fn above(&self, latitude: f64, longitude: f64, altitude_km: f64) -> Vec3 {
        let direction = direction(latitude, longitude);
        vec3(scale(direction, UNIT * (self.surface(direction) + altitude_km / radius_km(self.body))))
    }

    /// The place a line of sight meets the ground at, if it does.
    pub fn hit(&self, origin: Vec3, ray: Vec3) -> Option<(f64, f64)> {
        // As a unit sphere in stretched axes.
        let stretched = |a: Vec3| { let a = v(a); [a[0] / self.shape[0], a[1] / self.shape[1], a[2] / self.shape[2]] };
        let (origin_s, ray_s) = (stretched(origin), stretched(ray));
        let a = dot(ray_s, ray_s);
        let b = dot(origin_s, ray_s);
        let c = dot(origin_s, origin_s) - UNIT * UNIT;
        let disc = b * b - a * c;
        if c <= 0.0 || disc < 0.0 || b >= 0.0 {
            return None;
        }
        Some(place(add(v(origin), scale(v(ray), (-b - disc.sqrt()) / a))))
    }

    /// The Earth's kilometres that are as large for it as one of its own is
    /// for this world.
    pub fn earthly(body: Body) -> f64 {
        EARTH_EQUATORIAL_RADIUS_KM / radius_km(body)
    }

    /// The J2000 direction from the centre to a place.
    pub fn direction_j2000(&self, latitude: f64, longitude: f64) -> V {
        self.to_j2000(direction(latitude, longitude))
    }

    /// The place in a J2000 direction from the centre.
    pub fn place_of(&self, direction: V) -> (f64, f64) {
        place(self.from_j2000(direction))
    }
}

/// The latitude and longitude of a direction in mirrored axes.
fn place(p: V) -> (f64, f64) {
    ((p[2] / length(p).max(1.0e-12)).clamp(-1.0, 1.0).asin().to_degrees(), (-p[1]).atan2(p[0]).to_degrees())
}

fn direction(latitude: f64, longitude: f64) -> V {
    crate::orbit::scene_direction(latitude.to_radians(), longitude.to_radians())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(position: Vec3, forward: Vec3) -> ViewSample {
        let forward = forward.normalized();
        let right = Vec3::Z.cross(forward).normalized();
        ViewSample { pose: CameraPose { position, forward, right, up: forward.cross(right) }, tan_half_fov_x: 0.8, tan_half_fov_y: 0.5, to_moon: None }
    }

    #[test]
    fn a_view_goes_to_the_scene_and_back() {
        let celestial = crate::astronomy::celestial_state(1_798_305_000).unwrap();
        for name in ["earth", "moon", "jupiter", "io", "phobos", "uranus", "pluto"] {
            let body = Body::parse(name).unwrap();
            let ground = Ground::of(&celestial, body);
            let height = 420.0 / Ground::earthly(body);
            let position = ground.above(-23.0, 151.0, height);
            let (lat, lon, alt) = ground.below(position);
            assert!((lat + 23.0).abs() < 1.0e-4 && (lon - 151.0).abs() < 1.0e-4 && (alt / height - 1.0).abs() < 1.0e-4, "{name}: {lat} {lon} {alt}");
            let view = sample(position, Vec3::new(-0.3, 0.8, 0.1));
            let back = ground.from_scene(&celestial, drawn_for(body), &ground.to_scene(&celestial, &view));
            assert!((back.pose.position - view.pose.position).length() < 1.0e-5, "{name}: {:?} {:?}", back.pose, view.pose);
            assert!((back.pose.forward - view.pose.forward).length() < 1.0e-5 && (back.pose.up - view.pose.up).length() < 1.0e-5);
            // Straight down is the place below.
            let (lat, lon) = ground.hit(position, position * -1.0).unwrap();
            assert!((lat + 23.0).abs() < 1.0e-3 && (lon - 151.0).abs() < 1.0e-3, "{name}: {lat} {lon}");
            assert!(ground.hit(position, position).is_none());
        }
    }

    /// A place on the ground is where the drawn world has it: the shader
    /// turns the scene by `world_to_fixed`.
    #[test]
    fn a_place_is_where_the_map_has_it() {
        let celestial = crate::astronomy::celestial_state(1_798_305_000).unwrap();
        for name in ["jupiter", "io", "phobos", "uranus"] {
            let body = Body::parse(name).unwrap();
            let scene = Ground::of(&celestial, body).to_scene(&celestial, &sample(Ground::of(&celestial, body).above(12.0, 77.0, 0.0), Vec3::X)).pose.position;
            let asset = [scene.x, -scene.y, scene.z];
            let fixed = crate::solar_system::state(&celestial, body).unwrap().world_to_fixed.map(|row| (0..3).map(|c| row[c] * asset[c]).sum::<f32>());
            let lon = fixed[1].atan2(fixed[0]).to_degrees();
            let lat = (fixed[2] / fixed.iter().map(|c| c * c).sum::<f32>().sqrt()).asin().to_degrees();
            assert!((lon - 77.0).abs() < 1.0e-3 && (lat - 12.0).abs() < 1.0e-3, "{name}: {lat} {lon}");
        }
    }
}

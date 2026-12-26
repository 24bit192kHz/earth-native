//! Vectors and turns in f64, for cameras between worlds: J2000 axes, km.

use std::f64::consts::PI;

use crate::camera::Vec3;

pub type V = [f64; 3];

pub fn add(a: V, b: V) -> V { [a[0] + b[0], a[1] + b[1], a[2] + b[2]] }
pub fn sub(a: V, b: V) -> V { [a[0] - b[0], a[1] - b[1], a[2] - b[2]] }
pub fn scale(a: V, k: f64) -> V { [a[0] * k, a[1] * k, a[2] * k] }
pub fn dot(a: V, b: V) -> f64 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
pub fn cross(a: V, b: V) -> V { [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]] }
pub fn length(a: V) -> f64 { dot(a, a).sqrt() }
pub fn unit(a: V) -> V { let l = length(a); if l > 0.0 { scale(a, 1.0 / l) } else { [1.0, 0.0, 0.0] } }
pub fn mix(a: V, b: V, t: f64) -> V { add(scale(a, 1.0 - t), scale(b, t)) }
/// The angle between two unit vectors (exact for small ones, unlike acos).
pub fn angle(a: V, b: V) -> f64 { 2.0 * length(sub(a, b)).atan2(length(add(a, b))) }
pub fn vec3(v: V) -> Vec3 { Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32) }
pub fn v(v: Vec3) -> V { [f64::from(v.x), f64::from(v.y), f64::from(v.z)] }

pub fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 0 to 1 with no speed and no acceleration at either end.
pub fn smootherstep(x: f64) -> f64 {
    let t = x.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Any unit vector square to `a`.
pub fn square_to(a: V) -> V {
    let reference = if a[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
    unit(cross(a, reference))
}

/// `a` without its part along the unit vector `axis`, as a unit vector.
pub fn level(a: V, axis: V) -> V {
    let flat = sub(a, scale(axis, dot(a, axis)));
    if length(flat) > 1.0e-9 { unit(flat) } else { square_to(axis) }
}

/// A turn in space (a unit quaternion). Its sign is kept: `-w` is the same
/// turn the long way round, so a turn followed from frame to frame does not
/// change sides when it passes half a circle (`near`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    w: f64,
    v: V,
}

impl Turn {
    pub const NONE: Self = Self { w: 1.0, v: [0.0; 3] };

    pub fn about(axis: V, angle: f64) -> Self {
        let (sine, cosine) = (0.5 * angle).sin_cos();
        Self { w: cosine, v: scale(unit(axis), sine) }
    }

    /// The turn of a rate of `spin` (rad/s, about its own direction) in
    /// `seconds`.
    pub fn spun(spin: V, seconds: f64) -> Self {
        let rate = length(spin);
        if rate > 0.0 { Self::about(spin, rate * seconds) } else { Self::NONE }
    }

    /// The shortest turn from one unit vector to another.
    pub fn between(from: V, to: V) -> Self {
        let angle = angle(from, to);
        if angle < 1.0e-12 {
            return Self::NONE;
        }
        let axis = cross(from, to);
        Self::about(if length(axis) > 1.0e-12 { axis } else { square_to(from) }, angle)
    }

    /// The turn that takes +X to `forward` and +Z to `up` (square to it).
    pub fn facing(forward: V, up: V) -> Self {
        let z = level(up, forward);
        let y = cross(z, forward);
        // Rows of the rotation matrix: columns are the images of the axes.
        let m = [[forward[0], y[0], z[0]], [forward[1], y[1], z[1]], [forward[2], y[2], z[2]]];
        let trace = m[0][0] + m[1][1] + m[2][2];
        let (w, x, y, z) = if trace > 0.0 {
            let s = 2.0 * (trace + 1.0).sqrt();
            (0.25 * s, (m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s)
        } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
            let s = 2.0 * (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt();
            ((m[2][1] - m[1][2]) / s, 0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s)
        } else if m[1][1] > m[2][2] {
            let s = 2.0 * (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt();
            ((m[0][2] - m[2][0]) / s, (m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s)
        } else {
            let s = 2.0 * (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt();
            ((m[1][0] - m[0][1]) / s, (m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s)
        };
        let n = (w * w + x * x + y * y + z * z).sqrt();
        Self { w: w / n, v: [x / n, y / n, z / n] }
    }

    pub fn apply(self, a: V) -> V {
        let t = scale(cross(self.v, a), 2.0);
        add(add(a, scale(t, self.w)), cross(self.v, t))
    }

    /// This turn, then `after`.
    pub fn then(self, after: Self) -> Self {
        let (a, b) = (after, self);
        Self {
            w: a.w * b.w - dot(a.v, b.v),
            v: add(add(scale(b.v, a.w), scale(a.v, b.w)), cross(a.v, b.v)),
        }
    }

    pub fn back(self) -> Self {
        Self { w: self.w, v: scale(self.v, -1.0) }
    }

    /// The share `t` of the turn (the long way round when `w` is negative).
    pub fn part(self, t: f64) -> Self {
        let sine = length(self.v);
        if sine < 1.0e-12 {
            return if self.w > 0.0 { Self::NONE } else { Self::about(square_to([1.0, 0.0, 0.0]), 2.0 * PI * t) };
        }
        Self::about(self.v, 2.0 * sine.atan2(self.w) * t)
    }

    /// The same turn the short way round.
    pub fn short(self) -> Self {
        if self.w < 0.0 { Self { w: -self.w, v: scale(self.v, -1.0) } } else { self }
    }

    /// The same turn on the side of `other`.
    pub fn near(self, other: Self) -> Self {
        if self.w * other.w + dot(self.v, other.v) < 0.0 { Self { w: -self.w, v: scale(self.v, -1.0) } } else { self }
    }

    /// The axis it turns about.
    pub fn axis(self) -> V {
        unit(self.v)
    }

    /// Its angle, 0 to a full circle.
    pub fn angle(self) -> f64 {
        2.0 * length(self.v).atan2(self.w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: V, b: V) -> bool {
        length(sub(a, b)) < 1.0e-9
    }

    #[test]
    fn turns_turn_add_up_and_split() {
        let (x, y, z) = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
        let quarter = Turn::about(z, 0.5 * PI);
        assert!(close(quarter.apply(x), y));
        assert!(close(quarter.then(Turn::about(x, 0.5 * PI)).apply(x), z));
        assert!(close(quarter.then(quarter.back()).apply(y), y));
        assert!(close(quarter.part(0.5).apply(x), unit([1.0, 1.0, 0.0])));
        assert!(close(Turn::between(x, y).apply(x), y));
        assert!(close(Turn::between(x, scale(x, -1.0)).apply(x), scale(x, -1.0)));
        // The long way round ends in the same place.
        let long = Turn { w: -quarter.w, v: scale(quarter.v, -1.0) };
        assert!(close(long.apply(x), y) && (long.angle() - 1.5 * PI).abs() < 1.0e-9);
        assert!(close(long.part(1.0).apply(x), y) && close(long.short().part(0.5).apply(x), unit([1.0, 1.0, 0.0])));
        assert!((long.near(quarter).angle() - 0.5 * PI).abs() < 1.0e-9);
    }

    #[test]
    fn a_camera_faces_where_it_is_told() {
        for (forward, up) in [([0.3, -0.5, 0.8], [0.0, 0.0, 1.0]), ([-1.0, 0.02, 0.0], [0.1, 0.9, -0.3]), ([0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),
            ([-0.2, 0.1, -0.9], [0.7, 0.7, 0.1])] {
            let forward = unit(forward);
            let turn = Turn::facing(forward, up);
            assert!(close(turn.apply([1.0, 0.0, 0.0]), forward));
            assert!(close(turn.apply([0.0, 0.0, 1.0]), level(up, forward)));
        }
    }
}

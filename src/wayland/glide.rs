//! Camera moves between two views: round one world, or from one world to
//! another.
//!
//! Every move ends in a *live* view. The view asked for is set at once and
//! goes on by itself (an orbit is flown, a world turns, the user may steer
//! it); while the move lasts, each frame is mixed from where the camera was
//! and what that view shows at that very moment. The last frame of a move is
//! therefore the first of the view: the same place, attitude and lens, with
//! nothing to swap or to line up. In the same way it begins with the view
//! that was left, still moving as it moved.
//!
//! It is all worked out against the stars (J2000 axes, km from the Earth's
//! centre), in which neither the Earth's turning nor the drawn scene's frame
//! shows.

use std::f64::consts::PI;

use super::space::*;
use super::travel::{body_j2000_km, drawn_for, neighbour, radius_km, surface_km};
use crate::astronomy::CelestialState;
use crate::body::Body;

/// A view: where the camera is from the world it is about, and how it looks.
#[derive(Clone, Copy, Debug)]
pub(super) struct Eye {
    pub body: Body,
    /// From the body's centre, km.
    pub offset: V,
    pub forward: V,
    pub up: V,
    /// The lens: the natural logarithm of the zoom on the projection.
    pub lens: f64,
}

/// What a frame of a move shows.
#[derive(Clone, Copy, Debug)]
pub(super) struct Moment {
    /// Km from the Earth's centre.
    pub position: V,
    pub forward: V,
    pub up: V,
    pub lens: f64,
}

/// How a view moves as it is left: the move away from it begins at that
/// speed and brakes, whatever it was: an orbit, a world turning, a flight
/// broken off for another.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Drift {
    /// Round its world, rad/s about this axis.
    around: V,
    /// Up from it: how fast the height's logarithm grows (1/s).
    climbing: f64,
    /// The camera's own turning, rad/s about this axis.
    turning: V,
}

/// How long a view left keeps half to itself (s): its speed decays by e in
/// this time.
const BRAKING: f64 = 0.35;

impl Drift {
    /// From two sights of the same view, `seconds` apart.
    pub fn between(celestial: &CelestialState, before: &Eye, after: &Eye, seconds: f64) -> Self {
        let rate = |turn: Turn| scale(turn.short().axis(), turn.short().angle() / seconds);
        Self {
            around: rate(Turn::between(unit(before.offset), unit(after.offset))),
            climbing: (Glide::height(celestial, after) / Glide::height(celestial, before)).ln() / seconds,
            turning: rate(before.facing().back().then(after.facing())),
        }
    }

    /// What is left of it after `elapsed` seconds, when the move is `done`:
    /// the turn round the world, the turn of the camera, the height gained.
    fn after(&self, elapsed: f64, done: f64) -> (Turn, Turn, f64) {
        let run = BRAKING * (1.0 - (-elapsed / BRAKING).exp()) * (1.0 - done);
        (Turn::spun(self.around, run), Turn::spun(self.turning, run), (self.climbing * run).exp())
    }
}

impl Eye {
    pub fn moment(&self, celestial: &CelestialState) -> Moment {
        Moment { position: add(body_j2000_km(celestial, self.body), self.offset), forward: self.forward, up: self.up, lens: self.lens }
    }

    fn facing(&self) -> Turn {
        Turn::facing(self.forward, self.up)
    }
}

enum Way {
    /// About one world: along a great circle, the height changing by equal
    /// factors in equal times, higher on the way when it is far.
    Round { climb: f64 },
    /// To another world: a curve that leaves backwards, away from what was
    /// in view, and comes in along the line of sight of the view it ends in.
    Across {
        leave: V,
        /// Pushes the middle of the curve clear of a world in the way (km).
        bulge: V,
        table: Table,
        /// The attitude halfway: it faces the world gone to.
        middle: Turn,
    },
}

pub(super) struct Glide {
    pub seconds: f64,
    from: Eye,
    drift: Drift,
    /// The view flown to, as it was at the start.
    to: Eye,
    way: Way,
    /// The turns to the middle attitude and on to the last, as last used: one
    /// that grows past half a circle is followed instead of jumping to its
    /// other side.
    turned: Option<[Turn; 2]>,
}

/// Which share of a curve is done after which share of the time. The camera
/// moves as fast as it is far from the nearest world, so that leaving and
/// coming in look like one steady zoom. Its steps lie closer and closer
/// toward both ends, where the last thousand km count for as much as the
/// hundred million between.
struct Table {
    /// The steps run from -reach to +reach; a step x is the share
    /// 1 / (1 + e^-x) of the curve.
    reach: f64,
    /// The share of the time spent at each step.
    spent: Vec<f64>,
    /// The time before it is made 1: how many times the distance changes by
    /// a factor of e.
    folds: f64,
}

const STEPS: usize = 1600;

impl Table {
    fn new(span: f64, smallest: f64, point: impl Fn(f64, f64) -> V, near: impl Fn(V) -> f64) -> Self {
        let mut table = Self { reach: (span / (0.01 * smallest)).max(10.0).ln(), spent: vec![0.0], folds: 0.0 };
        let mut last = point(0.0, 1.0);
        for step in 1..=STEPS {
            let (s, u) = table.share(step as f64);
            let next = point(s, u);
            table.folds += length(sub(next, last)) / near(mix(last, next, 0.5));
            table.spent.push(table.folds);
            last = next;
        }
        let folds = table.folds.max(1.0e-9);
        table.spent.iter_mut().for_each(|t| *t /= folds);
        table
    }

    /// The share of the curve at a step, and what is left of it (by itself:
    /// near the end it is far below what 1 - share can tell).
    fn share(&self, step: f64) -> (f64, f64) {
        let x = self.reach * (2.0 * step / STEPS as f64 - 1.0);
        let edge = 1.0 / (1.0 + self.reach.exp());
        let share = |x: f64| ((1.0 / (1.0 + (-x).exp()) - edge) / (1.0 - 2.0 * edge)).max(0.0);
        (share(x), share(-x))
    }

    fn at(&self, time: f64) -> (f64, f64) {
        let index = self.spent.partition_point(|&spent| spent < time).clamp(1, STEPS);
        let (before, after) = (self.spent[index - 1], self.spent[index]);
        let part = if after > before { ((time - before) / (after - before)).clamp(0.0, 1.0) } else { 1.0 };
        self.share((index - 1) as f64 + part)
    }
}

/// `direction` raised until it points at least `sine` above the horizon.
fn raised(direction: V, up: V, sine: f64) -> V {
    if dot(direction, up) >= sine {
        return direction;
    }
    add(scale(level(direction, up), (1.0 - sine * sine).sqrt()), scale(up, sine))
}

/// The curve between two worlds, as it lies at a moment.
struct Curve {
    points: [V; 4],
    bulge: V,
}

impl Curve {
    fn new(start: V, leave: V, end: V, arrive: V, bulge: V) -> Self {
        let third = length(sub(end, start)) / 3.0;
        Self { points: [start, add(start, scale(leave, third)), sub(end, scale(arrive, third)), end], bulge }
    }

    fn point(&self, s: f64, u: f64) -> V {
        let [a, b, c, d] = self.points;
        // From whichever end is nearer, for its digits' sake.
        let (base, near) = if s > u { (d, [sub(a, d), sub(b, d), sub(c, d), [0.0; 3]]) } else { (a, [[0.0; 3], sub(b, a), sub(c, a), sub(d, a)]) };
        let weights = [u * u * u, 3.0 * u * u * s, 3.0 * u * s * s, s * s * s];
        let along = near.iter().zip(weights).fold([0.0; 3], |sum, (point, weight)| add(sum, scale(*point, weight)));
        add(base, add(along, scale(self.bulge, 16.0 * u * u * s * s)))
    }
}

impl Glide {
    /// From the view `from`, which moves on by `drift`, to the live view `to`.
    pub fn new(celestial: &CelestialState, from: Eye, drift: Drift, to: Eye) -> Self {
        let mut glide = Self { seconds: 0.0, from, drift, to, way: Way::Round { climb: 0.0 }, turned: None };
        if from.body == to.body {
            glide.plan_round(celestial);
        } else {
            glide.plan_across(celestial);
        }
        glide
    }

    /// The worlds it leaves and nears.
    pub fn worlds(&self) -> [Body; 2] {
        [self.from.body, self.to.body]
    }

    /// Between two worlds: how far both have shrunk to points for a camera at
    /// `position`, 0 while one is a sight to expose for (over 2 degrees
    /// across), to 1.
    pub fn stars(&self, celestial: &CelestialState, position: V) -> Option<f64> {
        matches!(self.way, Way::Across { .. }).then(|| {
            let far = self.worlds().map(|body| length(sub(position, body_j2000_km(celestial, body))) / radius_km(body));
            smoothstep(50f64.ln(), 400f64.ln(), far[0].min(far[1]).ln())
        })
    }

    /// The world of the two that is larger to a camera at `position`.
    pub fn nearest(&self, celestial: &CelestialState, position: V) -> Body {
        let [from, to] = self.worlds();
        let size = |body: Body| radius_km(body) / length(sub(position, body_j2000_km(celestial, body)));
        if size(to) >= size(from) { to } else { from }
    }

    /// The body whose scene shows most to a camera at `position`: the other
    /// is a globe or a point in it.
    pub fn drawn(&self, celestial: &CelestialState, position: V) -> Body {
        let [from, to] = self.worlds().map(drawn_for);
        let size = |body: Body| radius_km(body) / length(sub(position, body_j2000_km(celestial, body)));
        let shown = |body: Body| if body == Body::Earth { size(body).max(size(Body::Moon)) } else { size(body) };
        if shown(to) >= shown(from) { to } else { from }
    }

    fn height(celestial: &CelestialState, eye: &Eye) -> f64 {
        let radius = radius_km(eye.body);
        (length(eye.offset) - surface_km(celestial, eye.body, unit(eye.offset))).max(1.0e-3 * radius)
    }

    fn plan_round(&mut self, celestial: &CelestialState) {
        let radius = radius_km(self.from.body);
        let (low, high) = (Self::height(celestial, &self.from), Self::height(celestial, &self.to));
        let arc = angle(unit(self.from.offset), unit(self.to.offset));
        let turn = angle(self.from.forward, self.to.forward);
        self.way = Way::Round { climb: (0.4 * arc * radius - low.max(high)).clamp(0.0, radius) };
        self.seconds = (1.5 + 0.32 * (high / low).ln().abs() + 0.9 * arc + 0.4 * turn).clamp(1.6, 5.5);
    }

    fn plan_across(&mut self, celestial: &CelestialState) {
        let place = |body: Body| body_j2000_km(celestial, body);
        let (start, end) = (add(place(self.from.body), self.from.offset), add(place(self.to.body), self.to.offset));
        // Back away from the world left, or, already far from it, go.
        let far = smoothstep(8.0, 24.0, length(self.from.offset) / radius_km(self.from.body));
        let back = raised(scale(self.from.forward, -1.0), unit(self.from.offset), 0.35);
        let leave = unit(mix(back, unit(sub(end, start)), far));
        // Worlds to pass at a distance: both ends, the planet each circles,
        // the Earth and its Moon, the Sun. (centre, radius, closest pass)
        let mut around: Vec<Body> = Vec::new();
        for body in [self.from.body, self.to.body] {
            let pair = matches!(body, Body::Earth | Body::Moon).then_some([Body::Earth, Body::Moon]).into_iter().flatten();
            around.extend([Some(body), neighbour(body), Some(Body::Sun)].into_iter().flatten().chain(pair));
        }
        around.sort_by_key(|body| body.index());
        around.dedup();
        let worlds: Vec<(V, f64, f64)> = around.iter().map(|&body| {
            let (centre, radius) = (place(body), radius_km(body));
            let from_ends = length(sub(start, centre)).min(length(sub(end, centre))) / radius;
            let wanted: f64 = if body == Body::Sun { 4.0 } else { 1.25 };
            (centre, radius, wanted.min(1.0 + 0.8 * (from_ends - 1.0)))
        }).collect();
        let mut bulge = [0.0; 3];
        for _ in 0..40 {
            let curve = Curve::new(start, leave, end, self.arrive(), bulge);
            let steps = Table { reach: (length(sub(end, start)) / (0.01 * radius_km(self.from.body).min(radius_km(self.to.body)))).max(10.0).ln(), spent: Vec::new(), folds: 0.0 };
            // The deepest of all passes that are too close.
            let mut worst: Option<(f64, V, f64)> = None;
            for step in 1..200 {
                let (s, u) = steps.share(step as f64 * STEPS as f64 / 200.0);
                let point = curve.point(s, u);
                for &(centre, radius, closest) in &worlds {
                    let short = closest - length(sub(point, centre)) / radius;
                    if short > 0.0 && worst.is_none_or(|(deepest, ..)| short > deepest) {
                        let effect = (16.0 * u * u * s * s).max(0.05);
                        worst = Some((short, unit(sub(point, centre)), (short + 0.15) * radius / effect));
                    }
                }
            }
            let Some((_, outward, push)) = worst else { break };
            bulge = add(bulge, scale(outward, push));
        }
        let curve = Curve::new(start, leave, end, self.arrive(), bulge);
        // (Faster where they are points: there is nothing to watch grow.)
        let near = |point: V| worlds.iter().map(|&(centre, radius, _)| {
            let away = length(sub(point, centre));
            (away - 0.95 * radius).max(0.02 * radius) * (1.0 + 1.5 * smoothstep(60f64.ln(), 600f64.ln(), (away / radius).ln()))
        }).fold(f64::MAX, f64::min);
        let smallest = radius_km(self.from.body).min(radius_km(self.to.body));
        let table = Table::new(length(sub(end, start)), smallest, |s, u| curve.point(s, u), near);
        // Halfway in time the camera faces the world it goes to, rolled so that
        // the turns there and on from there are small.
        let (s, u) = table.at(0.5);
        let ahead = unit(sub(place(self.to.body), curve.point(s, u)));
        let turns = |middle: Turn| [self.from.facing().back().then(middle), middle.back().then(self.to.facing())].map(|turn| turn.short().angle());
        let level = Turn::facing(ahead, square_to(ahead));
        let middle = (0..180).map(|step| level.then(Turn::about(ahead, 2.0 * PI * f64::from(step) / 180.0)))
            .min_by(|a, b| turns(*a).map(|turn| turn * turn).iter().sum::<f64>().total_cmp(&turns(*b).map(|turn| turn * turn).iter().sum())).unwrap_or(level);
        // ~22 folds (the ISS to Jupiter) take 10 s, the Earth to the Moon ~6.
        self.seconds = (1.6 + 0.32 * table.folds + 0.45 * turns(middle).iter().sum::<f64>()).clamp(4.0, 10.0);
        self.way = Way::Across { leave, bulge, table, middle };
    }

    /// The direction a flight comes in by: the line of sight of the view it
    /// ends in, from above when that one looks up.
    fn arrive(&self) -> V {
        arrival(&self.to)
    }

    /// The frame `elapsed` seconds into the move; `to` is the view it goes to
    /// as it is at this moment.
    pub fn at(&mut self, elapsed: f64, celestial: &CelestialState, to: &Eye) -> Moment {
        let time = (elapsed / self.seconds).clamp(0.0, 1.0);
        if time >= 1.0 {
            return to.moment(celestial);
        }
        let done = smootherstep(time);
        let (carried, swung, raised) = self.drift.after(elapsed, done);
        let lens = self.from.lens + (to.lens - self.from.lens) * done;
        let (position, facing) = match &self.way {
            Way::Round { climb } => {
                let (start, end) = (unit(self.from.offset), unit(self.to.offset));
                let over = Turn::between(start, end);
                // How far the view flown to has moved on since the start.
                let moved = Turn::between(end, unit(to.offset)).part(done);
                let direction = unit(moved.apply(carried.apply(over.part(done).apply(start))));
                let (low, high) = (Self::height(celestial, &self.from) * raised, Self::height(celestial, to));
                let height = (low.ln() + (high / low).ln() * done).exp() + climb * (PI * done).sin();
                let position = scale(direction, surface_km(celestial, to.body, direction) + height);
                // The attitude relative to the ground below, from one to the
                // other, carried along the great circle.
                let (first, last) = (self.from.facing(), self.to.facing());
                let turn = first.back().then(last.then(over.back())).short();
                let turned_on = last.back().then(to.facing()).short();
                let facing = first.then(turn.part(done)).then(over.part(done)).then(swung).then(turned_on.part(done));
                (add(body_j2000_km(celestial, to.body), position), facing)
            }
            Way::Across { leave, bulge, table, middle } => {
                let height = Self::height(celestial, &self.from);
                let out = length(self.from.offset);
                let left = carried.apply(scale(self.from.offset, (out + height * (raised - 1.0)) / out));
                let start = add(body_j2000_km(celestial, self.from.body), left);
                let end = add(body_j2000_km(celestial, to.body), to.offset);
                let curve = Curve::new(start, *leave, end, arrival(to), *bulge);
                let (s, u) = table.at(done);
                let position = curve.point(s, u);
                // First to face the world it goes to, then into the attitude
                // the view flown to has. (The first turn may go past half a
                // circle as the view left drifts on; it is followed there.)
                let first = self.from.facing().then(swung);
                let [out, home] = self.turned.unwrap_or([first.back().then(*middle).short(), middle.back().then(to.facing()).short()]);
                let out = first.back().then(*middle).near(out);
                let facing = first.then(out.part(smootherstep((time - 0.03) / 0.62)));
                let home = facing.back().then(to.facing()).near(home);
                self.turned = Some([out, home]);
                (position, facing.then(home.part(smootherstep((time - 0.38) / 0.6))))
            }
        };
        Moment { position, forward: unit(facing.apply([1.0, 0.0, 0.0])), up: unit(facing.apply([0.0, 0.0, 1.0])), lens }
    }
}

fn arrival(to: &Eye) -> V {
    scale(raised(scale(to.forward, -1.0), unit(to.offset), 0.3), -1.0)
}

#[cfg(test)]
mod tests {
    use super::super::low_orbit::{LowOrbit, Wish};
    use super::super::travel::{arrival_direction, arrival_radii, planet_axes};
    use super::*;
    use crate::camera::pov_pose;

    const UNIX: i64 = 1_798_305_000;
    const FRAME: f64 = 1.0 / 60.0;

    /// The sky between two seconds, as the app follows it.
    struct Sky(Vec<CelestialState>);

    impl Sky {
        fn new() -> Self {
            Self((0..16).map(|second| crate::astronomy::celestial_state(UNIX + second).unwrap()).collect())
        }

        fn at(&self, seconds: f64) -> CelestialState {
            self.0[seconds as usize].between(&self.0[seconds as usize + 1], seconds.fract())
        }
    }

    /// A live view, by the moment it is seen at.
    type View = Box<dyn Fn(&CelestialState, f64) -> Eye>;

    /// The whole globe, from `side` of it.
    fn globe(body: Body, side: V) -> View {
        Box::new(move |celestial, _| {
            let offset = scale(side, arrival_radii(body) * radius_km(body));
            let forward = scale(side, -1.0);
            let pole = planet_axes(celestial, body)[2];
            Eye { body, offset, forward, up: unit(level(pole, forward)), lens: 0.0 }
        })
    }

    /// From a window in a low orbit, wide.
    fn window(celestial: &CelestialState, body: Body, incoming: Option<V>) -> View {
        let orbit = LowOrbit::new(celestial, body, UNIX as f64, Wish { incoming, over: None });
        Box::new(move |celestial, seconds| {
            let (offset, ahead) = orbit.at(celestial, UNIX as f64 + seconds);
            let pose = pov_pose(vec3(scale(offset, 1.0 / radius_km(body))), vec3(ahead), 0.0, 27.0);
            Eye { body, offset, forward: unit(v(pose.forward)), up: unit(level(v(pose.up), unit(v(pose.forward)))), lens: 0.55 }
        })
    }

    #[derive(Debug, Default)]
    struct Ride {
        seconds: f64,
        /// How far apart the last frame and the view itself are: the camera's
        /// place over its height, and its attitude (degrees).
        seam: (f64, f64),
        /// The largest turn from frame to frame, and the largest change of it
        /// (degrees).
        turn: f64,
        jolt: f64,
        /// All turning together over the turn between both ends (degrees).
        turned: f64,
        /// The closest to a surface, over the world's radius, and the largest
        /// change of the distance to one from frame to frame (a factor).
        clear: f64,
        rush: f64,
    }

    impl Ride {
        fn check(&self, name: &str) {
            assert!(self.seam.0 < 1.0e-6 && self.seam.1 < 1.0e-6, "{name}: it ends beside the view: {self:?}");
            assert!(self.turn < 1.8 && self.jolt < 0.06 && self.turned < 300.0, "{name}: it turns hard: {self:?}");
            assert!(self.clear > 0.05, "{name}: it comes too near: {self:?}");
            assert!(self.rush < 0.1 && self.seconds <= 10.0, "{name}: {self:?}");
        }
    }

    fn ride(sky: &Sky, from: &View, to: &View) -> Ride {
        let begin = sky.at(1.0);
        let first = from(&begin, 1.0);
        let drift = Drift::between(&begin, &first, &from(&sky.at(1.5), 1.5), 0.5);
        let mut glide = Glide::new(&begin, first, drift, to(&begin, 1.0));
        let mut ride = Ride { seconds: glide.seconds, clear: f64::MAX, ..Ride::default() };
        let around = [first.body, to(&begin, 1.0).body];
        let height = |celestial: &CelestialState, position: V, body: Body| {
            let offset = sub(position, body_j2000_km(celestial, body));
            (length(offset) - surface_km(celestial, body, unit(offset))) / radius_km(body)
        };
        let mut before: Option<(Moment, Turn, f64)> = None;
        let mut step: Option<Turn> = None;
        let frames = (glide.seconds / FRAME) as usize;
        for frame in 0..=frames + 1 {
            let elapsed = (frame as f64 * FRAME).min(glide.seconds - 1.0e-6);
            let celestial = sky.at(1.0 + elapsed);
            let live = to(&celestial, 1.0 + elapsed);
            let moment = glide.at(elapsed, &celestial, &live);
            let facing = Turn::facing(moment.forward, moment.up);
            let near = around.iter().map(|&body| height(&celestial, moment.position, body)).fold(f64::MAX, f64::min);
            ride.clear = ride.clear.min(near);
            if frame == 0 {
                // It begins in the view that is left.
                assert!(length(sub(moment.position, first.moment(&begin).position)) < 1.0e-6 * length(first.offset));
                assert!(angle(moment.forward, first.forward) < 1.0e-6 && angle(moment.up, first.up) < 1.0e-6 && moment.lens == first.lens);
            }
            if let Some((_, last, last_near)) = before {
                let turn = last.back().then(facing).short();
                ride.turn = ride.turn.max(turn.angle().to_degrees());
                ride.turned += turn.angle().to_degrees();
                if near < 60.0 {
                    ride.rush = ride.rush.max((near / last_near).ln().abs());
                }
                if let Some(step) = step {
                    let change = length(sub(scale(turn.axis(), turn.angle()), scale(step.axis(), step.angle())));
                    ride.jolt = ride.jolt.max(change.to_degrees());
                }
                step = Some(turn);
            }
            before = Some((moment, facing, near));
            if frame == frames + 1 {
                let there = live.moment(&celestial);
                ride.seam = (length(sub(moment.position, there.position)) / Glide::height(&celestial, &live),
                    facing.back().then(Turn::facing(there.forward, there.up)).short().angle().to_degrees());
                assert!((moment.lens - there.lens).abs() < 1.0e-6);
            }
        }
        ride
    }

    #[test]
    fn every_move_begins_and_ends_in_the_views_themselves() {
        let sky = Sky::new();
        let celestial = sky.at(1.0);
        let body = |name: &str| Body::parse(name).unwrap();
        let side = |from: Body, to: Body| arrival_direction(&celestial, to, unit(sub(body_j2000_km(&celestial, from), body_j2000_km(&celestial, to))));
        let pairs = [("earth", "jupiter"), ("jupiter", "earth"), ("earth", "moon"), ("moon", "earth"), ("jupiter", "io"), ("io", "jupiter"), ("io", "europa"),
            ("saturn", "titan"), ("titan", "saturn"), ("saturn", "enceladus"), ("mars", "phobos"), ("phobos", "mars"), ("earth", "uranus"), ("uranus", "miranda"),
            ("pluto", "charon"), ("earth", "sun"), ("sun", "mercury"), ("neptune", "triton"), ("mars", "earth"), ("moon", "mars")];
        for (one, other) in pairs {
            let (one, other) = (body(one), body(other));
            let incoming = Some(unit(sub(body_j2000_km(&celestial, other), body_j2000_km(&celestial, one))));
            // Its first world as one would have come to it, not from the other.
            let froms = [("globe", globe(one, arrival_direction(&celestial, one, side(other, one)))), ("window", window(&celestial, one, None))];
            for (from_name, from) in &froms {
                for (to_name, to) in [("globe", globe(other, side(one, other))), ("window", window(&celestial, other, incoming))] {
                    if (one == Body::Sun && *from_name == "window") || (other == Body::Sun && to_name == "window") {
                        continue;
                    }
                    let ride = ride(&sky, from, &to);
                    ride.check(&format!("{} {from_name} to {} {to_name}", one.name(), other.name()));
                }
            }
        }
    }

    #[test]
    fn a_move_round_one_world_ends_in_the_view_itself() {
        let sky = Sky::new();
        let celestial = sky.at(1.0);
        for name in ["earth", "jupiter", "io", "phobos", "uranus", "moon"] {
            let body = Body::parse(name).unwrap();
            let sun = super::super::travel::sun_direction_j2000(&celestial, body);
            let axes = planet_axes(&celestial, body);
            for side in [arrival_direction(&celestial, body, sun), unit(add(axes[0], scale(axes[2], 0.4))), scale(sun, -1.0)] {
                for (from, to) in [(globe(body, side), window(&celestial, body, None)), (window(&celestial, body, None), globe(body, side))] {
                    let ride = ride(&sky, &from, &to);
                    ride.check(name);
                }
            }
        }
    }
}

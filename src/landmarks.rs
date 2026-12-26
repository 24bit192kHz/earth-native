//! Named places of the other worlds: the Gazetteer of Planetary Nomenclature
//! (IAU, kept by the USGS), the landing sites, and the giants' weather. The
//! table is made by pipeline/landmarks.py and compiled in.

use crate::body::Body;
use crate::places::normalize;
use std::sync::LazyLock;

#[derive(Debug)]
pub struct Landmark {
    pub body: Body,
    pub name: &'static str,
    pub kind: &'static str,
    /// Planetocentric, degrees.
    pub lat: f64,
    /// East, -180 to 180. Without a meaning for a cloud belt (`around`).
    pub lon: f64,
    /// Across; a cloud belt's width.
    pub size_km: f64,
    /// Runs all the way round its world.
    pub around: bool,
    /// Its place in the list of the best known (1 first); 0 for every other.
    pub rank: u32,
    folded: String,
}

static PLACES: LazyLock<Vec<Landmark>> = LazyLock::new(|| {
    include_str!("../assets/landmarks.tsv").lines().skip(1).filter_map(|line| {
        let mut cells = line.split('\t');
        let body = cells.next().and_then(Body::parse)?;
        let (name, kind) = (cells.next()?, cells.next()?);
        let lat = cells.next()?.parse().ok()?;
        let lon = cells.next()?;
        let around = lon == "*";
        Some(Landmark {
            body, name, kind, lat, around,
            lon: if around { 0.0 } else { lon.parse().ok()? },
            size_km: cells.next()?.parse().ok()?,
            rank: cells.next()?.parse().ok()?,
            folded: normalize(name),
        })
    }).collect()
});

impl Landmark {
    /// From how high up it fills a view well: not so low that the maps go
    /// soft, not so high that it is lost on the globe.
    pub fn view_alt_km(&self) -> f32 {
        let radius = self.body.equatorial_radius_km();
        (1.3 * self.size_km).clamp(0.12 * radius, 2.5 * radius) as f32
    }

    /// How far a point is from its middle, along the ground.
    fn away_km(&self, lat: f64, lon: f64) -> f64 {
        let radius = self.body.equatorial_radius_km();
        if self.around {
            return (lat - self.lat).abs().to_radians() * radius;
        }
        let (a, b) = (lat.to_radians(), self.lat.to_radians());
        let half = ((lon - self.lon).to_radians() * 0.5).sin();
        2.0 * radius * (((a - b) * 0.5).sin().powi(2) + a.cos() * b.cos() * half * half).sqrt().min(1.0).asin()
    }
}

/// Places called something like `query` on every world, those of `here` first
/// among equals, scored on the gazetteer's scale (`Gazetteer::search`).
pub fn search(query: &str, limit: usize, here: Body) -> Vec<(f32, &'static Landmark)> {
    let query = normalize(query);
    if query.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(f32, &Landmark)> = PLACES.iter().filter_map(|place| {
        let tier = match place.folded.find(&query) {
            Some(0) if place.folded.len() == query.len() => 4.0,
            Some(0) => 3.0,
            Some(at) if place.folded.as_bytes()[at - 1] == b' ' => 2.0,
            Some(_) if query.len() >= 3 => 1.0,
            _ => return None,
        };
        // Half the rank at most, like the gazetteer: a famous place first.
        let known = if place.rank > 0 { 0.5 - 0.01 * place.rank.min(20) as f32 } else { 0.0 };
        Some((tier + known, place))
    }).collect();
    found.sort_by(|(a, one), (b, other)| {
        b.total_cmp(a).then((other.body == here).cmp(&(one.body == here))).then(other.size_km.total_cmp(&one.size_km))
    });
    found.truncate(limit);
    found
}

/// What a view centred on a point from about `view_km` up is a view of: the
/// smallest place the point is in that is worth a mention at that scale, else
/// the nearest, at most `view_km` away.
pub fn near(body: Body, lat: f64, lon: f64, view_km: f64) -> Option<(&'static Landmark, f64)> {
    PLACES.iter().filter(|place| place.body == body && (place.rank > 0 || place.size_km >= 0.04 * view_km))
        .filter_map(|place| {
            let away = place.away_km(lat, lon);
            let reach = 0.5 * place.size_km;
            // A place much wider than the view says little about it, but it
            // is better than none.
            let score = if away <= reach { place.size_km / (place.size_km + view_km) } else { 1.0 + (away - reach) / view_km };
            (away <= reach.max(view_km)).then_some((score, place, away))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, place, away)| (place, away))
}

/// The best-known places of a world, then its largest.
pub fn best(body: Body, limit: usize) -> Vec<&'static Landmark> {
    let mut places: Vec<&Landmark> = PLACES.iter().filter(|place| place.body == body).collect();
    places.sort_by(|a, b| {
        let order = |place: &Landmark| if place.rank == 0 { u32::MAX } else { place.rank };
        order(a).cmp(&order(b)).then(b.size_km.total_cmp(&a.size_km))
    });
    places.truncate(limit);
    places
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_of_the_table_is_a_place() {
        let lines = include_str!("../assets/landmarks.tsv").lines().skip(1).count();
        assert_eq!(PLACES.len(), lines);
        assert!(lines > 8000);
        for place in PLACES.iter() {
            assert!(place.lat.abs() <= 90.0 && place.lon.abs() <= 180.0, "{place:?}");
            assert!(place.view_alt_km() > 0.0);
        }
    }

    #[test]
    fn a_search_finds_places_on_other_worlds() {
        assert_eq!(search("great red", 5, Body::Earth)[0].1.name, "Great Red Spot");
        let (score, tycho) = search("Tycho", 5, Body::Earth)[0];
        assert_eq!((tycho.body, tycho.kind), (Body::Moon, "crater"));
        assert!(score > 4.0);
        assert_eq!(search("boosaule", 5, Body::Earth)[0].1.name, "Boösaule Montes");
        assert!(search("", 5, Body::Earth).is_empty());
    }

    #[test]
    fn a_view_is_named_after_what_it_shows() {
        // Over the middle of Tycho from 200 km, and from a globe's distance.
        assert_eq!(near(Body::Moon, -43.3, -11.2, 200.0).unwrap().0.name, "Tycho");
        // The Great Red Spot, and the belt that runs all the way round.
        assert_eq!(near(Body::Jupiter, -21.0, 127.0, 9000.0).unwrap().0.name, "Great Red Spot");
        for lon in [-170.0, 0.0, 95.0] {
            assert_eq!(near(Body::Jupiter, 12.5, lon, 9000.0).unwrap().0.name, "North Equatorial Belt");
        }
        assert!(near(Body::Earth, 0.0, 0.0, 9000.0).is_none());
    }

    #[test]
    fn the_worlds_with_maps_have_places_to_visit() {
        for name in ["moon", "mercury", "venus", "mars", "jupiter", "saturn", "uranus", "neptune", "pluto", "io", "europa", "ganymede", "callisto", "titan", "triton", "charon", "ceres"] {
            let body = Body::parse(name).unwrap();
            assert!(!best(body, 5).is_empty(), "{name}");
            assert_eq!(best(body, 5)[0].rank, 1, "{name}");
        }
    }
}

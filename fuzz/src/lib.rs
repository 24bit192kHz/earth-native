#![allow(dead_code)]

// These paths compile production code, not copies of the parsers. No harness
// calls the network, renderer, manifest payload loaders, or environment setters.
#[path = "../../src/astronomy.rs"]
pub mod astronomy;
#[path = "../../src/body.rs"]
pub mod body;
#[path = "../../src/day_color.rs"]
pub mod day_color;
#[path = "../../src/earthvt.rs"]
pub mod earthvt;
#[path = "../../src/ipc.rs"]
pub mod ipc;
#[path = "../../src/star_panorama.rs"]
pub mod star_panorama;

pub mod weather {
    include!("../../src/weather.rs");

    // Keep validation identical to WeatherState::load without reading paths
    // supplied by mutated JSON. This adapter adds no production API.
    pub fn validated(state: &WeatherState) -> bool {
        state.validate().is_ok()
    }
}

#[path = "../../src/ephemeris.rs"]
pub mod ephemeris;
#[path = "../../src/pck.rs"]
pub mod pck;
#[path = "../../src/places.rs"]
pub mod places;

// The text parsers as production calls them; these adapters add no API.
pub fn pck_entries(text: &str) -> usize {
    pck::parse(text).len()
}

pub fn place_lines(text: &str) -> usize {
    let (places, skipped) = places::parse_places(text);
    places.len() + skipped + places::parse_regions(text).len()
}

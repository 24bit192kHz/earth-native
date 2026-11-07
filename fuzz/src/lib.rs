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

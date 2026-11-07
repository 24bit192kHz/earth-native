#![no_main]
use earth_native_fuzz::weather::{self, WeatherState};
use libfuzzer_sys::fuzz_target;
use serde::Deserialize;

#[derive(Deserialize)]
struct Input {
    state: WeatherState,
    now: i64,
}

fuzz_target!(|data: &[u8]| {
    let Ok(input) = serde_json::from_slice::<Input>(data) else { return };
    if weather::validated(&input.state) {
        let _ = input.state.age_label(input.now);
        let _ = input.state.live_clouds(input.now);
        let _ = input.state.live_aerosol(input.now);
        let _ = input.state.live_sea_ice(input.now);
    }
});

#![no_main]
use earth_native_fuzz::weather::strongest_dark_aurora;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() < 16 { return; }
    let width = u64::from_le_bytes(data[0..8].try_into().unwrap()) as usize;
    let height = u64::from_le_bytes(data[8..16].try_into().unwrap()) as usize;
    if let Some((lat, lon, p)) = strongest_dark_aurora(&data[16..], width, height, [1.0, 0.0, 0.0]) {
        assert!(lat.is_finite() && lon.is_finite() && (0.0..=1.0).contains(&p));
    }
});

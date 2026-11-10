#![no_main]
use earth_native_fuzz::ephemeris::Ephemeris;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(eph) = Ephemeris::parse(data) {
        // Lookups must not panic for any body id or epoch the file yields.
        let naif = data.first().map_or(0, |b| i32::from(*b) * 10);
        let _ = eph.fix(naif, 2_460_000.5);
        let _ = eph.len();
    }
});

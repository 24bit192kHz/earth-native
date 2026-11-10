#![no_main]
use earth_native_fuzz::pck_entries;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = pck_entries(&text);
});

#![no_main]
use earth_native_fuzz::ipc::Request;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(request) = Request::parse(text) {
            assert_eq!(Request::parse(&request.encode()), Ok(request));
        }
    }
});

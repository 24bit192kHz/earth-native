#![no_main]
use earth_native_fuzz::earthvt::{EarthVt, TileKey};
use libfuzzer_sys::fuzz_target;

fn exercise(bytes: &[u8]) {
    let Ok(container) = EarthVt::parse(bytes) else { return };
    assert_eq!(container.header().file_bytes, bytes.len() as u64);
    let _ = container.payload_region();
    assert!(container.index_entry(container.header().index_count).is_none());
    for entry in container.entries() {
        let tile = container.tile(entry.key).expect("validated key must resolve");
        assert_eq!(tile.payload.len() as u64, entry.payload_bytes);
        assert_eq!(container.tile_entry(entry.key), Some(entry));
        let _ = container.parent_key(entry.key);
    }
    let _ = container.tile(TileKey::new(u16::MAX, u16::MAX, u32::MAX, u32::MAX));
}

fuzz_target!(|data: &[u8]| {
    exercise(data);
    // Size mutations otherwise stall at the exact file-length check. Also
    // exercise a size-correct variant, leaving every other validation intact.
    if data.len() >= 96 {
        let mut repaired = data.to_vec();
        repaired[56..64].copy_from_slice(&(data.len() as u64).to_le_bytes());
        exercise(&repaired);
    }
});

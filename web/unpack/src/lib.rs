//! Unpacks zstd frames in a worker of the page.

/// Room for `length` bytes; `drop_room` gives it back.
#[no_mangle]
pub extern "C" fn room(length: usize) -> *mut u8 {
    Box::into_raw(vec![0_u8; length].into_boxed_slice()).cast()
}

/// # Safety
/// `at` is a `room` of that length, not used again.
#[no_mangle]
pub unsafe extern "C" fn drop_room(at: *mut u8, length: usize) {
    // SAFETY: as above.
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(at, length)) });
}

/// Unpacks into a room of the size the bytes have unpacked; returns how many
/// there were, 0 if they are damaged.
///
/// # Safety
/// Both are rooms of these lengths.
#[no_mangle]
pub unsafe extern "C" fn unpack(from: *const u8, packed: usize, to: *mut u8, length: usize) -> usize {
    // SAFETY: as above.
    let (from, to) = unsafe { (std::slice::from_raw_parts(from, packed), std::slice::from_raw_parts_mut(to, length)) };
    zstd::bulk::decompress_to_buffer(from, to).unwrap_or(0)
}

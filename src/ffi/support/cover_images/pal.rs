use std::{panic::catch_unwind, ptr, slice};

use super::{ImageSink, MAX_BYTES, emit};

type Resolve = unsafe extern "C" fn(*const u8, usize, *mut *const u8) -> usize;

/// # Safety
/// See `art3m1s_cover_v1.h` for the input, resolver and callback lifetimes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn art3m1s_cover_decode_sena_v1(
    data: *const u8,
    len: usize,
    resolve: Option<Resolve>,
    sink: Option<ImageSink>,
) -> i32 {
    let Some(sink) = sink else { return 0 };
    if data.is_null() || len == 0 || len > MAX_BYTES / 2 {
        return 0;
    }
    let Some((width, height, pixels)) =
        catch_unwind(|| decode(unsafe { slice::from_raw_parts(data, len) }, resolve))
            .ok()
            .flatten()
    else {
        return 0;
    };
    emit(sink, width, height, &pixels)
}

pub(super) fn decode(input: &[u8], resolve: Option<Resolve>) -> Option<(u32, u32, Vec<u8>)> {
    art3m1s_sena::cover::decode(input, MAX_BYTES, |name| {
        let mut base = ptr::null();
        let size = unsafe { resolve?(name.as_ptr(), name.len(), &mut base) };
        if base.is_null() || size == 0 || size > MAX_BYTES / 2 {
            return None;
        }
        // The resolver keeps the returned bytes readable until decoding returns.
        Some(unsafe { slice::from_raw_parts(base, size) })
    })
}

use std::{io::Error, panic::catch_unwind, ptr, slice};

use super::{ImageSink, MAX_BYTES, emit, rgba_len};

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
    let mut remaining = MAX_BYTES.checked_sub(budget(input)?)?;
    let mut depth = 0;
    let image = pal_vm::image::decode_image_with_resolver(input, &mut |name| {
        let error = || Error::other("PAL cover base unavailable");
        let resolve = resolve.ok_or_else(error)?;
        depth += 1;
        if depth > 8 {
            return Err(error().into());
        }
        let mut base = ptr::null();
        let size = unsafe { resolve(name.as_ptr(), name.len(), &mut base) };
        if base.is_null() || size == 0 || size > MAX_BYTES / 2 {
            return Err(error().into());
        }
        let bytes = unsafe { slice::from_raw_parts(base, size) };
        let cost = budget(bytes).ok_or_else(error)?;
        remaining = remaining.checked_sub(cost).ok_or_else(error)?;
        Ok(bytes.to_vec())
    })
    .ok()?;
    let len = rgba_len(image.width, image.height)?;
    (image.rgba.len() == len).then_some((image.width, image.height, image.rgba))
}

fn short(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u16::from_le_bytes(bytes.get(offset..offset + 2)?.try_into().ok()?).into())
}

fn word(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn budget(bytes: &[u8]) -> Option<usize> {
    let (width, height, unpacked) = if bytes.starts_with(b"PGD3") {
        (short(bytes, 8)?, short(bytes, 10)?, word(bytes, 0x30)?)
    } else if bytes.starts_with(b"GE ") {
        let unpacked = word(bytes, 0x20)?;
        let (width, height) = if short(bytes, 0x1c)? == 3 {
            if unpacked < 8 {
                return None;
            }
            let header = ge_prefix(bytes.get(0x28..)?)?;
            (short(&header, 4)?, short(&header, 6)?)
        } else {
            (word(bytes, 0xc)?, word(bytes, 0x10)?)
        };
        (width, height, unpacked)
    } else {
        (short(bytes, 12)?, short(bytes, 14)?, 0)
    };
    let rgba = rgba_len(width, height)?;
    ((unpacked as usize) <= MAX_BYTES).then(|| rgba.max(unpacked as usize))
}

// GE method 3 stores its real dimensions in the compressed stream.
fn ge_prefix(mut input: &[u8]) -> Option<[u8; 8]> {
    let mut output = [0; 8];
    let mut written = 0;
    while written < output.len() {
        let (&flags, rest) = input.split_first()?;
        input = rest;
        for bit in 0..8 {
            if flags & (1 << bit) == 0 {
                let (&count, rest) = input.split_first()?;
                let n = usize::from(count).min(output.len() - written);
                output[written..written + n].copy_from_slice(rest.get(..n)?);
                written += n;
                input = rest.get(n..)?;
            } else {
                let raw = short(input, 0)? as usize;
                input = input.get(2..)?;
                let mut count = raw & 7;
                if raw & 8 == 0 {
                    let (&low, rest) = input.split_first()?;
                    input = rest;
                    count = (count << 8) | usize::from(low);
                }
                let distance = raw >> 4;
                if distance == 0 || distance > written {
                    return None;
                }
                for _ in 0..(count + 4).min(output.len() - written) {
                    output[written] = output[written - distance];
                    written += 1;
                }
            }
            if written == output.len() {
                break;
            }
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pgd3_resolves_base_and_applies_delta() {
        const BASE: [u8; 22] = [
            0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 32, 40, 10, 20, 30, 255,
        ];
        unsafe extern "C" fn resolve(name: *const u8, len: usize, out: *mut *const u8) -> usize {
            if unsafe { slice::from_raw_parts(name, len) } != b"BASE" {
                return 0;
            }
            unsafe { out.write(BASE.as_ptr()) };
            BASE.len()
        }
        let mut delta = vec![0; 0x38];
        delta[..4].copy_from_slice(b"PGD3");
        delta[8..14].copy_from_slice(&[1, 0, 1, 0, 32, 0]);
        delta[0xe..0x12].copy_from_slice(b"BASE");
        delta[0x30..0x38].copy_from_slice(&[5, 0, 0, 0, 7, 0, 0, 0]);
        delta.extend([0, 5, 0, 0, 0, 0xff, 0]);
        assert!(decode(&delta, None).is_none());
        assert_eq!(
            decode(&delta, Some(resolve)),
            Some((1, 1, vec![225, 20, 10, 255]))
        );
    }
}

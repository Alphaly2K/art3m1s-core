use std::io::Error;

/// Decode a PAL cover and any delta bases supplied by the Host, under a shared byte limit.
pub fn decode<'a>(
    input: &[u8],
    max_bytes: usize,
    mut resolve: impl FnMut(&str) -> Option<&'a [u8]>,
) -> Option<(u32, u32, Vec<u8>)> {
    if input.is_empty() || input.len() > max_bytes / 2 {
        return None;
    }
    let mut remaining = max_bytes.checked_sub(budget(input, max_bytes)?)?;
    let mut depth = 0;
    let image = pal_vm::image::decode_image_with_resolver(input, &mut |name| {
        let error = || Error::other("PAL cover base unavailable");
        depth += 1;
        if depth > 8 {
            return Err(error().into());
        }
        let bytes = resolve(name)
            .filter(|bytes| !bytes.is_empty() && bytes.len() <= max_bytes / 2)
            .ok_or_else(error)?;
        let cost = budget(bytes, max_bytes).ok_or_else(error)?;
        remaining = remaining.checked_sub(cost).ok_or_else(error)?;
        Ok(bytes.to_vec())
    })
    .ok()?;
    let len = rgba_len(image.width, image.height, max_bytes)?;
    (image.rgba.len() == len).then_some((image.width, image.height, image.rgba))
}

fn rgba_len(width: u32, height: u32, max_bytes: usize) -> Option<usize> {
    let len = art3m1s_render::Extent2D::new(width, height).rgba8_len()?;
    (len != 0 && len <= max_bytes).then_some(len)
}

fn short(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u16::from_le_bytes(bytes.get(offset..offset + 2)?.try_into().ok()?).into())
}

fn word(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn budget(bytes: &[u8], max_bytes: usize) -> Option<usize> {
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
    let rgba = rgba_len(width, height, max_bytes)?;
    ((unpacked as usize) <= max_bytes).then(|| rgba.max(unpacked as usize))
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
        let limit = 64 * 1024 * 1024;
        let mut delta = vec![0; 0x38];
        delta[..4].copy_from_slice(b"PGD3");
        delta[8..14].copy_from_slice(&[1, 0, 1, 0, 32, 0]);
        delta[0xe..0x12].copy_from_slice(b"BASE");
        delta[0x30..0x38].copy_from_slice(&[5, 0, 0, 0, 7, 0, 0, 0]);
        delta.extend([0, 5, 0, 0, 0, 0xff, 0]);
        assert!(decode(&delta, limit, |_| None).is_none());
        assert_eq!(
            decode(&delta, limit, |name| (name == "BASE").then_some(&BASE[..])),
            Some((1, 1, vec![225, 20, 10, 255]))
        );
    }
}

use std::io::Cursor;

use libtlg_rs::{TlgColorType, load_tlg};

use super::rgba_len;

pub(super) fn decode(input: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    // The wrapper can carry arbitrary metadata. Preview only the embedded image.
    let raw = if input.starts_with(b"TLG0.0\0sds\x1a") {
        let len = word(input, 11)? as usize;
        input.get(15..15usize.checked_add(len)?)?
    } else {
        input
    };
    match raw.get(..11)? {
        b"TLG5.0\0raw\x1a" => {
            let width = word(raw, 12)?;
            let height = word(raw, 16)?;
            let block_height = word(raw, 20)?;
            rgba_len(width, height)?;
            // Restrict the decoder's scratch space without requiring full-size final blocks.
            rgba_len(width, block_height)?;
        }
        b"TLG6.0\0raw\x1a" => {
            rgba_len(word(raw, 15)?, word(raw, 19)?)?;
            let bit_pool = (word(raw, 23)? as usize).div_ceil(8);
            let filter_size = word(raw, 27)? as usize;
            if bit_pool > raw.len() || filter_size > raw.len() - 31 {
                return None;
            }
        }
        _ => return None,
    }
    let mut image = load_tlg(Cursor::new(raw)).ok()?;
    let len = rgba_len(image.width, image.height)?;
    let pixels = match image.color {
        TlgColorType::Bgra32 => {
            for pixel in image.data.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            image.data
        }
        TlgColorType::Bgr24 => {
            let mut output = Vec::with_capacity(len);
            for pixel in image.data.chunks_exact(3) {
                output.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
            output
        }
        TlgColorType::Grayscale8 => {
            let mut output = Vec::with_capacity(len);
            for gray in image.data {
                output.extend_from_slice(&[gray, gray, gray, 255]);
            }
            output
        }
    };
    (pixels.len() == len).then_some((image.width, image.height, pixels))
}

fn word(input: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(input.get(at..at + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tlg6_decodes_a_single_opaque_pixel() {
        let mut raw = b"TLG6.0\0raw\x1a\x03\0\0\0".to_vec();
        for value in [1u32, 1, 2, 2] {
            raw.extend(value.to_le_bytes());
        }
        raw.extend([0, 0]);
        for _ in 0..3 {
            raw.extend(2u32.to_le_bytes());
            raw.push(2);
        }
        assert_eq!(decode(&raw), Some((1, 1, vec![0, 0, 0, 255])));
    }

    #[test]
    fn wrapped_tlg5_decodes_as_straight_rgba() {
        let mut raw = b"TLG5.0\0raw\x1a\x04".to_vec();
        for value in [1u32, 1, 4, 24] {
            raw.extend(value.to_le_bytes());
        }
        for channel in [20, 100, 40, 128] {
            raw.extend([1, 1, 0, 0, 0, channel]);
        }
        let mut wrapped = b"TLG0.0\0sds\x1a".to_vec();
        wrapped.extend((raw.len() as u32).to_le_bytes());
        wrapped.extend(raw);
        assert_eq!(decode(&wrapped), Some((1, 1, vec![140, 100, 120, 128])));
        wrapped[15 + 20..15 + 24].copy_from_slice(&0u32.to_le_bytes());
        assert!(decode(&wrapped).is_none());
    }
}

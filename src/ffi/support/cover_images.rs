use std::{io::Cursor, panic::catch_unwind, slice};

#[cfg(feature = "sena-engine")]
mod pal;
mod tlg;

type ImageSink = unsafe extern "C" fn(*const u8, usize, u32, u32);
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Decodes an engine image without creating a game session. `sink` receives
/// borrowed RGBA8 rows, or a standard encoded image if width and height are zero.
///
/// # Safety
/// `data` must point to `len` readable bytes. `sink` must copy any data it retains.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn art3m1s_cover_decode_v1(
    engine: u32,
    data: *const u8,
    len: usize,
    sink: Option<ImageSink>,
) -> i32 {
    let Some(sink) = sink else { return 0 };
    if data.is_null() || len == 0 || len > MAX_BYTES / 2 {
        return 0;
    }
    let Some((width, height, pixels)) = catch_unwind(|| {
        let input = unsafe { slice::from_raw_parts(data, len) };
        match engine {
            #[cfg(feature = "rfvp-engine")]
            1 => art3m1s_rfvp::decode_cover_texture(input),
            #[cfg(feature = "siglus-engine")]
            2 => siglus(input),
            #[cfg(feature = "sena-engine")]
            3 => pal::decode(input, None),
            4 => tlg::decode(input),
            5 => decode_tga(input),
            _ => None,
        }
    })
    .ok()
    .flatten() else {
        return 0;
    };
    emit(sink, width, height, &pixels)
}

fn emit(sink: ImageSink, width: u32, height: u32, pixels: &[u8]) -> i32 {
    if pixels.is_empty() || pixels.len() > MAX_BYTES {
        return 0;
    }
    unsafe { sink(pixels.as_ptr(), pixels.len(), width, height) };
    1
}

fn rgba_len(width: u32, height: u32) -> Option<usize> {
    let len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    (len != 0 && len <= MAX_BYTES).then_some(len)
}

fn decode_tga(input: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut reader = image::ImageReader::with_format(Cursor::new(input), image::ImageFormat::Tga);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(MAX_BYTES as u64);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    rgba_len(image.width(), image.height())?;
    Some((image.width(), image.height(), image.into_rgba8().into_raw()))
}

#[cfg(feature = "siglus-engine")]
fn siglus(input: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use art3m1s_siglus::siglus_scene_vm::formats::g00::{G00, G00Type, decode_type3_jpeg_payload};

    let kind = *input.first()?;
    let short = |offset| {
        input
            .get(offset..offset + 2)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u16::from_le_bytes)
    };
    if usize::from(short(1)?).checked_mul(usize::from(short(3)?))? > MAX_BYTES / 4 {
        return None;
    }
    if kind <= 2 {
        let payload = if kind == 2 {
            let cut_count = u32::from_le_bytes(input.get(5..9)?.try_into().ok()?) as usize;
            9usize.checked_add(cut_count.checked_mul(24)?)?
        } else {
            5
        };
        let len = art3m1s_siglus::siglus_scene_vm::formats::lzss::lzss_decompressed_size(
            input.get(payload..)?,
        )
        .ok()?;
        if len > MAX_BYTES {
            return None;
        }
    }
    let image = G00::parse(input).ok()?;
    let cut = image.cuts.first()?;
    if image.ty == G00Type::Type3 {
        let bytes = cut.chips.first()?.jpeg_bytes()?;
        let jpeg = decode_type3_jpeg_payload(bytes);
        return Some((0, 0, jpeg));
    }
    let width = cut.width as usize;
    let height = cut.height as usize;
    let length = width.checked_mul(height)?.checked_mul(4)?;
    if length == 0 || length > MAX_BYTES {
        return None;
    }
    let mut pixels = vec![0; length];
    for chip in &cut.chips {
        let x = chip.x as usize;
        let y = chip.y as usize;
        if x >= width || y >= height {
            continue;
        }
        let pitch = chip.width as usize * 4;
        if pitch.checked_mul(chip.height as usize)? > MAX_BYTES {
            return None;
        }
        let bytes = chip.decode_rgba().ok()?;
        let row_bytes = pitch.min((width - x) * 4);
        for row in 0..(height - y).min(chip.height as usize) {
            let at = ((y + row) * width + x) * 4;
            pixels[at..at + row_bytes]
                .copy_from_slice(bytes.get(row * pitch..row * pitch + row_bytes)?);
        }
    }
    Some((cut.width, cut.height, pixels))
}

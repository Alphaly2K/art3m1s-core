// SPDX-License-Identifier: MPL-2.0

use std::ptr::{self, NonNull};

use fontdue::Metrics;
use objc2_core_foundation::{CFArray, CFRetained, CFString, CFType, CGPoint, CGRect, Type};

const ALPHA_ONLY: u32 = 7;
const HORIZONTAL: u32 = 1;

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontManagerCopyAvailableFontFamilyNames() -> *mut CFArray<CFString>;
    fn CTFontCreateWithName(name: &CFString, size: f64, matrix: *const ()) -> *mut CFType;
    fn CTFontCopyFamilyName(font: &CFType) -> *mut CFString;
    fn CTFontCreateCopyWithAttributes(
        font: &CFType,
        size: f64,
        matrix: *const (),
        attributes: *const (),
    ) -> *mut CFType;
    fn CTFontGetGlyphsForCharacters(
        font: &CFType,
        characters: *const u16,
        glyphs: *mut u16,
        count: isize,
    ) -> bool;
    fn CTFontGetBoundingRectsForGlyphs(
        font: &CFType,
        orientation: u32,
        glyphs: *const u16,
        bounding_rects: *mut CGRect,
        count: isize,
    ) -> CGRect;
    fn CTFontDrawGlyphs(
        font: &CFType,
        glyphs: *const u16,
        positions: *const CGPoint,
        count: usize,
        context: &CFType,
    );
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGBitmapContextCreate(
        data: *mut u8,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        color_space: *const (),
        bitmap_info: u32,
    ) -> *mut CFType;
}

pub(super) fn families() -> Vec<String> {
    let Some(names) = (unsafe { owned(CTFontManagerCopyAvailableFontFamilyNames()) }) else {
        return Vec::new();
    };
    let mut families: Vec<_> = names.iter().map(|name| name.to_string()).collect();
    families.sort_unstable();
    families.dedup();
    families
}

pub(super) struct SystemFont(CFRetained<CFType>);

impl SystemFont {
    pub(super) fn load(family: &str) -> Option<Self> {
        let name = CFString::from_str(family);
        let font = unsafe { owned(CTFontCreateWithName(&name, 12.0, ptr::null()))? };
        let resolved = unsafe { owned(CTFontCopyFamilyName(&font))? }.to_string();
        // CoreText substitutes its default face when the requested family is absent.
        resolved.eq_ignore_ascii_case(family).then_some(Self(font))
    }

    pub(super) fn rasterize(&self, character: char, size: f32) -> Option<(Metrics, Vec<u8>)> {
        let mut utf16 = [0; 2];
        let input = character.encode_utf16(&mut utf16);
        let mut glyphs = [0; 2];
        unsafe {
            CTFontGetGlyphsForCharacters(
                &self.0,
                input.as_ptr(),
                glyphs.as_mut_ptr(),
                input.len() as isize,
            );
        }
        let glyph = glyphs[0];
        if glyph == 0 {
            return None;
        }
        let font = unsafe {
            owned(CTFontCreateCopyWithAttributes(
                &self.0,
                f64::from(size),
                ptr::null(),
                ptr::null(),
            ))?
        };
        let bounds = unsafe {
            CTFontGetBoundingRectsForGlyphs(&font, HORIZONTAL, &glyph, ptr::null_mut(), 1)
        };
        if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
            return Some((Metrics::default(), Vec::new()));
        }
        let left = bounds.origin.x.floor();
        let bottom = bounds.origin.y.floor();
        let width = ((bounds.origin.x + bounds.size.width).ceil() - left) as usize;
        let height = ((bounds.origin.y + bounds.size.height).ceil() - bottom) as usize;
        if width == 0 || height == 0 || width > 1024 || height > 1024 {
            return None;
        }
        let mut coverage = vec![0; width * height];
        // The context writes into coverage and is released before the buffer is returned.
        unsafe {
            let context = owned(CGBitmapContextCreate(
                coverage.as_mut_ptr(),
                width,
                height,
                8,
                width,
                ptr::null(),
                ALPHA_ONLY,
            ))?;
            let position = CGPoint {
                x: -left,
                y: -bottom,
            };
            CTFontDrawGlyphs(&font, &glyph, &position, 1, &context);
        }
        let metrics = Metrics {
            xmin: left as i32,
            ymin: bottom as i32,
            width,
            height,
            ..Metrics::default()
        };
        Some((metrics, coverage))
    }
}

// The caller passes the result of a CoreText or CoreGraphics Create or Copy function.
unsafe fn owned<T: Type>(ptr: *mut T) -> Option<CFRetained<T>> {
    NonNull::new(ptr).map(|ptr| unsafe { CFRetained::from_raw(ptr) })
}

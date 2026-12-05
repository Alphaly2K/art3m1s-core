// SPDX-License-Identifier: MPL-2.0

mod system_fonts;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::convert::Infallible;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use art3m1s_render::host::{FramePixels, FrameTexture};
use art3m1s_render::{Extent2D, TextureId};
use art3m1s_rnscripter::{FrameAssets, GlyphTexture, ImageSource};
use fontdue::{Font, FontSettings, Metrics};
use rnscripter::host_io;
use rnscripter::{
    Background, DialogueGlyph, ImageSpec, ImageTransparency, Sprite, TextDirection, TextImageSpec,
    TextWindow, decode_image,
};

use crate::translation::Translation;
use system_fonts::SystemFont;

const SYSTEM_FONT_PATHS: [&str; 4] = [
    "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/System/Library/Fonts/Supplemental/Arial.ttf",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
];
static SYSTEM_FONTS: [OnceLock<Option<Arc<Font>>>; SYSTEM_FONT_PATHS.len()] =
    [const { OnceLock::new() }; SYSTEM_FONT_PATHS.len()];

fn system_fonts() -> impl Iterator<Item = &'static Arc<Font>> {
    SYSTEM_FONTS
        .iter()
        .zip(SYSTEM_FONT_PATHS)
        .filter_map(|(cached, path)| {
            cached
                .get_or_init(|| {
                    Font::from_bytes(fs::read(path).ok()?, FontSettings::default())
                        .ok()
                        .map(Arc::new)
                })
                .as_ref()
        })
}

enum ScriptFont {
    File(Font),
    System(SystemFont),
}

impl ScriptFont {
    fn rasterize(&self, character: char, size: f32) -> Option<(Metrics, Vec<u8>)> {
        match self {
            Self::File(font) => (font.lookup_glyph_index(character) != 0)
                .then(|| font.rasterize(character, size)),
            Self::System(font) => font.rasterize(character, size),
        }
    }
}

#[derive(Clone)]
struct Raster {
    id: TextureId,
    extent: Extent2D,
    pixels: Arc<[u8]>,
}

impl Raster {
    fn texture(&self) -> FrameTexture<'static> {
        FrameTexture {
            id: self.id,
            revision: Some(1),
            extent: self.extent,
            pixels: FramePixels::SharedRgba8(Arc::clone(&self.pixels)),
        }
    }
}

#[derive(Hash, PartialEq, Eq)]
struct GlyphKey {
    character: char,
    size: [u16; 2],
    direction: TextDirection,
    bold: bool,
    font: Option<String>,
}

#[derive(Hash, PartialEq, Eq)]
enum ImageKey {
    Raster(String, ImageTransparency, u16),
    Text(TextKey),
}

fn raster_path_key(path: &str) -> String {
    let path = path.replace('\\', "/");
    Path::new(&path)
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect::<PathBuf>()
        .to_string_lossy()
        .to_lowercase()
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct TextKey {
    text: String,
    font: Option<String>,
    size: [u16; 2],
    spacing: [i32; 2],
    grid: [i32; 2],
    colors: Vec<[u8; 3]>,
    bold: bool,
    shadow: bool,
    antialias: bool,
}

impl TextKey {
    fn new(sprite: &Sprite, default_font: Option<&str>) -> Option<Self> {
        let font = sprite
            .text_font
            .as_ref()
            .map(|font| font.name.clone())
            .or_else(|| default_font.map(str::to_owned));
        if let Some(style) = &sprite.multiline_text {
            return Some(Self {
                text: sprite.image.clone(),
                font,
                size: style.font_size,
                spacing: style.spacing,
                grid: style.grid,
                colors: style.colors.clone(),
                bold: style.bold,
                shadow: style.shadow,
                antialias: true,
            });
        }
        let spec = TextImageSpec::parse(&sprite.image).ok()?;
        let typography = sprite.text_font.as_ref().and_then(|font| font.metrics);
        let spacing = match (spec.font_size, typography) {
            (Some(_), Some(style)) => [i32::from(spec.spacing), style.spacing[1]],
            (None, Some(style)) => style.spacing,
            (_, None) => [i32::from(spec.spacing), 0],
        };
        Some(Self {
            text: spec.text.to_owned(),
            font,
            size: sprite.text_font_size.or(spec.font_size).unwrap_or([24; 2]),
            spacing,
            grid: [i32::MAX; 2],
            colors: spec.colors,
            bold: typography.is_some_and(|style| style.bold),
            shadow: typography.is_some_and(|style| style.shadow),
            antialias: spec.antialias,
        })
    }
}

pub(crate) struct Assets {
    files: host_io::Assets,
    translation: Arc<Mutex<Translation>>,
    next_texture: Cell<u64>,
    images: RefCell<HashMap<ImageKey, Option<Raster>>>,
    glyphs: RefCell<HashMap<GlyphKey, Option<(Raster, [i32; 2])>>>,
    fonts: RefCell<HashMap<String, Option<Rc<ScriptFont>>>>,
    player_font: RefCell<Option<SystemFont>>,
    fallback: Arc<Font>,
}

impl Assets {
    pub(crate) fn new(root: &Path, translation: Arc<Mutex<Translation>>) -> Result<Self, String> {
        let files = host_io::Assets::open(root).map_err(|error| error.to_string())?;
        let fallback = files
            .read("default.ttf")
            .ok()
            .and_then(|bytes| Font::from_bytes(bytes, FontSettings::default()).ok())
            .map(Arc::new)
            .or_else(|| system_fonts().next().cloned())
            .ok_or("no usable RNScripter font")?;
        Ok(Self {
            files,
            translation,
            next_texture: Cell::new(1),
            images: RefCell::default(),
            glyphs: RefCell::default(),
            fonts: RefCell::default(),
            player_font: RefCell::default(),
            fallback,
        })
    }

    pub(crate) fn set_archives(&self, directory: &str, paths: &[String]) -> Result<bool, String> {
        let changed = self
            .files
            .sync_archives(directory, paths)
            .map_err(|error| error.to_string())?;
        if changed {
            self.images.borrow_mut().clear();
            self.fonts.borrow_mut().clear();
            self.glyphs.borrow_mut().clear();
        }
        Ok(changed)
    }

    pub(crate) fn system_font_families(&self) -> Vec<String> {
        system_fonts::families()
    }

    pub(crate) fn set_player_font(&self, family: Option<&str>) -> Result<(), String> {
        let font = family
            .map(|name| {
                SystemFont::load(name).ok_or_else(|| format!("Could not open font {name:?}"))
            })
            .transpose()?;
        *self.player_font.borrow_mut() = font;
        self.glyphs.borrow_mut().clear();
        self.images
            .borrow_mut()
            .retain(|key, _| matches!(key, ImageKey::Raster(..)));
        Ok(())
    }

    pub(crate) fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        self.files
            .read(path)
            .map(|bytes| bytes.into_owned())
            .map_err(|error| error.to_string())
    }

    pub(crate) fn complete_io(
        &self,
        request: host_io::AssetRequest,
        vm: &mut rnscripter::Vm<'_>,
    ) -> Result<Option<rnscripter::Input>, String> {
        match request {
            host_io::AssetRequest::Exists(path) => Ok(Some(rnscripter::Input::FileExists(
                self.files
                    .complete(host_io::AssetRequest::Exists(path), vm)
                    .ok()
                    .flatten()
                    == Some(rnscripter::Input::FileExists(true)),
            ))),
            request => self
                .files
                .complete(request, vm)
                .map_err(|error| error.to_string()),
        }
    }

    pub(crate) fn save_screenshot(
        &self,
        screenshot: &host_io::Screenshot,
        path: &str,
    ) -> Result<(), String> {
        screenshot
            .save(&self.files, path)
            .map_err(|error| error.to_string())?;
        let name = raster_path_key(path);
        self.images
            .borrow_mut()
            .retain(|key, _| !matches!(key, ImageKey::Raster(path, ..) if path == &name));
        Ok(())
    }

    fn raster(&self, width: u32, height: u32, pixels: Vec<u8>) -> Raster {
        let id = self.next_texture.get();
        self.next_texture.set(id + 1);
        Raster {
            id: TextureId(id),
            extent: Extent2D::new(width, height),
            pixels: pixels.into(),
        }
    }

    fn decode(&self, spec: ImageSpec<'_>) -> Option<Raster> {
        let bytes = self.files.read(spec.path).ok()?;
        let rgba = decode_image(&bytes, spec).ok()?;
        Some(self.raster(rgba.width(), rgba.height(), rgba.into_raw()))
    }

    fn script_font(&self, name: &str) -> Option<Rc<ScriptFont>> {
        let mut fonts = self.fonts.borrow_mut();
        fonts
            .entry(name.to_owned())
            .or_insert_with(|| {
                let load = |path: &str| {
                    Font::from_bytes(self.files.read(path).ok()?, FontSettings::default()).ok()
                };
                load(name)
                    .or_else(|| {
                        if Path::new(name).extension().is_some() {
                            return None;
                        }
                        ["ttf", "otf", "ttc"]
                            .into_iter()
                            .find_map(|extension| load(&format!("{name}.{extension}")))
                    })
                    .map(ScriptFont::File)
                    .or_else(|| SystemFont::load(name).map(ScriptFont::System))
                    .map(Rc::new)
            })
            .clone()
    }

    fn raster_glyph(&self, key: &GlyphKey) -> Option<(Raster, [i32; 2])> {
        let [font_width, font_height] = key.size.map(i32::from);
        let size = font_height as f32;
        let script_font = key.font.as_deref().and_then(|name| self.script_font(name));
        let selected = match script_font.as_deref() {
            Some(font) => font.rasterize(key.character, size),
            None => self
                .player_font
                .borrow()
                .as_ref()
                .and_then(|font| font.rasterize(key.character, size)),
        };
        let (metrics, mask) = selected.unwrap_or_else(|| {
            let mut font = &self.fallback;
            if font.lookup_glyph_index(key.character) == 0
                && let Some(system) =
                    system_fonts().find(|font| font.lookup_glyph_index(key.character) != 0)
            {
                font = system;
            }
            font.rasterize(key.character, size)
        });
        if metrics.width == 0 || metrics.height == 0 {
            return None;
        }
        let scale = font_width as f32 / font_height as f32;
        let width = (metrics.width as f32 * scale).round().clamp(1., 1024.) as usize;
        let height = metrics.height.min(1024);
        let mut offset = [
            (metrics.xmin as f32 * scale).floor() as i32,
            font_height - metrics.ymin - height as i32,
        ];
        let rotate = key.direction == TextDirection::Vertical
            && (key.character.is_ascii()
                || "ー―‐〜～…‥()（）［］〔〕「」『』【】〈〉《》".contains(key.character));
        if rotate {
            offset = [
                (font_width - height as i32) / 2,
                (font_height - width as i32) / 2,
            ];
        } else if key.direction == TextDirection::Vertical && "、。，．".contains(key.character)
        {
            offset = [
                font_width.saturating_sub(width as i32 + font_width / 8),
                font_height / 8,
            ];
        }
        let (output_width, output_height) = if rotate {
            (height, width)
        } else {
            (width, height)
        };
        let stride = output_width + usize::from(key.bold);
        let mut pixels = vec![255; stride * output_height * 4];
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 0;
        }
        for row in 0..height {
            for col in 0..width {
                let alpha = mask[row * metrics.width + col * metrics.width / width];
                let (x, y) = if rotate {
                    (height - row - 1, col)
                } else {
                    (col, row)
                };
                let index = (y * stride + x) * 4 + 3;
                pixels[index] = pixels[index].max(alpha);
                if key.bold {
                    pixels[index + 4] = pixels[index + 4].max(alpha);
                }
            }
        }
        Some((
            self.raster(stride as u32, output_height as u32, pixels),
            offset,
        ))
    }

    fn raster_text(&self, key: &TextKey) -> Option<Raster> {
        if key.text.len() > 32 * 1024 || key.colors.is_empty() {
            return None;
        }
        let size = key.size.map(|size| size.clamp(1, 256));
        let window = TextWindow {
            origin: [0; 2],
            grid: key.grid,
            font_size: size.map(i32::from),
            spacing: key.spacing,
            char_delay_ms: 0,
            bold: key.bold,
            shadow: key.shadow,
            surface: Background::Color([255; 3]),
            bounds: [0; 4],
            bounds_image: None,
        };
        let mut glyphs = Vec::new();
        let mut start = [0; 2];
        let mut end = [1; 2];
        let layout = window.position_text(
            &key.text,
            [0; 2],
            TextDirection::Horizontal,
            |character, origin| {
                let glyph = DialogueGlyph {
                    character,
                    origin,
                    size: window.font_size,
                    advance: 0,
                    font: key.font.as_deref(),
                    color: [255; 3],
                    link: None,
                };
                if let Some((raster, offset)) =
                    self.cached_glyph(glyph, TextDirection::Horizontal, key.bold)
                {
                    let position: [i32; 2] =
                        std::array::from_fn(|axis| origin[axis].saturating_add(offset[axis]));
                    let dimensions = [raster.extent.width, raster.extent.height];
                    for axis in 0..2 {
                        start[axis] = start[axis].min(position[axis]);
                        let shadow_offset = if key.shadow { [1, 2][axis] } else { 0 };
                        end[axis] = end[axis].max(
                            position[axis].saturating_add(dimensions[axis] as i32 + shadow_offset),
                        );
                    }
                    glyphs.push((raster, position));
                }
                Ok::<_, Infallible>(())
            },
        );
        match layout {
            Ok(_) => {}
            Err(error) => match error {},
        }
        let [width, height] = [0, 1].map(|axis| end[axis].saturating_sub(start[axis]) as usize);
        let sheet_width = width.checked_mul(key.colors.len())?;
        if sheet_width > 4096 || height > 4096 {
            return None;
        }
        let mut pixels = vec![0; sheet_width * height * 4];
        for (cell, &color) in key.colors.iter().enumerate() {
            let x_offset = cell * width;
            for (raster, position) in &glyphs {
                let left = (position[0] - start[0]) as usize + x_offset;
                let top = (position[1] - start[1]) as usize;
                let stride = raster.extent.width as usize;
                for (index, pixel) in raster.pixels.chunks_exact(4).enumerate() {
                    let alpha = if key.antialias {
                        pixel[3]
                    } else {
                        u8::from(pixel[3] >= 128) * 255
                    };
                    if alpha == 0 {
                        continue;
                    }
                    let x = left + index % stride;
                    let y = top + index / stride;
                    if key.shadow {
                        let shadow = ((y + 2) * sheet_width + x + 1) * 4;
                        if pixels[shadow + 3] == 0 {
                            pixels[shadow + 3] = alpha;
                        }
                    }
                    let base = (y * sheet_width + x) * 4;
                    pixels[base..base + 3].copy_from_slice(&color);
                    pixels[base + 3] = pixels[base + 3].max(alpha);
                }
            }
        }
        Some(self.raster(sheet_width as u32, height as u32, pixels))
    }

    fn cached_glyph(
        &self,
        glyph: DialogueGlyph<'_>,
        direction: TextDirection,
        bold: bool,
    ) -> Option<(Raster, [i32; 2])> {
        let key = GlyphKey {
            character: glyph.character,
            size: glyph.size.map(|size| size.clamp(1, 256) as u16),
            direction,
            bold,
            font: glyph.font.map(str::to_owned),
        };
        let mut glyphs = self.glyphs.borrow_mut();
        if glyphs.len() >= 1024 && !glyphs.contains_key(&key) {
            glyphs.clear();
        }
        glyphs
            .entry(key)
            .or_insert_with_key(|key| self.raster_glyph(key))
            .clone()
    }

    pub(crate) fn text_image(
        &self,
        sprite: &Sprite,
        default_font: Option<&str>,
        translate_text: bool,
    ) -> Option<FrameTexture<'_>> {
        let key = TextKey::new(sprite, default_font)?;
        if translate_text {
            let replacement = self.translation.lock().ok()?.lookup(&key.text);
            if let Some(text) = replacement.filter(|text| *text != key.text) {
                let translated = TextKey {
                    text,
                    ..key.clone()
                };
                if let Some(texture) = self.cached_text(translated) {
                    return Some(texture);
                }
            }
        }
        self.cached_text(key)
    }

    fn get_image(&self, source: ImageSource<'_>, translate_text: bool) -> Option<FrameTexture<'_>> {
        match source {
            ImageSource::Raster(spec) => {
                let key = ImageKey::Raster(raster_path_key(spec.path), spec.transparency, spec.cells);
                self.cached_image(key, |_| self.decode(spec))
            }
            ImageSource::Text(sprite) => self.text_image(sprite, None, translate_text),
        }
    }

    fn cached_text(&self, key: TextKey) -> Option<FrameTexture<'static>> {
        self.cached_image(ImageKey::Text(key), |key| {
            let ImageKey::Text(key) = key else {
                unreachable!()
            };
            self.raster_text(key)
        })
    }

    fn cached_image(
        &self,
        key: ImageKey,
        load: impl FnOnce(&ImageKey) -> Option<Raster>,
    ) -> Option<FrameTexture<'static>> {
        let mut images = self.images.borrow_mut();
        if let Some(raster) = images.get(&key) {
            return raster.as_ref().map(Raster::texture);
        }
        let raster = load(&key);
        let cached_bytes: usize = images
            .values()
            .filter_map(Option::as_ref)
            .map(|raster| raster.pixels.len())
            .sum();
        if images.len() >= 128
            || cached_bytes + raster.as_ref().map_or(0, |raster| raster.pixels.len())
                > 96 * 1024 * 1024
        {
            images.clear();
        }
        let texture = raster.as_ref().map(Raster::texture);
        images.insert(key, raster);
        texture
    }
}

impl FrameAssets for Assets {
    fn image(&self, source: ImageSource<'_>) -> Option<FrameTexture<'_>> {
        self.get_image(source, true)
    }

    fn dialogue_font<'a>(&self, script_font: Option<&'a str>) -> Option<&'a str> {
        if self.player_font.borrow().is_some() {
            None
        } else {
            script_font
        }
    }

    fn text_sprite(
        &self,
        sprite: &Sprite,
        default_font: Option<&str>,
    ) -> Option<FrameTexture<'_>> {
        self.text_image(sprite, default_font, true)
    }

    fn glyph(
        &self,
        glyph: DialogueGlyph<'_>,
        direction: TextDirection,
        bold: bool,
    ) -> Option<GlyphTexture<'_>> {
        let (raster, offset) = self.cached_glyph(glyph, direction, bold)?;
        Some(GlyphTexture {
            texture: raster.texture(),
            offset,
        })
    }
}

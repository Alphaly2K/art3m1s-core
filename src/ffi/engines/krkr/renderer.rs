//! Same-thread KRKR window-texture adapter for `art3m1s-render`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use art3m1s_krkr::protocol::{
    ART3M1S_KRKR_STATUS_ENGINE, ART3M1S_KRKR_STATUS_INVALID_ARGUMENT, ART3M1S_KRKR_STATUS_OK,
};
use art3m1s_krkr::render_host::Art3m1sKrkrRenderHostV1;
use art3m1s_render::host::{DrawPass, FramePixels, FrameTexture, FrameTextures, SceneFrame};
use art3m1s_render::{
    BlendMode, ClipRect, ColorFilter, DrawCommand, DrawList, Extent2D, FrameTarget, GpuBackend,
    NativeSurface, TextureId, TextureInfo,
};
use glam::{Affine2, Vec2};

struct WindowTexture {
    info: TextureInfo,
    pixels: Vec<u8>,
    revision: u64,
}

struct FrameRecorder {
    textures: HashMap<u64, WindowTexture>,
    next_texture: u64,
    draw_list: DrawList,
    extent: Extent2D,
    in_progress: bool,
}

pub(super) struct KrkrRenderer {
    backend: Box<dyn GpuBackend>,
    recorder: FrameRecorder,
    extent: Extent2D,
    generation: u64,
    surface_attached: bool,
    frame_textures: FrameTextures,
}

// The public KRKR handle table serializes access, while callbacks additionally
// take this renderer's mutex. The backend never escapes either boundary.
unsafe impl Send for KrkrRenderer {}

impl KrkrRenderer {
    pub(super) fn new(backend: Box<dyn GpuBackend>, width: u32, height: u32) -> Self {
        Self {
            backend,
            recorder: FrameRecorder {
                textures: HashMap::new(),
                next_texture: 1,
                draw_list: DrawList::new(),
                extent: Extent2D::new(width, height),
                in_progress: false,
            },
            extent: Extent2D::new(width, height),
            generation: 0,
            surface_attached: false,
            frame_textures: FrameTextures::default(),
        }
    }

    pub(super) fn host_v1(renderer: &Arc<Mutex<Self>>) -> Art3m1sKrkrRenderHostV1 {
        let mut host =
            Art3m1sKrkrRenderHostV1::new(Arc::as_ptr(renderer).cast_mut().cast::<c_void>());
        host.begin_frame = Some(begin_frame);
        host.create_texture = Some(create_texture);
        host.update_texture = Some(update_texture);
        host.destroy_texture = Some(destroy_texture);
        host.draw_texture = Some(draw_texture);
        host.end_frame = Some(end_frame);
        host
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn frame_in_progress(&self) -> bool {
        self.recorder.in_progress
    }

    pub(super) fn extent(&self) -> Extent2D {
        self.extent
    }

    pub(super) fn readback_rgba(&mut self) -> Result<Vec<u8>, String> {
        self.backend.readback_owned(FrameTarget::Main, self.extent)
    }

    pub(super) fn set_native_surface(
        &mut self,
        kind: i32,
        handle: *mut c_void,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let surface = NativeSurface::from_legacy_parts(kind, handle, width, height)?;
        self.backend.set_native_surface(surface)?;
        self.surface_attached = true;
        Ok(())
    }

    pub(super) fn clear_native_surface(&mut self) {
        self.backend.clear_native_surface();
        self.surface_attached = false;
    }

    fn end_frame(&mut self) -> Result<(), String> {
        let extent = self.recorder.extent;
        let frame = self.recorder.finish();
        self.backend.begin_access();
        let result = (|| {
            if extent != self.extent {
                self.backend.resize(extent)?;
                self.extent = extent;
            }
            self.frame_textures
                .submit(self.backend.as_mut(), frame, self.surface_attached)
        })();
        self.backend.end_access();
        result?;
        self.generation = self.generation.wrapping_add(1).max(1);
        Ok(())
    }
}

impl FrameRecorder {
    fn begin_frame(&mut self, width: u32, height: u32) -> Result<(), String> {
        let extent = Extent2D::new(width, height);
        if extent.is_empty() {
            return Err("KRKR frame extent is empty".into());
        }
        self.extent = extent;
        self.draw_list = DrawList::new();
        self.in_progress = true;
        Ok(())
    }

    fn create_texture(&mut self, width: u32, height: u32) -> Result<u64, String> {
        let info = TextureInfo { width, height };
        if width == 0 || height == 0 {
            return Err("KRKR window texture extent is empty".into());
        }
        let handle = self.next_texture;
        self.next_texture = handle.checked_add(1).ok_or("KRKR texture IDs exhausted")?;
        let len = Extent2D::new(width, height)
            .rgba8_len()
            .ok_or("KRKR texture size overflow")?;
        self.textures.insert(
            handle,
            WindowTexture {
                info,
                pixels: vec![0; len],
                revision: 0,
            },
        );
        Ok(handle)
    }

    fn update_texture(
        &mut self,
        handle: u64,
        pixels: &[u8],
        width: u32,
        height: u32,
        pitch: u32,
    ) -> Result<(), String> {
        let cached = self
            .textures
            .get_mut(&handle)
            .ok_or_else(|| format!("unknown KRKR window texture {handle}"))?;
        if cached.info.width != width || cached.info.height != height {
            return Err(format!(
                "KRKR texture {handle} changed from {}x{} to {width}x{height} without recreation",
                cached.info.width, cached.info.height
            ));
        }
        let row_bytes = (width as usize)
            .checked_mul(4)
            .ok_or_else(|| "KRKR texture row size overflow".to_owned())?;
        let pitch = pitch as usize;
        if pitch < row_bytes {
            return Err("KRKR texture pitch is smaller than one RGBA row".into());
        }
        let required = pitch
            .checked_mul(height as usize)
            .ok_or_else(|| "KRKR texture byte size overflow".to_owned())?;
        if pixels.len() < required {
            return Err("KRKR texture payload is truncated".into());
        }

        let revision = cached
            .revision
            .checked_add(1)
            .ok_or("KRKR texture revisions exhausted")?;
        for (dest, source) in cached
            .pixels
            .chunks_exact_mut(row_bytes)
            .zip(pixels.chunks_exact(pitch))
        {
            dest.copy_from_slice(&source[..row_bytes]);
        }
        cached.revision = revision;
        Ok(())
    }

    fn destroy_texture(&mut self, handle: u64) {
        self.textures.remove(&handle);
    }

    fn draw_texture(
        &mut self,
        handle: u64,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Result<(), String> {
        let cached = self
            .textures
            .get(&handle)
            .ok_or_else(|| format!("unknown KRKR window texture {handle}"))?;
        if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
            return Err("KRKR draw extent is invalid".into());
        }
        let scale = Vec2::new(
            width / cached.info.width as f32,
            height / cached.info.height as f32,
        );
        self.draw_list.push(DrawCommand {
            texture: TextureId(handle),
            size: cached.info,
            transform: Affine2::from_scale_angle_translation(scale, 0.0, Vec2::new(x, y)),
            opacity: 1.0,
            blend: BlendMode::Alpha,
            color: ColorFilter::default(),
            clip: ClipRect::full(cached.info),
            clip_bounds: None,
            shader: None,
            mesh: None,
            stencil: None,
            native_emote: None,
        });
        Ok(())
    }

    fn finish(&mut self) -> SceneFrame<'_> {
        self.in_progress = false;
        SceneFrame {
            draw: std::mem::take(&mut self.draw_list),
            textures: self
                .textures
                .iter()
                .map(|(&handle, texture)| FrameTexture {
                    id: TextureId(handle),
                    revision: Some(texture.revision),
                    extent: Extent2D::new(texture.info.width, texture.info.height),
                    pixels: FramePixels::Rgba8(Cow::Borrowed(&texture.pixels)),
                })
                .collect(),
            pass: DrawPass::Clear([0.0; 4]),
        }
    }
}

fn renderer(user_data: *mut c_void) -> Result<&'static Mutex<KrkrRenderer>, i32> {
    if user_data.is_null() {
        return Err(ART3M1S_KRKR_STATUS_INVALID_ARGUMENT);
    }
    Ok(unsafe { &*user_data.cast::<Mutex<KrkrRenderer>>() })
}

fn with_renderer(
    user_data: *mut c_void,
    callback: impl FnOnce(&mut KrkrRenderer) -> Result<(), String>,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let renderer = renderer(user_data)?;
        let mut renderer = renderer.lock().map_err(|_| ART3M1S_KRKR_STATUS_ENGINE)?;
        callback(&mut renderer).map_err(|error| {
            eprintln!("[KRKR] render host callback failed: {error}");
            ART3M1S_KRKR_STATUS_ENGINE
        })?;
        Ok(ART3M1S_KRKR_STATUS_OK)
    }))
    .unwrap_or(Err(ART3M1S_KRKR_STATUS_ENGINE))
    .unwrap_or_else(|status| status)
}

unsafe extern "C" fn begin_frame(user_data: *mut c_void, width: u32, height: u32) -> i32 {
    with_renderer(user_data, |renderer| {
        renderer.recorder.begin_frame(width, height)
    })
}

unsafe extern "C" fn create_texture(user_data: *mut c_void, width: u32, height: u32) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        let renderer = renderer(user_data).ok()?;
        let mut renderer = renderer.lock().ok()?;
        renderer.recorder.create_texture(width, height).ok()
    }))
    .ok()
    .flatten()
    .unwrap_or(0)
}

unsafe extern "C" fn update_texture(
    user_data: *mut c_void,
    texture: u64,
    pixels: *const u8,
    width: u32,
    height: u32,
    pitch: u32,
) -> i32 {
    if pixels.is_null() {
        return ART3M1S_KRKR_STATUS_INVALID_ARGUMENT;
    }
    let Some(length) = (pitch as usize).checked_mul(height as usize) else {
        return ART3M1S_KRKR_STATUS_INVALID_ARGUMENT;
    };
    let pixels = unsafe { std::slice::from_raw_parts(pixels, length) };
    with_renderer(user_data, |renderer| {
        renderer
            .recorder
            .update_texture(texture, pixels, width, height, pitch)
    })
}

unsafe extern "C" fn destroy_texture(user_data: *mut c_void, texture: u64) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Ok(renderer) = renderer(user_data)
            && let Ok(mut renderer) = renderer.lock()
        {
            renderer.recorder.destroy_texture(texture);
        }
    }));
}

unsafe extern "C" fn draw_texture(
    user_data: *mut c_void,
    texture: u64,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
) -> i32 {
    with_renderer(user_data, |renderer| {
        renderer.recorder.draw_texture(texture, x, y, width, height)
    })
}

unsafe extern "C" fn end_frame(user_data: *mut c_void) -> i32 {
    with_renderer(user_data, KrkrRenderer::end_frame)
}

#[cfg(test)]
mod tests {
    #[test]
    fn padded_rows_pack_without_leaking_padding() {
        let pixels = [1, 2, 3, 4, 99, 99, 5, 6, 7, 8, 99, 99];
        let packed = pixels
            .chunks_exact(6)
            .take(2)
            .flat_map(|row| row[..4].iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(packed, [1, 2, 3, 4, 5, 6, 7, 8]);
    }
}

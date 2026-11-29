//! Native Host entry point for projected draw frames.

use art3m1s_render::backend::metal::MetalBackend;
use art3m1s_render::host::{
    AddressMode, FramePixels, FrameTexture, FrameTextures, ProjectedBlend, ProjectedTriangle,
    ProjectedVertex,
};
use art3m1s_render::{
    Extent2D, FrameTarget, GpuBackend, NativeSurface, NativeSurfaceKind, RenderTarget,
    RenderTargetDesc, TextureId,
};
use std::collections::hash_map::DefaultHasher;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::slice;

const VERSION: u32 = 1;
const PRESENT: u32 = 1;
const READBACK: u32 = 2;

#[repr(C)]
struct Triangle {
    vertices: [ProjectedVertex; 3],
    texture_index: u32,
    filter: u32,
    address: [u32; 2],
    blend_mode: u32,
    clipped: u32,
    clip: [i32; 4],
}

#[repr(C)]
struct Texture {
    width: u32,
    height: u32,
    bgra: *const u8,
    len: usize,
}

#[repr(C)]
struct Frame {
    width: u32,
    height: u32,
    triangles: *const Triangle,
    triangle_count: usize,
    textures: *const Texture,
    texture_count: usize,
}

#[repr(C)]
pub struct ProjectedHostV1 {
    struct_size: u32,
    version: u32,
    create: extern "C" fn() -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    attach: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32) -> i32,
    draw: unsafe extern "C" fn(*mut c_void, u32, *const Frame, *mut u8, usize) -> i32,
}

static API: ProjectedHostV1 = ProjectedHostV1 {
    struct_size: size_of::<ProjectedHostV1>() as u32,
    version: VERSION,
    create,
    destroy,
    attach,
    draw,
};

#[unsafe(no_mangle)]
pub extern "C" fn art3m1s_projected_host_v1() -> *const ProjectedHostV1 {
    &API
}

#[derive(Default)]
struct Host {
    surface: Option<NativeSurface>,
    renderer: Option<Renderer>,
}

struct Renderer {
    gpu: MetalBackend,
    extent: Extent2D,
    textures: FrameTextures,
    capture: Option<RenderTarget>,
}

impl Host {
    fn renderer(&mut self, extent: Extent2D, present: bool) -> Result<&mut Renderer, String> {
        if self.renderer.is_none() {
            let mut gpu = MetalBackend::new(extent.width, extent.height)?;
            if let Some(surface) = self.surface {
                gpu.set_native_surface(surface)?;
            }
            self.renderer = Some(Renderer {
                gpu,
                extent,
                textures: FrameTextures::default(),
                capture: None,
            });
        }
        let renderer = self.renderer.as_mut().unwrap();
        if present && renderer.extent != extent {
            renderer.gpu.resize(extent)?;
            renderer.extent = extent;
        }
        Ok(renderer)
    }
}

impl Renderer {
    fn draw(
        &mut self,
        extent: Extent2D,
        triangles: &mut [ProjectedTriangle],
        textures: &[FrameTexture<'_>],
        pixels: Option<&mut [u8]>,
    ) -> Result<(), String> {
        let Some(pixels) = pixels else {
            let region = self.textures.draw_projected(
                &mut self.gpu,
                FrameTarget::Main,
                triangles,
                textures,
                true,
            )?;
            return self.gpu.present(region.damage());
        };
        if self
            .capture
            .is_none_or(|target| target.desc.extent != extent)
        {
            let capture = self.gpu.create_render_target(
                "projected frame readback",
                RenderTargetDesc::sampled_rgba8(extent.width, extent.height),
            )?;
            if let Some(old) = self.capture.replace(capture) {
                self.gpu.destroy_render_target(old.id);
            }
        }
        let target = FrameTarget::Offscreen(self.capture.unwrap().id);
        self.textures
            .draw_projected(&mut self.gpu, target, triangles, textures, false)?;
        self.gpu.readback(target, extent, pixels)?;
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        Ok(())
    }
}

extern "C" fn create() -> *mut c_void {
    Box::into_raw(Box::new(Host::default())).cast()
}

unsafe extern "C" fn destroy(context: *mut c_void) {
    if !context.is_null() {
        drop(unsafe { Box::from_raw(context.cast::<Host>()) });
    }
}

unsafe extern "C" fn attach(
    context: *mut c_void,
    iosurface: *mut c_void,
    width: u32,
    height: u32,
) -> i32 {
    boundary(|| {
        let host = unsafe { context.cast::<Host>().as_mut() }.ok_or("missing projected host")?;
        let surface = if let Some(handle) = NonNull::new(iosurface) {
            Some(NativeSurface {
                kind: NativeSurfaceKind::AppleIoSurface,
                handle: handle.as_ptr(),
                extent: checked_extent(width, height)?,
            })
        } else {
            None
        };
        if let Some(renderer) = &mut host.renderer {
            if let Some(surface) = surface {
                renderer.gpu.set_native_surface(surface)?;
            } else {
                renderer.gpu.clear_native_surface();
            }
        }
        host.surface = surface;
        Ok(())
    })
}

unsafe extern "C" fn draw(
    context: *mut c_void,
    purpose: u32,
    frame: *const Frame,
    output: *mut u8,
    output_len: usize,
) -> i32 {
    boundary(|| {
        let host = unsafe { context.cast::<Host>().as_mut() }.ok_or("missing projected host")?;
        let frame = unsafe { frame.as_ref() }.ok_or("missing projected frame")?;
        let extent = checked_extent(frame.width, frame.height)?;
        let pixels = match (purpose, output.is_null(), output_len) {
            (PRESENT, true, 0) if host.surface.is_some() => None,
            (READBACK, false, len) if Some(len) == extent.rgba8_len() => {
                Some(unsafe { slice::from_raw_parts_mut(output, len) })
            }
            _ => return Err("invalid projected frame output".into()),
        };
        let input = unsafe { checked_slice(frame.textures, frame.texture_count)? };
        let mut textures = Vec::with_capacity(input.len());
        for (i, texture) in input.iter().enumerate() {
            let extent = checked_extent(texture.width, texture.height)?;
            if extent.rgba8_len() != Some(texture.len) {
                return Err("invalid projected texture size".into());
            }
            let bytes = unsafe { checked_slice(texture.bgra, texture.len)? };
            let mut hash = DefaultHasher::new();
            bytes.hash(&mut hash);
            textures.push(FrameTexture {
                id: TextureId(i as u64 + 1),
                revision: Some(hash.finish()),
                extent,
                pixels: FramePixels::Bgra8 {
                    bytes,
                    mipmapped: true,
                },
            });
        }
        let mut triangles = Vec::with_capacity(frame.triangle_count);
        for triangle in unsafe { checked_slice(frame.triangles, frame.triangle_count)? } {
            let texture = match triangle.texture_index {
                u32::MAX => TextureId(0),
                i if (i as usize) < textures.len() => TextureId(u64::from(i) + 1),
                _ => return Err("projected triangle refers to a missing texture".into()),
            };
            let [left, top, right, bottom] = triangle.clip.map(|v| v as f32);
            triangles.push(ProjectedTriangle {
                vertices: triangle.vertices,
                texture,
                linear: triangle.filter == 1,
                address: triangle.address.map(|mode| match mode {
                    1 => AddressMode::Repeat,
                    _ => AddressMode::Mirror,
                }),
                blend: match triangle.blend_mode {
                    1 => ProjectedBlend::Add,
                    2 => ProjectedBlend::Premultiplied,
                    3 => ProjectedBlend::Multiply,
                    4 => ProjectedBlend::Invert,
                    5 => ProjectedBlend::ModulateAdd,
                    _ => ProjectedBlend::Alpha,
                },
                clip: (triangle.clipped != 0).then_some([left, top, right - left, bottom - top]),
            });
        }
        host.renderer(extent, pixels.is_none())?
            .draw(extent, &mut triangles, &textures, pixels)
    })
}

fn checked_extent(width: u32, height: u32) -> Result<Extent2D, String> {
    if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
        return Err("projected extent outside supported range".into());
    }
    Ok(Extent2D::new(width, height))
}

unsafe fn checked_slice<'a, T>(ptr: *const T, count: usize) -> Result<&'a [T], String> {
    if count == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() || !ptr.is_aligned() || count > isize::MAX as usize / size_of::<T>() {
        return Err("invalid projected frame array".into());
    }
    Ok(unsafe { slice::from_raw_parts(ptr, count) })
}

fn boundary(f: impl FnOnce() -> Result<(), String>) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            if let Some(logger) = art3m1s_log::global() {
                logger.log(art3m1s_log::Record::new(
                    art3m1s_log::Level::Error,
                    "projected_host",
                    error,
                ));
            } else {
                eprintln!("projected host: {error}");
            }
            -5
        }
        Err(_) => -5,
    }
}

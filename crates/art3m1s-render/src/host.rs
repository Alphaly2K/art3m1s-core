//! Execution of a prepared draw list into a Host-owned target.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::{
    DrawList, Extent2D, FrameTarget, GpuBackend, RenderRegion, ShaderEffect, TextureData,
    TextureDesc, TextureId, TextureUpdate, TextureUsage,
};

#[derive(Debug, Clone, Copy)]
pub enum DrawPass {
    Default,
    Clear([f32; 4]),
    Visualize { clear: Option<[f32; 4]> },
    Damage { rect: [f32; 4], visualize: bool },
}

/// Execute a pass in the target already opened by the Host.
pub fn draw_active(gpu: &mut dyn GpuBackend, list: &DrawList, pass: DrawPass) -> RenderRegion {
    match pass {
        DrawPass::Default => gpu.render(list),
        DrawPass::Clear(color) => gpu.render_with_clear_color(list, color),
        DrawPass::Visualize { clear } => {
            if let Some(color) = clear {
                gpu.clear(color);
            }
            gpu.render_visualized(list)
        }
        DrawPass::Damage {
            rect,
            visualize: true,
        } => gpu.render_damage_visualized(list, rect),
        DrawPass::Damage {
            rect,
            visualize: false,
        } => gpu.render_damage(list, rect),
    }
}

/// Projected vertices use top-left logical pixels, normalized depth and UVs.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ProjectedVertex {
    pub position: [f32; 3],
    pub reciprocal_w: f32,
    pub argb: u32,
    pub uv: [f32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjectedBlend {
    Alpha,
    Add,
    Premultiplied,
    Multiply,
    Invert,
    ModulateAdd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddressMode {
    Mirror,
    Repeat,
}

#[derive(Debug, Clone, Copy)]
pub struct ProjectedTriangle {
    pub vertices: [ProjectedVertex; 3],
    pub texture: TextureId,
    pub linear: bool,
    pub address: [AddressMode; 2],
    pub blend: ProjectedBlend,
    pub clip: Option<[f32; 4]>,
}

/// Execute a complete pass. Surface presentation and device access belong to the Host.
pub fn draw_frame(
    gpu: &mut dyn GpuBackend,
    target: FrameTarget,
    list: &DrawList,
    pass: DrawPass,
) -> Result<RenderRegion, String> {
    in_frame(gpu, target, |gpu| Ok(draw_active(gpu, list, pass)))
}

fn in_frame<R>(
    gpu: &mut dyn GpuBackend,
    target: FrameTarget,
    render: impl FnOnce(&mut dyn GpuBackend) -> Result<R, String>,
) -> Result<R, String> {
    gpu.begin_frame(target)?;
    let result = render(gpu);
    gpu.end_frame();
    result
}

/// A CPU texture referenced by logical ID. `None` uploads the pixels on every use.
pub struct FrameTexture<'a> {
    pub id: TextureId,
    pub revision: Option<u64>,
    pub extent: Extent2D,
    pub pixels: FramePixels<'a>,
}

pub enum FramePixels<'a> {
    Rgba8(Cow<'a, [u8]>),
    SharedRgba8(Arc<[u8]>),
    LumaAlpha8(&'a [u8]),
    Bgra8 { bytes: &'a [u8], mipmapped: bool },
}

impl FramePixels<'_> {
    fn valid(&self, extent: Extent2D) -> bool {
        let Some(len) = extent.rgba8_len() else {
            return false;
        };
        match self {
            Self::Rgba8(bytes) => bytes.len() == len,
            Self::SharedRgba8(bytes) => bytes.len() == len,
            Self::LumaAlpha8(bytes) => bytes.len() == len / 2,
            Self::Bgra8 { bytes, .. } => bytes.len() == len,
        }
    }

    fn rgba(&self) -> Cow<'_, [u8]> {
        match self {
            Self::Rgba8(bytes) => Cow::Borrowed(bytes),
            Self::SharedRgba8(bytes) => Cow::Borrowed(bytes),
            Self::Bgra8 { bytes, .. } => Cow::Owned(
                bytes
                    .chunks_exact(4)
                    .flat_map(|p| [p[2], p[1], p[0], p[3]])
                    .collect(),
            ),
            Self::LumaAlpha8(bytes) => Cow::Owned(
                bytes
                    .chunks_exact(2)
                    .flat_map(|p| [p[0], p[0], p[0], p[1]])
                    .collect(),
            ),
        }
    }
}

/// A complete scene with logical texture IDs. Texture ID zero denotes the renderer's white texel.
pub struct SceneFrame<'a> {
    pub draw: DrawList,
    pub textures: Vec<FrameTexture<'a>>,
    pub pass: DrawPass,
}

struct UploadedTexture {
    id: TextureId,
    revision: Option<u64>,
    extent: Extent2D,
    mipmapped: bool,
}

/// Per-session texture bindings in the Host. Drop or release them before replacing the backend.
#[derive(Default)]
pub struct FrameTextures {
    uploaded: HashMap<TextureId, UploadedTexture>,
}

impl FrameTextures {
    /// Resolve logical resources, render into the specified target, and retire unused uploads.
    /// The caller holds backend access across this operation and any optional presentation.
    pub fn draw(
        &mut self,
        gpu: &mut dyn GpuBackend,
        target: FrameTarget,
        frame: SceneFrame<'_>,
    ) -> Result<RenderRegion, String> {
        self.with_textures(gpu, frame.draw, &frame.textures, |gpu, draw| {
            draw_frame(gpu, target, draw, frame.pass)
        })
    }

    /// Submit a scene to the session target and optionally publish the resulting damage.
    /// The caller keeps GPU access active for the entire submission.
    pub fn submit(
        &mut self,
        gpu: &mut dyn GpuBackend,
        frame: SceneFrame<'_>,
        present: bool,
    ) -> Result<RenderRegion, String> {
        let region = self.draw(gpu, FrameTarget::Main, frame)?;
        if present {
            gpu.present(region.damage())?;
        }
        Ok(region)
    }

    pub fn with_textures<R>(
        &mut self,
        gpu: &mut dyn GpuBackend,
        mut draw: DrawList,
        textures: &[FrameTexture<'_>],
        render: impl FnOnce(&mut dyn GpuBackend, &DrawList) -> Result<R, String>,
    ) -> Result<R, String> {
        let live = self.prepare(gpu, textures)?;
        let remap = |id: &mut TextureId| self.remap(&live, id);
        let remap_effect = |effect: &mut ShaderEffect| {
            for id in [&mut effect.mask_texture, &mut effect.user_texture]
                .into_iter()
                .flatten()
            {
                remap(id)?;
            }
            Ok::<_, String>(())
        };
        for command in draw.commands.iter_mut().chain(&mut draw.mask_commands) {
            remap(&mut command.texture)?;
            if let Some(effect) = &mut command.shader {
                remap_effect(effect)?;
            }
        }
        for group in &mut draw.shader_groups {
            remap_effect(&mut group.effect)?;
        }
        let result = render(gpu, &draw)?;
        self.retire(gpu, &live);
        Ok(result)
    }

    pub fn draw_projected(
        &mut self,
        gpu: &mut dyn GpuBackend,
        target: FrameTarget,
        triangles: &mut [ProjectedTriangle],
        textures: &[FrameTexture<'_>],
        presentation: bool,
    ) -> Result<RenderRegion, String> {
        let live = self.prepare(gpu, textures)?;
        for triangle in triangles.iter_mut() {
            self.remap(&live, &mut triangle.texture)?;
        }
        let region = in_frame(gpu, target, |gpu| {
            gpu.render_projected(triangles, presentation)
        })?;
        self.retire(gpu, &live);
        Ok(region)
    }

    fn prepare(
        &mut self,
        gpu: &mut dyn GpuBackend,
        textures: &[FrameTexture<'_>],
    ) -> Result<HashSet<TextureId>, String> {
        let mut live = HashSet::with_capacity(textures.len());
        for texture in textures {
            if texture.id == TextureId(0)
                || !live.insert(texture.id)
                || texture.extent.is_empty()
                || !texture.pixels.valid(texture.extent)
            {
                return Err(format!("invalid frame texture {}", texture.id.0));
            }
        }
        for texture in textures {
            self.upload(gpu, texture)?;
        }
        Ok(live)
    }

    fn remap(&self, live: &HashSet<TextureId>, id: &mut TextureId) -> Result<(), String> {
        if *id != TextureId(0) {
            *id = self
                .uploaded
                .get(id)
                .filter(|_| live.contains(id))
                .ok_or_else(|| format!("missing frame texture {}", id.0))?
                .id;
        }
        Ok(())
    }

    fn retire(&mut self, gpu: &mut dyn GpuBackend, live: &HashSet<TextureId>) {
        self.uploaded.retain(|logical, texture| {
            let keep = live.contains(logical);
            if !keep {
                gpu.destroy_texture(texture.id);
            }
            keep
        });
    }

    fn upload(
        &mut self,
        gpu: &mut dyn GpuBackend,
        texture: &FrameTexture<'_>,
    ) -> Result<(), String> {
        let mipmapped = matches!(
            texture.pixels,
            FramePixels::Bgra8 {
                mipmapped: true,
                ..
            }
        );
        if let Some(uploaded) = self.uploaded.get_mut(&texture.id)
            && uploaded.extent == texture.extent
            && uploaded.mipmapped == mipmapped
        {
            if texture.revision.is_none() || uploaded.revision != texture.revision {
                gpu.update_texture(
                    uploaded.id,
                    TextureUpdate {
                        origin: [0, 0],
                        extent: texture.extent,
                        data: TextureData::Rgba8(&texture.pixels.rgba()),
                    },
                )?;
                uploaded.revision = texture.revision;
            }
            return Ok(());
        }
        let mut desc = TextureDesc::sampled_rgba8(texture.extent.width, texture.extent.height);
        if mipmapped {
            desc.usage |= TextureUsage::MIPMAPPED;
        }
        let id = gpu.create_texture(
            &format!("frame texture {}", texture.id.0),
            desc,
            TextureData::Rgba8(&texture.pixels.rgba()),
        )?;
        if let Some(old) = self.uploaded.insert(
            texture.id,
            UploadedTexture {
                id,
                revision: texture.revision,
                extent: texture.extent,
                mipmapped,
            },
        ) {
            gpu.destroy_texture(old.id);
        }
        Ok(())
    }

    pub fn release(&mut self, gpu: &mut dyn GpuBackend) {
        for (_, texture) in self.uploaded.drain() {
            gpu.destroy_texture(texture.id);
        }
    }
}

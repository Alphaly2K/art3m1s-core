// SPDX-License-Identifier: MPL-2.0

//! Projects an Ethornell frame into the shared draw format.

pub use ethornell_app::host_runtime::{HostConfig, HostFrame, HostRuntime};
pub use ethornell_app::hosted_files::{ResourceFiles, UserStore};
pub use ethornell_archive::ArchiveSource;
pub use ethornell_image::DecodedImage;
pub use ethornell_render::{FontProvider, RenderCommand, TextRasterizer};

use art3m1s_render::host::{DrawPass, FramePixels, FrameTexture, SceneFrame};
use art3m1s_render::{
    BlendMode, ClipRect, DrawCommand, DrawList, DrawMesh, Extent2D, TextureId, TextureInfo,
};
use glam::{Affine2, Vec2};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

/// Host supplies rasterized text for the commands it needs to present.
#[derive(Default)]
pub struct Projection {
    image_ids: HashMap<(String, bool), TextureId>,
    next_id: u64,
}

impl Projection {
    pub fn frame<'a>(
        &mut self,
        frame: &'a HostFrame<'_>,
        rasterize: impl Fn(&RenderCommand) -> Result<Option<DecodedImage>, String>,
    ) -> Result<SceneFrame<'a>, String> {
        let mut textures = Vec::new();
        let mut clear = [0.0, 0.0, 0.0, 1.0];
        let mut commands = Vec::new();
        let mut images = HashMap::<(u64, bool), TextureId>::new();
        // Only retain image identities for textures in the submitted scene.
        let previous = std::mem::take(&mut self.image_ids);
        for command in &frame.commands {
            match command {
                RenderCommand::Clear { color } => clear = *color,
                RenderCommand::DrawTexture {
                    texture,
                    x,
                    y,
                    width,
                    height,
                    src_x,
                    src_y,
                    src_width,
                    src_height,
                    opacity,
                    ignore_source_alpha,
                    blend_mode,
                    rotation_degrees,
                    destination_quad,
                    clip,
                    z,
                    ..
                } => {
                    let index = texture
                        .checked_sub(1)
                        .ok_or("invalid Ethornell texture ID")?;
                    let asset = frame
                        .textures
                        .get(index as usize)
                        .ok_or("missing Ethornell texture")?;
                    let size = TextureInfo {
                        width: asset.image.width,
                        height: asset.image.height,
                    };
                    let opaque = *ignore_source_alpha || *blend_mode == 0xf0;
                    let id = if let Some(id) = images.get(&(*texture, opaque)) {
                        *id
                    } else {
                        let key = (asset.key.clone(), opaque);
                        let id = if let Some(id) = previous.get(&key) {
                            *id
                        } else {
                            self.allocate_id()?
                        };
                        let bytes = if opaque {
                            let mut pixels = asset.image.rgba.clone();
                            for pixel in pixels.chunks_exact_mut(4) {
                                pixel[3] = 255;
                            }
                            Cow::Owned(pixels)
                        } else {
                            Cow::Borrowed(asset.image.rgba.as_slice())
                        };
                        textures.push(FrameTexture {
                            id,
                            revision: Some(asset.revision),
                            extent: Extent2D::new(size.width, size.height),
                            pixels: FramePixels::Rgba8(bytes),
                        });
                        self.image_ids.insert(key, id);
                        images.insert((*texture, opaque), id);
                        id
                    };
                    let blend = match *blend_mode {
                        2 => BlendMode::NativeAdd,
                        3 => BlendMode::NativeReverseSubtract,
                        _ => BlendMode::Alpha,
                    };
                    let clip_rect = ClipRect {
                        uv_offset: [*src_x, *src_y],
                        uv_scale: [*src_width, *src_height],
                        quad_size: [*width, *height],
                    };
                    let (transform, mesh) = placement(
                        *x,
                        *y,
                        *width,
                        *height,
                        *rotation_degrees,
                        *destination_quad,
                    );
                    commands.push((
                        *z,
                        DrawCommand {
                            texture: id,
                            size,
                            transform,
                            opacity: *opacity,
                            blend,
                            color: Default::default(),
                            clip: clip_rect,
                            clip_bounds: *clip,
                            shader: None,
                            mesh,
                            stencil: None,
                            native_emote: None,
                        },
                    ));
                }
                RenderCommand::DrawText { x, y, clip, z, .. } => {
                    let Some(image) = rasterize(command)? else {
                        continue;
                    };
                    let id = self.allocate_id()?;
                    let size = TextureInfo {
                        width: image.width,
                        height: image.height,
                    };
                    textures.push(FrameTexture {
                        id,
                        revision: None,
                        extent: Extent2D::new(size.width, size.height),
                        pixels: FramePixels::Rgba8(Cow::Owned(image.rgba)),
                    });
                    commands.push((
                        *z,
                        DrawCommand {
                            texture: id,
                            size,
                            transform: Affine2::from_translation(Vec2::new(*x, *y)),
                            opacity: 1.0,
                            blend: BlendMode::Alpha,
                            color: Default::default(),
                            clip: ClipRect::full(size),
                            clip_bounds: *clip,
                            shader: None,
                            mesh: None,
                            stencil: None,
                            native_emote: None,
                        },
                    ));
                }
            }
        }
        commands.sort_by_key(|(z, _)| *z);
        Ok(SceneFrame {
            draw: DrawList {
                commands: commands.into_iter().map(|(_, draw)| draw).collect(),
                ..Default::default()
            },
            pass: DrawPass::Clear(clear),
            textures,
        })
    }

    fn allocate_id(&mut self) -> Result<TextureId, String> {
        self.next_id = self.next_id.checked_add(1).ok_or("texture IDs exhausted")?;
        Ok(TextureId(self.next_id))
    }
}

fn placement(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    degrees: f32,
    quad: Option<[[f32; 2]; 4]>,
) -> (Affine2, Option<DrawMesh>) {
    if let Some(quad) = quad {
        let uv = [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
        let vertices = [0, 1, 2, 0, 2, 3].map(|index| {
            let [x, y] = quad[index];
            [x, y, uv[index][0], uv[index][1]]
        });
        (
            Affine2::IDENTITY,
            Some(DrawMesh {
                vertices: Arc::from(vertices),
            }),
        )
    } else {
        let position = Vec2::new(x, y);
        let half = Vec2::new(width * 0.5, height * 0.5);
        let rotate = Affine2::from_angle(degrees.to_radians());
        (
            Affine2::from_translation(position + half) * rotate * Affine2::from_translation(-half),
            None,
        )
    }
}

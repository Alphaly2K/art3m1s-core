// SPDX-License-Identifier: MPL-2.0

//! Projects CMVS and CVNS frames into the shared Art3m1s draw format.

pub use cmvs_core;
pub use cmvs_font;
pub use cmvs_host;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use art3m1s_render::host::{DrawPass, FramePixels, FrameTexture, SceneFrame};
use art3m1s_render::{
    BlendMode, ClipRect, ColorFilter, DrawCommand, DrawList, DrawMesh, Extent2D, SPRITE_NEAREST_SHADER,
    SPRITE_RESAMPLE_SHADER, ShaderEffect, TextureId, TextureInfo,
};
use cmvs_core::host::platform::RenderMode;
use cmvs_core::render::raster::{CacheKey, RgbaImage};
use cmvs_core::render::scene_render::{Blend, Layer, RenderFrame};
use cmvs_core::render::viewport::Viewport;
use cmvs_host::GpuTarget;
use glam::{Affine2, Vec2};

const SOLID_WHITE_ID: TextureId = TextureId(1);
const TRANSIENT_FRAME_ID: TextureId = TextureId(2);
const FIRST_DYNAMIC_ID: u64 = 3;
const SOLID_WHITE_RGBA: [u8; 4] = [255, 255, 255, 255];

/// Stateful mapper from CMVS GPU targets to [`SceneFrame`] draw lists and textures.
pub struct Projection {
    image_ids: HashMap<CacheKey, TextureId>,
    next_id: u64,
}

impl Default for Projection {
    fn default() -> Self {
        Self {
            image_ids: HashMap::new(),
            next_id: FIRST_DYNAMIC_ID,
        }
    }
}

impl Projection {
    /// Converts an active movie frame or layered CMVS scene into a shared [`SceneFrame`].
    pub fn project<'a>(&mut self, target: GpuTarget<'a>) -> Result<SceneFrame<'a>, String> {
        match target {
            GpuTarget::Movie {
                image,
                size,
                render_mode,
            } => self.project_movie(image, size, render_mode),
            GpuTarget::Scene(frame) => self.project_scene(frame),
        }
    }

    fn project_movie<'a>(
        &mut self,
        image: &'a RgbaImage,
        size: [u32; 2],
        render_mode: RenderMode,
    ) -> Result<SceneFrame<'a>, String> {
        let [width, height] = size;
        if width == 0 || height == 0 {
            return Err("invalid CMVS movie stage dimensions".into());
        }
        let viewport = Viewport::new([image.width(), image.height()], size, 1)
            .map_err(|error| error.to_string())?;
        let previous = std::mem::take(&mut self.image_ids);
        let mut textures = Vec::with_capacity(1);
        let mut frame_seen = HashMap::with_capacity(1);
        let texture_id = self.register_borrowed_image(image, &previous, &mut frame_seen, &mut textures)?;

        let mut draw = DrawList::new();
        draw.push(DrawCommand {
            texture: texture_id,
            size: TextureInfo {
                width: image.width(),
                height: image.height(),
            },
            transform: Affine2::from_translation(Vec2::new(
                viewport.left as f32,
                viewport.top as f32,
            )),
            opacity: 1.0,
            blend: BlendMode::Opaque,
            color: ColorFilter::default(),
            clip: ClipRect {
                uv_offset: [0.0, 0.0],
                uv_scale: [1.0, 1.0],
                quad_size: [viewport.width as f32, viewport.height as f32],
            },
            clip_bounds: None,
            shader: (render_mode == RenderMode::Point).then(|| shader_effect(SPRITE_NEAREST_SHADER)),
            mesh: None,
            stencil: None,
            native_emote: None,
        });
        Ok(SceneFrame {
            pass: DrawPass::Clear([0.0, 0.0, 0.0, 1.0]),
            draw,
            textures,
        })
    }

    fn project_scene<'a>(&mut self, frame: RenderFrame<'a>) -> Result<SceneFrame<'a>, String> {
        let [width, height] = frame.dimensions();
        if width == 0 || height == 0 {
            return Err("invalid CMVS scene dimensions".into());
        }
        if let Some(image) = frame.precomposited() {
            return self.project_full_stage_owned(width, height, image.pixels().to_vec());
        }
        if frame.commands().iter().any(requires_software_composition) {
            let composited = frame.render_cpu().map_err(|error| error.to_string())?;
            return self.project_full_stage_owned(width, height, composited.pixels().to_vec());
        }

        let previous = std::mem::take(&mut self.image_ids);
        let mut frame_seen = HashMap::new();
        let mut textures = Vec::new();
        let mut solid_added = false;
        let mut draw = DrawList::new();
        let clear = frame.clear_color().map(|channel| f32::from(channel) / 255.0);

        for &layer in frame.commands() {
            match layer {
                Layer::Image {
                    image,
                    rect: [sx, sy, rw, rh],
                    corner: [cx, cy],
                    alpha,
                    mask: None,
                    screen_mask: None,
                    blend,
                } => {
                    if rw <= 0 || rh <= 0 || alpha == 0 {
                        continue;
                    }
                    let tex_id = self.register_borrowed_image(
                        &image.pixels,
                        &previous,
                        &mut frame_seen,
                        &mut textures,
                    )?;
                    let size = texture_info(&image.pixels);
                    let (blend_mode, black) = map_blend(blend);
                    draw.push(DrawCommand {
                        texture: tex_id,
                        size,
                        transform: Affine2::from_translation(Vec2::new(cx as f32, cy as f32)),
                        opacity: normalized_alpha(alpha),
                        blend: blend_mode,
                        color: black_filter(black),
                        clip: source_clip(size, [sx as f32, sy as f32, rw as f32, rh as f32], [rw as f32, rh as f32]),
                        clip_bounds: None,
                        shader: Some(shader_effect(SPRITE_NEAREST_SHADER)),
                        mesh: None,
                        stencil: None,
                        native_emote: None,
                    });
                }
                Layer::Projected {
                    image,
                    rect: [sx, sy, rw, rh],
                    quad: [l, t, r, b],
                    alpha,
                    blend,
                } => {
                    if rw <= 0 || rh <= 0 || alpha == 0 {
                        continue;
                    }
                    let [x0, y0, x1, y1] = [l + 0.5, t + 0.5, r + 0.5, b + 0.5];
                    if (x1 - x0).abs() <= f32::EPSILON || (y1 - y0).abs() <= f32::EPSILON {
                        continue;
                    }
                    let tex_id = self.register_borrowed_image(
                        &image.pixels,
                        &previous,
                        &mut frame_seen,
                        &mut textures,
                    )?;
                    let size = texture_info(&image.pixels);
                    let (blend_mode, black) = map_blend(blend);
                    let flip_x = if x1 < x0 { -1.0 } else { 1.0 };
                    let flip_y = if y1 < y0 { -1.0 } else { 1.0 };
                    draw.push(DrawCommand {
                        texture: tex_id,
                        size,
                        transform: Affine2::from_scale_angle_translation(
                            Vec2::new(flip_x, flip_y),
                            0.0,
                            Vec2::new(x0, y0),
                        ),
                        opacity: normalized_alpha(alpha),
                        blend: blend_mode,
                        color: black_filter(black),
                        clip: source_clip(
                            size,
                            [sx as f32, sy as f32, rw as f32, rh as f32],
                            [(x1 - x0).abs(), (y1 - y0).abs()],
                        ),
                        clip_bounds: None,
                        shader: Some(shader_effect(SPRITE_RESAMPLE_SHADER)),
                        mesh: None,
                        stencil: None,
                        native_emote: None,
                    });
                }
                Layer::Rotated {
                    image,
                    rect: [sx, sy, rw, rh],
                    corners,
                    alpha,
                    mask: None,
                    blend,
                } => {
                    if rw <= 0.0 || rh <= 0.0 || alpha == 0 {
                        continue;
                    }
                    let tex_id = self.register_borrowed_image(
                        &image.pixels,
                        &previous,
                        &mut frame_seen,
                        &mut textures,
                    )?;
                    let size = texture_info(&image.pixels);
                    let (blend_mode, black) = map_blend(blend);
                    let [tl, tr, bl, br] = corners.map(|point| [point[0] + 0.5, point[1] + 0.5]);
                    let vertices: Arc<[[f32; 4]]> = Arc::from([
                        [tl[0], tl[1], 0.0, 0.0],
                        [tr[0], tr[1], 1.0, 0.0],
                        [bl[0], bl[1], 0.0, 1.0],
                        [tr[0], tr[1], 1.0, 0.0],
                        [br[0], br[1], 1.0, 1.0],
                        [bl[0], bl[1], 0.0, 1.0],
                    ]);
                    draw.push(DrawCommand {
                        texture: tex_id,
                        size,
                        transform: Affine2::IDENTITY,
                        opacity: normalized_alpha(alpha),
                        blend: blend_mode,
                        color: black_filter(black),
                        clip: source_clip(size, [sx, sy, rw, rh], [1.0, 1.0]),
                        clip_bounds: None,
                        shader: Some(shader_effect(SPRITE_RESAMPLE_SHADER)),
                        mesh: Some(DrawMesh { vertices }),
                        stencil: None,
                        native_emote: None,
                    });
                }
                Layer::Solid {
                    rect: [x, y, rw, rh],
                    color: [r, g, b],
                    alpha,
                    screen_mask: None,
                    blend,
                } => {
                    if rw <= 0 || rh <= 0 || alpha == 0 {
                        continue;
                    }
                    ensure_solid_texture(&mut solid_added, &mut textures);
                    let (blend_mode, black) = map_blend(blend);
                    draw.push(DrawCommand {
                        texture: SOLID_WHITE_ID,
                        size: TextureInfo {
                            width: 1,
                            height: 1,
                        },
                        transform: Affine2::from_translation(Vec2::new(x as f32, y as f32)),
                        opacity: normalized_alpha(alpha),
                        blend: blend_mode,
                        color: if black {
                            black_filter(true)
                        } else {
                            ColorFilter {
                                multiply: [
                                    f32::from(r) / 255.0,
                                    f32::from(g) / 255.0,
                                    f32::from(b) / 255.0,
                                ],
                                ..ColorFilter::default()
                            }
                        },
                        clip: ClipRect {
                            uv_offset: [0.0, 0.0],
                            uv_scale: [1.0, 1.0],
                            quad_size: [rw as f32, rh as f32],
                        },
                        clip_bounds: None,
                        shader: Some(shader_effect(SPRITE_NEAREST_SHADER)),
                        mesh: None,
                        stencil: None,
                        native_emote: None,
                    });
                }
                Layer::Fade(fade) => {
                    let opacity = fade.opacity.clamp(0, 255) as u32;
                    if opacity == 0 {
                        continue;
                    }
                    ensure_solid_texture(&mut solid_added, &mut textures);
                    // CMVS packs screen fades as 0x00RRGGBB in a u32 word.
                    let [b, g, r, _] = fade.color.to_le_bytes();
                    draw.push(DrawCommand {
                        texture: SOLID_WHITE_ID,
                        size: TextureInfo {
                            width: 1,
                            height: 1,
                        },
                        transform: Affine2::IDENTITY,
                        opacity: normalized_alpha(opacity),
                        blend: if opacity == 255 {
                            BlendMode::Opaque
                        } else {
                            BlendMode::Alpha
                        },
                        color: ColorFilter {
                            multiply: [
                                f32::from(r) / 255.0,
                                f32::from(g) / 255.0,
                                f32::from(b) / 255.0,
                            ],
                            ..ColorFilter::default()
                        },
                        clip: ClipRect {
                            uv_offset: [0.0, 0.0],
                            uv_scale: [1.0, 1.0],
                            quad_size: [width as f32, height as f32],
                        },
                        clip_bounds: None,
                        shader: Some(shader_effect(SPRITE_NEAREST_SHADER)),
                        mesh: None,
                        stencil: None,
                        native_emote: None,
                    });
                }
                _ => unreachable!("complex layers are handled by software fallback"),
            }
        }

        Ok(SceneFrame {
            pass: DrawPass::Clear(clear),
            draw,
            textures,
        })
    }

    fn project_full_stage_owned<'a>(
        &mut self,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    ) -> Result<SceneFrame<'a>, String> {
        // Retire previously tracked dynamic IDs because only the fallback surface is submitted.
        self.image_ids.clear();
        let extent = Extent2D::new(width, height);
        let size = TextureInfo { width, height };
        let mut draw = DrawList::new();
        draw.push(DrawCommand {
            texture: TRANSIENT_FRAME_ID,
            size,
            transform: Affine2::IDENTITY,
            opacity: 1.0,
            blend: BlendMode::Opaque,
            color: ColorFilter::default(),
            clip: ClipRect::full(size),
            clip_bounds: None,
            shader: Some(shader_effect(SPRITE_NEAREST_SHADER)),
            mesh: None,
            stencil: None,
            native_emote: None,
        });
        Ok(SceneFrame {
            pass: DrawPass::Clear([0.0, 0.0, 0.0, 1.0]),
            draw,
            textures: vec![FrameTexture {
                id: TRANSIENT_FRAME_ID,
                revision: None,
                extent,
                pixels: FramePixels::Rgba8(Cow::Owned(pixels)),
            }],
        })
    }

    fn register_borrowed_image<'a>(
        &mut self,
        image: &'a RgbaImage,
        previous: &HashMap<CacheKey, TextureId>,
        frame_seen: &mut HashMap<CacheKey, TextureId>,
        textures: &mut Vec<FrameTexture<'a>>,
    ) -> Result<TextureId, String> {
        let key = image.cache_key();
        if let Some(&id) = frame_seen.get(&key) {
            return Ok(id);
        }
        let id = if let Some(&id) = previous.get(&key) {
            id
        } else {
            self.allocate_id()?
        };
        frame_seen.insert(key, id);
        self.image_ids.insert(key, id);
        textures.push(FrameTexture {
            id,
            revision: Some(1),
            extent: Extent2D::new(image.width(), image.height()),
            pixels: FramePixels::Rgba8(Cow::Borrowed(image.pixels())),
        });
        Ok(id)
    }

    fn allocate_id(&mut self) -> Result<TextureId, String> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or("CMVS texture IDs exhausted")?;
        Ok(TextureId(id))
    }
}

fn requires_software_composition(layer: &Layer<'_>) -> bool {
    matches!(
        layer,
        Layer::Billboard { .. }
            | Layer::ProjectedMasked { .. }
            | Layer::Cvns(_)
            | Layer::Image { mask: Some(_), .. }
            | Layer::Image {
                screen_mask: Some(_),
                ..
            }
            | Layer::Rotated { mask: Some(_), .. }
            | Layer::Solid {
                screen_mask: Some(_),
                ..
            }
    )
}

fn map_blend(blend: Blend) -> (BlendMode, bool) {
    match blend {
        Blend::Replace => (BlendMode::Opaque, false),
        Blend::Alpha => (BlendMode::Alpha, false),
        Blend::Additive => (BlendMode::NativeAdd, false),
        Blend::BlackReplace => (BlendMode::Opaque, true),
        Blend::BlackAlpha => (BlendMode::Alpha, true),
        Blend::BlackAdditive => (BlendMode::NativeAdd, true),
    }
}

fn normalized_alpha(alpha: u32) -> f32 {
    alpha.min(255) as f32 / 255.0
}

fn black_filter(black: bool) -> ColorFilter {
    ColorFilter {
        multiply: if black { [0.0; 3] } else { [1.0; 3] },
        ..ColorFilter::default()
    }
}

fn texture_info(image: &RgbaImage) -> TextureInfo {
    TextureInfo {
        width: image.width(),
        height: image.height(),
    }
}

fn source_clip(size: TextureInfo, src_rect: [f32; 4], quad_size: [f32; 2]) -> ClipRect {
    let w = size.width.max(1) as f32;
    let h = size.height.max(1) as f32;
    ClipRect {
        uv_offset: [src_rect[0] / w, src_rect[1] / h],
        uv_scale: [src_rect[2] / w, src_rect[3] / h],
        quad_size,
    }
}

fn shader_effect(name: &str) -> ShaderEffect {
    ShaderEffect {
        name: name.to_owned(),
        uniforms: BTreeMap::new(),
        mask_texture: None,
        user_texture: None,
    }
}

fn ensure_solid_texture(added: &mut bool, textures: &mut Vec<FrameTexture<'_>>) {
    if !*added {
        *added = true;
        textures.push(FrameTexture {
            id: SOLID_WHITE_ID,
            revision: Some(1),
            extent: Extent2D::new(1, 1),
            pixels: FramePixels::Rgba8(Cow::Borrowed(&SOLID_WHITE_RGBA)),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cmvs_core::render::scene::{DrawState, ObjectImage, SceneHost, SceneObject};
    use cmvs_core::render::scene_render::prepare_scene;

    fn solid_object_image(width: u32, height: u32, rgba: [u8; 4], alpha: bool) -> ObjectImage {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            pixels.extend_from_slice(&rgba);
        }
        ObjectImage {
            filter: None,
            name: Vec::new(),
            pixels: RgbaImage::new(width, height, pixels).unwrap(),
            alpha,
            surface: false,
        }
    }

    fn base_2d_object(slot: u32, image: ObjectImage, shown: bool) -> SceneObject {
        let mut draw = DrawState::default();
        draw.set_blend_mode(1);
        draw.set_source_size(image.pixels.width(), image.pixels.height());
        draw.set_layer(slot);
        draw.set_opacity(255);
        SceneObject {
            collision_vertices: None,
            image: Some(image),
            secondary_image: None,
            draw: Some(draw),
            special_effect: None,
            change: None,
            shown,
            flags: 0,
            logical_size: [0, 0],
            dispose: false,
            children: BTreeMap::new(),
        }
    }

    #[test]
    fn projects_layers_and_reuses_cache_keys() {
        let scene = SceneHost::default();
        // CMVS sorts render orders descending (larger order behind smaller order).
        let obj0 = base_2d_object(20, solid_object_image(8, 6, [100, 150, 200, 255], false), true);
        let mut obj1 = base_2d_object(10, solid_object_image(4, 4, [255, 128, 64, 200], true), true);
        if let Some(draw) = &mut obj1.draw {
            draw.set_blend_mode(2); // additive
            draw.set_position([2, 3]);
            draw.set_rotation_hundredths(4500); // 45.00 degrees -> Layer::Rotated
        }
        let obj2 = SceneObject {
            collision_vertices: None,
            image: None,
            secondary_image: None,
            draw: Some({
                let mut draw = DrawState::default();
                draw.set_blend_mode(1);
                draw.set_source_size(10, 5);
                draw.set_layer(0);
                draw.set_position([4, 6]);
                draw.set_color(0x0012_3456);
                draw.set_opacity(128);
                draw
            }),
            special_effect: None,
            change: None,
            shown: true,
            flags: 0,
            logical_size: [0, 0],
            dispose: false,
            children: BTreeMap::new(),
        };

        let frame = prepare_scene(&scene, None, &[&obj0, &obj1, &obj2], 32, 24).unwrap();
        let mut projection = Projection::default();
        let projected1 = projection.project(GpuTarget::Scene(frame)).unwrap();

        assert!(matches!(projected1.pass, DrawPass::Clear(_)));
        assert_eq!(projected1.draw.commands.len(), 3);

        // Layer 0 (order 20): Image (opaque -> BlendMode::Opaque)
        let cmd0 = &projected1.draw.commands[0];
        assert_eq!(cmd0.blend, BlendMode::Opaque);
        assert_eq!(cmd0.clip.quad_size, [8.0, 6.0]);

        // Layer 1 (order 10): Rotated additive (DrawMesh 6 vertices + NativeAdd)
        let cmd1 = &projected1.draw.commands[1];
        assert_eq!(cmd1.blend, BlendMode::NativeAdd);
        assert_eq!(cmd1.mesh.as_ref().unwrap().vertices.len(), 6);

        // Layer 2 (order 0): Solid rect (0x00123456)
        let cmd2 = &projected1.draw.commands[2];
        assert_eq!(cmd2.blend, BlendMode::Alpha);
        assert_eq!(cmd2.clip.quad_size, [10.0, 5.0]);
        assert!((cmd2.color.multiply[0] - (0x12 as f32 / 255.0)).abs() < 1e-4);
        assert!((cmd2.color.multiply[1] - (0x34 as f32 / 255.0)).abs() < 1e-4);
        assert!((cmd2.color.multiply[2] - (0x56 as f32 / 255.0)).abs() < 1e-4);

        assert_eq!(map_blend(Blend::BlackReplace), (BlendMode::Opaque, true));
        assert_eq!(map_blend(Blend::BlackAlpha), (BlendMode::Alpha, true));
        assert_eq!(map_blend(Blend::BlackAdditive), (BlendMode::NativeAdd, true));

        let id0_first = cmd0.texture;
        // Re-project with only slot 0 -> ID stays stable, unused slots retired.
        let frame2 = prepare_scene(&scene, None, &[&obj0], 32, 24).unwrap();
        let projected2 = projection.project(GpuTarget::Scene(frame2)).unwrap();
        assert_eq!(projected2.draw.commands[0].texture, id0_first);
        assert_eq!(projected2.textures.len(), 1);
    }

    #[test]
    fn precomposited_and_movie_targets_project_cleanly() {
        let mut projection = Projection::default();
        let movie = RgbaImage::new(16, 9, vec![200; 16 * 9 * 4]).unwrap().into_frame();
        let projected_movie = projection
            .project(GpuTarget::Movie {
                image: &movie,
                size: [32, 24],
                render_mode: RenderMode::Point,
            })
            .unwrap();
        assert_eq!(projected_movie.draw.commands.len(), 1);
        assert_eq!(
            projected_movie.draw.commands[0]
                .shader
                .as_ref()
                .map(|s| s.name.as_str()),
            Some(SPRITE_NEAREST_SHADER)
        );
        // 16:9 fit in 32x24 -> 32x18 centered vertically (top = 3)
        assert_eq!(projected_movie.draw.commands[0].clip.quad_size, [32.0, 18.0]);
        assert_eq!(
            projected_movie.draw.commands[0].transform.translation,
            Vec2::new(0.0, 3.0)
        );

        let pre = RgbaImage::new(32, 24, vec![42; 32 * 24 * 4]).unwrap();
        let projected_pre = projection
            .project(GpuTarget::Scene(RenderFrame::from_precomposited(pre)))
            .unwrap();
        assert_eq!(projected_pre.draw.commands.len(), 1);
        assert_eq!(projected_pre.draw.commands[0].texture, TRANSIENT_FRAME_ID);
        assert_eq!(projected_pre.textures.len(), 1);
        assert_eq!(projected_pre.textures[0].revision, None);
    }
}

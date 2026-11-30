use std::borrow::Cow;
use std::collections::HashMap;

use art3m1s_render::host::{DrawPass, FramePixels, FrameTexture, SceneFrame};

use art3m1s_render::{
    BlendMode, ClipRect, ColorFilter, DrawCommand, DrawList, Extent2D, SPRITE_NEAREST_SHADER,
    SPRITE_RESAMPLE_SHADER, ShaderEffect, TextureId, TextureInfo,
};
use glam::{Affine2, Vec2};
use pal_vm::scene::{
    DrawCommand as PalDraw, FrameScene, RectF, SceneTextureId, rasterize_scene_rgba,
};

pub(super) fn frame(scene: &FrameScene) -> SceneFrame<'_> {
    let extent = Extent2D::new(scene.logical_width, scene.logical_height);
    let mut list = DrawList::new();
    let textures;
    if scene.raster_stage.is_some()
        || scene
            .commands
            .iter()
            .any(|command| matches!(command, PalDraw::Sprite(sprite) if sprite.raster_fx.is_some()))
    {
        let id = TextureId(1);
        let size = TextureInfo {
            width: extent.width,
            height: extent.height,
        };
        textures = vec![FrameTexture {
            id,
            revision: None,
            extent,
            pixels: FramePixels::Rgba8(Cow::Owned(rasterize_scene_rgba(scene))),
        }];
        list.push(command(
            id,
            size,
            RectF::new(0., 0., size.width as f32, size.height as f32),
            RectF::new(0., 0., 1., 1.),
            [1.; 4],
            BlendMode::Opaque,
        ));
    } else {
        let sources: HashMap<_, _> = scene
            .textures
            .iter()
            .map(|texture| (texture.id, texture))
            .collect();
        textures = scene
            .textures
            .iter()
            .map(|texture| FrameTexture {
                id: logical_id(texture.id),
                revision: Some(texture.generation),
                extent: Extent2D::new(texture.width, texture.height),
                pixels: FramePixels::Rgba8(Cow::Borrowed(texture.pixels.as_slice())),
            })
            .collect();
        for draw in &scene.commands {
            match draw {
                PalDraw::Sprite(sprite) if sprite.dst.is_drawable() && sprite.src.is_drawable() => {
                    let Some(texture) = sources.get(&sprite.texture_id) else {
                        continue;
                    };
                    let state = sprite.effective_blend_state();
                    let mut draw = command(
                        logical_id(texture.id),
                        TextureInfo {
                            width: texture.width,
                            height: texture.height,
                        },
                        sprite.dst,
                        sprite.src,
                        state.modulation(sprite.color),
                        blend(state.pipeline_index(sprite.render_mode)),
                    );
                    let [top_left, top_right, _, bottom_left] =
                        sprite.quad(false).map(Vec2::from_array);
                    draw.transform = Affine2::from_cols(
                        (top_right - top_left) / sprite.dst.w,
                        (bottom_left - top_left) / sprite.dst.h,
                        top_left,
                    );
                    let src_size = Vec2::new(
                        sprite.src.w * texture.width as f32,
                        sprite.src.h * texture.height as f32,
                    );
                    let scale = (Vec2::new(sprite.dst.w, sprite.dst.h) / src_size).abs();
                    let position = Vec2::new(sprite.dst.x, sprite.dst.y);
                    let aligned = |v: Vec2| (v - v.round()).abs().max_element() < 0.001;
                    let preserve_texels = !sprite.smooth_upscale
                        && sprite.rotation[2].rem_euclid(512.) == 0.
                        && scale.min_element() >= 0.999
                        && aligned(scale)
                        && aligned(position);
                    draw.shader = Some(ShaderEffect {
                        name: if preserve_texels {
                            SPRITE_NEAREST_SHADER
                        } else {
                            SPRITE_RESAMPLE_SHADER
                        }
                        .into(),
                        uniforms: Default::default(),
                        mask_texture: None,
                        user_texture: None,
                    });
                    list.push(draw);
                }
                PalDraw::SolidQuad(quad) if quad.dst.is_drawable() => list.push(command(
                    TextureId(0),
                    TextureInfo {
                        width: 1,
                        height: 1,
                    },
                    quad.dst,
                    RectF::new(0., 0., 1., 1.),
                    quad.color,
                    BlendMode::Alpha,
                )),
                _ => {}
            }
        }
    }
    let mut clear = scene.clear_color.map(|value| value as f32);
    clear[3] = 1.;
    SceneFrame {
        draw: list,
        textures,
        pass: DrawPass::Clear(clear),
    }
}

fn logical_id(id: SceneTextureId) -> TextureId {
    // PAL can assign zero to a scene texture. The backend reserves it for solid quads.
    TextureId(if id.0 == 0 { u64::MAX - 1 } else { id.0 })
}

fn command(
    texture: TextureId,
    size: TextureInfo,
    dst: RectF,
    uv: RectF,
    color: [f32; 4],
    blend: BlendMode,
) -> DrawCommand {
    DrawCommand {
        texture,
        size,
        transform: Affine2::from_translation(Vec2::new(dst.x, dst.y)),
        opacity: color[3],
        blend,
        color: ColorFilter {
            multiply: [color[0], color[1], color[2]],
            ..Default::default()
        },
        clip: ClipRect {
            uv_offset: [uv.x, uv.y],
            uv_scale: [uv.w, uv.h],
            quad_size: [dst.w, dst.h],
        },
        clip_bounds: None,
        shader: None,
        mesh: None,
        stencil: None,
        native_emote: None,
    }
}

fn blend(mode: usize) -> BlendMode {
    match mode {
        2 => BlendMode::NativeAdd,
        3 | 5 => BlendMode::Product,
        4 => BlendMode::DestinationSquared,
        6 => BlendMode::NativeScreen,
        7 => BlendMode::Minimum,
        8 => BlendMode::Maximum,
        9 => BlendMode::PremultipliedAdd,
        10 => BlendMode::Subtract,
        11 => BlendMode::Opaque,
        _ => BlendMode::Alpha,
    }
}

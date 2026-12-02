// SPDX-License-Identifier: MPL-2.0

use art3m1s_render::host::{DrawPass, FrameTextures, SceneFrame, draw_frame};
use art3m1s_render::{
    BlendMode, ClipRect, DrawCommand, DrawList, Extent2D, FrameCapture, FrameTarget, GpuBackend,
    RenderTarget, RenderTargetDesc, SPRITE_MONOCHROME_SHADER, SPRITE_MOSAIC_SHADER,
    SPRITE_RULE_REVEAL_SHADER, ShaderEffect, TextureData, TextureDesc, TextureId, TextureInfo,
    TextureOrigin,
};
use art3m1s_rnscripter::SceneFilterPass;
use rnscripter::host_effects::{reveal_rects, scroll_offsets, shake_offset, transition_progress};
use rnscripter::{NegativeFilter, Scene, Shake, decode_rule_mask};

use crate::assets::Assets;

const BLACK: DrawPass = DrawPass::Clear([0.0, 0.0, 0.0, 1.0]);

#[derive(PartialEq, Eq)]
pub(super) enum Effect {
    Transition {
        kind: u16,
        duration_ms: u32,
        mask: Option<String>,
    },
    Shake(Shake),
}

#[derive(PartialEq, Eq)]
pub(super) struct TimedEffect {
    until_ms: u64,
    effect: Effect,
}

impl TimedEffect {
    pub(super) fn from_scene(scene: &Scene, until_ms: u64, now_ms: u64) -> Option<Self> {
        if now_ms >= until_ms {
            return None;
        }
        let effect = if let Some(shake) = scene
            .shake
            .filter(|shake| shake.amplitude > 0 && shake.duration_ms > 0)
        {
            Effect::Shake(shake)
        } else {
            let transition = scene
                .effect
                .as_ref()
                .filter(|effect| effect.kind >= 2 && effect.duration_ms > 0)?;
            Effect::Transition {
                kind: transition.kind,
                duration_ms: transition.duration_ms,
                mask: transition.mask.clone(),
            }
        };
        Some(Self { until_ms, effect })
    }
}

#[derive(Default)]
pub(super) struct VisualEffects {
    pub(super) active: Option<TimedEffect>,
    previous: Option<TextureId>,
    mask: Option<TextureId>,
    target: Option<RenderTarget>,
    filter_target: Option<RenderTarget>,
}

impl VisualEffects {
    pub(super) fn update(
        &mut self,
        gpu: &mut dyn GpuBackend,
        next: Option<TimedEffect>,
        extent: Extent2D,
        has_rendered: bool,
        assets: &Assets,
    ) -> Result<(), String> {
        if self.active == next {
            return Ok(());
        }
        if let Some(previous) = self.previous.take() {
            gpu.destroy_texture(previous);
        }
        if let Some(mask) = self.mask.take() {
            gpu.destroy_texture(mask);
        }
        if has_rendered
            && matches!(
                next.as_ref().map(|value| &value.effect),
                Some(Effect::Transition { kind, .. }) if *kind != 17
            )
        {
            gpu.begin_frame(FrameTarget::Main)?;
            let capture = gpu.capture_frame("rnscripter-transition-from", extent);
            gpu.end_frame();
            if let FrameCapture::Texture(texture, _, origin) = capture {
                if origin == TextureOrigin::TopLeft {
                    self.previous = Some(texture);
                } else {
                    gpu.destroy_texture(texture);
                }
            }
        }
        if let Some(Effect::Transition {
            kind: 15 | 18,
            mask: Some(path),
            ..
        }) = next.as_ref().map(|value| &value.effect)
        {
            match upload_mask(gpu, assets, path, extent) {
                Ok(mask) => self.mask = Some(mask),
                Err(error) => crate::report_error(&error),
            }
        }
        self.active = next;
        Ok(())
    }

    pub(super) fn snapshot(
        &mut self,
        gpu: &mut dyn GpuBackend,
        textures: &mut FrameTextures,
        frame: SceneFrame<'_>,
        filter: Option<SceneFilterPass>,
        extent: Extent2D,
    ) -> Result<Vec<u8>, String> {
        let desc = RenderTargetDesc::sampled_rgba8(extent.width, extent.height);
        let target = gpu.create_render_target("rnscripter-screenshot", desc)?;
        let output = FrameTarget::Offscreen(target.id);
        let pixels = draw_scene(
            gpu,
            textures,
            output,
            frame,
            filter,
            extent,
            &mut self.filter_target,
        )
        .and_then(|()| gpu.readback_owned(output, extent));
        gpu.destroy_render_target(target.id);
        pixels
    }

    pub(super) fn draw(
        &mut self,
        gpu: &mut dyn GpuBackend,
        textures: &mut FrameTextures,
        frame: SceneFrame<'_>,
        filter: Option<SceneFilterPass>,
        extent: Extent2D,
        now_ms: u64,
        scene_changed: bool,
    ) -> Result<(), String> {
        let Some(active) = &self.active else {
            draw_scene(
                gpu,
                textures,
                FrameTarget::Main,
                frame,
                filter,
                extent,
                &mut self.filter_target,
            )?;
            return Ok(());
        };
        let target = if let Some(target) = self.target {
            target
        } else {
            let desc = RenderTargetDesc::sampled_rgba8(extent.width, extent.height);
            let target = gpu.create_render_target("rnscripter-transition-to", desc)?;
            self.target = Some(target);
            target
        };
        if scene_changed && !matches!(active.effect, Effect::Transition { kind: 16, .. }) {
            draw_scene(
                gpu,
                textures,
                FrameTarget::Offscreen(target.id),
                frame,
                filter,
                extent,
                &mut self.filter_target,
            )?;
        }
        let mut list = DrawList::new();
        match &active.effect {
            Effect::Shake(shake) => {
                let offset = shake_offset(
                    *shake,
                    active.until_ms,
                    now_ms,
                    [extent.width, extent.height],
                );
                list.push(surface(target.color, extent, offset, 1.0));
            }
            Effect::Transition {
                kind, duration_ms, ..
            } => {
                let kind = *kind;
                let progress = transition_progress(*duration_ms, active.until_ms, now_ms);
                let stage = [extent.width, extent.height];
                if matches!(kind, 16 | 17) {
                    let (phase, texture) = if kind == 16 {
                        (progress, self.previous)
                    } else {
                        (1.0 - progress, Some(target.color))
                    };
                    if let Some(texture) = texture {
                        let block_size = (1u32 << (phase * 6.0).ceil() as u32) as f32;
                        let mut command = surface(texture, extent, [0, 0], 1.0);
                        command.shader = Some(ShaderEffect {
                            name: SPRITE_MOSAIC_SHADER.into(),
                            uniforms: [("block_size".into(), vec![block_size])].into(),
                            mask_texture: None,
                            user_texture: None,
                        });
                        list.push(command);
                    }
                } else if let Some([old_offset, new_offset]) = scroll_offsets(kind, progress, stage)
                {
                    if let Some(previous) = self.previous {
                        list.push(surface(previous, extent, old_offset, 1.0));
                    }
                    list.push(surface(target.color, extent, new_offset, 1.0));
                } else {
                    if let Some(previous) = self.previous {
                        list.push(surface(previous, extent, [0, 0], 1.0));
                    }
                    if matches!(kind, 2..=9) {
                        for rect in reveal_rects(kind, progress, stage) {
                            let mut command = surface(target.color, extent, [0, 0], 1.0);
                            command.clip_bounds = Some(rect.map(|coordinate| coordinate as f32));
                            list.push(command);
                        }
                    } else if let Some(mask) = self.mask {
                        let mut command = surface(target.color, extent, [0, 0], 1.0);
                        command.shader = Some(ShaderEffect {
                            name: SPRITE_RULE_REVEAL_SHADER.into(),
                            uniforms: [
                                ("progress".into(), vec![progress]),
                                ("soft".into(), vec![if kind == 18 { 1.0 } else { 0.0 }]),
                            ]
                            .into(),
                            mask_texture: Some(mask),
                            user_texture: None,
                        });
                        list.push(command);
                    } else {
                        list.push(surface(target.color, extent, [0, 0], progress));
                    }
                }
            }
        }
        draw_frame(gpu, FrameTarget::Main, &list, BLACK)?;
        Ok(())
    }
}

fn draw_scene(
    gpu: &mut dyn GpuBackend,
    textures: &mut FrameTextures,
    output: FrameTarget,
    frame: SceneFrame<'_>,
    filter: Option<SceneFilterPass>,
    extent: Extent2D,
    filter_target: &mut Option<RenderTarget>,
) -> Result<(), String> {
    let Some(filter) = filter else {
        textures.draw(gpu, output, frame)?;
        return Ok(());
    };
    let target = if let Some(target) = *filter_target {
        target
    } else {
        let desc = RenderTargetDesc::sampled_rgba8(extent.width, extent.height);
        let target = gpu.create_render_target("rnscripter-scene-filter", desc)?;
        *filter_target = Some(target);
        target
    };
    textures.with_textures(gpu, frame.draw, &frame.textures, |gpu, draw| {
        let (prefix, overlays) = draw.commands.split_at(filter.prefix_len);
        let prefix = DrawList {
            commands: prefix.to_vec(),
            ..Default::default()
        };
        draw_frame(gpu, FrameTarget::Offscreen(target.id), &prefix, frame.pass)?;
        let mut composite = surface(target.color, extent, [0, 0], 1.0);
        let negative = filter.filter.negative;
        if let Some(tint) = filter.filter.monochrome {
            composite.color.multiply = tint.map(|channel| f32::from(channel) / 255.0);
            composite.color.negative = negative == NegativeFilter::AfterMonochrome;
            composite.shader = Some(ShaderEffect {
                name: SPRITE_MONOCHROME_SHADER.into(),
                uniforms: [(
                    "invert_input".into(),
                    vec![f32::from(negative == NegativeFilter::BeforeMonochrome)],
                )]
                .into(),
                mask_texture: None,
                user_texture: None,
            });
        } else {
            composite.color.negative = negative != NegativeFilter::Off;
        }
        let mut list = DrawList::new();
        list.push(composite);
        for overlay in overlays {
            list.push(overlay.clone());
        }
        draw_frame(gpu, output, &list, BLACK)?;
        Ok(())
    })
}

fn upload_mask(
    gpu: &mut dyn GpuBackend,
    assets: &Assets,
    path: &str,
    extent: Extent2D,
) -> Result<TextureId, String> {
    let bytes = assets.read(path)?;
    let mask = decode_rule_mask(&bytes, [extent.width, extent.height])
        .map_err(|error| error.to_string())?;
    let rgba: Vec<_> = mask
        .into_iter()
        .flat_map(|level| [level, level, level, 255])
        .collect();
    let desc = TextureDesc::sampled_rgba8(extent.width, extent.height);
    gpu.create_texture(
        "rnscripter-transition-mask",
        desc,
        TextureData::Rgba8(&rgba),
    )
}

fn surface(texture: TextureId, extent: Extent2D, [x, y]: [i32; 2], opacity: f32) -> DrawCommand {
    let size = TextureInfo {
        width: extent.width,
        height: extent.height,
    };
    let mut command = DrawCommand {
        texture,
        size,
        transform: Default::default(),
        opacity,
        blend: BlendMode::Alpha,
        color: Default::default(),
        clip: ClipRect::full(size),
        clip_bounds: None,
        shader: None,
        mesh: None,
        stencil: None,
        native_emote: None,
    };
    command.transform.translation = [x as f32, y as f32].into();
    command
}

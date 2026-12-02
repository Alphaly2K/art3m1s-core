// SPDX-License-Identifier: MPL-2.0

use std::collections::HashSet;

use art3m1s_render::{BlendMode, Extent2D, SPRITE_PIXEL_COPY_SHADER, ShaderEffect};
use glam::{Affine2, Vec2};
use rnscripter::{ImageTransparency, ScreenBlit};

use super::{FrameAssets, Projection};

impl<A: FrameAssets> Projection<'_, A> {
    pub(super) fn screen_blits(
        &mut self,
        blits: &[ScreenBlit],
        extent: Extent2D,
    ) -> Result<(), String> {
        let mut covered = HashSet::new();
        let mut commands = Vec::new();
        for blit in blits.iter().rev() {
            let [dx, dy, dw, dh] = blit.destination.map(i64::from);
            let [sx, sy, sw, sh] = blit.source.map(i64::from);
            if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
                continue;
            }
            let mut left = dx.min(dx + dw).max(0);
            let mut top = dy.min(dy + dh).max(0);
            let mut right = dx.max(dx + dw).min(i64::from(extent.width));
            let mut bottom = dy.max(dy + dh).min(i64::from(extent.height));
            if left >= right || top >= bottom || covered.contains(&[left, top, right, bottom]) {
                continue;
            }
            let Some(mut quad) = self.image(&blit.image, ImageTransparency::Copy, 0)? else {
                continue;
            };
            if dw == sw && dh == sh && dw > 0 && dh > 0 {
                left = left.max(dx - sx);
                top = top.max(dy - sy);
                right = right.min(dx - sx + i64::from(quad.info.width));
                bottom = bottom.min(dy - sy + i64::from(quad.info.height));
            }
            if left >= right || top >= bottom || !covered.insert([left, top, right, bottom]) {
                continue;
            }
            quad.clip.quad_size = [(right - left) as f32, (bottom - top) as f32];
            let mut command = quad.command(
                Affine2::from_translation(Vec2::new(left as f32, top as f32)),
                [1.; 4],
            );
            command.blend = BlendMode::Opaque;
            command.shader = Some(ShaderEffect {
                name: SPRITE_PIXEL_COPY_SHADER.into(),
                uniforms: [
                    ("source".into(), blit.source.map(|v| v as f32).into()),
                    (
                        "destination".into(),
                        blit.destination.map(|v| v as f32).into(),
                    ),
                ]
                .into(),
                mask_texture: None,
                user_texture: None,
            });
            commands.push(command);
        }
        for command in commands.into_iter().rev() {
            self.push(command);
        }
        Ok(())
    }
}

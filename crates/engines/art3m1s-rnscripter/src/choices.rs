// SPDX-License-Identifier: MPL-2.0

use art3m1s_render::host::SceneFrame;
use art3m1s_render::{DrawCommand, Extent2D};
use glam::{Affine2, Vec2};
use rnscripter::{Background, DialogueGlyph, Input, Scene, TextDirection, TextWindow};

use super::{FrameAssets, Projection, Quad, color};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChoiceArea {
    /// Left, top, width, and height in script coordinates.
    pub rect: [i32; 4],
    pub input: Input,
}

impl ChoiceArea {
    pub fn contains(self, x: i32, y: i32) -> bool {
        let [left, top, width, height] = self.rect;
        let x = i64::from(x) - i64::from(left);
        let y = i64::from(y) - i64::from(top);
        (0..i64::from(width)).contains(&x) && (0..i64::from(height)).contains(&y)
    }
}

/// A scene projection with compositing effects and script-space choice hit areas.
pub struct InteractiveFrame<'a> {
    pub frame: SceneFrame<'a>,
    /// The color filter, also included in `effects`.
    pub filter: Option<super::SceneFilterPass>,
    /// Effects in compositing order. Each effect takes the scene composed so far.
    pub effects: Vec<super::SceneEffectPass>,
    pub choice_areas: Vec<ChoiceArea>,
}

impl InteractiveFrame<'_> {
    /// Return the input corresponding to the topmost choice at this point.
    pub fn choice_at(&self, x: i32, y: i32) -> Option<Input> {
        self.choice_areas
            .iter()
            .rev()
            .find(|area| area.contains(x, y))
            .map(|area| area.input)
    }
}

impl<A: FrameAssets> Projection<'_, A> {
    pub(super) fn choices(
        &mut self,
        scene: &Scene,
        extent: Extent2D,
        options: &[String],
        focused: Option<usize>,
    ) -> Vec<ChoiceArea> {
        let mut areas = Vec::new();
        let viewport = [extent.width, extent.height].map(|value| value.min(i32::MAX as u32) as i32);
        for (&id, button) in &scene.choice_buttons {
            let mut window = caption_window(button.position, button.font_size.map(i32::from));
            window.grid[button.direction.inline_axis()] = i32::MAX;
            let mut caption = self.caption(
                button.presentation_caption(),
                &window,
                button.direction,
                scene.dialogue_font.as_deref(),
                button.label_color(),
                None,
            );
            caption.anchor(button.position);
            if let Some(bounds) = caption
                .bounds
                .and_then(|bounds| bounds.in_viewport(viewport))
            {
                areas.push(ChoiceArea {
                    rect: bounds.rect(),
                    input: Input::Button(id),
                });
            }
            caption.draw.into_iter().for_each(|draw| self.push(draw));
        }

        let [width, height] = viewport;
        if options.is_empty() || width == 0 || height == 0 {
            return areas;
        }
        let (origin, size, advance, right) = match &scene.text_window {
            Some(window) => {
                let size = window.font_size.map(|value| value.clamp(1, 256));
                let pitch = std::array::from_fn::<_, 2, _>(|axis| {
                    size[axis].saturating_add(window.spacing[axis]).max(1)
                });
                let origin = std::array::from_fn(|axis| {
                    window.origin[axis]
                        .saturating_add(pitch[axis].saturating_mul(scene.text_cursor[axis]))
                });
                (origin, size, pitch[1].max(size[1] + 4), width)
            }
            None => ([width / 6, height / 3], [23; 2], 36, width - width / 6),
        };
        let x = origin[0].clamp(0, width - 1);
        let mut y = origin[1].clamp(0, height.saturating_sub(advance).max(0));
        for (index, label) in options.iter().enumerate() {
            if y >= height {
                break;
            }
            let mut window = caption_window([x.saturating_add(8), y.saturating_add(2)], size);
            window.grid[0] = right
                .saturating_sub(x)
                .saturating_sub(16)
                .saturating_div(size[0])
                .max(1);
            let caption = self.caption(
                label,
                &window,
                TextDirection::Horizontal,
                scene.dialogue_font.as_deref(),
                scene.choice_color(focused == Some(index)),
                None,
            );
            let [left, top, right, bottom] = caption.bounds.map_or([x, y, x, y], |bounds| bounds.0);
            let area = Bounds([
                x.min(left),
                y.min(top),
                right.saturating_add(8),
                y.saturating_add(advance).max(bottom.saturating_add(2)),
            ]);
            y = area.0[3];
            if let Some(visible) = area.in_viewport(viewport) {
                let [x, y, width, height] = visible.rect();
                let tint = if focused == Some(index) {
                    color([46, 79, 100], 224)
                } else {
                    color([12, 20, 30], 220)
                };
                self.push(Quad::solid([width as f32, height as f32]).command(
                    Affine2::from_translation(Vec2::new(x as f32, y as f32)),
                    tint,
                ));
                areas.push(ChoiceArea {
                    rect: visible.rect(),
                    input: Input::Choose(index),
                });
            }
            caption.draw.into_iter().for_each(|draw| self.push(draw));
        }
        areas
    }

    pub(super) fn caption(
        &mut self,
        label: &str,
        window: &TextWindow,
        direction: TextDirection,
        font: Option<&str>,
        rgb: [u8; 3],
        clip: Option<[i32; 4]>,
    ) -> Caption {
        let mut caption = Caption::default();
        let font = self.assets.dialogue_font(font);
        let axis = direction.inline_axis();
        let _ = window.position_text(label, [0, 0], direction, |character, origin| {
            if let Some([_, top, _, height]) = clip
                && origin[1] >= top.saturating_add(height)
            {
                return Err(());
            }
            let size = window.font_size;
            let mut cell = size;
            if character.is_ascii() || ('\u{ff61}'..='\u{ff9f}').contains(&character) {
                cell[axis] = (cell[axis] / 2).max(1);
            }
            caption.include(origin, cell);
            let glyph = DialogueGlyph {
                character,
                origin,
                size,
                font,
                color: rgb,
                link: None,
                advance: cell[axis],
            };
            if let Some(raster) = self.assets.glyph(glyph, direction, window.bold)
                && let Some(quad) = self.bind(raster.texture, 1, 0)
            {
                let position =
                    std::array::from_fn(|axis| origin[axis].saturating_add(raster.offset[axis]));
                caption.include(position, quad.clip.quad_size.map(|size| size as i32));
                let transform =
                    Affine2::from_translation(Vec2::from_array(position.map(|axis| axis as f32)));
                let mut command = quad.command(transform, color(rgb, 255));
                command.clip_bounds = clip.map(|rect| rect.map(|value| value as f32));
                caption.draw.push(command);
            }
            Ok(())
        });
        caption
    }
}

pub(super) fn caption_window(origin: [i32; 2], font_size: [i32; 2]) -> TextWindow {
    TextWindow {
        origin,
        grid: [1; 2],
        font_size: font_size.map(|axis| axis.max(1)),
        spacing: [0; 2],
        char_delay_ms: 0,
        bold: false,
        shadow: false,
        surface: Background::Color([255; 3]),
        bounds: [0; 4],
        bounds_image: None,
    }
}

#[derive(Default)]
pub(super) struct Caption {
    bounds: Option<Bounds>,
    pub(super) draw: Vec<DrawCommand>,
}

impl Caption {
    fn include(&mut self, [x, y]: [i32; 2], [width, height]: [i32; 2]) {
        let right = x.saturating_add(width);
        let bottom = y.saturating_add(height);
        let bounds = match self.bounds {
            Some(Bounds([a, b, c, d])) => [a.min(x), b.min(y), c.max(right), d.max(bottom)],
            None => [x, y, right, bottom],
        };
        self.bounds = Some(Bounds(bounds));
    }

    fn anchor(&mut self, [x, y]: [i32; 2]) {
        let Some(Bounds([left, top, right, bottom])) = self.bounds else {
            return;
        };
        let offset = Vec2::new(x.saturating_sub(left) as f32, y.saturating_sub(top) as f32);
        for draw in &mut self.draw {
            draw.transform.translation += offset;
        }
        self.bounds = Some(Bounds([
            x,
            y,
            x.saturating_add(right.saturating_sub(left)),
            y.saturating_add(bottom.saturating_sub(top)),
        ]));
    }
}

#[derive(Clone, Copy)]
struct Bounds([i32; 4]);

impl Bounds {
    fn in_viewport(self, [width, height]: [i32; 2]) -> Option<Self> {
        let [left, top, right, bottom] = self.0;
        let [left, top] = [left.max(0), top.max(0)];
        let [right, bottom] = [right.min(width), bottom.min(height)];
        (left < right && top < bottom).then_some(Self([left, top, right, bottom]))
    }

    fn rect(self) -> [i32; 4] {
        let [left, top, right, bottom] = self.0;
        [left, top, right - left, bottom - top]
    }
}

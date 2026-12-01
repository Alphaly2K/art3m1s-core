// SPDX-License-Identifier: MPL-2.0

use art3m1s_render::Extent2D;
use glam::{Affine2, Vec2};
use rnscripter::{Input, Scene, TextDirection};

use super::choices::caption_window;
use super::{ChoiceArea, FrameAssets, InteractiveFrame, Projection, Quad, color, project_scene};

/// A menu label and whether it currently accepts input.
pub struct MenuRow<'a> {
    pub text: &'a str,
    pub enabled: bool,
}

/// Overlay a menu on the scene. Enabled rows yield `Input::Choose` with their menu index.
pub fn project_menu_frame<'a>(
    scene: &Scene,
    extent: Extent2D,
    assets: &'a impl FrameAssets,
    title: &str,
    rows: &[MenuRow<'_>],
    selected: Option<usize>,
) -> Result<InteractiveFrame<'a>, String> {
    let (mut scope, _) = project_scene(scene, extent, assets, &[], None)?;
    let choice_areas = scope.menu(
        extent,
        title,
        rows,
        selected,
        scene.dialogue_font.as_deref(),
    );
    Ok(InteractiveFrame {
        frame: scope.frame,
        choice_areas,
    })
}

impl<A: FrameAssets> Projection<'_, A> {
    fn menu(
        &mut self,
        extent: Extent2D,
        title: &str,
        rows: &[MenuRow<'_>],
        selected: Option<usize>,
        font: Option<&str>,
    ) -> Vec<ChoiceArea> {
        let [width, height] =
            [extent.width, extent.height].map(|axis| axis.min(i32::MAX as u32) as i32);
        if width == 0 || height == 0 {
            return Vec::new();
        }

        self.menu_rect([0, 0, width, height], color([0; 3], 144));
        let has_title = !title.is_empty();
        let lines = rows
            .len()
            .saturating_add(usize::from(has_title))
            .min(i32::MAX as usize) as i32;
        if lines == 0 {
            return Vec::new();
        }

        let panel_width = (width - width / 4).min(544);
        let padding = (height / 48).min((panel_width - 1) / 2).min(10);
        let inner_width = panel_width - 2 * padding;
        let available_height = height - 2 * (height / 20 + padding);
        let line_height = (available_height / lines).clamp(1, 36);
        let visible_lines = lines.min(available_height / line_height);
        let panel_height = visible_lines * line_height + 2 * padding;
        let panel_x = (width - panel_width) / 2;
        let panel_y = (height - panel_height) / 2;
        self.menu_rect(
            [panel_x, panel_y, panel_width, panel_height],
            color([22, 31, 40], 242),
        );

        let x = panel_x + padding;
        let mut y = panel_y + padding;
        if has_title {
            self.menu_caption(
                title,
                [x, y, inner_width, line_height],
                font,
                [240, 242, 244],
            );
            y += line_height;
        }
        let visible_rows = visible_lines.saturating_sub(i32::from(has_title)) as usize;
        let mut choice_areas = Vec::new();
        for (index, row) in rows.iter().take(visible_rows).enumerate() {
            let rect = [x, y, inner_width, line_height];
            let text_color = if !row.enabled {
                [129, 143, 152]
            } else if selected == Some(index) {
                self.menu_rect(rect, color([54, 85, 108], 255));
                [255; 3]
            } else {
                [222, 229, 235]
            };
            self.menu_caption(row.text, rect, font, text_color);
            if row.enabled {
                choice_areas.push(ChoiceArea {
                    rect,
                    input: Input::Choose(index),
                });
            }
            y += line_height;
        }
        choice_areas
    }

    fn menu_rect(&mut self, [x, y, width, height]: [i32; 4], tint: [f32; 4]) {
        self.push(Quad::solid([width as f32, height as f32]).command(
            Affine2::from_translation(Vec2::new(x as f32, y as f32)),
            tint,
        ));
    }

    fn menu_caption(&mut self, text: &str, rect: [i32; 4], font: Option<&str>, rgb: [u8; 3]) {
        let [x, y, width, height] = rect;
        let size = (height - 4).clamp(1, 23);
        let inset = (width / 16).min(8);
        let [x, y] = [x + inset, y + (height - size) / 2];
        let mut window = caption_window([x, y], [size; 2]);
        window.grid[0] = ((width - 2 * inset) / size).max(1);
        let text = text.lines().next().unwrap_or_default();
        let mut units = 0;
        let max_units = window.grid[0] * 2;
        let end = text
            .char_indices()
            .find_map(|(offset, character)| {
                units += if character.is_ascii() || ('\u{ff61}'..='\u{ff9f}').contains(&character) {
                    1
                } else {
                    2
                };
                (units > max_units).then_some(offset)
            })
            .unwrap_or(text.len());
        let caption = self.caption(&text[..end], &window, TextDirection::Horizontal, font, rgb);
        for mut command in caption.draw {
            command.clip_bounds = Some(rect.map(|value| value as f32));
            self.push(command);
        }
    }
}

#[cfg(test)]
mod tests {
    use art3m1s_render::TextureId;
    use art3m1s_render::host::{FramePixels, FrameTexture};
    use rnscripter::DialogueGlyph;
    use std::borrow::Cow;

    use super::*;
    use crate::{GlyphTexture, ImageSource};

    struct LabelAssets;

    impl FrameAssets for LabelAssets {
        fn image(&self, _: ImageSource<'_>) -> Option<FrameTexture<'_>> {
            None
        }

        fn glyph(
            &self,
            _: DialogueGlyph<'_>,
            _: TextDirection,
            _: bool,
        ) -> Option<GlyphTexture<'_>> {
            Some(GlyphTexture {
                texture: FrameTexture {
                    id: TextureId(1),
                    extent: Extent2D::new(1, 1),
                    revision: Some(0),
                    pixels: FramePixels::Rgba8(Cow::Borrowed(&[255; 4])),
                },
                offset: [0; 2],
            })
        }
    }

    #[test]
    fn slot_menu_fits_navigation_and_keeps_disabled_rows_out_of_hit_testing() {
        let rows: Vec<_> = (0..12)
            .map(|index| MenuRow {
                text: "A",
                enabled: index != 1,
            })
            .collect();
        let frame = project_menu_frame(
            &Scene::default(),
            Extent2D::new(320, 240),
            &LabelAssets,
            "A",
            &rows,
            Some(2),
        )
        .unwrap();
        assert_eq!(frame.choice_areas.len(), 11);
        let [left, top, width, height] = frame.choice_areas[0].rect;
        let x = left + width / 2;
        assert_eq!(frame.choice_at(x, top - height / 2), None);
        assert_eq!(frame.choice_at(x, top + height / 2), Some(Input::Choose(0)));
        assert_eq!(frame.choice_at(x, top + height + height / 2), None);
        assert_eq!(
            frame.choice_at(x, top + 2 * height + height / 2),
            Some(Input::Choose(2))
        );
        let [_, last_y, _, last_height] = frame.choice_areas.last().unwrap().rect;
        assert!(last_y + last_height <= 240);
        assert_eq!(
            frame.choice_at(x, last_y + last_height / 2),
            Some(Input::Choose(11))
        );
        assert_eq!(
            frame
                .frame
                .draw
                .commands
                .iter()
                .filter(|command| command.texture == TextureId(1))
                .count(),
            13
        );
    }
}

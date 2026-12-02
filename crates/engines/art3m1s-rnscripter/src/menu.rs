// SPDX-License-Identifier: MPL-2.0

use art3m1s_render::Extent2D;
use glam::{Affine2, Vec2};
use rnscripter::{Input, MenuSelectColors, MenuWindowStyle, Scene, TextDirection};

use super::choices::caption_window;
use super::{ChoiceArea, FrameAssets, InteractiveFrame, Projection, Quad, color, project_scene};

/// A menu label and whether it currently accepts input.
pub struct MenuRow<'a> {
    pub text: &'a str,
    pub enabled: bool,
}

/// Menu content and optional script styling.
pub struct MenuView<'a> {
    pub title: &'a str,
    pub body: Option<&'a str>,
    pub body_color: Option<[u8; 3]>,
    pub rows: &'a [MenuRow<'a>],
    pub selected: Option<usize>,
    pub colors: Option<MenuSelectColors>,
    pub window_style: Option<MenuWindowStyle>,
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
    project_menu_frame_with_body(scene, extent, assets, title, None, rows, selected)
}

/// Overlay a menu with optional wrapped text between the heading and its rows.
/// Text is clipped to the available area above the input rows.
pub fn project_menu_frame_with_body<'a>(
    scene: &Scene,
    extent: Extent2D,
    assets: &'a impl FrameAssets,
    title: &str,
    body: Option<&str>,
    rows: &[MenuRow<'_>],
    selected: Option<usize>,
) -> Result<InteractiveFrame<'a>, String> {
    project_menu_frame_with_body_at(scene, extent, assets, title, body, rows, selected, 0)
}

/// Overlay a menu while displaying effects at the given script time.
#[allow(clippy::too_many_arguments)]
pub fn project_menu_frame_with_body_at<'a>(
    scene: &Scene,
    extent: Extent2D,
    assets: &'a impl FrameAssets,
    title: &str,
    body: Option<&str>,
    rows: &[MenuRow<'_>],
    selected: Option<usize>,
    now_ms: u64,
) -> Result<InteractiveFrame<'a>, String> {
    project_menu_frame_at(
        scene,
        extent,
        assets,
        MenuView {
            title,
            body,
            body_color: None,
            rows,
            selected,
            colors: None,
            window_style: None,
        },
        now_ms,
    )
}

/// Overlay a styled menu at the given script time.
pub fn project_menu_frame_at<'a>(
    scene: &Scene,
    extent: Extent2D,
    assets: &'a impl FrameAssets,
    view: MenuView<'_>,
    now_ms: u64,
) -> Result<InteractiveFrame<'a>, String> {
    let (mut scope, _) = project_scene(scene, extent, assets, &[], None, now_ms)?;
    let choice_areas = scope.menu(extent, view, scene);
    Ok(scope.finish(choice_areas))
}

impl<A: FrameAssets> Projection<'_, A> {
    fn menu(&mut self, extent: Extent2D, view: MenuView<'_>, scene: &Scene) -> Vec<ChoiceArea> {
        let MenuView {
            title,
            body,
            body_color,
            rows,
            selected,
            colors,
            window_style,
        } = view;
        let font = scene.dialogue_font.as_deref();
        let colors = colors.unwrap_or(MenuSelectColors {
            selected: [255; 3],
            normal: [222, 229, 235],
            unavailable: [129, 143, 152],
        });
        let [width, height] =
            [extent.width, extent.height].map(|axis| axis.min(i32::MAX as u32) as i32);
        if width == 0 || height == 0 {
            return Vec::new();
        }

        self.menu_rect([0, 0, width, height], color([0; 3], 144));
        let has_title = !title.is_empty();
        let body = body.filter(|text| !text.trim().is_empty());
        let lines = rows
            .len()
            .saturating_add(usize::from(has_title))
            .min(i32::MAX as usize) as i32;
        if lines == 0 && body.is_none() {
            return Vec::new();
        }

        let panel_width = (width - width / 4).min(544);
        let padding = (height / 48).min((panel_width - 1) / 2).min(10);
        let inner_width = panel_width - 2 * padding;
        let available_height = height - 2 * (height / 20 + padding);
        let reserved_lines = if body.is_some() { 3 } else { 0 };
        let row_limit = (available_height / lines.saturating_add(reserved_lines)).max(1);
        let line_height = window_style.map_or(row_limit.min(36), |style| {
            style.font_size[1]
                .saturating_add(style.spacing[1])
                .saturating_add(6)
                .clamp(1, row_limit)
        });
        let visible_lines = lines.min(available_height / line_height);
        let rows_height = visible_lines * line_height;
        let body_height = if body.is_some() {
            available_height - rows_height
        } else {
            0
        };
        let panel_height = rows_height + body_height + 2 * padding;
        let panel_x = (width - panel_width) / 2;
        let panel_y = (height - panel_height) / 2;
        self.menu_rect(
            [panel_x, panel_y, panel_width, panel_height],
            color(window_style.map_or([22, 31, 40], |style| style.color), 242),
        );

        let x = panel_x + padding;
        let mut y = panel_y + padding;
        if has_title {
            self.menu_caption(
                title,
                [x, y, inner_width, line_height],
                scene,
                [240, 242, 244],
                window_style,
            );
            y += line_height;
        }
        if let Some(text) = body.filter(|_| body_height > 0) {
            self.menu_body(
                text,
                [x, y, inner_width, body_height],
                font,
                body_color.unwrap_or([222, 229, 235]),
            );
            y += body_height;
        }
        let visible_rows = visible_lines.saturating_sub(i32::from(has_title)) as usize;
        let mut choice_areas = Vec::new();
        for (index, row) in rows.iter().take(visible_rows).enumerate() {
            let rect = [x, y, inner_width, line_height];
            let text_color = if !row.enabled {
                colors.unavailable
            } else if selected == Some(index) {
                self.menu_rect(rect, color([54, 85, 108], 255));
                colors.selected
            } else {
                colors.normal
            };
            self.menu_caption(row.text, rect, scene, text_color, window_style);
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

    fn menu_caption(
        &mut self,
        text: &str,
        rect: [i32; 4],
        scene: &Scene,
        rgb: [u8; 3],
        style: Option<MenuWindowStyle>,
    ) {
        let [x, y, width, height] = rect;
        let max_height = (height - 4).max(1);
        let size = style.map_or([max_height.min(23); 2], |style| {
            let [width, height] = style.font_size.map(|size| size.clamp(1, 256));
            let fitted_height = height.min(max_height);
            [(width * fitted_height / height).max(1), fitted_height]
        });
        let inset = (width / 16).min(8);
        let mut window = caption_window([x + inset, y + (height - size[1]) / 2], size);
        if let Some(style) = style {
            window.spacing = style.spacing;
            window.bold = style.bold;
            window.shadow = style.shadow;
        }
        let pitch = size[0].saturating_add(window.spacing[0]).max(1);
        window.grid[0] = ((width - 2 * inset) / pitch).max(1);
        let text = text.lines().next().unwrap_or_default();
        let mut units = 0;
        let max_units = window.grid[0].saturating_mul(2);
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
        let caption = self.caption(
            &text[..end],
            &window,
            TextDirection::Horizontal,
            scene.dialogue_font.as_deref(),
            rgb,
            Some(rect),
        );
        let shadow_offset = Vec2::from_array(scene.text_shadow_offset.map(|axis| axis as f32));
        let [r, g, b, _] = color([20, 17, 18], 255);
        for draw in caption.draw {
            if window.shadow {
                let mut shadow = draw.clone();
                shadow.transform.translation += shadow_offset;
                shadow.color.multiply = [r, g, b];
                self.push(shadow);
            }
            self.push(draw);
        }
    }

    fn menu_body(&mut self, text: &str, rect: [i32; 4], font: Option<&str>, color: [u8; 3]) {
        let [x, y, width, height] = rect;
        let size = height.clamp(1, 16);
        let inset = (width / 16).min(8);
        let mut window = caption_window([x + inset, y], [size; 2]);
        window.grid[0] = ((width - 2 * inset) / size).max(1);
        window.spacing[1] = 3;
        let caption = self.caption(
            text,
            &window,
            TextDirection::Horizontal,
            font,
            color,
            Some(rect),
        );
        caption.draw.into_iter().for_each(|draw| self.push(draw));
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
    fn slot_menu_keeps_disabled_labels_visible_without_making_them_clickable() {
        let rows: Vec<_> = (0..12)
            .map(|index| MenuRow {
                text: "A",
                enabled: index != 1,
            })
            .collect();
        let frame = project_menu_frame_at(
            &Scene::default(),
            Extent2D::new(320, 240),
            &LabelAssets,
            MenuView {
                title: "A",
                body: None,
                body_color: None,
                rows: &rows,
                selected: Some(2),
                colors: Some(MenuSelectColors {
                    selected: [255, 0, 0],
                    normal: [0, 255, 0],
                    unavailable: [0, 0, 255],
                }),
                window_style: None,
            },
            0,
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
        let labels: Vec<_> = frame
            .frame
            .draw
            .commands
            .iter()
            .filter(|command| command.texture == TextureId(1))
            .map(|command| command.color.multiply)
            .collect();
        assert_eq!(labels.len(), 13);
        assert_eq!(labels[1..4], [[0., 1., 0.], [0., 0., 1.], [1., 0., 0.]]);
    }

    #[test]
    fn taller_script_menu_extends_the_clickable_rows() {
        let rows = ["History", "Resume"].map(|text| MenuRow {
            text,
            enabled: true,
        });
        let scene = Scene::default();
        let extent = Extent2D::new(640, 480);
        let default = project_menu_frame(&scene, extent, &LabelAssets, "", &rows, Some(0)).unwrap();
        assert_eq!(default.choice_at(320, 290), None);

        let styled = project_menu_frame_at(
            &scene,
            extent,
            &LabelAssets,
            MenuView {
                title: "",
                body: None,
                body_color: None,
                rows: &rows,
                selected: Some(0),
                colors: None,
                window_style: Some(MenuWindowStyle {
                    font_size: [28, 36],
                    spacing: [0, 14],
                    bold: false,
                    shadow: false,
                    color: [0; 3],
                }),
            },
            0,
        )
        .unwrap();
        assert_eq!(styled.choice_at(320, 290), Some(Input::Choose(1)));
    }

    #[test]
    fn lookback_wraps_utf8_and_keeps_navigation_below_the_body() {
        let rows = ["Previous", "Next", "Back"].map(|text| MenuRow {
            text,
            enabled: true,
        });
        let body = format!("{}\n{}", "台詞".repeat(10), "続".repeat(180));
        let frame = project_menu_frame_with_body(
            &Scene::default(),
            Extent2D::new(320, 240),
            &LabelAssets,
            "History",
            Some(&body),
            &rows,
            Some(0),
        )
        .unwrap();
        assert_eq!(frame.choice_areas.len(), rows.len());
        for (index, area) in frame.choice_areas.iter().enumerate() {
            let [x, y, width, height] = area.rect;
            assert!(y >= 0 && y + height <= 240);
            assert_eq!(
                frame.choice_at(x + width / 2, y + height / 2),
                Some(Input::Choose(index))
            );
        }
        let first_row_top = frame.choice_areas[0].rect[1] as f32;
        let mut glyph_rows = frame
            .frame
            .draw
            .commands
            .iter()
            .filter_map(|command| {
                let [_, top, _, height] = command.clip_bounds?;
                (top + height == first_row_top).then_some(command.transform.translation.y)
            })
            .collect::<Vec<_>>();
        assert!(glyph_rows.iter().all(|&y| y < first_row_top));
        assert!(glyph_rows.len() < body.chars().count());
        glyph_rows.dedup();
        assert!(glyph_rows.len() > 2);
    }
}

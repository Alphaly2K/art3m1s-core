// SPDX-License-Identifier: MPL-2.0

#![forbid(unsafe_code)]

mod choices;
mod menu;
mod screen_blits;

pub use choices::{ChoiceArea, InteractiveFrame};
pub use menu::{
    MenuRow, MenuView, project_menu_frame, project_menu_frame_at, project_menu_frame_with_body,
    project_menu_frame_with_body_at,
};

use std::collections::HashSet;

use art3m1s_render::host::{DrawPass, FrameTexture, SceneFrame};
use art3m1s_render::{
    BlendMode, ClipRect, ColorFilter, DrawCommand, DrawList, Extent2D, TextureId, TextureInfo,
};
use glam::{Affine2, Vec2};
use rnscripter::host_effects::{OldMovieFrame, old_movie_frame};
use rnscripter::{
    Background, Button, DialogueGlyph, ImageSpec, ImageTransparency, LayerEffect, Scene,
    SceneFilter, Sprite, StandingPosition, TextDirection, TextImageSpec,
};

/// A Host texture lookup for an image sheet or a rasterized text sprite.
pub enum ImageSource<'a> {
    Raster(ImageSpec<'a>),
    Text(&'a Sprite),
}

pub struct GlyphTexture<'a> {
    pub texture: FrameTexture<'a>,
    /// Top-left position of the bitmap relative to the script's glyph origin.
    pub offset: [i32; 2],
}

/// Provide prepared CPU textures for a frame. An unavailable texture is omitted
/// until the next projection. Each distinct live texture needs a stable, nonzero ID.
pub trait FrameAssets {
    fn image(&self, source: ImageSource<'_>) -> Option<FrameTexture<'_>>;
    /// Choose the default script font for dialogue and captions. Hosts may supply their own.
    fn dialogue_font<'a>(&self, script_font: Option<&'a str>) -> Option<&'a str> {
        script_font
    }
    /// Resolve a text sprite using the scene's default script font when the sprite has no `spfont`.
    fn text_sprite(
        &self,
        sprite: &Sprite,
        _default_font: Option<&str>,
    ) -> Option<FrameTexture<'_>> {
        self.image(ImageSource::Text(sprite))
    }
    fn glyph(
        &self,
        glyph: DialogueGlyph<'_>,
        direction: TextDirection,
        bold: bool,
    ) -> Option<GlyphTexture<'_>>;
}

/// Project the draw commands of a published NScripter scene.
/// Use `project_interactive_frame` to also obtain the optional scene filter.
pub fn project_frame<'a>(
    scene: &Scene,
    extent: Extent2D,
    assets: &'a impl FrameAssets,
) -> Result<SceneFrame<'a>, String> {
    Ok(project_interactive_frame(scene, extent, assets, &[], None)?.frame)
}

/// Project the scene and its choice hit areas in script coordinates.
/// Pass the current `Yield::Choice` labels as `options`, or an empty slice.
pub fn project_interactive_frame<'a>(
    scene: &Scene,
    extent: Extent2D,
    assets: &'a impl FrameAssets,
    options: &[String],
    focused: Option<usize>,
) -> Result<InteractiveFrame<'a>, String> {
    project_interactive_frame_at(scene, extent, assets, options, focused, 0)
}

/// Project effects using the elapsed time of the running script.
pub fn project_interactive_frame_at<'a>(
    scene: &Scene,
    extent: Extent2D,
    assets: &'a impl FrameAssets,
    options: &[String],
    focused: Option<usize>,
    now_ms: u64,
) -> Result<InteractiveFrame<'a>, String> {
    let (scope, choice_areas) = project_scene(scene, extent, assets, options, focused, now_ms)?;
    Ok(scope.finish(choice_areas))
}

/// Draw the frame clear and its first `prefix_len` commands into an offscreen target.
/// Composite that result with `filter`, then draw the remaining commands over it.
#[derive(Clone, Copy)]
pub struct SceneFilterPass {
    pub prefix_len: usize,
    pub filter: SceneFilter,
}

/// Apply an effect after drawing `prefix_len` commands, then continue compositing.
pub struct SceneEffectPass {
    pub prefix_len: usize,
    pub effect: SceneEffect,
}

pub enum SceneEffect {
    Color(SceneFilter),
    OldMovie(OldMovieFrame),
}

fn project_scene<'a, A: FrameAssets>(
    scene: &Scene,
    extent: Extent2D,
    assets: &'a A,
    options: &[String],
    focused: Option<usize>,
    now_ms: u64,
) -> Result<(Projection<'a, A>, Vec<ChoiceArea>), String> {
    let mut scope = Projection {
        assets,
        frame: SceneFrame {
            draw: DrawList::new(),
            textures: Vec::new(),
            pass: DrawPass::Clear(match &scene.background {
                Background::Color(rgb) => color(*rgb, 255),
                Background::Image(_) => [0., 0., 0., 1.],
            }),
        },
        ids: HashSet::new(),
        effects: Vec::new(),
        extent,
        now_ms,
    };
    let view = Vec2::new(extent.width as f32, extent.height as f32);
    if let Background::Image(path) = &scene.background
        && let Some(sheet) = scope.image(path, ImageTransparency::Copy, 0)?
    {
        scope.push(sheet.command(
            Affine2::from_translation(((view - sheet.size()) / 2.).trunc()),
            [1.; 4],
        ));
    }
    if !scene.sprites_hidden {
        for (_, sprite) in scene
            .sprites
            .range((
                std::ops::Bound::Excluded(scene.standing_layer),
                std::ops::Bound::Unbounded,
            ))
            .rev()
        {
            scope.sprite(scene, sprite)?;
        }
    }
    for (position, path) in scene.standing_back_to_front() {
        let opacity = scene.standing_opacity(position);
        if opacity == 0 {
            continue;
        }
        if let Some(sheet) = scope.image(
            path,
            ImageTransparency::KeyTopLeft,
            scene.standing_cell(position),
        )? {
            let [width, height] = sheet.size().to_array();
            let center = match position {
                StandingPosition::Left => (view.x / 4.).trunc(),
                StandingPosition::Center => (view.x / 2.).trunc(),
                StandingPosition::Right => (view.x * 3. / 4.).trunc(),
            };
            let baseline = scene
                .standing_baseline(position)
                .map_or(view.y, |y| y as f32);
            let origin = Vec2::new(center - (width / 2.).trunc(), baseline - height);
            scope.push(sheet.command(
                Affine2::from_translation(origin),
                color([255; 3], opacity),
            ));
        }
    }
    if scene.window_behind_sprites {
        scope.set_filter(scene.filter);
        scope.extended_sprites(scene)?;
        scope.text_window(scene)?;
    }
    if !scene.sprites_hidden {
        for (_, sprite) in scene.sprites.range(..=scene.standing_layer).rev() {
            scope.sprite(scene, sprite)?;
        }
    }
    if !scene.window_behind_sprites {
        scope.extended_sprites(scene)?;
        scope.set_filter(scene.filter);
    }
    for bar in scene.bars.values() {
        let [x, y, width, height] = bar.rect;
        if width > 0 && height > 0 {
            let quad = Quad::solid([width as f32, height as f32]);
            let origin = Vec2::new(x as f32, y as f32);
            scope.push(quad.command(Affine2::from_translation(origin), color(bar.color, 255)));
        }
    }
    for display in scene.number_displays.values() {
        scope.sprite(scene, display)?;
    }
    if !scene.window_behind_sprites {
        scope.text_window(scene)?;
    }
    let choice_areas = scope.choices(scene, extent, options, focused);
    if let (Some(path), Some(button)) = (&scene.button_atlas, scene.selected_button) {
        scope.button(path, button)?;
    }
    scope.screen_blits(&scene.screen_blits, extent)?;
    Ok((scope, choice_areas))
}

struct Projection<'a, A> {
    assets: &'a A,
    frame: SceneFrame<'a>,
    ids: HashSet<TextureId>,
    effects: Vec<SceneEffectPass>,
    extent: Extent2D,
    now_ms: u64,
}

impl<'a, A: FrameAssets> Projection<'a, A> {
    fn finish(self, choice_areas: Vec<ChoiceArea>) -> InteractiveFrame<'a> {
        let filter = self.effects.iter().find_map(|pass| match pass.effect {
            SceneEffect::Color(filter) => Some(SceneFilterPass {
                prefix_len: pass.prefix_len,
                filter,
            }),
            SceneEffect::OldMovie(_) => None,
        });
        InteractiveFrame {
            frame: self.frame,
            filter,
            effects: self.effects,
            choice_areas,
        }
    }

    fn set_filter(&mut self, filter: SceneFilter) {
        if !filter.is_identity() {
            self.effects.push(SceneEffectPass {
                prefix_len: self.frame.draw.commands.len(),
                effect: SceneEffect::Color(filter),
            });
        }
    }

    fn image(
        &mut self,
        path: &str,
        mode: ImageTransparency,
        cell: u16,
    ) -> Result<Option<Quad>, String> {
        let spec = ImageSpec::parse(path, mode)?;
        Ok(self
            .assets
            .image(ImageSource::Raster(spec))
            .and_then(|texture| self.bind(texture, spec.cells, cell)))
    }

    fn sprite(&mut self, scene: &Scene, sprite: &Sprite) -> Result<(), String> {
        if !sprite.visible {
            return Ok(());
        }
        if let Some(layer) = sprite.layer_id() {
            self.old_movie(scene, layer);
            return Ok(());
        }
        if sprite.opacity == 0 {
            return Ok(());
        }
        let quad = if let Some(style) = &sprite.multiline_text {
            self.text_sprite(scene, sprite, style.colors.len())
        } else if TextImageSpec::is_tagged(&sprite.image) {
            self.text_sprite(
                scene,
                sprite,
                TextImageSpec::parse(&sprite.image)?.colors.len(),
            )
        } else {
            self.image(&sprite.image, ImageTransparency::KeyTopLeft, sprite.cell)?
        };
        let Some(quad) = quad else { return Ok(()) };
        let origin = Vec2::new(sprite.x as f32, sprite.y as f32);
        let transform = if let Some(effect) = sprite.transform {
            let scale = Vec2::new(
                effect.scale_percent[0] as f32,
                effect.scale_percent[1] as f32,
            ) / 100.;
            if scale.x == 0. || scale.y == 0. {
                return Ok(());
            }
            Affine2::from_scale_angle_translation(
                scale,
                -(effect.angle_degrees_ccw % 360) as f32 * std::f32::consts::PI / 180.,
                origin,
            ) * Affine2::from_translation(-quad.size() / 2.)
        } else {
            Affine2::from_translation(origin)
        };
        self.push(quad.command(transform, color([255; 3], sprite.opacity)));
        Ok(())
    }

    fn old_movie(&mut self, scene: &Scene, layer: u16) {
        let Some(LayerEffect::OldMovie {
            interval_ms,
            settings: Some(settings),
        }) = scene.layers.get(&layer)
        else {
            return;
        };
        let dust_spec = (settings.dust > 0)
            .then_some(settings.dust_sprite)
            .flatten()
            .and_then(|slot| scene.sprites.get(&slot))
            .filter(|sprite| sprite.layer_id().is_none() && sprite.multiline_text.is_none())
            .and_then(|sprite| ImageSpec::parse(&sprite.image, ImageTransparency::KeyTopLeft).ok());
        let dust_cells = dust_spec.map_or(0, |spec| spec.cells);
        if settings.blur == 0
            && settings.noise == 0
            && settings.glow == 0
            && settings.scratches == 0
            && dust_cells == 0
        {
            return;
        }
        let mut film = old_movie_frame(
            *interval_ms,
            *settings,
            layer,
            self.now_ms,
            [self.extent.width, self.extent.height],
            dust_cells,
        );
        let dust = std::mem::take(&mut film.dust);
        self.effects.push(SceneEffectPass {
            prefix_len: self.frame.draw.commands.len(),
            effect: SceneEffect::OldMovie(film),
        });
        if let Some(spec) = dust_spec {
            for speck in dust {
                if let Some(quad) = self
                    .assets
                    .image(ImageSource::Raster(spec))
                    .and_then(|texture| self.bind(texture, spec.cells, speck.cell))
                {
                    let origin = Vec2::from_array(speck.position.map(|axis| axis as f32));
                    self.push(quad.command(Affine2::from_translation(origin), [1.; 4]));
                }
            }
        }
    }

    fn text_sprite(&mut self, scene: &Scene, sprite: &Sprite, cells: usize) -> Option<Quad> {
        let cells = u16::try_from(cells).ok()?;
        let font = self.assets.dialogue_font(scene.dialogue_font.as_deref());
        let texture = self.assets.text_sprite(sprite, font)?;
        self.bind(texture, cells, sprite.cell)
    }

    fn extended_sprites(&mut self, scene: &Scene) -> Result<(), String> {
        if !scene.extended_sprites_hidden {
            for sprite in scene.extended_sprites.values().rev() {
                self.sprite(scene, sprite)?;
            }
        }
        Ok(())
    }

    fn text_window(&mut self, scene: &Scene) -> Result<(), String> {
        if scene.text_window_visible
            && let Some(window) = &scene.text_window
        {
            let [left, top, right, bottom] = window.bounds;
            let origin = Vec2::new(left as f32, top as f32);
            match &window.surface {
                Background::Color(rgb) if *rgb != [255; 3] => {
                    let default_size = [
                        right.saturating_sub(left).saturating_add(1).max(1),
                        bottom.saturating_sub(top).saturating_add(1).max(1),
                    ];
                    let size = match &window.bounds_image {
                        Some(path) => self
                            .image(path, ImageTransparency::Copy, 0)?
                            .map(|quad| quad.clip.quad_size),
                        None => None,
                    }
                    .unwrap_or(default_size.map(|axis| axis as f32));
                    let quad = Quad::solid(size);
                    self.push(quad.command(Affine2::from_translation(origin), color(*rgb, 104)));
                }
                Background::Image(path) => {
                    if let Some(quad) = self.image(path, ImageTransparency::Copy, 0)? {
                        self.push(quad.command(Affine2::from_translation(origin), [1.; 4]));
                    }
                }
                _ => {}
            }
            let dialogue_font = self.assets.dialogue_font(scene.dialogue_font.as_deref());
            scene.position_dialogue(|glyph| {
                let glyph = DialogueGlyph {
                    font: glyph.font.or(dialogue_font),
                    ..glyph
                };
                if let Some(texture) = self.assets.glyph(glyph, scene.text_direction, window.bold)
                    && let Some(quad) = self.bind(texture.texture, 1, 0)
                {
                    let pos = Vec2::from_array(std::array::from_fn(|idx| {
                        glyph.origin[idx].saturating_add(texture.offset[idx]) as f32
                    }));
                    if window.shadow {
                        let offset =
                            Vec2::from_array(scene.text_shadow_offset.map(|axis| axis as f32));
                        self.push(quad.command(
                            Affine2::from_translation(pos + offset),
                            color([20, 17, 18], 255),
                        ));
                    }
                    self.push(
                        quad.command(Affine2::from_translation(pos), color(glyph.color, 255)),
                    );
                }
                Ok::<(), String>(())
            })?;
        }
        Ok(())
    }

    fn button(&mut self, path: &str, button: Button) -> Result<(), String> {
        let [x, y, width, height] = button.rect;
        let [source_x, source_y] = button.source;
        let (Ok(source_x), Ok(source_y), Ok(width), Ok(height)) = (
            u32::try_from(source_x),
            u32::try_from(source_y),
            u32::try_from(width),
            u32::try_from(height),
        ) else {
            return Ok(());
        };
        if width == 0 || height == 0 {
            return Ok(());
        }
        let Some(mut quad) = self.image(path, ImageTransparency::KeyTopLeft, 0)? else {
            return Ok(());
        };
        if source_x.saturating_add(width) > quad.info.width
            || source_y.saturating_add(height) > quad.info.height
        {
            return Ok(());
        }
        let extent = Vec2::new(quad.info.width as f32, quad.info.height as f32);
        quad.clip = ClipRect {
            uv_offset: (Vec2::new(source_x as f32, source_y as f32) / extent).to_array(),
            uv_scale: (Vec2::new(width as f32, height as f32) / extent).to_array(),
            quad_size: [width as f32, height as f32],
        };
        self.push(quad.command(
            Affine2::from_translation(Vec2::new(x as f32, y as f32)),
            [1.; 4],
        ));
        Ok(())
    }

    fn bind(&mut self, texture: FrameTexture<'a>, cells: u16, cell: u16) -> Option<Quad> {
        if texture.id == TextureId(0) || texture.extent.height == 0 {
            return None;
        }
        let width = texture.extent.width.checked_div(u32::from(cells))?;
        if width == 0 {
            return None;
        }
        let extent = texture.extent;
        let step = width as f32 / extent.width as f32;
        let quad = Quad {
            texture: texture.id,
            info: TextureInfo {
                width: extent.width,
                height: extent.height,
            },
            clip: ClipRect {
                uv_offset: [f32::from(cell.min(cells - 1)) * step, 0.],
                uv_scale: [step, 1.],
                quad_size: [width as f32, extent.height as f32],
            },
        };
        if self.ids.insert(texture.id) {
            self.frame.textures.push(texture);
        }
        Some(quad)
    }

    fn push(&mut self, command: DrawCommand) {
        self.frame.draw.push(command);
    }
}

#[derive(Clone, Copy)]
struct Quad {
    texture: TextureId,
    info: TextureInfo,
    clip: ClipRect,
}

impl Quad {
    fn solid(size: [f32; 2]) -> Self {
        let info = TextureInfo {
            width: 1,
            height: 1,
        };
        Self {
            texture: TextureId(0),
            info,
            clip: ClipRect {
                quad_size: size,
                ..ClipRect::full(info)
            },
        }
    }

    fn size(self) -> Vec2 {
        Vec2::from_array(self.clip.quad_size)
    }

    fn command(self, transform: Affine2, [red, green, blue, opacity]: [f32; 4]) -> DrawCommand {
        DrawCommand {
            texture: self.texture,
            size: self.info,
            transform,
            opacity,
            blend: BlendMode::Alpha,
            color: ColorFilter {
                multiply: [red, green, blue],
                ..ColorFilter::default()
            },
            clip: self.clip,
            clip_bounds: None,
            shader: None,
            mesh: None,
            stencil: None,
            native_emote: None,
        }
    }
}

fn color([r, g, b]: [u8; 3], a: u8) -> [f32; 4] {
    [r, g, b, a].map(|value| f32::from(value) / 255.)
}

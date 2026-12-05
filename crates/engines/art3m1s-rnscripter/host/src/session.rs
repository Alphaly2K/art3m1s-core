// SPDX-License-Identifier: MPL-2.0

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use art3m1s_render::backend::metal::MetalBackend;
use art3m1s_render::host::{FramePixels, FrameTexture, FrameTextures};
use art3m1s_render::{Extent2D, FrameTarget, GpuBackend, NativeSurface, NativeSurfaceKind};
use art3m1s_rnscripter::{
    ChoiceArea, FrameAssets, ImageSource, MenuView, SceneEffect, project_interactive_frame_at,
    project_menu_frame_at,
};
use rnscripter::{
    Background, Button, ButtonKey, ImageSpec, ImageTransparency, Input, Program, Scene,
    SystemRequest, TextWindow, Vm, Yield, read_script_bundle,
};

use rnscripter::host_io::{AssetRequest, Saves, Screenshot, local_time};
use rnscripter::host_menu::MenuModal;

use crate::assets::Assets;
use crate::audio::Playback;
use crate::translation::Translation;

mod effects;
mod menu;

use effects::{TimedEffect, VisualEffects};

const MAX_REQUESTS_PER_TICK: usize = 32;
const INSTRUCTION_BUDGET: usize = 2048;
const SKIP_INTERVAL_MS: u64 = 60;
const KEY_F10: u32 = 121;

#[derive(Default, PartialEq, Eq)]
enum Wait {
    #[default]
    Budget,
    Advance,
    Button,
    Choice(Vec<String>),
    Timer(u64),
    System,
    End,
}

enum MenuContent {
    Standard,
    ScriptPrompt,
    ScriptMenu(Vec<usize>),
    ScriptPanel {
        path: Vec<usize>,
        entry: usize,
        panel: ScriptPanel,
    },
    SaveSlots { saving: bool, page: usize },
    History(usize),
}

#[derive(Clone, Copy)]
enum ScriptPanel {
    Version,
    WaveVolume,
    Fonts { page: usize },
}

pub(crate) struct Session {
    gpu: MetalBackend,
    textures: FrameTextures,
    effects: VisualEffects,
    pub extent: Extent2D,
    assets: Assets,
    audio: Playback,
    saves: Option<Saves>,
    screenshot: Screenshot,
    started: bool,
    paused: bool,
    vm: Vm<'static>,
    translation: Arc<Mutex<Translation>>,
    now: u64,
    input: Option<Input>,
    last_key: Option<u32>,
    held_keys: HashSet<u32>,
    key_release_pending: HashSet<u32>,
    pointer: Option<[i32; 2]>,
    keyboard_button: Option<ButtonHit>,
    hovered_atlas: Option<Button>,
    transparent_hit: Option<([i32; 2], Option<ButtonHit>)>,
    release_pending: [bool; 3],
    menu: Option<MenuModal>,
    menu_content: MenuContent,
    script_font_families: Option<Vec<String>>,
    dialogue_hidden: bool,
    fullscreen_request: Option<bool>,
    skip_at: Option<u64>,
    wait: Wait,
    selected_choice: Option<usize>,
    choices: Vec<ChoiceArea>,
    rendered: Option<Scene>,
    next_effect_update: Option<u64>,
    dirty: bool,
}

impl Session {
    pub fn open(root: &Path) -> Result<Self, String> {
        let translation = Arc::new(Mutex::new(Translation::default()));
        let assets = Assets::new(root, Arc::clone(&translation))?;
        let files = std::fs::read_dir(root)
            .map_err(|error| error.to_string())?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        let (format, script) = read_script_bundle(
            files.iter().filter_map(|name| name.to_str()),
            None,
            |name| assets.read(name),
        )
        .map_err(|error| error.to_string())?;
        let program =
            Program::from_bytes_auto(&script, format).map_err(|error| error.to_string())?;
        let (width, height) = program.screen_size();
        let lookup = Arc::clone(&translation);
        let mut vm = Vm::from_owned(program);
        vm.set_allow_unknown_commands(true);
        vm.set_text_translator(move |source| lookup.lock().ok()?.lookup(source));
        Ok(Self {
            gpu: MetalBackend::new(width, height)?,
            textures: FrameTextures::default(),
            effects: VisualEffects::default(),
            extent: Extent2D::new(width, height),
            assets,
            audio: Playback::new(),
            saves: None,
            screenshot: Screenshot::new(width, height),
            started: false,
            paused: false,
            vm,
            translation,
            now: 0,
            input: None,
            last_key: None,
            held_keys: HashSet::new(),
            key_release_pending: HashSet::new(),
            pointer: None,
            keyboard_button: None,
            hovered_atlas: None,
            transparent_hit: None,
            release_pending: [false; 3],
            menu: None,
            menu_content: MenuContent::Standard,
            script_font_families: None,
            dialogue_hidden: false,
            fullscreen_request: None,
            skip_at: None,
            wait: Wait::Budget,
            selected_choice: None,
            choices: Vec::new(),
            rendered: None,
            next_effect_update: None,
            dirty: true,
        })
    }

    pub fn set_save_directory(&mut self, directory: &Path) -> Result<(), String> {
        if self.started || self.saves.is_some() {
            return Err("set the save directory once before the first tick".into());
        }
        std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        let directory = directory
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let mut saves = Saves::new(directory, &self.vm);
        for result in [
            saves.restore_globals(&mut self.vm),
            saves.restore_label_log(&mut self.vm),
            saves.restore_file_log(&mut self.vm),
        ] {
            if let Err(error) = result {
                crate::report_error(&error.to_string());
            }
        }
        self.saves = Some(saves);
        Ok(())
    }

    pub fn flush(&mut self) -> Result<(), String> {
        if !self.started {
            return Ok(());
        }
        if let Some(saves) = &mut self.saves {
            saves
                .persist_globals(&self.vm)
                .map_err(|error| error.to_string())?;
            saves
                .persist_label_log(&self.vm)
                .map_err(|error| error.to_string())?;
            saves
                .persist_file_log(&self.vm)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    pub fn tick(&mut self, delta_ms: u32) -> Result<i32, String> {
        if self.paused {
            return Ok(0);
        }
        self.started = true;
        if self.menu.is_none() && !self.dialogue_hidden && self.wait != Wait::End {
            self.now = self.now.saturating_add(u64::from(delta_ms));
            self.queue_skip_input();
            let has_input = self.input.is_some();
            let choosing = matches!(self.input, Some(Input::Choose(_)));
            let wait = self.run()?;
            self.last_key = None;
            if wait != self.wait || choosing {
                let preserve_focus = !has_input
                    && matches!((&self.wait, &wait),
                    (Wait::Choice(old), Wait::Choice(next)) if old.len() == next.len());
                if !preserve_focus {
                    self.selected_choice = matches!(wait, Wait::Choice(_)).then_some(0);
                }
                self.cancel_pointer_buttons();
                self.key_release_pending.clear();
                self.transparent_hit = None;
                self.keyboard_button = None;
                self.wait = wait;
                self.dirty = true;
            }
        }
        if self.wait == Wait::End {
            self.flush()?;
            return Ok(2);
        }
        self.update_button_hover();
        let scene = self.vm.scene();
        let effect = match self.wait {
            Wait::Timer(until_ms) => TimedEffect::from_scene(scene, until_ms, self.now),
            _ => None,
        };
        let scene_changed = self.dirty
            || self.rendered.as_ref() != Some(scene)
            || self.effects.active != effect
            || self.next_effect_update.is_some_and(|at| self.now >= at);
        if !scene_changed && effect.is_none() {
            return Ok(0);
        }
        let options = match &self.wait {
            Wait::Choice(labels) if !self.dialogue_hidden => labels.as_slice(),
            _ => &[],
        };
        let display = self.display_scene(scene);
        let display = display.as_ref().unwrap_or(scene);
        let projection = if let Some(menu) = &self.menu {
            let title = menu.title().unwrap_or_default();
            let history_page = match self.menu_content {
                MenuContent::History(index) => self.vm.lookback_pages().nth(index),
                _ => None,
            };
            let body = history_page.as_deref().map(str::trim_end).or(menu.body());
            let (translated_title, translated_body) =
                if matches!(self.menu_content, MenuContent::ScriptPrompt) {
                    let mut translation = self.translation.lock().unwrap();
                    (
                        translation.lookup(title),
                        body.and_then(|text| translation.lookup(text)),
                    )
                } else {
                    (None, None)
                };
            let labels = self.translate_menu_labels(menu);
            project_menu_frame_at(
                display,
                self.extent,
                &self.assets,
                MenuView {
                    title: translated_title.as_deref().unwrap_or(title),
                    body: translated_body.as_deref().or(body),
                    body_color: matches!(self.menu_content, MenuContent::History(_))
                        .then(|| self.vm.lookback_color()),
                    rows: &self.menu_rows(menu, &labels),
                    selected: Some(menu.selected()),
                    colors: self.vm.menu_select_colors(),
                    window_style: self.vm.menu_window_style(),
                },
                self.now,
            )?
        } else {
            project_interactive_frame_at(
                display,
                self.extent,
                &self.assets,
                options,
                self.vm.choice_hover(),
                self.now,
            )?
        };
        self.gpu.begin_access();
        let result = self
            .effects
            .update(
                &mut self.gpu,
                effect,
                self.extent,
                self.rendered.is_some(),
                &self.assets,
            )
            .and_then(|()| {
                self.effects.draw(
                    &mut self.gpu,
                    &mut self.textures,
                    projection.frame,
                    &projection.effects,
                    self.extent,
                    self.now,
                    scene_changed,
                )
            });
        self.gpu.end_access();
        result?;
        self.choices = projection.choice_areas;
        self.rendered = Some(scene.clone());
        self.next_effect_update = projection
            .effects
            .iter()
            .filter_map(|pass| match &pass.effect {
                SceneEffect::OldMovie(film) => Some(film.next_update_ms),
                SceneEffect::Color(_) => None,
            })
            .min();
        self.dirty = false;
        Ok(1)
    }

    pub unsafe fn attach_iosurface(
        &mut self,
        address: usize,
        extent: Extent2D,
    ) -> Result<(), String> {
        if address == 0 || extent != self.extent {
            return Err("shared surface must match the RNScripter stage".into());
        }
        self.gpu.begin_access();
        let result = self.gpu.set_native_surface(NativeSurface {
            kind: NativeSurfaceKind::AppleIoSurface,
            handle: std::ptr::with_exposed_provenance_mut(address),
            extent,
        });
        if result.is_err() {
            self.gpu.clear_native_surface();
        }
        self.gpu.end_access();
        result
    }

    pub fn detach_iosurface(&mut self) {
        self.gpu.begin_access();
        self.gpu.clear_native_surface();
        self.gpu.end_access();
    }

    pub fn present(&mut self) -> Result<(), String> {
        if self.rendered.is_none() {
            return Err("no frame has been drawn".into());
        }
        self.gpu.begin_access();
        let result = self.gpu.present(None);
        self.gpu.end_access();
        result
    }

    pub fn read_rgba(&mut self, capacity: usize) -> Result<Vec<u8>, String> {
        if self.rendered.is_none() {
            return Err("no frame has been drawn".into());
        }
        if capacity < self.extent.rgba8_len().ok_or("frame size overflow")? {
            return Err("pixel buffer is too small".into());
        }
        self.gpu.readback_owned(FrameTarget::Main, self.extent)
    }

    pub fn move_pointer(&mut self, x: i32, y: i32) {
        self.update_pointer(x, y, true);
    }

    pub fn sync_pointer(&mut self, x: i32, y: i32) {
        self.update_pointer(x, y, false);
    }

    fn update_pointer(&mut self, x: i32, y: i32, from_motion: bool) {
        if self.paused {
            return;
        }
        if !self.pointer_in_stage(x, y) {
            self.set_host_pointer_position(x, y);
            return;
        }
        if self.pointer == Some([x, y]) && self.keyboard_button.is_none() {
            return;
        }
        if self.dialogue_hidden {
            return;
        }
        if self.menu.is_some() {
            if from_motion && let Some(Input::Choose(index)) = self.choice_at(x, y) {
                self.select_menu_row(index);
            }
            return;
        }
        self.set_pointer_position(x, y);
        if from_motion && let Some(range) = self.vm.hover_activation_range() {
            let id = self.button_at(x, y);
            if let Some(id) = id.filter(|id| range.contains(id)) {
                self.input.get_or_insert(Input::ButtonHit(id));
            }
        }
        if matches!(self.wait, Wait::Choice(_)) {
            let choice = match self.choice_at(x, y) {
                Some(Input::Choose(index)) => Some(index),
                _ => None,
            };
            if choice.is_some() {
                self.selected_choice = choice;
            }
            self.dirty |= self.vm.set_choice_hover(choice);
        }
    }

    fn pointer_in_stage(&self, x: i32, y: i32) -> bool {
        contains([0, 0], [self.extent.width, self.extent.height], x, y)
    }

    fn set_host_pointer_position(&mut self, x: i32, y: i32) {
        if self.pointer_in_stage(x, y) {
            self.set_pointer_position(x, y);
        } else {
            self.keyboard_button = None;
            if self.pointer.take().is_some() {
                self.transparent_hit = None;
                self.dirty |= self.vm.set_choice_hover(None);
                self.dirty |= self.vm.set_button_pressed(None);
            }
        }
    }

    fn set_pointer_position(&mut self, x: i32, y: i32) {
        self.keyboard_button = None;
        let position = Some([x, y]);
        if self.pointer != position {
            self.transparent_hit = None;
        }
        self.pointer = position;
        self.vm.set_pointer_position([x, y]);
    }

    fn button_focus(&mut self) -> Option<ButtonHit> {
        self.keyboard_button
            .or_else(|| self.pointer.and_then(|[x, y]| self.hit_button(x, y)))
    }

    fn move_button_focus(&mut self, backwards: bool) {
        if self.input.is_some() || self.stop_auto_mode() {
            return;
        }
        let current = self.button_focus().map(ButtonHit::id);
        let mut buttons = Vec::new();
        let mut seen = HashSet::new();
        let stage = [self.extent.width as i32, self.extent.height as i32];
        let mut add = |hit: ButtonHit, [x, y, width, height]: [i32; 4]| {
            let start = [x.max(0), y.max(0)];
            let end = [
                x.saturating_add(width).min(stage[0]),
                y.saturating_add(height).min(stage[1]),
            ];
            if start[0] < end[0] && start[1] < end[1] && seen.insert(hit.id()) {
                let center = std::array::from_fn(|axis| start[axis] + (end[axis] - start[axis]) / 2);
                buttons.push((hit, center));
            }
        };
        let scene = self.vm.scene();
        for &button in &scene.buttons {
            add(ButtonHit::Atlas(button), button.rect);
        }
        if !scene.transparent_button_hits || !scene.sprites_hidden {
            for button in &scene.sprite_buttons {
                if let Some(sprite) = scene.sprites.get(&button.sprite_slot)
                    && (!scene.transparent_button_hits || sprite.visible)
                    && let Some((texture, width, _)) = self.sprite_sheet(sprite, true)
                {
                    let [x, y] = button.hit_origin.unwrap_or([sprite.x, sprite.y]);
                    add(
                        ButtonHit::Control(button.id),
                        [x, y, width as i32, texture.extent.height as i32],
                    );
                }
            }
        }
        for area in &self.choices {
            if let Input::Button(id) = area.input {
                add(ButtonHit::Control(id), area.rect);
            }
        }
        if scene.text_buttons_enabled() {
            let axis = scene.text_direction.inline_axis();
            let _ = scene.position_dialogue(|glyph| {
                if let Some(link) = glyph.link {
                    let [x, y] = glyph.origin;
                    let mut size = glyph.size.map(|size| size.clamp(1, 256));
                    size[axis] = glyph.advance;
                    add(ButtonHit::Control(link.id), [x, y, size[0], size[1]]);
                }
                Ok::<_, std::convert::Infallible>(())
            });
        }
        if buttons.is_empty() {
            return;
        }
        let len = buttons.len();
        let current = buttons.iter().position(|(hit, _)| Some(hit.id()) == current);
        let index = match (current, backwards) {
            (Some(index), false) => (index + 1) % len,
            (Some(index), true) => index.checked_sub(1).unwrap_or(len - 1),
            (None, false) => 0,
            (None, true) => len - 1,
        };
        let (hit, [x, y]) = buttons[index];
        // Later waits hit-test the same position against their own buttons.
        self.set_pointer_position(x, y);
        self.keyboard_button = Some(hit);
        if self
            .vm
            .hover_activation_range()
            .is_some_and(|range| range.contains(&hit.id()))
        {
            self.input = Some(Input::ButtonHit(hit.id()));
        }
    }

    fn update_button_hover(&mut self) {
        let hit = if self.wait == Wait::Button && self.menu.is_none() && !self.dialogue_hidden {
            self.button_focus()
        } else {
            None
        };
        let hovered = match hit {
            Some(ButtonHit::Atlas(button)) => Some(button),
            _ => None,
        };
        self.dirty |= self.hovered_atlas != hovered;
        self.hovered_atlas = hovered;
        self.dirty |= self.vm.set_button_hover(hit.map(ButtonHit::id));
    }

    pub fn pointer_button(&mut self, button: u32, pressed: bool, x: i32, y: i32) {
        if self.paused {
            return;
        }
        let index = match button {
            1 => 0,
            2 => 1,
            3 if self.vm.captures_middle_click() => 2,
            _ => return,
        };
        if self.dialogue_hidden {
            if pressed {
                self.restore_dialogue_window();
            }
            return;
        }
        if self.menu.is_some() {
            if pressed {
                if button == 1 {
                    self.click(x, y);
                } else if button == 2 {
                    self.secondary_click();
                }
            }
            return;
        }
        self.set_host_pointer_position(x, y);
        let on_press = self.wait != Wait::Button || self.vm.button_activates_on_press();
        if pressed {
            if self.input.is_none() && self.stop_auto_mode() {
                return;
            }
            self.release_pending[index] = !on_press;
            if !on_press {
                if button == 1 && self.input.is_none() {
                    let hit = self.button_at(x, y);
                    self.dirty |= self.vm.set_button_pressed(hit);
                }
                return;
            }
        } else if !std::mem::take(&mut self.release_pending[index]) || on_press {
            return;
        }
        match button {
            1 => self.handle_left_click(x, y, pressed),
            2 => self.secondary_click(),
            3 if !self.stop_auto_mode() => {
                self.input.get_or_insert(Input::MiddleClick);
            }
            _ => {}
        }
    }

    pub fn click(&mut self, x: i32, y: i32) {
        self.handle_left_click(x, y, false);
    }

    fn handle_left_click(&mut self, x: i32, y: i32, pressed: bool) {
        if self.paused {
            return;
        }
        if self.restore_dialogue_window() {
            return;
        }
        if self.menu.is_some() {
            if let Some(Input::Choose(index)) = self.choice_at(x, y) {
                self.activate_menu_row(index);
            }
            return;
        }
        self.set_host_pointer_position(x, y);
        self.set_skipping(false);
        if self.handle_click_before_wait(false) {
            return;
        }
        let input = match self.wait {
            Wait::Choice(_) => self.choice_at(x, y),
            Wait::Button if pressed => Some(Input::ButtonDown(self.button_at(x, y))),
            Wait::Button => Some(
                self.button_at(x, y)
                    .map_or(Input::Button(0), Input::ButtonHit),
            ),
            Wait::Advance | Wait::System | Wait::Timer(_) => Some(Input::Advance),
            Wait::Budget | Wait::End => None,
        };
        if let Some(input) = input {
            self.input.get_or_insert(input);
        }
    }

    fn stop_auto_mode(&mut self) -> bool {
        let active = self.vm.auto_mode();
        if active {
            self.vm.set_auto_mode(false, self.now);
        }
        active
    }

    fn handle_click_before_wait(&mut self, right: bool) -> bool {
        if self.input.is_some() || self.stop_auto_mode() {
            return true;
        }
        if !self.vm.trigger_click_trap(right) {
            return false;
        }
        self.set_skipping(false);
        self.wait = Wait::Budget;
        self.cancel_pointer_buttons();
        self.dirty = true;
        true
    }

    fn secondary_click(&mut self) {
        if self.menu.is_some() {
            self.activate_menu_back();
            return;
        }
        if self.handle_click_before_wait(true) {
            return;
        }
        if self.wait == Wait::Button {
            self.input.get_or_insert(Input::Button(-1));
        } else if self.vm.waiting_for_right_click() {
            self.input.get_or_insert(Input::RightClick);
        } else if matches!(self.wait, Wait::Advance | Wait::Choice(_))
            && self.input.is_none()
            && self.vm.right_menu().is_some()
        {
            self.open_system_menu();
        }
    }

    fn choice_at(&self, x: i32, y: i32) -> Option<Input> {
        self.choices
            .iter()
            .rev()
            .find(|area| area.contains(x, y))
            .map(|area| area.input)
    }

    fn button_at(&mut self, x: i32, y: i32) -> Option<i32> {
        self.hit_button(x, y).map(ButtonHit::id)
    }

    fn hit_button(&mut self, x: i32, y: i32) -> Option<ButtonHit> {
        if !self.pointer_in_stage(x, y) {
            return None;
        }
        if !self.vm.scene().transparent_button_hits {
            return self.probe_button(x, y, false);
        }
        if let Some((position, hit)) = self.transparent_hit
            && position == [x, y]
        {
            return hit;
        }
        let hit = self.probe_button(x, y, true);
        // Changing the hover cell can change its alpha under a stationary pointer.
        self.transparent_hit = Some(([x, y], hit));
        hit
    }

    fn probe_button(&self, x: i32, y: i32, transparent: bool) -> Option<ButtonHit> {
        if let Some(Input::Button(id)) = self.choice_at(x, y) {
            return Some(ButtonHit::Control(id));
        }
        let scene = self.vm.scene();
        let mut best = None;
        let mut best_alpha = 0;
        for button in &scene.sprite_buttons {
            let Some(sprite) = scene.sprites.get(&button.sprite_slot) else {
                continue;
            };
            if transparent && (!sprite.visible || scene.sprites_hidden) {
                continue;
            }
            let Some((texture, width, cells)) = self.sprite_sheet(sprite, true) else {
                continue;
            };
            let origin = button.hit_origin.unwrap_or([sprite.x, sprite.y]);
            let size = [width, texture.extent.height];
            if !contains(origin, size, x, y) {
                continue;
            }
            let hit = ButtonHit::Control(button.id);
            if !transparent {
                return Some(hit);
            }
            if contains([sprite.x, sprite.y], size, x, y) {
                let cell = u32::from(sprite.cell).min(cells - 1);
                let sample_x = i64::from(cell * width) + i64::from(x) - i64::from(sprite.x);
                let sample_y = i64::from(y) - i64::from(sprite.y);
                let alpha = pixel_alpha(&texture, sample_x, sample_y);
                if alpha > best_alpha {
                    best_alpha = alpha;
                    best = Some(hit);
                }
            }
        }
        if best.is_none() && scene.text_buttons_enabled() {
            let axis = scene.text_direction.inline_axis();
            let hit = scene.position_dialogue(|glyph| {
                if let Some(link) = glyph.link {
                    let mut dimensions = glyph.size.map(|size| size.clamp(1, 256) as u32);
                    dimensions[axis] = glyph.advance.max(0) as u32;
                    if contains(glyph.origin, dimensions, x, y) {
                        return Err(link.id);
                    }
                }
                Ok(())
            });
            if let Err(id) = hit {
                return Some(ButtonHit::Control(id));
            }
        }
        let matching_atlas_buttons = scene.buttons.iter().filter(|button| button.contains(x, y));
        if !transparent {
            return matching_atlas_buttons.copied().next().map(ButtonHit::Atlas);
        }
        if let Some(texture) = scene
            .button_atlas
            .as_deref()
            .and_then(|path| ImageSpec::parse(path, ImageTransparency::KeyTopLeft).ok())
            .and_then(|spec| self.assets.image(ImageSource::Raster(spec)))
        {
            for button in matching_atlas_buttons {
                let sample_x =
                    i64::from(button.source[0]) + i64::from(x) - i64::from(button.rect[0]);
                let sample_y =
                    i64::from(button.source[1]) + i64::from(y) - i64::from(button.rect[1]);
                let alpha = pixel_alpha(&texture, sample_x, sample_y);
                if alpha > best_alpha {
                    best_alpha = alpha;
                    best = Some(ButtonHit::Atlas(*button));
                }
            }
        }
        best
    }

    fn sprite_size(&self, sprite: &rnscripter::Sprite) -> Option<[u32; 2]> {
        // Script layout uses the original size. Mouse hit testing uses the displayed texture.
        let (texture, width, _) = self.sprite_sheet(sprite, false)?;
        Some([width, texture.extent.height])
    }

    fn sprite_sheet(
        &self,
        sprite: &rnscripter::Sprite,
        translate_text: bool,
    ) -> Option<(FrameTexture<'_>, u32, u32)> {
        if sprite.layer_id().is_some() {
            return None;
        }
        let (texture, cells) = if let Some(style) = &sprite.multiline_text {
            let font = self
                .assets
                .dialogue_font(self.vm.scene().dialogue_font.as_deref());
            (
                self.assets.text_image(sprite, font, translate_text)?,
                style.colors.len() as u32,
            )
        } else if rnscripter::TextImageSpec::is_tagged(&sprite.image) {
            let spec = rnscripter::TextImageSpec::parse(&sprite.image).ok()?;
            let font = self
                .assets
                .dialogue_font(self.vm.scene().dialogue_font.as_deref());
            (
                self.assets.text_image(sprite, font, translate_text)?,
                spec.colors.len() as u32,
            )
        } else {
            let spec = ImageSpec::parse(&sprite.image, ImageTransparency::KeyTopLeft).ok()?;
            (
                self.assets.image(ImageSource::Raster(spec))?,
                u32::from(spec.cells),
            )
        };
        let width = texture.extent.width.checked_div(cells)?;
        Some((texture, width, cells))
    }

    pub fn key_event(&mut self, key: u32, pressed: bool) {
        if self.paused || key > 0xff {
            return;
        }
        let fresh_press = if pressed {
            self.held_keys.insert(key)
        } else {
            self.held_keys.remove(&key);
            if self.last_key == Some(key) {
                self.last_key = None;
            }
            false
        };
        let click_key = matches!(key, 13 | 27 | 32);
        if self.wait == Wait::Button && self.menu.is_none() && !self.dialogue_hidden {
            if key == KEY_F10
                && !self.vm.captures_button_key(ButtonKey::Function(10))
                && fresh_press
                && self.open_script_menu()
            {
                return;
            }
            let input = self.button_key_input(key);
            if (click_key || input.is_some()) && fresh_press && self.stop_auto_mode() {
                return;
            }
            if input.is_none() && fresh_press && matches!(key, 38 | 40) {
                self.move_button_focus(key == 38);
            }
            if let Some(input) = input {
                if fresh_press {
                    let on_press = match input {
                        Input::ButtonKey(key) => self.vm.button_key_activates_on_press(key),
                        _ => self.vm.button_activates_on_press(),
                    };
                    if on_press {
                        let input = match (key, input) {
                            (_, Input::ButtonKey(key)) => Input::ButtonKeyDown(key),
                            (13, Input::ButtonHit(id)) => Input::ButtonDown(Some(id)),
                            (13, Input::Button(0)) => Input::ButtonDown(None),
                            (_, input) => input,
                        };
                        self.input.get_or_insert(input);
                    } else {
                        self.key_release_pending.insert(key);
                    }
                } else if !pressed && self.key_release_pending.remove(&key) {
                    self.input.get_or_insert(input);
                }
            }
        } else if pressed && (fresh_press || !(click_key || key == KEY_F10)) {
            self.key(key);
        }
    }

    fn button_key_input(&mut self, key: u32) -> Option<Input> {
        let shortcut = match key {
            9 => Some(ButtonKey::Tab),
            13 => Some(ButtonKey::Enter),
            16 => Some(ButtonKey::Shift),
            17 => Some(ButtonKey::Ctrl),
            27 => Some(ButtonKey::Escape),
            32 => Some(ButtonKey::Space),
            33 => Some(ButtonKey::PageUp),
            34 => Some(ButtonKey::PageDown),
            37 => Some(ButtonKey::Left),
            38 => Some(ButtonKey::Up),
            39 => Some(ButtonKey::Right),
            40 => Some(ButtonKey::Down),
            45 => Some(ButtonKey::Insert),
            48..=57 => Some(ButtonKey::Digit((key - 48) as u8)),
            65..=90 => Some(ButtonKey::Letter(key as u8)),
            112..=123 => Some(ButtonKey::Function((key - 111) as u8)),
            _ => None,
        };
        if let Some(key) = shortcut.filter(|&key| self.vm.captures_button_key(key)) {
            return Some(Input::ButtonKey(key));
        }
        match key {
            27 => Some(Input::Button(-1)),
            13 | 32 => self
                .button_focus()
                .map(|hit| Input::ButtonHit(hit.id()))
                .or_else(|| {
                    if self.vm.is_text_button_wait() {
                        Some(Input::Advance)
                    } else {
                        (key == 13).then_some(Input::Button(0))
                    }
                }),
            _ => None,
        }
    }

    pub fn key(&mut self, key: u32) {
        if self.paused {
            return;
        }
        if self.restore_dialogue_window() {
            return;
        }
        if self.menu.is_some() {
            self.menu_key(key);
            return;
        }
        if key == KEY_F10
            && !self.vm.captures_button_key(ButtonKey::Function(10))
            && self.open_script_menu()
        {
            return;
        }
        self.last_key = Some(key);
        if key == 27 && !self.vm.captures_button_key(ButtonKey::Escape) {
            self.secondary_click();
            return;
        }
        if matches!(key, 13 | 32) && self.handle_click_before_wait(false) {
            return;
        }
        if self.wait == Wait::Button {
            if let Some(input) = self.button_key_input(key) {
                self.input.get_or_insert(input);
            } else if matches!(key, 38 | 40) {
                self.move_button_focus(key == 38);
            }
            return;
        }
        match (&self.wait, key) {
            (Wait::Choice(labels), 38 | 40) if !labels.is_empty() => {
                let current = self.selected_choice.unwrap_or(0);
                self.selected_choice = Some(if key == 38 {
                    current.checked_sub(1).unwrap_or(labels.len() - 1)
                } else {
                    (current + 1) % labels.len()
                });
                self.dirty |= self.vm.set_choice_hover(self.selected_choice);
            }
            (Wait::Choice(_), 13 | 32) => self.input = self.selected_choice.map(Input::Choose),
            (Wait::Advance | Wait::System | Wait::Timer(_), 13 | 32) => {
                self.input = Some(Input::Advance)
            }
            _ => {}
        }
    }

    pub fn wheel(&mut self, up: bool) {
        if self.paused || self.dialogue_hidden {
            return;
        }
        if self.menu.is_some() {
            self.move_menu_selection(up);
        } else if !self.stop_auto_mode() && self.vm.captures_wheel() {
            self.input.get_or_insert(Input::Wheel { up });
        }
    }

    pub fn cancel_pointer_buttons(&mut self) {
        self.release_pending = [false; 3];
        self.dirty |= self.vm.set_button_pressed(None);
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            if matches!(
                self.wait,
                Wait::Advance | Wait::Button | Wait::Choice(_) | Wait::Timer(_)
            ) {
                self.input = None;
            }
            self.cancel_pointer_buttons();
            self.held_keys.clear();
            self.key_release_pending.clear();
            self.last_key = None;
        }
        self.audio.set_paused(paused);
    }

    pub fn set_fullscreen(&mut self, fullscreen: bool) {
        self.vm.set_fullscreen(fullscreen);
    }

    pub fn take_fullscreen_request(&mut self) -> Option<bool> {
        self.fullscreen_request.take()
    }

    pub fn set_translation(&mut self, values: HashMap<String, String>) {
        self.translation.lock().unwrap().replace_cache(values);
        self.transparent_hit = None;
        self.refresh_slot_labels();
        self.vm.refresh_text_translations();
        self.dirty = true;
    }

    pub fn set_online_translation(&mut self, enabled: bool) {
        let changed = self.translation.lock().unwrap().set_enabled(enabled);
        if enabled && changed {
            self.refresh_slot_labels();
            self.vm.refresh_text_translations();
            self.dirty = true;
        }
    }

    pub fn take_translation_request(
        &mut self,
        capacity: usize,
    ) -> Result<Option<Arc<str>>, String> {
        self.translation.lock().unwrap().take(capacity)
    }

    fn set_skipping(&mut self, enabled: bool) {
        self.skip_at = enabled.then_some(self.now);
        self.vm.set_fast_forwarding(enabled);
    }

    fn queue_skip_input(&mut self) {
        if let Some(advance_at) = self.skip_at
            && self.input.is_none()
            && (self.vm.is_revealing_text()
                || (self.now >= advance_at
                    && (self.wait == Wait::Advance
                        || self.vm.is_text_button_wait()
                        || self.vm.is_bexec_wait())))
        {
            self.input = Some(Input::AdvanceSilently);
            self.skip_at = Some(self.now.saturating_add(SKIP_INTERVAL_MS));
        }
    }

    fn run(&mut self) -> Result<Wait, String> {
        for _ in 0..MAX_REQUESTS_PER_TICK {
            self.vm.set_voice_playing(self.audio.voice_playing());
            self.vm.set_bgm_playing(self.audio.bgm_playing());
            if matches!(
                self.input,
                Some(
                    Input::ButtonKey(ButtonKey::Enter | ButtonKey::Space)
                        | Input::ButtonKeyDown(ButtonKey::Enter | ButtonKey::Space)
                )
            ) {
                self.update_button_hover();
            }
            if self.wait == Wait::Button
                && (self.input.is_some()
                    || self
                        .vm
                        .input_wait_deadline()
                        .is_some_and(|at| at <= self.now))
            {
                self.release_pending = [false; 3];
                self.key_release_pending.clear();
                self.transparent_hit = None;
                self.keyboard_button = None;
            }
            let wait = match self.vm.run(self.now, self.input.take(), INSTRUCTION_BUDGET) {
                Ok(wait) => wait,
                Err(error) => {
                    self.log_script_warnings();
                    return Err(error.to_string());
                }
            };
            let request = match wait {
                Yield::Budget => Request::Wait(Wait::Budget),
                Yield::Advance => Request::Wait(Wait::Advance),
                Yield::Button => Request::Wait(Wait::Button),
                Yield::Choice(labels) => Request::Wait(Wait::Choice(labels.to_vec())),
                Yield::Timer { until_ms } => Request::Wait(Wait::Timer(until_ms)),
                Yield::End => Request::Wait(Wait::End),
                Yield::System(request) => Request::System(request),
                Yield::Message { title, text } => Request::Message(MenuModal::message(title, text)),
                Yield::Confirm {
                    title,
                    text,
                    yes_no,
                } => Request::Message(MenuModal::script_confirmation(title, text, yes_no)),
                Yield::CheckKey(name) => Request::Keys(name.to_ascii_lowercase()),
                Yield::MovePointer(position) => Request::Pointer(position),
                Yield::SpriteSize(sprite) => Request::Sprite(Box::new(sprite.clone())),
                Yield::SaveSlotExists(slot) => Request::SlotExists(slot.into()),
                Yield::SaveSlotTime(slot) => Request::SlotTime(slot.into()),
                Yield::SaveSlotCaption(slot) => Request::SlotCaption(slot.into()),
                Yield::SaveSlot { slot, write } => Request::SaveSlot {
                    slot: slot.into(),
                    write,
                },
                Yield::LocalClock => Request::Input(local_time()),
                Yield::CaptureScreenshot { width, height } => {
                    Request::CaptureScreenshot([width, height])
                }
                Yield::SaveScreenshot(path) => Request::SaveScreenshot(path.to_owned()),
                Yield::DeleteScreenshot => Request::DeleteScreenshot,
                request @ (Yield::FileExists(_)
                | Yield::ImageAccess(_)
                | Yield::ReadCsv(_)
                | Yield::WriteCsv { .. }) => {
                    Request::Asset(AssetRequest::from_yield(request).expect("asset request"))
                }
            };
            self.log_script_warnings();
            if self.vm.take_stop_skip_request() {
                self.set_skipping(false);
            }
            self.dirty |= self
                .assets
                .set_archives(self.vm.nsa_directory(), self.vm.sar_paths())?;
            for event in self.vm.take_audio() {
                if let Err(error) = self.audio.handle(event, &self.assets) {
                    crate::report_error(&error);
                }
            }
            match request {
                Request::Wait(wait) => return Ok(wait),
                Request::Message(menu) => {
                    self.show_menu(menu);
                    self.menu_content = MenuContent::ScriptPrompt;
                    return Ok(Wait::System);
                }
                Request::System(SystemRequest::Fullscreen(enabled)) => {
                    self.fullscreen_request = Some(enabled);
                    self.input = Some(Input::Advance);
                    return Ok(Wait::Budget);
                }
                Request::System(request) => {
                    self.handle_menu_request(request);
                    if self.menu.is_some() || self.dialogue_hidden {
                        return Ok(Wait::System);
                    }
                    self.input = Some(Input::Advance);
                }
                Request::Keys(name) => {
                    let pressed = key_code(&name).is_some_and(|key| {
                        self.held_keys.contains(&key) || self.last_key == Some(key)
                    });
                    self.input = Some(Input::KeyPressed(pressed));
                }
                Request::Pointer(position) => {
                    self.set_pointer_position(position[0], position[1]);
                    self.input = Some(Input::Advance);
                }
                Request::Sprite(sprite) => {
                    let dimensions = self.sprite_size(&sprite).unwrap_or_default();
                    self.input = Some(Input::SpriteSize(dimensions));
                }
                Request::Input(input) => self.input = Some(input),
                Request::SlotExists(slot) => {
                    self.input = Some(Input::SaveSlotExists(
                        self.saves
                            .as_ref()
                            .is_some_and(|saves| saves.has_slot(slot)),
                    ));
                }
                Request::SlotTime(slot) => {
                    self.input = Some(Input::SaveSlotTime(
                        self.saves.as_ref().and_then(|saves| saves.slot_time(slot)),
                    ));
                }
                Request::SlotCaption(slot) => {
                    let caption = self
                        .saves
                        .as_ref()
                        .and_then(|saves| saves.load_slot(slot).ok())
                        .and_then(|data| self.vm.saved_caption(&data).ok().flatten());
                    self.vm.provide_save_caption(caption);
                }
                Request::SaveSlot { slot, write } => self.handle_slot(slot, write)?,
                Request::CaptureScreenshot(size) => {
                    self.capture_screenshot(size)?;
                    self.input = Some(Input::Advance);
                }
                Request::SaveScreenshot(path) => {
                    match self.assets.save_screenshot(&self.screenshot, &path) {
                        Ok(()) => self.dirty = true,
                        Err(error) => crate::report_error(&error),
                    }
                    self.input = Some(Input::Advance);
                }
                Request::DeleteScreenshot => {
                    self.screenshot.clear();
                    self.input = Some(Input::Advance);
                }
                Request::Asset(request) => {
                    self.input = self.assets.complete_io(request, &mut self.vm)?;
                }
            }
        }
        Ok(Wait::Budget)
    }

    fn log_script_warnings(&mut self) {
        for warning in self.vm.take_script_warnings() {
            crate::report_error(&format!("warning: {warning}"));
        }
    }

    fn capture_screenshot(&mut self, size: [u32; 2]) -> Result<(), String> {
        let scene = self.vm.scene();
        let display = self.display_scene(scene);
        let frame = project_interactive_frame_at(
            display.as_ref().unwrap_or(scene),
            self.extent,
            &self.assets,
            &[],
            None,
            self.now,
        )?;
        self.gpu.begin_access();
        let pixels = self.effects.snapshot(
            &mut self.gpu,
            &mut self.textures,
            frame.frame,
            &frame.effects,
            self.extent,
        );
        self.gpu.end_access();
        self.screenshot
            .capture(size, [self.extent.width, self.extent.height], &pixels?)
            .map_err(|error| error.to_string())
    }

    fn handle_slot(&mut self, slot: usize, write: bool) -> Result<(), String> {
        if write {
            self.write_slot(slot)?;
            self.input = Some(Input::Advance);
        } else if let Err(error) = self.load_slot(slot) {
            if error.kind() != io::ErrorKind::NotFound {
                crate::report_error(&error.to_string());
            }
            self.input = Some(Input::Advance);
        }
        Ok(())
    }

    fn write_slot(&mut self, slot: usize) -> Result<(), String> {
        let saves = self
            .saves
            .as_ref()
            .ok_or("set a save directory before writing a slot")?;
        let data = self
            .vm
            .save_game_at(self.now)
            .map_err(|error| error.to_string())?;
        saves
            .write_slot(slot, &data)
            .map_err(|error| error.to_string())?;
        self.flush()
    }

    fn load_slot(&mut self, slot: usize) -> io::Result<()> {
        let saves = self.saves.as_ref().ok_or(io::ErrorKind::NotFound)?;
        let data = saves.load_slot(slot)?;
        self.vm
            .load_game_at(&data, self.now)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        self.dirty = true;
        self.selected_choice = self.vm.choice_hover();
        self.keyboard_button = None;
        self.choices.clear();
        Ok(())
    }

    fn display_scene(&self, scene: &Scene) -> Option<Scene> {
        if self.dialogue_hidden {
            let mut display = scene.clone();
            display.text_window_visible = false;
            display.choice_buttons.clear();
            return Some(display);
        }
        let needs_window = scene.text_window.is_none()
            && scene.text_window_visible
            && !matches!(self.wait, Wait::Choice(_));
        if !needs_window && self.hovered_atlas.is_none() {
            return None;
        }
        let mut display = scene.clone();
        display.selected_button = self.hovered_atlas.or(scene.selected_button);
        if needs_window {
            let [width, height] = [self.extent.width as i32, self.extent.height as i32];
            let top = (height - 124).max(0);
            display.text_window = Some(TextWindow {
                origin: [24, top + 8],
                grid: [((width - 48) / 20).max(1), 4],
                font_size: [20; 2],
                spacing: [0, 4],
                char_delay_ms: 0,
                bold: false,
                shadow: true,
                surface: Background::Color([12, 20, 30]),
                bounds: [16, top, (width - 16).max(16), height.saturating_sub(1)],
                bounds_image: None,
            });
        }
        Some(display)
    }
}

#[derive(Clone, Copy)]
enum ButtonHit {
    Atlas(Button),
    Control(i32),
}

impl ButtonHit {
    fn id(self) -> i32 {
        match self {
            Self::Atlas(button) => button.id,
            Self::Control(id) => id,
        }
    }
}

enum Request {
    Wait(Wait),
    System(SystemRequest),
    Message(MenuModal),
    Keys(String),
    Pointer([i32; 2]),
    Sprite(Box<rnscripter::Sprite>),
    Input(Input),
    SlotExists(usize),
    SlotTime(usize),
    SlotCaption(usize),
    SaveSlot { slot: usize, write: bool },
    CaptureScreenshot([u32; 2]),
    SaveScreenshot(String),
    DeleteScreenshot,
    Asset(AssetRequest),
}

fn key_code(name: &str) -> Option<u32> {
    Some(match name {
        " " | "space" => 32,
        "return" | "enter" => 13,
        "tab" => 9,
        "escape" | "esc" => 27,
        "backspace" => 8,
        "shift" => 16,
        "ctrl" | "control" => 17,
        "alt" => 18,
        "pageup" => 33,
        "pagedown" => 34,
        "left" => 37,
        "up" => 38,
        "right" => 39,
        "down" => 40,
        "insert" => 45,
        name => match name.as_bytes() {
            [key] if key.is_ascii_alphanumeric() => u32::from(key.to_ascii_uppercase()),
            _ => {
                let function = name.strip_prefix('f')?.parse::<u32>().ok()?;
                if !(1..=12).contains(&function) {
                    return None;
                }
                111 + function
            }
        },
    })
}

fn pixel_alpha(texture: &FrameTexture<'_>, x: i64, y: i64) -> u8 {
    let (width, height) = (
        i64::from(texture.extent.width),
        i64::from(texture.extent.height),
    );
    let FramePixels::SharedRgba8(pixels) = &texture.pixels else {
        return 0;
    };
    if !(0..width).contains(&x) || !(0..height).contains(&y) {
        return 0;
    }
    pixels[((y as usize * width as usize + x as usize) * 4) + 3]
}

fn contains([left, top]: [i32; 2], [width, height]: [u32; 2], x: i32, y: i32) -> bool {
    let x = i64::from(x) - i64::from(left);
    let y = i64::from(y) - i64::from(top);
    (0..i64::from(width)).contains(&x) && (0..i64::from(height)).contains(&y)
}

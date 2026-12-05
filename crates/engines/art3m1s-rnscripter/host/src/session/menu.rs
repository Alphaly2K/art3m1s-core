// SPDX-License-Identifier: MPL-2.0

use std::sync::LazyLock;

use art3m1s_rnscripter::MenuRow;
use rnscripter::host_menu::{MenuAction, MenuConfirmation, MenuModal};
use rnscripter::{AudioEvent, Input, MenuBarAction, MenuBarEntry, MenuSound, SystemRequest};

use super::{MenuContent, ScriptPanel, Session, Wait};

const FONTS_PER_PAGE: usize = 8;
const DEFAULT_FONT: usize = 0;
const PREVIOUS_FONT_PAGE: usize = 1;
const NEXT_FONT_PAGE: usize = 2;
const FIRST_FONT_FAMILY: usize = 3;

static AUTO_MODE_MENU: LazyLock<[MenuBarEntry; 1]> = LazyLock::new(|| {
    [MenuBarEntry {
        caption: String::from("Auto mode"),
        action: MenuBarAction::System(SystemRequest::AutoMode),
    }]
});

impl Session {
    pub(super) fn translate_menu_labels(&self, menu: &MenuModal) -> Vec<Option<String>> {
        let has_right_menu = self.vm.right_menu().is_some_and(|items| !items.is_empty());
        let has_script_menu =
            matches!(self.menu_content, MenuContent::ScriptMenu(_)) && self.vm.menu_bar().is_some();
        if !has_right_menu && !has_script_menu {
            return Vec::new();
        }
        let mut translation = self.translation.lock().unwrap();
        (0..menu.labels().len())
            .map(|index| match menu.action(index) {
                Some(MenuAction::ScriptEntry(_)) if has_script_menu => {
                    translation.lookup(menu.source_label(index)?)
                }
                Some(MenuAction::System(_)) if has_right_menu => {
                    translation.lookup(menu.source_label(index)?)
                }
                _ => None,
            })
            .collect()
    }

    pub(super) fn menu_rows<'m>(
        &self,
        menu: &'m MenuModal,
        labels: &'m [Option<String>],
    ) -> Vec<MenuRow<'m>> {
        menu.labels()
            .iter()
            .enumerate()
            .map(|(index, text)| MenuRow {
                text: labels.get(index).and_then(Option::as_deref).unwrap_or(text),
                enabled: menu
                    .action(index)
                    .is_some_and(|action| self.menu_action_enabled(action)),
            })
            .collect()
    }

    pub(super) fn show_menu(&mut self, menu: MenuModal) {
        self.menu = Some(menu);
        self.menu_content = MenuContent::Standard;
        self.choices.clear();
        self.cancel_pointer_buttons();
        self.dirty = true;
    }

    fn dismiss_menu(&mut self) {
        self.menu = None;
        self.menu_content = MenuContent::Standard;
        self.choices.clear();
        self.cancel_pointer_buttons();
        self.dirty = true;
    }

    fn return_from_menu(&mut self) {
        match &self.menu_content {
            MenuContent::ScriptMenu(path) => {
                if let Some((&entry, parent)) = path.split_last()
                    && self.show_script_menu(parent.to_vec(), Some(entry))
                {
                    return;
                }
            }
            MenuContent::ScriptPanel { path, entry, .. } => {
                if self.show_script_menu(path.clone(), Some(*entry)) {
                    return;
                }
            }
            _ => {}
        }
        self.dismiss_menu();
        if self.wait == Wait::System {
            self.input = Some(Input::Advance);
        }
    }

    pub(super) fn open_system_menu(&mut self) {
        let menu = MenuModal::system(
            self.vm.right_menu().unwrap_or_default(),
            self.vm.saving_allowed() && self.saves.is_some(),
        );
        self.set_skipping(false);
        self.vm.set_auto_mode(false, self.now);
        self.show_menu(menu);
        self.play_menu_sound(MenuSound::Open);
    }

    pub(super) fn open_script_menu(&mut self) -> bool {
        if !matches!(self.wait, Wait::Advance | Wait::Choice(_) | Wait::Button)
            || self.input.is_some()
            || !self.show_script_menu(Vec::new(), None)
        {
            return false;
        }
        self.set_skipping(false);
        self.vm.set_auto_mode(false, self.now);
        self.key_release_pending.clear();
        self.play_menu_sound(MenuSound::Open);
        true
    }

    fn script_entries(&self, path: &[usize]) -> Option<&[MenuBarEntry]> {
        let mut entries = self
            .vm
            .menu_bar()
            .or_else(|| self.vm.auto_mode_menu().then_some(AUTO_MODE_MENU.as_slice()))?;
        for &index in path {
            let MenuBarAction::Submenu(children) = &entries.get(index)?.action else {
                return None;
            };
            entries = children;
        }
        Some(entries)
    }

    fn show_script_menu(&mut self, path: Vec<usize>, selected_entry: Option<usize>) -> bool {
        let Some(entries) = self.script_entries(&path) else {
            return false;
        };
        let mut rows = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| supported_script_action(&entry.action))
            .map(|(index, entry)| (index, entry.caption.as_str()))
            .peekable();
        if rows.peek().is_none() {
            return false;
        }
        let mut menu = MenuModal::script_entries(rows, path.is_empty());
        if let Some(entry) = selected_entry
            && let Some(row) = (0..menu.labels().len())
                .find(|&row| menu.action(row) == Some(MenuAction::ScriptEntry(entry)))
        {
            menu.select(row);
        }
        self.show_menu(menu);
        self.menu_content = MenuContent::ScriptMenu(path);
        true
    }

    fn activate_script_entry(&mut self, index: usize) {
        let MenuContent::ScriptMenu(path) = &self.menu_content else {
            return;
        };
        let Some(entry) = self
            .script_entries(path)
            .and_then(|entries| entries.get(index))
        else {
            return;
        };
        match &entry.action {
            MenuBarAction::Submenu(_) => {
                let mut path = path.clone();
                path.push(index);
                self.show_script_menu(path, None);
            }
            MenuBarAction::System(request) => self.activate_menu_system(*request),
            MenuBarAction::Fullscreen(enabled) => {
                self.activate_menu_system(SystemRequest::Fullscreen(*enabled))
            }
            MenuBarAction::WaveEnabled(enabled) => self.audio.set_wave_enabled(*enabled),
            action => {
                if let Some(panel) = script_panel(action) {
                    self.show_script_panel(path.clone(), index, panel, 0);
                } else if let Some(mode) = action.click_mode() {
                    self.vm.set_click_mode(mode);
                } else if let Some(speed) = action.text_speed() {
                    self.vm.set_text_speed(speed);
                }
            }
        }
    }

    fn show_script_panel(
        &mut self,
        path: Vec<usize>,
        entry: usize,
        panel: ScriptPanel,
        selected: usize,
    ) {
        let mut menu = match panel {
            ScriptPanel::Version => {
                MenuModal::message("RNScripter", self.vm.version_text().unwrap_or(""))
            }
            ScriptPanel::WaveVolume => {
                let percent = self.audio.wave_volume();
                let lower = format!("Lower wave volume ({percent}%)");
                let raise = format!("Raise wave volume ({percent}%)");
                MenuModal::script_entries([(0, lower.as_str()), (1, raise.as_str())], false)
            }
            ScriptPanel::Fonts { page } => {
                let families = self
                    .script_font_families
                    .get_or_insert_with(|| self.assets.system_font_families());
                let first = page * FONTS_PER_PAGE;
                let mut rows = vec![(DEFAULT_FONT, "Default font")];
                rows.extend(
                    families
                        .iter()
                        .enumerate()
                        .skip(first)
                        .take(FONTS_PER_PAGE)
                        .map(|(index, family)| (FIRST_FONT_FAMILY + index, family.as_str())),
                );
                if page > 0 {
                    rows.push((PREVIOUS_FONT_PAGE, "Previous page"));
                }
                if first + FONTS_PER_PAGE < families.len() {
                    rows.push((NEXT_FONT_PAGE, "Next page"));
                }
                MenuModal::script_entries(rows, false)
            }
        };
        menu.select(selected);
        self.show_menu(menu);
        self.menu_content = MenuContent::ScriptPanel { path, entry, panel };
    }

    fn activate_script_panel_item(&mut self, item: usize) {
        let MenuContent::ScriptPanel { path, entry, panel } = &self.menu_content else {
            return;
        };
        match *panel {
            ScriptPanel::Version => {}
            ScriptPanel::WaveVolume => {
                let (step, selected) = match item {
                    0 => (-10, 0),
                    1 => (10, 1),
                    _ => return,
                };
                let percent = self
                    .audio
                    .wave_volume()
                    .saturating_add_signed(step)
                    .min(100);
                self.audio.set_wave_volume(percent);
                self.show_script_panel(path.clone(), *entry, *panel, selected);
            }
            ScriptPanel::Fonts { page } => match item {
                PREVIOUS_FONT_PAGE if page > 0 => self.show_script_panel(
                    path.clone(),
                    *entry,
                    ScriptPanel::Fonts { page: page - 1 },
                    0,
                ),
                NEXT_FONT_PAGE => self.show_script_panel(
                    path.clone(),
                    *entry,
                    ScriptPanel::Fonts { page: page + 1 },
                    0,
                ),
                _ => {
                    let family = if item == DEFAULT_FONT {
                        None
                    } else {
                        let Some(family) =
                            self.script_font_families.as_ref().and_then(|families| {
                                families.get(item.checked_sub(FIRST_FONT_FAMILY)?)
                            })
                        else {
                            return;
                        };
                        Some(family.as_str())
                    };
                    match self.assets.set_player_font(family) {
                        Ok(()) => self.return_from_menu(),
                        Err(error) => crate::report_error(&error),
                    }
                }
            },
        }
    }

    fn slots_menu(&self, saving: bool, page: usize) -> MenuModal {
        let mut settings = self.vm.save_menu().clone();
        if let Some(names) = &mut settings.names {
            let mut translation = self.translation.lock().unwrap();
            for index in [usize::from(!saving), 2] {
                if let Some(text) = translation.lookup(&names[index]) {
                    names[index] = text;
                }
            }
        }
        MenuModal::slots(saving, &settings, page, |slot| {
            self.saves
                .as_ref()
                .is_some_and(|saves| saves.has_slot(slot))
        })
    }

    fn show_slots(&mut self, saving: bool, page: usize) {
        self.show_menu(self.slots_menu(saving, page));
        self.menu_content = MenuContent::SaveSlots { saving, page };
    }

    pub(super) fn refresh_slot_labels(&mut self) {
        if let MenuContent::SaveSlots { saving, page } = self.menu_content
            && let Some(menu) = &self.menu
            && self.vm.save_menu().names.is_some()
        {
            let mut updated = self.slots_menu(saving, page);
            updated.select(menu.selected());
            self.menu = Some(updated);
        }
    }

    pub(super) fn handle_menu_request(&mut self, request: SystemRequest) {
        match request {
            SystemRequest::Save if self.saves.is_none() || !self.vm.saving_allowed() => {}
            SystemRequest::Load if self.saves.is_none() => {}
            SystemRequest::Save | SystemRequest::Load => {
                self.show_slots(request == SystemRequest::Save, 0);
            }
            SystemRequest::Menu => self.open_system_menu(),
            SystemRequest::Reset => self.show_menu(MenuModal::confirm(MenuConfirmation::Reset)),
            SystemRequest::End => self.show_menu(MenuModal::confirm(MenuConfirmation::Quit)),
            SystemRequest::AutoMode => {
                self.set_skipping(false);
                self.vm.set_auto_mode(true, self.now);
            }
            SystemRequest::Skip => {
                self.vm.set_auto_mode(false, self.now);
                self.set_skipping(true);
            }
            SystemRequest::Fullscreen(enabled) => self.fullscreen_request = Some(enabled),
            SystemRequest::Lookback => self.show_history(0),
            SystemRequest::WindowErase => {
                self.set_skipping(false);
                self.vm.set_auto_mode(false, self.now);
                self.vm.set_window_erased(true);
                self.dialogue_hidden = true;
                self.dirty = true;
            }
        }
    }

    pub(super) fn restore_dialogue_window(&mut self) -> bool {
        if !std::mem::take(&mut self.dialogue_hidden) {
            return false;
        }
        self.vm.set_window_erased(false);
        self.return_from_menu();
        true
    }

    pub(super) fn select_menu_row(&mut self, index: usize) {
        if self.menu.as_mut().is_some_and(|menu| menu.select(index)) {
            self.dirty = true;
            self.play_menu_sound(MenuSound::Hover);
        }
    }

    pub(super) fn move_menu_selection(&mut self, backwards: bool) {
        if self
            .menu
            .as_mut()
            .is_some_and(|menu| menu.move_selection(backwards))
        {
            self.dirty = true;
            self.play_menu_sound(MenuSound::Hover);
        }
    }

    pub(super) fn menu_key(&mut self, key: u32) {
        match key {
            38 | 40 => self.move_menu_selection(key == 38),
            13 | 32 => {
                if let Some(menu) = &self.menu {
                    self.activate_menu_row(menu.selected());
                }
            }
            27 => self.activate_menu_back(),
            _ => {}
        }
    }

    pub(super) fn activate_menu_row(&mut self, index: usize) {
        if let Some(action) = self.menu.as_ref().and_then(|menu| menu.action(index)) {
            self.activate_menu_action(action);
        }
    }

    pub(super) fn activate_menu_back(&mut self) {
        if let Some(action) = self.menu.as_ref().map(MenuModal::back_action) {
            self.activate_menu_action(action);
        }
    }

    fn menu_action_enabled(&self, action: MenuAction) -> bool {
        match action {
            MenuAction::EmptySlot => false,
            MenuAction::System(SystemRequest::Load) => self.saves.is_some(),
            MenuAction::ScriptEntry(index)
                if let MenuContent::ScriptMenu(path) = &self.menu_content =>
            {
                self.script_entries(path)
                    .and_then(|entries| entries.get(index))
                    .is_some_and(|entry| match entry.action {
                        MenuBarAction::System(SystemRequest::Load) => self.saves.is_some(),
                        MenuBarAction::System(SystemRequest::Save) => {
                            self.saves.is_some() && self.vm.saving_allowed()
                        }
                        _ => true,
                    })
            }
            _ => true,
        }
    }

    fn activate_menu_system(&mut self, request: SystemRequest) {
        self.dismiss_menu();
        self.handle_menu_request(request);
        if self.menu.is_none() && !self.dialogue_hidden && self.wait == Wait::System {
            self.input = Some(Input::Advance);
        }
    }

    fn activate_menu_action(&mut self, action: MenuAction) {
        if !self.menu_action_enabled(action) {
            self.play_menu_sound(MenuSound::Unavailable);
            return;
        }
        if let Some(cue) = self.menu.as_ref().map(|menu| menu.activation_sound(action)) {
            self.play_menu_sound(cue);
        }
        match action {
            MenuAction::System(request) => self.activate_menu_system(request),
            MenuAction::ScriptEntry(index) => {
                if matches!(self.menu_content, MenuContent::ScriptPanel { .. }) {
                    self.activate_script_panel_item(index);
                } else {
                    self.activate_script_entry(index);
                }
            }
            MenuAction::SlotPage { saving, page } => self.show_slots(saving, page),
            MenuAction::History(index) => self.show_history(index),
            MenuAction::Confirm(action) => self.show_menu(MenuModal::confirm(action)),
            MenuAction::Back => self.return_from_menu(),
            MenuAction::Answer(accepted) => {
                self.dismiss_menu();
                self.input = Some(Input::Confirm(accepted));
            }
            MenuAction::Confirmed(action) => match action {
                MenuConfirmation::Save(slot) => match self.write_slot(slot) {
                    Ok(()) => self.return_from_menu(),
                    Err(error) => crate::report_error(&error),
                },
                MenuConfirmation::Load(slot) => match self.load_slot(slot) {
                    Ok(()) => self.resume_after_menu_restore(),
                    Err(error) => crate::report_error(&error.to_string()),
                },
                MenuConfirmation::Reset => match self.vm.reset_game() {
                    Ok(()) => self.resume_after_menu_restore(),
                    Err(error) => crate::report_error(&error.to_string()),
                },
                MenuConfirmation::Quit => {
                    self.dismiss_menu();
                    self.wait = Wait::End;
                }
            },
            MenuAction::EmptySlot => {}
        }
    }

    fn show_history(&mut self, index: usize) {
        let menu = MenuModal::history(self.vm.lookback_pages(), index);
        self.show_menu(menu);
        self.menu_content = MenuContent::History(index);
    }

    fn resume_after_menu_restore(&mut self) {
        self.set_skipping(false);
        self.dismiss_menu();
        self.wait = Wait::Budget;
        self.selected_choice = None;
        self.input = None;
    }

    fn play_menu_sound(&mut self, cue: MenuSound) {
        if let Some(path) = self.vm.menu_sound(cue)
            && let Err(error) = self.audio.handle(
                AudioEvent::InterfaceSound { path: path.into() },
                &self.assets,
            )
        {
            crate::report_error(&error);
        }
    }
}

fn supported_script_action(action: &MenuBarAction) -> bool {
    match action {
        MenuBarAction::Submenu(children) => children
            .iter()
            .any(|entry| supported_script_action(&entry.action)),
        MenuBarAction::System(_) | MenuBarAction::Fullscreen(_) | MenuBarAction::WaveEnabled(_) => {
            true
        }
        _ => {
            script_panel(action).is_some()
                || action.click_mode().is_some()
                || action.text_speed().is_some()
        }
    }
}

fn script_panel(action: &MenuBarAction) -> Option<ScriptPanel> {
    match action {
        MenuBarAction::Version => Some(ScriptPanel::Version),
        MenuBarAction::WaveVolume => Some(ScriptPanel::WaveVolume),
        MenuBarAction::Font => Some(ScriptPanel::Fonts { page: 0 }),
        MenuBarAction::Other(command) if command == "DWAVEVOLUME" => Some(ScriptPanel::WaveVolume),
        MenuBarAction::Other(command) if command == "FONT" => Some(ScriptPanel::Fonts { page: 0 }),
        _ => None,
    }
}

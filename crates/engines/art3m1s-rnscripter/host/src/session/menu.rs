// SPDX-License-Identifier: MPL-2.0

use art3m1s_rnscripter::MenuRow;
use rnscripter::host_menu::{MenuAction, MenuConfirmation, MenuModal};
use rnscripter::{AudioEvent, Input, MenuSound, SystemRequest};

use super::{MenuContent, Session, Wait};

impl Session {
    pub(super) fn translate_right_menu_labels(&self, menu: &MenuModal) -> Vec<Option<String>> {
        if !self.vm.right_menu().is_some_and(|items| !items.is_empty()) {
            return Vec::new();
        }
        let mut translation = self.translation.lock().unwrap();
        (0..menu.labels().len())
            .map(|index| match menu.action(index) {
                Some(MenuAction::System(_)) => translation.lookup(menu.source_label(index)?),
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
            _ => true,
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
            MenuAction::System(request) => {
                self.dismiss_menu();
                self.handle_menu_request(request);
                if self.menu.is_none() && !self.dialogue_hidden && self.wait == Wait::System {
                    self.input = Some(Input::Advance);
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

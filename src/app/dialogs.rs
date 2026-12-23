//! Pages, dialogs, toasts and the update card.

use super::*;

impl App {
    /// Help or Settings: the same window from the start screen and from a
    /// file. Esc or a click outside closes it.
    pub(super) fn page(&mut self, ctx: &egui::Context) {
        let Some(page) = self.page else {
            return;
        };
        let palette = self.theme.palette;
        let settings = self.settings.clone();
        let mut new_settings = settings.clone();
        let mut next = Some(page);
        let current = self.tagged(ctx);
        let known = self.folder_tags();
        let mut meta = current.as_deref().map(|path| self.meta_of(path));
        let mut panel_change = None;
        let mut settings_change = None;
        let mut filter = self.folder.filter.clone();
        let mut filter_changed = false;
        let count = self.filter_count();
        let mut tag_input = std::mem::take(&mut self.tag_input);
        let mut rebinding = self
            .rebinding
            .filter(|_| page == Page::Settings(SettingsTab::Keybinds));
        if let Some(rebind) = rebinding
            && let Some((key, modifiers)) = take_key_press(ctx)
        {
            rebinding = None;
            // Esc cancels; it can't be a shortcut, since it leaves modes.
            let chord = Chord::pressed(key, modifiers);
            if let Some(fixed) = Action::fixed_for(chord) {
                self.notify(ctx, format!("{chord} is kept for {}", fixed.label()));
            } else if key != Key::Escape {
                let mut keys = new_settings.keys.keys(rebind.action);
                match rebind.slot {
                    Some(index) if index < keys.len() => keys[index] = chord,
                    _ => keys.push(chord),
                }
                let mut unique = Vec::new();
                for key in keys {
                    if !unique.contains(&key) {
                        unique.push(key);
                    }
                }
                let lost = new_settings.keys.set(rebind.action, unique);
                if let Some(other) = lost.first() {
                    self.notify(ctx, format!("{chord} no longer does {}", other.label()));
                }
            }
        }
        // Pages hang from just under the top, edit and tag bars, so switching
        // tabs never moves their top; the space left decides their height.
        let page_top = self.top_bar_bottom.map_or(24.0, |bottom| {
            bottom + 6.0 + self.edit_bar_extent() + self.tag_bar_height + 12.0
        });
        let page_room = ctx.content_rect().height() - page_top - 170.0;
        let area = egui::Modal::default_area(Id::unique("page"))
            .anchor(Align2::CENTER_TOP, vec2(0.0, page_top));
        let modal = modal("page", ctx, &palette).area(area).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.horizontal(|ui| {
                let title = match page {
                    Page::Settings(_) => "Settings",
                    Page::Help(_) => "Help",
                    Page::Tags => "Edit tags",
                    Page::Filter => "Filter",
                };
                ui.heading(title);
                if page == Page::Tags
                    && let Some(name) = current.as_deref().and_then(Path::file_name)
                {
                    let name = ellipsize(&name.to_string_lossy(), 40);
                    ui.label(egui::RichText::new(name).color(palette.muted));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        next = None;
                    }
                });
            });
            ui.add_space(4.0);
            match page {
                Page::Settings(tab) => {
                    ui.horizontal(|ui| {
                        for (label, option) in [
                            ("General", SettingsTab::General),
                            ("Tags", SettingsTab::Tags),
                            ("Video", SettingsTab::Video),
                            ("Slideshow", SettingsTab::Slideshow),
                            ("Keybinds", SettingsTab::Keybinds),
                        ] {
                            if hand(ui.selectable_label(tab == option, label)).clicked() {
                                next = Some(Page::Settings(option));
                            }
                        }
                    });
                    ui.separator();
                    match tab {
                        SettingsTab::Keybinds => {
                            // In a window too small for the list and its tabs,
                            // the whole page scrolls instead of running off it.
                            let screen = ctx.content_rect().size();
                            let room = page_room.max(60.0);
                            // The whole list and the button under it; the modal lays
                            // out within last frame's size, so without this minimum
                            // the page never grows past its first guess.
                            let page = keybinds_list_height(ui) + 70.0;
                            egui::ScrollArea::both()
                                .id_salt("keybinds page")
                                .max_height(room)
                                .min_scrolled_height(page.min(room))
                                .max_width((screen.x - 80.0).max(120.0))
                                .show(ui, |ui| {
                                    let keys = &mut new_settings.keys;
                                    keybinds_ui(
                                        ui,
                                        keys,
                                        &mut rebinding,
                                        &settings.quick_tags,
                                        &palette,
                                    );
                                });
                        }
                        _ => {
                            let is_default = tab == SettingsTab::General
                                && *self
                                    .is_default
                                    .get_or_insert_with(crate::desktop::is_default);
                            let height = page_room.max(60.0);
                            // The modal lays out within last frame's size, so without a
                            // minimum the scroll area never grows past its first guess.
                            let new_settings_font = new_settings.subtitle_font.clone();
                            egui::ScrollArea::vertical()
                                .max_height(height)
                                .min_scrolled_height(height)
                                .show(ui, |ui| {
                                    settings_change = settings_ui(
                                        ui,
                                        tab,
                                        &mut new_settings,
                                        TagSets {
                                            list: &self.tag_list,
                                            folder: &known,
                                            input: &mut self.list_input,
                                        },
                                        is_default,
                                        SubtitleUi {
                                            family: self.subtitle_font.family(&new_settings_font),
                                            search: &mut self.font_search,
                                        },
                                        &palette,
                                    );
                                });
                        }
                    }
                }
                Page::Tags => match meta.as_mut() {
                    Some(meta) => {
                        panel_change = tags::panel(
                            ui,
                            meta,
                            &known,
                            &self.tag_list,
                            &settings.quick_tags,
                            &quick_tag_keys(&settings.keys),
                            &mut tag_input,
                            &palette,
                        );
                    }
                    None => {
                        ui.label("Open a photo or video to tag it.");
                    }
                },
                Page::Filter => {
                    filter_changed = tags::filter_panel(ui, &mut filter, &known, count, &palette);
                }
                Page::Help(tab) => {
                    ui.horizontal(|ui| {
                        for (label, option) in [
                            ("Keys", HelpTab::Keys),
                            ("Version", HelpTab::Version),
                            ("Report an issue", HelpTab::Report),
                        ] {
                            if hand(ui.selectable_label(tab == option, label)).clicked() {
                                next = Some(Page::Help(option));
                            }
                        }
                    });
                    ui.separator();
                    match tab {
                        HelpTab::Keys => {
                            let room = (page_room - 100.0).max(120.0);
                            keys_overview(ui, &settings, &mut self.help_search, room, &palette);
                        }
                        HelpTab::Version => self.version_ui(ctx, ui, &palette),
                        HelpTab::Report => self.report_ui(ctx, ui, &palette),
                    }
                }
            }
        });
        self.page = if modal.should_close() { None } else { next };
        if !matches!(self.page, Some(Page::Settings(_))) {
            // Checked again next time, in case another app took over.
            self.is_default = None;
        }
        self.rebinding =
            rebinding.filter(|_| self.page == Some(Page::Settings(SettingsTab::Keybinds)));
        self.tag_input = tag_input;
        match settings_change {
            Some(SettingsChange::MakeDefault) => {
                match crate::desktop::make_default() {
                    Ok(count) => {
                        self.notify(
                            ctx,
                            format!("Ommata now opens {count} photo and video types"),
                        );
                    }
                    Err(error) => {
                        self.notify(ctx, format!("Couldn't make Ommata the default: {error}"));
                    }
                }
                self.is_default = None;
            }
            Some(SettingsChange::List(tags::ListChange::Add(tag))) => self.remember_tags([tag]),
            Some(SettingsChange::List(tags::ListChange::Forget(tag))) => self.forget_tag(ctx, &tag),
            None => {}
        }
        match panel_change {
            Some(tags::PanelChange::Tags) => {
                if let (Some(path), Some(meta)) = (current, meta) {
                    self.set_meta(ctx, &path, meta);
                }
            }
            Some(tags::PanelChange::Forget(tag)) => self.forget_tag(ctx, &tag),
            None => {}
        }
        if filter_changed {
            self.folder.filter = filter;
            self.apply_filter(ctx, None);
        }
        if new_settings != settings {
            let check_turned_on = new_settings.check_updates && !settings.check_updates;
            self.settings = new_settings.clamp();
            if let Err(error) = self.settings.save() {
                self.notify(ctx, format!("Couldn't save settings: {error}"));
            }
            if check_turned_on && self.updater.state() == update::State::Unknown {
                self.updater.check();
            }
            self.sync_waveform(ctx);
        }
    }

    pub(super) fn version_ui(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        palette: &ommata_ui::theme::Palette,
    ) {
        let version = format!("Ommata {}", update::VERSION);
        ui.label(egui::RichText::new(version).size(18.0).strong());
        ui.label(egui::RichText::new(update::install_kind()).color(palette.muted));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            self.update_controls(ctx, ui, palette, true);
        });
        ui.add_space(8.0);
        if ui.link("What's new in each release").clicked()
            && let Err(error) = update::open_url(&update::releases_url())
        {
            self.notify(ctx, error);
        }
    }

    pub(super) fn report_ui(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        palette: &ommata_ui::theme::Palette,
    ) {
        let details = update::system_details(&self.renderer, &self.video_decoding);
        ui.label("Something not working? Report it on GitHub, with these details filled in:");
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(palette.surface)
            .corner_radius(6.0)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new(format!(
                        "Ommata {} ({})\n{details}",
                        update::VERSION,
                        update::install_kind()
                    ))
                    .monospace()
                    .size(12.0)
                    .color(palette.muted),
                );
            });
        ui.add_space(8.0);
        let mut url = None;
        ui.horizontal(|ui| {
            if filled_button(ui, "Report an issue", palette.accent, palette).clicked() {
                url = Some(update::report_url(&details));
            }
            if ui.button("Suggest a feature").clicked() {
                url = Some(update::feature_url());
            }
        });
        if let Some(url) = url
            && let Err(error) = update::open_url(&url)
        {
            self.notify(ctx, error);
        }
    }

    /// Quit and start the newly installed version on the same file.
    pub(super) fn restart(&mut self, ctx: &egui::Context) {
        if self.any_dirty() || self.job.is_some() {
            self.notify(ctx, "Save or revert your edits first");
            return;
        }
        // Else the new version would hand its file to this one and exit.
        if let Some(instance) = self.instance.take() {
            instance.release();
        }
        match update::restart(self.current().map(PathBuf::as_path)) {
            Ok(()) => {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(error) => self.notify(ctx, format!("Couldn't restart: {error}")),
        }
    }

    /// A card in the corner while an update is out, from the moment the
    /// window opens, until it is installed or closed with Later.
    pub(super) fn update_card(&mut self, ctx: &egui::Context) {
        let version = match self.updater.state() {
            update::State::Available(version)
            | update::State::Downloading(version)
            | update::State::Installed(version)
            | update::State::Failed(version, _) => version,
            _ => return,
        };
        if self.update_card_closed || self.page.is_some() || self.slideshow.on {
            return;
        }
        let palette = self.theme.palette;
        let offset = if self.player.is_some() { -84.0 } else { -24.0 };
        egui::Area::new(Id::unique("update card"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, offset))
            .show(ctx, |ui| {
                bar_frame(&palette).show(ui, |ui| {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("Update available").strong());
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("Ommata {version} is out."))
                                .color(palette.muted),
                        )
                        .extend(),
                    );
                    ui.horizontal(|ui| {
                        self.update_controls(ctx, ui, &palette, false);
                        // Without an AppImage, the button above already opens
                        // the release page.
                        if update::appimage().is_some()
                            && hand(ui.button("What's new")).clicked()
                            && let Err(error) = update::open_url(&update::release_url(&version))
                        {
                            self.notify(ctx, error);
                        }
                        if hand(ui.button("Later")).clicked() {
                            self.update_card_closed = true;
                        }
                    });
                    ui.add_space(2.0);
                });
            });
    }

    pub(super) fn toast(&mut self, ctx: &egui::Context) {
        let Some((message, until)) = self.toast.clone() else {
            return;
        };
        let now = ctx.input(|input| input.time);
        if now > until {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_secs_f64(until - now));
        let palette = self.theme.palette;
        // Above the player's bar, which has a second row for two videos.
        let offset = if self.compared_videos().is_some() {
            -100.0
        } else if self.player.is_some() {
            -84.0
        } else {
            -24.0
        };
        // An area lays out inside last frame's size, so a toast reusing the
        // area of a shorter one would wrap into it. Each message gets its own
        // area, sized in an invisible first pass, and the text never wraps.
        egui::Area::new(Id::unique(("toast", message.as_str())))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, offset))
            .interactable(false)
            .show(ctx, |ui| {
                bar_frame(&palette).show(ui, |ui| {
                    ui.add(egui::Label::new(message.as_str()).extend());
                });
            });
    }

    pub(super) fn trash_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut skip) = self.confirm_trash else {
            return;
        };
        let Some(path) = self.current() else {
            self.confirm_trash = None;
            return;
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = ellipsize(&name, 40);
        let palette = self.theme.palette;
        // Consumed here, so Enter confirms instead of also toggling a focused
        // checkbox.
        let enter = ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Enter));
        let escape = ctx.input(|input| input.key_pressed(Key::Escape));
        let mut confirmed = enter;
        let mut cancelled = escape;
        modal("trash", ctx, &palette).show(ctx, |ui| {
            ui.set_width(320.0);
            ui.heading(format!("Move {name} to the trash?"));
            ui.label(
                egui::RichText::new("You can restore it from the trash.").color(palette.muted),
            );
            ui.add_space(4.0);
            hand(ui.checkbox(&mut skip, "Don't ask again until Ommata closes"));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
                if filled_button(ui, "Move to trash", palette.danger, &palette).clicked() {
                    confirmed = true;
                }
            });
        });
        if cancelled {
            self.confirm_trash = None;
        } else if confirmed {
            self.confirm_trash = None;
            self.trash_without_asking = skip;
            self.trash_current(ctx);
        } else {
            self.confirm_trash = Some(skip);
        }
    }

    /// Asked before saving over a file that has no trash to go to: the
    /// original, and with it whatever a trim cut off, is gone for good.
    pub(super) fn overwrite_dialog(&mut self, ctx: &egui::Context) {
        let Some(path) = self.confirm_overwrite.clone() else {
            return;
        };
        if self.current() != Some(&path) {
            self.confirm_overwrite = None;
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = ellipsize(&name, 40);
        let trimmed = self.trims.contains_key(&path);
        let palette = self.theme.palette;
        // Escape cancels; Enter doesn't confirm, as this can't be undone.
        let mut cancelled = ctx.input(|input| input.key_pressed(Key::Escape));
        let mut choice = None;
        modal("overwrite", ctx, &palette).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading(format!("Save over {name}?"));
            ui.label(if trimmed {
                "There's no trash here, so the parts trimmed off can't be recovered."
            } else {
                "There's no trash here, so the original can't be recovered."
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
                if ui.button("Save copy").clicked() {
                    choice = Some(SaveMode::Copy);
                }
                if filled_button(ui, "Save over", palette.danger, &palette).clicked() {
                    choice = Some(SaveMode::Overwrite);
                }
            });
        });
        if cancelled || choice.is_some() {
            self.confirm_overwrite = None;
        }
        if let Some(mode) = choice {
            self.start_save(ctx, mode, true);
        }
    }

    /// Asked after the trash failed: delete the current file for good?
    pub(super) fn delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(reason) = self.confirm_delete.clone() else {
            return;
        };
        let Some(path) = self.current() else {
            self.confirm_delete = None;
            return;
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = ellipsize(&name, 40);
        let palette = self.theme.palette;
        // Escape cancels; Enter doesn't confirm, as deleting can't be undone.
        let mut cancelled = ctx.input(|input| input.key_pressed(Key::Escape));
        let mut confirmed = false;
        modal("delete", ctx, &palette).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading(format!("Delete {name} permanently?"));
            ui.label("It can't be moved to the trash here, so it can't be restored.");
            ui.label(egui::RichText::new(ellipsize(&reason, 160)).color(palette.muted));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
                if filled_button(ui, "Delete", palette.danger, &palette).clicked() {
                    confirmed = true;
                }
            });
        });
        if cancelled {
            self.confirm_delete = None;
        } else if confirmed {
            self.confirm_delete = None;
            self.delete_current(ctx);
        }
    }

    pub(super) fn quit_dialog(&mut self, ctx: &egui::Context) {
        let close_requested = ctx.input(|input| input.viewport().close_requested());
        if close_requested && !self.quitting && self.any_dirty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_quit = true;
        }
        if !self.confirm_quit {
            return;
        }
        let palette = self.theme.palette;
        modal("quit", ctx, &palette).show(ctx, |ui| {
            ui.set_width(300.0);
            ui.heading("Discard unsaved edits?");
            ui.label(
                egui::RichText::new("Your crops, rotations and trims haven't been saved.")
                    .color(palette.muted),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    self.confirm_quit = false;
                }
                if filled_button(ui, "Discard", palette.danger, &palette).clicked() {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }
}

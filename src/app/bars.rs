//! The top, edit, tag and bottom bars.

use super::*;

impl App {
    /// The top bar; returns its bottom edge, or `None` with no file open.
    pub(super) fn top_bar(&mut self, ctx: &egui::Context, opacity: f32) -> Option<f32> {
        let path = self.current().cloned()?;
        let kind = library::kind(&path);
        let dirty = self.is_dirty(&path);
        let palette = self.theme.palette;
        let wrap = self.top_bar_wrap;
        let last = self.top_bar_widths;
        // Wrapped rows are centred on each other.
        let pads = if wrap {
            let widest = last.0.max(last.1);
            ((widest - last.0) / 2.0, (widest - last.1) / 2.0)
        } else {
            (0.0, 0.0)
        };
        let mut widths = (0.0, 0.0);
        let area = egui::Area::new(Id::unique("top"))
            .anchor(Align2::CENTER_TOP, vec2(0.0, 12.0))
            .show(ctx, |ui| {
                ui.set_opacity(opacity);
                bar_frame(&palette).show(ui, |ui| {
                    let mut name = |this: &mut Self, ui: &mut egui::Ui| {
                        ui.add_space(pads.0);
                        let row = ui.horizontal(|ui| {
                            this.top_name(ctx, ui, &path, dirty, &palette);
                        });
                        widths.0 = row.response.rect.width();
                    };
                    let mut controls = |this: &mut Self, ui: &mut egui::Ui| {
                        ui.add_space(pads.1);
                        let row = ui.horizontal(|ui| {
                            this.top_controls(ctx, ui, kind, dirty, &palette);
                        });
                        widths.1 = row.response.rect.width();
                    };
                    if wrap {
                        // Too wide for the window: the controls go on a second row.
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| name(self, ui));
                            ui.horizontal(|ui| controls(self, ui));
                        });
                    } else {
                        ui.horizontal(|ui| {
                            name(self, ui);
                            ui.separator();
                            controls(self, ui);
                        });
                    }
                });
            });
        // Each part is measured on its own, so the choice doesn't depend on
        // the layout it made; redo the frame when it changes. The bar is
        // centred on last frame's size, so a frame drawn at a new width would
        // sit off-centre and visibly jump back on the next one.
        let spacing = ctx.global_style().spacing.item_spacing.x * 2.0 + 8.0;
        let room = ctx.content_rect().width() - 24.0 - 2.0 * BAR_MARGIN;
        let wrap_now = widths.0 + spacing + widths.1 > room;
        let moved = (widths.0 - last.0).abs() > 0.5 || (widths.1 - last.1).abs() > 0.5;
        self.top_bar_widths = widths;
        if wrap_now != wrap || moved {
            self.top_bar_wrap = wrap_now;
            ctx.request_discard("top bar layout");
        }
        // The save buttons sit beside the bar, not in it, so the bar stays put
        // when edits come and go; in it only when the window has no room.
        let bar = area.response.rect;
        let room = ctx.content_rect().right() - BAR_MARGIN - (bar.right() + 8.0);
        self.save_beside = self.save_width + 24.0 <= room;
        if self.save_beside && (dirty || self.job.is_some()) {
            egui::Area::new(Id::unique("save"))
                .fixed_pos(bar.right_top() + vec2(8.0, 0.0))
                .show(ctx, |ui| {
                    ui.set_opacity(opacity);
                    bar_frame(&palette).show(ui, |ui| {
                        // As tall as the bar, the buttons level with its own.
                        ui.set_height(bar.height() - 14.0);
                        let layout = egui::Layout::left_to_right(egui::Align::Center);
                        ui.with_layout(layout, |ui| self.save_row(ctx, ui, kind, &palette));
                    });
                });
        }
        Some(bar.bottom())
    }

    /// Space the edit bar takes under the top bar, with the gap after it;
    /// none while it is closed or there is no file.
    pub(super) fn edit_bar_extent(&self) -> f32 {
        if self.edit_bar && self.current().is_some() {
            self.edit_bar_height + 6.0
        } else {
            0.0
        }
    }

    /// The edit bar, just under the top bar at `top`: the tools that change
    /// the current file (rotate, flip, crop and annotate for a photo, rotate
    /// and trim for a video, trim for audio). While drawing, it has two rows:
    /// Undo and Redo, the tools and Done, which stay in place whatever the
    /// tool, and the options of the tool in use.
    pub(super) fn edit_bar(&mut self, ctx: &egui::Context, top: f32, opacity: f32) {
        if self.edit_bar_extent() == 0.0 {
            return;
        }
        let palette = self.theme.palette;
        let kind = self.current_kind();
        // Items wrap inside the window instead of running off it.
        let window = ctx.content_rect();
        let room = window.width() - 2.0 * BAR_MARGIN - 40.0;
        // Everything is placed by the rows' last widths and never by the size
        // egui remembers for the area: that one is still the bar of before
        // when drawing starts or ends, and the bar would jump (#80).
        let last = self.edit_rows;
        let widest = last.tools.max(last.options);
        let mut rows = last;
        let frame = bar_frame(&palette);
        let left = window.center().x - (widest + frame.total_margin().sum().x) / 2.0;
        let shown = egui::Area::new(Id::unique("edit bar"))
            .fixed_pos(pos2(left, top + 6.0))
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_opacity(opacity);
                frame.show(ui, |ui| {
                    ui.set_max_width(room);
                    if self.annotating() {
                        markup::themed(ui);
                        rows = self.annotation_rows(ui, room);
                    } else {
                        let row = ui.horizontal(|ui| self.edit_icons(ctx, ui, kind));
                        rows = EditRows {
                            tools: row.response.rect.width(),
                            ..Default::default()
                        };
                    }
                });
            });
        let height = shown.response.rect.height();
        // Redo a frame laid out for other rows, or it would show off-centre.
        if !rows.fit(&last) || (height - self.edit_bar_height).abs() > 0.5 {
            self.edit_rows = rows;
            self.edit_bar_height = height;
            ctx.request_discard("edit bar layout");
        }
    }

    /// The two rows of the edit bar while drawing, each wrapping within `room`;
    /// returns their size.
    fn annotation_rows(&mut self, ui: &mut egui::Ui, room: f32) -> EditRows {
        let last = self.edit_rows;
        let widest = last.tools.max(last.options);
        let spare = (widest - last.tools) / 2.0;
        // On one line, Undo and Redo are at the bar's left edge and Done at its
        // right, with the spare room around the tools. Wrapped, the items stay
        // together in the middle.
        let (pad, gap) = if last.wrapped {
            (spare, 0.0)
        } else {
            (0.0, spare.min((room - last.tools) / 2.0).max(0.0))
        };
        let palette = self.theme.palette;
        let mut done = false;
        let tools = padded_row(ui, pad, room, |ui| {
            self.annotation_history(ui);
            ui.add_space(gap);
            self.markup.tools(ui, self.settings.tool_labels, &palette);
            ui.add_space(gap);
            done = filled_button(ui, "Done", palette.accent, &palette)
                .on_hover_text("Stop annotating (Esc)")
                .clicked();
        });
        let options = padded_row(ui, (widest - last.options) / 2.0, room, |ui| {
            self.markup.options(ui, self.settings.tool_labels, &palette);
        });
        if done {
            self.toggle_markup();
        }
        EditRows {
            tools: tools.x - 2.0 * gap,
            options: options.x,
            wrapped: tools.y > 1.5 * ICON_SIZE,
        }
    }

    /// The buttons of the edit bar for a file of `kind`.
    fn edit_icons(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, kind: Option<Kind>) {
        match kind {
            Some(Kind::Image) => {
                let tips = self.edit_tips();
                let cropping = self.crop.is_some();
                let action = crop_ui::edit_buttons(ui, &tips.as_ref(), cropping);
                self.run_edit(ctx, action);
                if self.can_annotate() {
                    let tip = "Annotate: draw, add lines and shapes";
                    let label = self.settings.tool_labels.then_some("Annotate");
                    if label_button(ui, Icon::Pencil, label, false, tip).clicked() {
                        self.toggle_markup();
                    }
                }
            }
            Some(Kind::Video | Kind::Audio) => {
                if kind == Some(Kind::Video) {
                    let tips = self.edit_tips();
                    let action = crop_ui::rotate_buttons(ui, &tips.as_ref());
                    self.run_edit(ctx, action);
                }
                self.trim_button(ctx, ui);
            }
            None => {}
        }
    }

    /// Show or hide the tag bar; shown, its field takes the cursor.
    pub(super) fn toggle_tag_bar(&mut self, ctx: &egui::Context) {
        if self.tag_bar {
            self.tag_bar = false;
        } else {
            self.open_tag_bar(ctx);
        }
    }

    pub(super) fn open_tag_bar(&mut self, ctx: &egui::Context) {
        self.enter(ctx, Mode::Tags);
        self.tag_bar = true;
        self.focus_tag_input = true;
    }

    /// The tag bar, just under the top bar at `top`.
    pub(super) fn tag_bar(&mut self, ctx: &egui::Context, top: f32, opacity: f32) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        let mut input = std::mem::take(&mut self.tag_input);
        let focus = std::mem::take(&mut self.focus_tag_input);
        let area =
            egui::Area::new(Id::unique("tag bar")).anchor(Align2::CENTER_TOP, vec2(0.0, top + 6.0));
        let room = ctx.content_rect().width();
        let (rect, edit) = self.tag_fields(ctx, area, room, &path, &mut input, focus, opacity);
        self.tag_bar_height = rect.height();
        self.tag_input = input;
        if edit {
            self.page = Some(Page::Tags);
        }
    }

    /// What tags the file at `path`, in `area` with `room` points of width:
    /// rating, label, a field to add tags that holds `input`, and Edit tags for
    /// removing them. Returns where it is, and whether Edit tags was clicked.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tag_fields(
        &mut self,
        ctx: &egui::Context,
        area: egui::Area,
        room: f32,
        path: &Path,
        input: &mut String,
        focus: bool,
        opacity: f32,
    ) -> (Rect, bool) {
        let palette = self.theme.palette;
        let mut meta = self.meta_of(path);
        let known = self.known_tags();
        let reject_key = self.key_name(Action::Reject);
        let shown = area.show(ctx, |ui| {
            ui.set_opacity(opacity);
            let bar = bar_frame(&palette).show(ui, |ui| {
                ui.set_max_width(room - 2.0 * BAR_MARGIN - 24.0);
                let reject = reject_key.as_deref();
                tags::bar(ui, &mut meta, input, focus, &known, reject, &palette)
            });
            bar.inner
        });
        let (changed, edit) = shown.inner;
        if changed {
            self.set_meta(ctx, path, meta);
        }
        (shown.response.rect, edit)
    }

    /// The file's name, which renames it, and its place in the folder.
    pub(super) fn top_name(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        path: &Path,
        dirty: bool,
        palette: &ommata_ui::theme::Palette,
    ) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let short = ellipsize(&name, 48);
        let text = egui::RichText::new(short).strong();
        let galley = egui::WidgetText::from(text).into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Body,
        );
        // The name and the rename field share one box, so the
        // whole box is the click target and nothing shifts.
        let size = vec2(
            (galley.size().x + 2.0 * NAME_MARGIN.x).max(120.0),
            ui.spacing().interact_size.y,
        );
        if self.rename.is_some() {
            self.rename_field(ctx, ui, size);
        } else {
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            if response.hovered() {
                let widget = &ui.visuals().widgets.hovered;
                ui.painter().rect(
                    rect,
                    widget.corner_radius,
                    ui.visuals().extreme_bg_color,
                    widget.bg_stroke,
                    egui::StrokeKind::Inside,
                );
            }
            let text_pos = pos2(
                rect.left() + NAME_MARGIN.x,
                rect.center().y - galley.size().y / 2.0,
            );
            ui.painter().galley(text_pos, galley, palette.fg);
            focus_ring(ui, &response);
            if hand(response).on_hover_text("Rename (F2)").clicked() {
                self.start_rename();
            }
        }
        // Its room is kept without edits too, so the bar doesn't move.
        let (dot, response) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
        if dirty {
            ui.painter()
                .circle_filled(dot.center(), 3.5, palette.accent);
            response.on_hover_text("Unsaved edits");
        }
        if self.folder.files.len() > 1 {
            ui.label(
                egui::RichText::new(format!(
                    "{} / {}",
                    self.folder.index + 1,
                    self.folder.files.len()
                ))
                .color(palette.muted),
            );
        }
        if self.folder.filter.is_active() {
            let (matching, total) = self.filter_count();
            let filter_tip = self.tip("Filter", Action::Filter);
            let text =
                egui::RichText::new(format!("Filter {matching}/{total}")).color(palette.accent);
            if hand(ui.selectable_label(true, text))
                .on_hover_text(filter_tip)
                .clicked()
            {
                self.page = Some(Page::Filter);
            }
        }
        let meta = self.meta_of(path);
        match tags::summary(ui, &meta, palette) {
            Some(tags::SummaryClick::TagBar) => self.toggle_tag_bar(ctx),
            Some(tags::SummaryClick::EditTags) => self.page = Some(Page::Tags),
            None => {}
        }
    }

    /// Saving's progress, or Revert, Save copy and Save; measured for
    /// `save_width`.
    pub(super) fn save_row(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        kind: Option<Kind>,
        palette: &ommata_ui::theme::Palette,
    ) {
        let row = ui.horizontal(|ui| {
            if let Some(job) = &self.job {
                ui.add(egui::Spinner::new());
                let fraction = job.progress.fraction();
                ui.label(if fraction > 0.0 {
                    format!("Saving {:.0}%", fraction * 100.0)
                } else {
                    "Saving…".into()
                });
                if kind.is_some_and(Kind::plays) && ui.button("Cancel").clicked() {
                    job.progress.cancel.store(true, Relaxed);
                }
            } else {
                if ui
                    .button("Revert")
                    .on_hover_text("Discard edits (Ctrl+Z)")
                    .clicked()
                {
                    self.revert(ctx);
                }
                if ui
                    .button("Save copy")
                    .on_hover_text("Save as name-edit (Ctrl+Shift+S)")
                    .clicked()
                {
                    self.save(ctx, SaveMode::Copy);
                }
                if filled_button(ui, "Save", palette.accent, palette)
                    .on_hover_text("Overwrite the original (Ctrl+S)")
                    .clicked()
                {
                    self.save(ctx, SaveMode::Overwrite);
                }
            }
        });
        self.save_width = row.response.rect.width();
    }

    /// The edit buttons' hover texts, with their keys.
    pub(super) fn edit_tips(&self) -> OwnedEditTips {
        OwnedEditTips {
            rotate_left: self.tip("Rotate left", Action::RotateLeft),
            rotate_right: self.tip("Rotate right", Action::RotateRight),
            flip: self.tip("Flip", Action::Flip),
            crop: self.tip("Crop", Action::Crop),
        }
    }

    /// Do what a click in the edit bar asked for.
    pub(super) fn run_edit(&mut self, ctx: &egui::Context, action: Option<EditAction>) {
        match action {
            Some(EditAction::RotateLeft) => self.rotate(false),
            Some(EditAction::RotateRight) => self.rotate(true),
            Some(EditAction::Flip) => self.flip(),
            Some(EditAction::ToggleCrop) if self.crop.is_some() => self.apply_crop(),
            Some(EditAction::ToggleCrop) => self.start_crop(ctx),
            None => {}
        }
    }

    /// The trim button of a video's or an audio file's edit bar.
    fn trim_button(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let key = |action| self.key_name(action).unwrap_or_default();
        let tip = format!(
            "Trim ({}), set in/out with {} / {}",
            key(Action::Trim),
            key(Action::TrimStart),
            key(Action::TrimEnd)
        );
        if icon_toggle(ui, Icon::Trim, self.trim_mode, &tip).clicked() {
            self.toggle_trim(ctx);
        }
    }

    /// The tools for the current file, saving, and the window buttons.
    pub(super) fn top_controls(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        kind: Option<Kind>,
        dirty: bool,
        palette: &ommata_ui::theme::Palette,
    ) {
        if let Some(current) = self.crop.as_ref().map(|tool| tool.aspect) {
            match crop_ui::crop_controls(ui, current, palette) {
                Some(CropChoice::Aspect(aspect)) => self.set_crop_aspect(aspect),
                Some(CropChoice::Cancel) => self.crop = None,
                Some(CropChoice::Done) => self.apply_crop(),
                None => {}
            }
            return;
        }
        if kind.is_some() {
            let edit = icon_toggle(ui, Icon::Edit, self.edit_bar, "Edit");
            edit.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, self.edit_bar, "Edit")
            });
            if edit.clicked() {
                self.toggle_edit_bar(ctx);
            }
        }
        if self.can_compare() {
            self.compare_button(ctx, ui, palette);
        }
        if icon_toggle(ui, Icon::Tag, self.tag_bar, "Tags and rating (Ctrl+K)").clicked() {
            self.toggle_tag_bar(ctx);
        }
        if (dirty || self.job.is_some()) && !self.save_beside {
            ui.separator();
            self.save_row(ctx, ui, kind, palette);
        }
        ui.separator();
        let fullscreen = ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
        let (screen_icon, screen_tip) = if fullscreen {
            (
                Icon::ExitFullscreen,
                self.tip("Leave fullscreen", Action::Fullscreen),
            )
        } else {
            (Icon::Fullscreen, self.tip("Fullscreen", Action::Fullscreen))
        };
        if icon(ui, screen_icon, &screen_tip).clicked() {
            toggle_fullscreen(ctx);
        }
        if self.folder.files.len() > 1 {
            let tip = self.tip("Slideshow", Action::Slideshow);
            if icon_toggle(ui, Icon::Slideshow, self.slideshow.on, &tip).clicked() {
                self.toggle_slideshow(ctx);
            }
        }
        ui.add_space(8.0);
        if icon(ui, Icon::Settings, "Settings").clicked() {
            self.page = Some(Page::Settings(SettingsTab::General));
        }
        if icon(ui, Icon::Help, &self.tip("Help", Action::Help)).clicked() {
            self.page = Some(Page::Help(HelpTab::Keys));
        }
        // Last, and set apart, so a click meant for Help can't land on it.
        ui.add_space(16.0);
        let trash = if self.trash_without_asking {
            icon_button(
                ui,
                Icon::Trash,
                false,
                Some(palette.danger),
                "Move to trash without asking (Del)",
            )
        } else {
            icon(ui, Icon::Trash, "Move to trash (Del)")
        };
        if trash.clicked() {
            self.ask_trash(ctx);
        }
    }

    pub(super) fn bottom_bar(&mut self, ctx: &egui::Context, opacity: f32) {
        // Put back below while it is open, so it ends with the video.
        let mut time_entry = self.time_entry.take();
        let Some(path) = self.current().cloned() else {
            return;
        };
        let trim = self
            .trim_mode
            .then(|| self.trims.get(&path).copied())
            .flatten();
        let palette = self.theme.palette;
        let Some(duration) = self
            .player
            .as_ref()
            .filter(|(_, player)| player.info.is_some())
            .map(|(_, player)| player.duration())
        else {
            return;
        };
        let width = (ctx.content_rect().width() - 32.0).min(900.0);
        let has_subtitles = self
            .player
            .as_ref()
            .is_some_and(|(_, player)| !player.subtitles().tracks().is_empty());
        // The seek bar takes what the other items leave: play, the time,
        // subtitles, mute and the volume bar, with the gaps between them.
        // The time is measured at its widest, the duration on both sides.
        let time_width = time_width(ctx, duration);
        let icons = if has_subtitles { 3.0 } else { 2.0 };
        let gaps = icons + 2.0;
        let others = time_width + icons * ICON_SIZE + VOLUME_WIDTH + gaps * BAR_GAP;
        let timeline_width = (width - 24.0 - others).max(40.0);
        let step = wave_step(ctx.pixels_per_point());
        let columns = ((timeline_width - 12.0) / step).max(1.0) as usize;
        let levels = self.wave_columns(columns, duration).map(<[f32]>::to_vec);
        // A finished waveform sweeps in from the left, easing out.
        let levels = levels.map(|mut levels| {
            let started = *self.wave_reveal.get_or_insert_with(Instant::now);
            let progress = (started.elapsed().as_secs_f32() / WAVE_REVEAL_SECS).min(1.0);
            if progress < 1.0 {
                let eased = 1.0 - (1.0 - progress).powi(2);
                levels.truncate((levels.len() as f32 * eased).ceil() as usize);
                ctx.request_repaint();
            }
            levels
        });
        let settings = self.settings.clone();
        // Until the scan is done the bar keeps the waveform's height and
        // shows that it is loading.
        let loading = settings.waveform
            && self
                .wave
                .as_ref()
                .is_some_and(|(_, waveform)| !waveform.done.load(Relaxed));
        let wave = match levels.as_deref().filter(|_| settings.waveform) {
            Some(levels) => Some(levels),
            None if loading => Some(&[][..]),
            None => None,
        }
        .map(|levels| Wave {
            levels,
            min: settings.wave_min,
            max: settings.wave_max,
            filled: settings.wave_filled,
            loading,
        });
        let mute_tip = self.tip("Mute", Action::Mute);
        let subtitles_tip = self.tip("Subtitles", Action::Subtitles);
        let time_tip = self.tip("Type a time to jump to", Action::JumpToTime);
        // Seek-bar thumbnails come turned as the file asks; add the user's turn.
        let turns = self.current().map_or(0, |path| self.turns_of(path));
        let Some((_, player)) = &mut self.player else {
            return;
        };
        let tracks = player.subtitles().tracks();
        let chosen = player.subtitles().chosen();
        let mut picked = None;
        let mut action = None;
        let shown = egui::Area::new(Id::unique("bottom"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -12.0))
            .show(ctx, |ui| {
                ui.set_opacity(opacity);
                bar_frame(&palette).show(ui, |ui| {
                    ui.set_width(width - 24.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = BAR_GAP;
                        // The row centres each item in its height so far, so
                        // it starts at the seek bar's full height: otherwise
                        // play and the time sit higher than the waveform.
                        ui.set_min_height(timeline_height(wave.as_ref()));
                        let play = if player.paused {
                            Icon::Play
                        } else {
                            Icon::Pause
                        };
                        if icon(ui, play, "Play/pause (Space)").clicked() {
                            action = Some(BarAction::TogglePlay);
                        }
                        if let Some(time) = time_display(
                            ui,
                            time_width,
                            &mut time_entry,
                            player.shown_time(),
                            duration,
                            &time_tip,
                        ) {
                            action = Some(BarAction::Seek(time, true));
                        }
                        let (timeline_action, hover) = timeline(
                            ui,
                            timeline_width,
                            player.shown_time(),
                            duration,
                            trim,
                            wave,
                            &mut self.drag,
                            &palette,
                        );
                        if timeline_action.is_some() {
                            action = timeline_action;
                        }
                        if let Some((time, at)) = hover {
                            hover_preview(ctx, &mut self.view, player, time, at, turns, &palette);
                        }
                        if !tracks.is_empty() {
                            let button =
                                icon_toggle(ui, Icon::Subtitles, chosen.is_some(), &subtitles_tip);
                            picked = subtitles_menu(&button, &tracks, chosen);
                            // Where the screenshot tool clicks to open the menu.
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| {
                                data.insert_temp(Id::unique(SUBTITLES_BUTTON), button.rect);
                            });
                        }
                        let volume_icon = if player.muted || player.volume == 0.0 {
                            Icon::Muted
                        } else {
                            Icon::Volume
                        };
                        if icon(ui, volume_icon, &mute_tip).clicked() {
                            player.muted = !player.muted;
                        }
                        let muted = player.muted;
                        if volume_bar(ui, VOLUME_WIDTH, &mut player.volume, muted, &palette) {
                            player.muted = false;
                        }
                    });
                });
            });
        self.bottom_bar_top = Some(shown.response.rect.top());
        self.time_entry = time_entry;
        if let Some(index) = picked {
            self.pick_subtitles(index);
        }
        match action {
            Some(BarAction::TogglePlay) => self.toggle_play(),
            // Dragging the playhead pauses so each frame under the pointer
            // shows; playback resumes on release if it was running.
            Some(BarAction::Scrub(time)) => {
                if let Some((_, player)) = &mut self.player {
                    if self.resume_after_drag.is_none() {
                        self.resume_after_drag = Some(!player.paused);
                        player.set_paused(true);
                    }
                    player.scrub(time);
                }
            }
            Some(BarAction::Seek(time, exact)) => {
                if let Some((_, player)) = &mut self.player {
                    // Ending an active drag: the drag preview stays on screen
                    // until the full-resolution exact frame replaces it.
                    player.seek(time, exact);
                    if self.resume_after_drag.take() == Some(true) {
                        player.set_paused(false);
                    }
                }
            }
            Some(BarAction::Trim { start, time, done }) => {
                self.set_trim_point(start, time, done);
            }
            None => {}
        }
    }

    /// Update status and its action. `full` (the Version tab) shows every
    /// state; the update card shows only an update on offer or in progress.
    pub(super) fn update_controls(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        palette: &ommata_ui::theme::Palette,
        full: bool,
    ) {
        let accent =
            |ui: &mut egui::Ui, text: String| filled_button(ui, text, palette.accent, palette);
        let muted = |text: &str| egui::RichText::new(text).color(palette.muted);
        match self.updater.state() {
            update::State::Unknown if full => {
                if ui.button("Check for updates").clicked() {
                    self.updater.check();
                }
            }
            update::State::Checking if full => {
                ui.add(egui::Spinner::new());
                ui.label(muted("Checking for updates…"));
            }
            update::State::UpToDate if full => {
                ui.label(muted("You have the latest version."));
                if ui.button("Check again").clicked() {
                    self.updater.check();
                }
            }
            update::State::CheckFailed(error) if full => {
                ui.label(muted("Couldn't check for updates."))
                    .on_hover_text(error);
                if ui.button("Try again").clicked() {
                    self.updater.check();
                }
            }
            update::State::Available(version) => {
                if update::appimage().is_none() {
                    let hint = if update::is_system_package() {
                        "Arrives with your next system update; click for the release notes"
                    } else {
                        "Open the release page"
                    };
                    let available = ui
                        .button(format!("v{version} available"))
                        .on_hover_text(hint);
                    if available.clicked()
                        && let Err(error) = update::open_url(&update::release_url(&version))
                    {
                        self.notify(ctx, error);
                    }
                } else if accent(ui, format!("Update to v{version}"))
                    .on_hover_text("Download and install the new version")
                    .clicked()
                {
                    self.updater.install(version);
                }
            }
            update::State::Downloading(version) => {
                ui.add(egui::Spinner::new());
                ui.label(format!("Updating to v{version}…"));
            }
            update::State::Installed(version) => {
                if accent(ui, "Restart to update".into())
                    .on_hover_text(format!("Ommata {version} is installed"))
                    .clicked()
                {
                    self.restart(ctx);
                }
            }
            update::State::Failed(version, error) => {
                if ui
                    .button("Update failed, retry")
                    .on_hover_text(error)
                    .clicked()
                {
                    self.updater.install(version);
                }
            }
            _ => {}
        }
    }
}

/// The width `time_display` needs for times up to `duration`.
pub(super) fn time_width(ctx: &egui::Context, duration: f64) -> f32 {
    ctx.fonts_mut(|fonts| {
        let text = format!("{0} / {0}", fmt_time(duration));
        fonts
            .layout_no_wrap(text, FontId::monospace(12.0), Color32::WHITE)
            .size()
            .x
    })
}

/// The time shown and the duration, `width` wide. A click turns them into a
/// field for `entry`: Enter returns the time typed, if it is one, and Esc or
/// clicking away cancels.
pub(super) fn time_display(
    ui: &mut egui::Ui,
    width: f32,
    entry: &mut Option<TimeEntry>,
    time: f64,
    duration: f64,
    tip: &str,
) -> Option<f64> {
    let font = FontId::monospace(12.0);
    let Some(typed) = entry else {
        let text = format!("{} / {}", fmt_time(time), fmt_time(duration));
        let label = egui::Label::new(egui::RichText::new(text).font(font))
            .selectable(false)
            .sense(Sense::click());
        if hand(ui.add(label)).on_hover_text(tip).clicked() {
            *entry = Some(TimeEntry::at(time));
        }
        return None;
    };
    let id = Id::unique("time entry");
    let field = egui::TextEdit::singleline(&mut typed.text)
        .id(id)
        .font(font)
        .margin(vec2(4.0, 2.0))
        .min_size(vec2(width, ICON_SIZE))
        .align(Align2::LEFT_CENTER)
        .desired_width(width);
    let response = ui.add(field);
    if typed.fresh {
        typed.fresh = false;
        response.request_focus();
        // Everything is selected, so typing replaces it.
        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
            let range = egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(typed.text.chars().count()),
            );
            state.cursor.set_char_range(Some(range));
            state.store(ui.ctx(), id);
        }
        return None;
    }
    if !response.lost_focus() {
        return None;
    }
    let entered = ui.input(|input| input.key_pressed(Key::Enter));
    let text = entry.take()?.text;
    parse_time(&text).filter(|_| entered)
}

/// The size of the edit bar's rows when last drawn.
#[derive(Clone, Copy, Default)]
pub(super) struct EditRows {
    /// Width of the row of tools, without the spare room in it.
    tools: f32,
    /// Width of the options of the tool in use; 0 when not drawing.
    options: f32,
    /// The tools take more than one line.
    wrapped: bool,
}

impl EditRows {
    /// Whether a bar laid out for `other` is right for these rows too.
    fn fit(&self, other: &Self) -> bool {
        (self.tools - other.tools).abs() < 0.5
            && (self.options - other.options).abs() < 0.5
            && self.wrapped == other.wrapped
    }
}

/// A row `pad` from the left whose items wrap within `room`; its size without
/// the pad.
fn padded_row(ui: &mut egui::Ui, pad: f32, room: f32, add: impl FnOnce(&mut egui::Ui)) -> Vec2 {
    ui.horizontal(|ui| {
        ui.add_space(pad);
        let row = ui.scope(|ui| {
            ui.set_max_width(room);
            ui.horizontal_wrapped(add).response.rect.size()
        });
        row.inner
    })
    .inner
}

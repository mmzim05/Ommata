//! Key handling and playback commands.

use super::*;

impl App {
    pub(super) fn keys(&mut self, ctx: &egui::Context) {
        // Every key belongs to the time being typed. Its focus doesn't tell:
        // egui has dropped it by now when Esc is pressed.
        if self.time_entry.is_some() {
            return;
        }
        // Esc ends the eyedropper, and no other key does anything meanwhile.
        if eyedropper::picking(ctx) {
            return;
        }
        // The tag bar's keys close it even while its field has the cursor.
        let typing_beside = self
            .compare
            .as_ref()
            .is_some_and(|compare| compare.typing.is_some());
        if (self.tag_bar || typing_beside) && self.page.is_none() {
            let toggle = self.settings.keys.keys(Action::TagBar);
            let closed = ctx.input_mut(|input| {
                toggle
                    .iter()
                    .any(|chord| input.consume_key(chord.modifiers(), chord.key))
            });
            if closed {
                self.tag_bar = false;
                if let Some(compare) = &mut self.compare
                    && let Some(side) = compare.typing.take()
                {
                    compare.toggle_tags(side);
                }
                return;
            }
        }
        if self.confirm_quit
            || self.confirm_trash.is_some()
            || self.confirm_delete.is_some()
            || self.confirm_overwrite.is_some()
            || self.page.is_some()
        {
            return;
        }
        // A button keeps the focus a click gave it, and would take Space and
        // Enter too: let go of it, the keys are the app's.
        if let Some(id) = ctx.memory(|memory| memory.focused())
            && !text_field_focused(ctx)
        {
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
        if text_field_focused(ctx) {
            // Only the tag bar's field lets keys through, and only with Ctrl
            // or Alt held: quick tags and the rest work while typing a tag.
            if (self.tag_bar || typing_beside) && self.rename.is_none() {
                self.modified_keys(ctx);
            }
            return;
        }
        let pressed: Vec<(Key, egui::Modifiers)> = ctx.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => Some((*key, *modifiers)),
                    // The window turns Ctrl+X, C and V into clipboard events
                    // and sends no key for them: they are keys here.
                    // (Shift+Delete counts as cut too.)
                    egui::Event::Cut if !input.modifiers.command => {
                        Some((Key::Delete, input.modifiers))
                    }
                    egui::Event::Cut => Some((Key::X, input.modifiers)),
                    egui::Event::Copy => Some((Key::C, input.modifiers)),
                    egui::Event::Paste(_) | egui::Event::PasteImage(_) => {
                        Some((Key::V, input.modifiers))
                    }
                    _ => None,
                })
                .collect()
        });
        let mut handled = false;
        let timed = self.player.is_some() || self.compared_videos().is_some();
        for (key, modifiers) in pressed {
            if self.mode_key(ctx, key, modifiers) {
                handled = true;
                continue;
            }
            let action = self
                .settings
                .keys
                .action(Chord::pressed(key, modifiers))
                // Without a video there is no time to jump to: T starts a tag.
                .filter(|action| *action != Action::JumpToTime || timed);
            if let Some(action) = action {
                handled = true;
                self.run(ctx, action);
            }
        }
        // Typing that no key took starts a tag: the tag bar opens with the
        // text in its field, and typing carries on there. Not in a slideshow,
        // which a stray key must not end.
        if !handled && self.current().is_some() && self.crop.is_none() && !self.slideshow.on {
            let typed: String = ctx.input(|input| {
                input
                    .events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect()
            });
            if typed.trim().is_empty() {
                return;
            }
            if let Some(compare) = &mut self.compare {
                let menu = &mut compare.tags[compare.tagged_side(ctx, false).index()];
                menu.open = true;
                menu.focus = true;
                menu.input.push_str(&typed);
            } else {
                self.open_tag_bar(ctx);
                self.tag_input.push_str(&typed);
            }
        }
    }

    /// While the tag field has the cursor: run the keymap's Ctrl and Alt
    /// keys, and keep them (and what they type) from the field until the
    /// modifier is released. Text editing keeps its own: copy, cut, paste,
    /// select all, undo, and Ctrl with the arrows, Backspace or Delete.
    pub(super) fn modified_keys(&mut self, ctx: &egui::Context) {
        let editing = |key: Key, modifiers: egui::Modifiers| {
            !modifiers.alt
                && matches!(
                    key,
                    Key::A
                        | Key::C
                        | Key::V
                        | Key::X
                        | Key::Z
                        | Key::Y
                        | Key::ArrowLeft
                        | Key::ArrowRight
                        | Key::ArrowUp
                        | Key::ArrowDown
                        | Key::Backspace
                        | Key::Delete
                        | Key::Home
                        | Key::End
                )
        };
        let mut actions = Vec::new();
        ctx.input_mut(|input| {
            let held = input.modifiers.alt || input.modifiers.command;
            input.events.retain(|event| match event {
                egui::Event::Key {
                    key,
                    pressed,
                    modifiers,
                    ..
                } if (modifiers.alt || modifiers.command) && !editing(*key, *modifiers) => {
                    if *pressed
                        && let Some(action) =
                            self.settings.keys.action(Chord::pressed(*key, *modifiers))
                    {
                        actions.push(action);
                    }
                    false
                }
                // What the held modifier would type into the field.
                egui::Event::Text(_) => !held,
                _ => true,
            });
        });
        for action in actions {
            self.run(ctx, action);
        }
    }

    /// The keys that depend on what is going on rather than on the keymap:
    /// Esc, and Enter and 1 to 5 while cropping. Returns whether `key` was one.
    pub(super) fn mode_key(
        &mut self,
        ctx: &egui::Context,
        key: Key,
        modifiers: egui::Modifiers,
    ) -> bool {
        let plain = modifiers.is_none();
        match key {
            Key::Escape => {
                if egui::Popup::is_any_open(ctx) {
                    // It closes the open list, and only that.
                } else if let Some(compare) = &mut self.compare {
                    // The tag menus go first, as the tag bar does.
                    if compare.tags.iter().any(|menu| menu.open) {
                        compare.tags = Default::default();
                    } else {
                        self.toggle_compare(ctx);
                    }
                } else if self.slideshow.on {
                    self.toggle_slideshow(ctx);
                } else if self.crop.is_some() {
                    self.crop = None;
                } else if self.markup.drawing() {
                    self.markup.cancel();
                } else if self.annotating() {
                    self.markup.on = false;
                } else if self.trim_mode {
                    self.toggle_trim(ctx);
                } else if self.tag_bar {
                    self.tag_bar = false;
                } else if self.edit_bar {
                    self.edit_bar = false;
                } else if ctx.input(|input| input.viewport().fullscreen.unwrap_or(false)) {
                    toggle_fullscreen(ctx);
                }
            }
            Key::Enter if plain && self.crop.is_some() => self.apply_crop(),
            // The arrows alone move one side or both, as Settings says; with
            // Ctrl, the other way.
            Key::ArrowLeft | Key::ArrowRight
                if self.compare.is_some() && modifiers.command_only() =>
            {
                let delta = if key == Key::ArrowLeft { -1 } else { 1 };
                self.step_compare(ctx, delta, !self.settings.compare_step_both);
            }
            // Ctrl+Z undoes a step while drawing (see `Action::Revert`).
            Key::Z if self.annotating() && modifiers.command && modifiers.shift => {
                self.step_annotations(ctx, markup::Command::Redo);
            }
            Key::Y if self.annotating() && modifiers.command && !modifiers.shift => {
                self.step_annotations(ctx, markup::Command::Redo);
            }
            _ if plain && self.crop.is_some() && keys::DIGITS[1..=5].contains(&key) => {
                let index = keys::DIGITS[1..=5]
                    .iter()
                    .position(|number| *number == key)
                    .unwrap_or(0);
                self.set_crop_aspect(ASPECTS[index].1);
            }
            _ => return false,
        }
        true
    }

    /// Do what `action`'s key does.
    pub(super) fn run(&mut self, ctx: &egui::Context, action: Action) {
        if self.compare_takes(ctx, action) {
            return;
        }
        let has_file = self.current().is_some();
        // What needs controls or the window's own size ends the slideshow, which
        // has neither (crop and tags do so in `enter`). It holds fullscreen, so the key to leave that
        // leaves the slideshow.
        if self.slideshow.on {
            match action {
                Action::Fullscreen => {
                    self.stop_slideshow(ctx, "Slideshow stopped");
                    return;
                }
                Action::Trim
                | Action::TrimStart
                | Action::TrimEnd
                | Action::JumpToTime
                | Action::Compare
                | Action::Rename => self.stop_slideshow(ctx, "Slideshow stopped"),
                // Every slide fits the screen.
                Action::Fit | Action::ActualSize | Action::ZoomIn | Action::ZoomOut => return,
                _ => {}
            }
        }
        match action {
            Action::QuickTag(index) if has_file => self.toggle_quick_tag(ctx, usize::from(index)),
            Action::Rate(stars) if has_file => self.rate(ctx, stars as i8),
            Action::Reject if has_file => self.rate(ctx, -1),
            Action::Label(index) if has_file => {
                let label = tags::LABELS[usize::from(index)].0;
                self.set_label(ctx, label);
            }
            Action::TagBar if has_file => self.toggle_tag_bar(ctx),
            Action::CopyTags if has_file => self.copy_tags(ctx),
            Action::PasteTags if has_file => self.paste_tags(ctx, false),
            Action::PasteTagsReplace if has_file => self.paste_tags(ctx, true),
            Action::QuickTag(_)
            | Action::Rate(_)
            | Action::Reject
            | Action::Label(_)
            | Action::TagBar
            | Action::CopyTags
            | Action::PasteTags
            | Action::PasteTagsReplace => {}
            Action::Filter => self.page = Some(Page::Filter),
            Action::Save => self.save(ctx, SaveMode::Overwrite),
            Action::SaveCopy => self.save(ctx, SaveMode::Copy),
            Action::Open => self.open_dialog(ctx, OpenFor::Viewing),
            Action::Revert if self.annotating() => {
                self.step_annotations(ctx, markup::Command::Undo)
            }
            Action::Revert => self.revert(ctx),
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Action::Back => self.seek_by(-5.0),
            Action::Forward => self.seek_by(5.0),
            Action::Previous => self.step(ctx, -1),
            Action::Next => self.step(ctx, 1),
            Action::First => self.go(ctx, 0),
            Action::Last => self.go(ctx, usize::MAX),
            Action::PlayPause => self.toggle_play(),
            Action::FrameForward => self.frame_step(1),
            Action::FrameBack => self.frame_step(-1),
            Action::JumpToTime => {
                self.time_entry = self
                    .player
                    .as_ref()
                    .map(|(_, player)| TimeEntry::at(player.shown_time()));
            }
            Action::Mute => {
                if let Some((_, player)) = &mut self.player {
                    player.muted = !player.muted;
                }
            }
            Action::VolumeUp | Action::VolumeDown => {
                if let Some((_, player)) = &mut self.player {
                    let change = if action == Action::VolumeUp {
                        0.05
                    } else {
                        -0.05
                    };
                    player.volume = (player.volume + change).clamp(0.0, 1.0);
                    player.muted = false;
                }
            }
            Action::Fullscreen => toggle_fullscreen(ctx),
            Action::Slideshow => self.toggle_slideshow(ctx),
            Action::Compare => self.toggle_compare(ctx),
            Action::Help => self.page = Some(Page::Help(HelpTab::Keys)),
            Action::Trash => self.ask_trash(ctx),
            Action::Rename => self.start_rename(),
            Action::Crop if self.crop.is_some() => self.apply_crop(),
            Action::Crop => self.start_crop(ctx),
            Action::RotateRight => self.rotate(true),
            Action::RotateLeft => self.rotate(false),
            Action::Flip => self.flip(),
            Action::Trim => self.toggle_trim(ctx),
            Action::Subtitles => self.cycle_subtitles(ctx),
            Action::TrimStart | Action::TrimEnd => {
                if let Some((_, player)) = &self.player {
                    let position = player.position;
                    self.set_trim_point(action == Action::TrimStart, position, true);
                }
            }
            Action::Fit => {
                self.zoom = None;
                self.pan = Vec2::ZERO;
            }
            Action::ActualSize => {
                self.zoom = Some(1.0);
                self.pan = Vec2::ZERO;
            }
            Action::ZoomIn => self.zoom_by(1.25),
            Action::ZoomOut => self.zoom_by(0.8),
        }
    }

    /// Act on media keys, and show the desktop what is playing.
    pub(super) fn media_keys(&mut self, ctx: &egui::Context) {
        let playing = self.player.is_some() || self.compared_videos().is_some();
        if self.media.is_none() && playing && !self.media_tried {
            self.media_tried = true;
            self.media = MediaKeys::new(ctx);
        }
        let Some(keys) = &self.media else {
            return;
        };
        for request in keys.requests() {
            let paused = match self.compared_videos() {
                Some(pair) => Some(pair.paused()),
                None => self.player.as_ref().map(|(_, player)| player.paused),
            };
            match request {
                media::Request::Play if paused == Some(true) => self.toggle_play(),
                media::Request::Pause if paused == Some(false) => self.toggle_play(),
                media::Request::PlayPause => self.toggle_play(),
                media::Request::Next => self.step(ctx, 1),
                media::Request::Previous => self.step(ctx, -1),
                media::Request::SeekBy(seconds) => self.seek_by(seconds),
                media::Request::SeekTo(time) => {
                    if let Some(pair) = self.compared_videos() {
                        pair.seek(time);
                    } else if let Some((_, player)) = &mut self.player {
                        player.seek(time, true);
                    }
                }
                media::Request::Play | media::Request::Pause => {}
            }
        }
        let title = |path: &Path| {
            let name = path.file_name().unwrap_or_default();
            name.to_string_lossy().into_owned()
        };
        let mut now = self.player.as_ref().map(|(path, player)| media::Now {
            title: title(path),
            duration: player.duration(),
            playing: !player.paused,
            position: player.position,
        });
        // Two videos compared show as the open one.
        let open = self
            .compare
            .as_ref()
            .map(|compare| title(&compare.paths[0]))
            .unwrap_or_default();
        if let Some(pair) = self.compared_videos() {
            now = Some(media::Now {
                title: open,
                duration: pair.span().1,
                playing: !pair.paused(),
                position: pair.time().max(0.0),
            });
        }
        if let Some(keys) = &mut self.media {
            keys.show(now.as_ref());
        }
    }

    pub(super) fn zoom_by(&mut self, factor: f32) {
        if self.crop.is_none() {
            let zoom = self
                .zoom
                .map_or(self.fit_scale, |zoom| clamp_zoom(zoom, self.fit_scale));
            self.zoom = Some(clamp_zoom(zoom * factor, self.fit_scale));
        }
    }

    /// Next subtitle track of the video, then off; the choice (by language)
    /// carries over to the videos opened after.
    pub(super) fn cycle_subtitles(&mut self, ctx: &egui::Context) {
        let Some((_, player)) = &mut self.player else {
            return;
        };
        let tracks = player.subtitles().tracks();
        if tracks.is_empty() {
            self.notify(ctx, "No subtitles");
            return;
        }
        let next = match player.subtitles().chosen() {
            None => Some(0),
            Some(index) if index + 1 < tracks.len() => Some(index + 1),
            Some(_) => None,
        };
        self.pick_subtitles(next);
        let message = match next {
            Some(index) => format!(
                "Subtitles: {} ({} of {})",
                tracks[index].label,
                index + 1,
                tracks.len()
            ),
            None => "Subtitles off".to_string(),
        };
        self.notify(ctx, message);
    }

    /// Show subtitle track `index` of the current video, or none; the choice
    /// (by language) carries over to the videos opened after.
    pub(super) fn pick_subtitles(&mut self, index: Option<usize>) {
        let Some((_, player)) = &mut self.player else {
            return;
        };
        let tracks = player.subtitles().tracks();
        player.choose_subtitles(index);
        self.subtitle_choice = index
            .and_then(|index| tracks.get(index))
            .map(|track| track.language.clone());
    }

    /// Turn on the subtitles chosen for an earlier video: the first track in
    /// the same language, or the first track if that one had none.
    pub(super) fn apply_subtitle_choice(&mut self) {
        let (Some(choice), Some((_, player))) = (self.subtitle_choice.clone(), &mut self.player)
        else {
            return;
        };
        let tracks = player.subtitles().tracks();
        let index = match &choice {
            Some(language) => tracks
                .iter()
                .position(|track| track.language.as_ref() == Some(language)),
            None => (!tracks.is_empty()).then_some(0),
        };
        if index.is_some() {
            player.choose_subtitles(index);
        }
    }

    pub(super) fn toggle_play(&mut self) {
        if let Some(pair) = self.compared_videos() {
            pair.toggle_play();
            return;
        }
        let trim = self
            .current()
            .and_then(|path| self.trims.get(path).copied());
        let Some((_, player)) = &mut self.player else {
            return;
        };
        if player.paused {
            let position = player.position;
            let outside_trim =
                trim.filter(|trim| position < trim.start - 0.05 || position >= trim.end - 0.02);
            if let Some(trim) = outside_trim {
                player.seek(trim.start, true);
            } else if player.at_end() {
                player.seek(0.0, true);
            }
        }
        let paused = !player.paused;
        player.set_paused(paused);
    }

    pub(super) fn seek_by(&mut self, offset: f64) {
        if let Some(pair) = self.compared_videos() {
            pair.seek(pair.time() + offset);
            return;
        }
        if let Some((_, player)) = &mut self.player {
            let time = player.position + offset;
            player.seek(time, true);
        }
    }

    pub(super) fn frame_step(&mut self, frames: i32) {
        if let Some(pair) = self.compared_videos() {
            pair.step(frames);
            return;
        }
        if let Some((_, player)) = &mut self.player {
            player.step(frames);
        }
    }
}

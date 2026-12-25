//! Saving, renaming, trashing and deleting files.

use super::*;

impl App {
    pub(super) fn save(&mut self, ctx: &egui::Context, mode: SaveMode) {
        self.start_save(ctx, mode, false);
    }

    /// Save the current file's edits. Saving over a file whose drive has no
    /// trash (a network share) loses the original for good, so it waits for
    /// `confirmed`, asked in `overwrite_dialog`.
    pub(super) fn start_save(&mut self, ctx: &egui::Context, mode: SaveMode, confirmed: bool) {
        if self.job.is_some() {
            return;
        }
        if self.crop.is_some() {
            self.apply_crop();
        }
        let Some(src) = self.current().cloned() else {
            return;
        };
        if !self.is_dirty(&src) {
            self.notify(ctx, "No changes to save");
            return;
        }
        // Camera RAW saves as DNG: over the original, `name.dng` replaces it
        // (the original goes to the trash).
        let raw = picture::is_raw(&src);
        let dst = match mode {
            SaveMode::Overwrite if raw => src.with_extension("dng"),
            SaveMode::Overwrite => src.clone(),
            SaveMode::Copy => library::edit_copy_path(&src, raw.then_some("dng")),
        };
        if dst != src && mode == SaveMode::Overwrite && dst.exists() {
            let name = dst.file_name().unwrap_or_default().to_string_lossy();
            self.notify(ctx, format!("{name} already exists. Use Save copy"));
            return;
        }
        let trash = readahead::has_trash(&src);
        if mode == SaveMode::Overwrite && !trash && !confirmed {
            self.confirm_overwrite = Some(src);
            return;
        }
        let progress = Arc::new(Progress::default());
        let handle = match library::kind(&src) {
            Some(Kind::Image) => {
                if !picture::can_save(&src) {
                    self.notify(ctx, "This format can't be saved");
                    return;
                }
                let edit = self.edits.get(&src).copied().unwrap_or_default();
                let marks = self
                    .layers
                    .get(&src)
                    .map_or_else(Vec::new, |layer| layer.items().to_vec());
                let (source, thread_ctx) = (src.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let result = save_to(&source, &dst, mode, trash, |temp| {
                        picture::save(&source, temp, &edit, &marks)
                    });
                    thread_ctx.request_repaint();
                    result.map(|note| (dst, note))
                })
            }
            Some(Kind::Video | Kind::Audio) => {
                let turns = self.turns_of(&src);
                if turns != 0 && !trim::can_rotate(&src) {
                    self.notify(ctx, "A turn can't be saved in this format");
                    return;
                }
                // A turned video that isn't trimmed keeps all of itself.
                let whole =
                    self.player
                        .as_ref()
                        .filter(|(path, _)| *path == src)
                        .map(|(_, player)| Trim {
                            start: 0.0,
                            end: player.duration(),
                        });
                let Some(trim) = self.trims.get(&src).copied().or(whole) else {
                    return;
                };
                if mode == SaveMode::Overwrite {
                    // Saving over renames the original aside, which a
                    // network share (SMB) refuses while the file is open.
                    // The player reopens once the job is done.
                    self.release_file(&src);
                }
                let (source, thread_ctx) = (src.clone(), ctx.clone());
                let job_progress = progress.clone();
                std::thread::spawn(move || {
                    let result = save_to(&source, &dst, mode, trash, |temp| {
                        trim::export(&source, temp, trim.start, trim.end, turns, job_progress)
                    });
                    thread_ctx.request_repaint();
                    result.map(|note| (dst, note))
                })
            }
            None => return,
        };
        self.job = Some(Job {
            src,
            mode,
            progress,
            handle,
        });
    }

    pub(super) fn revert(&mut self, ctx: &egui::Context) {
        if let Some(path) = self.current().cloned() {
            let had = self.is_dirty(&path) || self.crop.is_some();
            self.edits.remove(&path);
            self.layers.remove(&path);
            self.markup.cancel();
            self.trims.remove(&path);
            self.crop = None;
            self.trim_mode = false;
            if had {
                self.notify(ctx, "Edits reverted");
            }
        }
    }

    pub(super) fn start_rename(&mut self) {
        if self.job.is_some() {
            return;
        }
        if let Some(path) = self.current() {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            self.rename = Some(Rename { name, fresh: true });
        }
    }

    /// The name field that replaces the file name while renaming: Enter
    /// renames, Esc or clicking away cancels.
    pub(super) fn rename_field(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, size: Vec2) {
        let Some(rename) = &mut self.rename else {
            return;
        };
        let id = Id::unique("rename");
        let field = egui::TextEdit::singleline(&mut rename.name)
            .id(id)
            .margin(NAME_MARGIN)
            .desired_width(size.x - 2.0 * NAME_MARGIN.x)
            .min_size(size)
            // Centred like the name it replaces, so the text doesn't move.
            .align(Align2::LEFT_CENTER);
        let response = ui.add(field);
        if rename.fresh {
            rename.fresh = false;
            response.request_focus();
            // Select the stem so typing replaces the name but keeps the extension.
            let stem = Path::new(&rename.name)
                .file_stem()
                .map_or(0, |stem| stem.to_string_lossy().chars().count());
            if let Some(mut state) = egui::TextEdit::load_state(ctx, id) {
                let range = egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(stem),
                );
                state.cursor.set_char_range(Some(range));
                state.store(ctx, id);
            }
        } else if response.lost_focus() {
            let name = self.rename.take().map(|rename| rename.name);
            if let Some(name) = name.filter(|_| ctx.input(|input| input.key_pressed(Key::Enter))) {
                self.rename_current(ctx, &name);
            }
        }
    }

    /// Rename the current file within its folder, keeping its place, its
    /// unsaved edits and, for a video, the playback position.
    pub(super) fn rename_current(&mut self, ctx: &egui::Context, name: &str) {
        let Some(old) = self.current().cloned() else {
            return;
        };
        let name = name.trim();
        if name.is_empty() || Some(name) == old.file_name().and_then(|old| old.to_str()) {
            return;
        }
        if name.contains('/') || name == "." || name == ".." {
            self.notify(ctx, "A file name can't contain /");
            return;
        }
        let new = old.with_file_name(name);
        if new.exists() {
            self.notify(ctx, format!("{name} already exists"));
            return;
        }
        // The player reads its file by path (previews, waveform), so it
        // reopens on the new name where it was.
        let resume = self.release_file(&old);
        if let Err(error) = std::fs::rename(&old, &new) {
            self.notify(ctx, format!("Couldn't rename: {error}"));
            self.start_loads(ctx);
            self.resume(resume);
            return;
        }
        if let Err(error) = sidecar::follow_rename(&old, &new) {
            self.notify(ctx, format!("Renamed, but its tags stayed behind: {error}"));
        }
        if let Some(meta) = self.folder.meta.remove(&old) {
            self.folder.meta.insert(new.clone(), meta);
        }
        if let Some(slot) = self.images.remove(&old) {
            self.images.insert(new.clone(), slot);
        }
        if let Some(edit) = self.edits.remove(&old) {
            self.edits.insert(new.clone(), edit);
        }
        if let Some(layer) = self.layers.remove(&old) {
            self.layers.insert(new.clone(), layer);
        }
        if let Some(trim) = self.trims.remove(&old) {
            self.trims.insert(new.clone(), trim);
        }
        self.reload_listing(ctx, &new);
        self.resume(resume);
        self.notify(ctx, format!("Renamed to {name}"));
    }

    /// Trash the current file, after asking unless the user chose not to be
    /// asked again this session.
    pub(super) fn ask_trash(&mut self, ctx: &egui::Context) {
        if self.current().is_none() {
            return;
        }
        if self.trash_without_asking {
            self.trash_current(ctx);
        } else {
            self.confirm_trash = Some(false);
        }
    }

    pub(super) fn trash_current(&mut self, ctx: &egui::Context) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        self.release_file(&path);
        match trash::delete(&path) {
            Ok(()) => {
                // Its tags go to the trash with it, to come back together.
                if let Some(sidecar) = sidecar::find(&path)
                    && let Err(error) = trash::delete(&sidecar)
                {
                    eprintln!("ommata: trash {}: {error}", sidecar.display());
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let message = format!("Moved {name} to trash");
                self.forget_removed(ctx, &path, message);
            }
            Err(error) => {
                // Network shares (SMB, SFTP) have no trash: offer to delete
                // for good, as Files does.
                self.confirm_delete = Some(error.to_string());
                self.go(ctx, self.folder.index);
            }
        }
    }

    /// Delete the current file for good, with its tags: for a file that
    /// can't go to the trash.
    pub(super) fn delete_current(&mut self, ctx: &egui::Context) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        self.release_file(&path);
        match std::fs::remove_file(&path) {
            Ok(()) => {
                if let Some(sidecar) = sidecar::find(&path)
                    && let Err(error) = std::fs::remove_file(&sidecar)
                {
                    eprintln!("ommata: delete {}: {error}", sidecar.display());
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let message = format!("Deleted {name}");
                self.forget_removed(ctx, &path, message);
            }
            Err(error) => {
                self.notify(ctx, format!("Couldn't delete: {error}"));
                self.go(ctx, self.folder.index);
            }
        }
    }

    /// Drop everything held for `path`, which is gone, and move on.
    pub(super) fn forget_removed(&mut self, ctx: &egui::Context, path: &Path, message: String) {
        self.edits.remove(path);
        self.layers.remove(path);
        self.trims.remove(path);
        self.images.remove(path);
        self.folder.meta.remove(path);
        self.folder.listing.retain(|file| file != path);
        self.folder.files.remove(self.folder.index);
        self.notify(ctx, message);
        self.go(
            ctx,
            after_removal(
                self.folder.index,
                self.folder.files.len(),
                self.folder.last_step,
            ),
        );
    }

    /// Close everything reading `path` (player, hover previews, waveform)
    /// and wait, up to 3 s, until the file is closed: a network share (SMB)
    /// refuses to rename or delete a file that is still open. Returns where
    /// a video was and whether it was paused, for `resume`.
    pub(super) fn release_file(&mut self, path: &Path) -> Option<(f64, bool)> {
        let mut threads = Vec::new();
        let mut resume = None;
        if let Some((_, player)) = self.player.take_if(|(open, _)| open == path) {
            resume = Some((player.position, player.paused));
            threads.extend(player.close());
        }
        if let Some(player) = self
            .held
            .as_mut()
            .filter(|held| held.path == path)
            .and_then(|held| held.player.take())
        {
            threads.extend(player.close());
        }
        let wave = self.wave.take_if(|(open, _)| open == path);
        self.wave_cache = None;
        self.wave_reveal = None;
        if let Some((_, wave)) = &wave {
            wave.cancel();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline
            && !(threads.iter().all(std::thread::JoinHandle::is_finished)
                && wave
                    .as_ref()
                    .is_none_or(|(_, wave)| wave.done.load(Relaxed)))
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        resume
    }

    /// Put a reopened video back where `release_file` found it.
    pub(super) fn resume(&mut self, resume: Option<(f64, bool)>) {
        if let (Some((position, paused)), Some((_, player))) = (resume, &mut self.player) {
            player.seek(position, true);
            player.set_paused(paused);
        }
    }

    /// Show the Open dialog on its own thread; `take_open_choice` does with the
    /// file picked what it is for. Blocking the UI thread here made the compositor report
    /// "Application Not Responding" for as long as the dialog was up.
    pub(super) fn open_dialog(&mut self, ctx: &egui::Context, purpose: OpenFor) {
        if self.open_choice.is_some() {
            return;
        }
        let start = self
            .current()
            .and_then(|path| path.parent().map(Path::to_path_buf));
        // Only files that can be compared with the open one. The dialog tells
        // `.MOV` from `.mov`.
        let kind = self.current_kind().filter(|_| purpose == OpenFor::Compare);
        let extensions: Vec<String> = kind
            .map(library::extensions)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|extension| [extension.to_string(), extension.to_uppercase()])
            .collect();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title(match purpose {
                OpenFor::Viewing => "Open",
                OpenFor::Compare => "Compare with",
            });
            if !extensions.is_empty() {
                dialog = dialog.add_filter("Same kind of file", &extensions);
            }
            if let Some(dir) = start {
                dialog = dialog.set_directory(dir);
            }
            let _ = tx.send(dialog.pick_file());
            ctx.request_repaint();
        });
        self.open_choice = Some((rx, purpose));
    }

    /// Open the file the Open dialog returned, or compare with it, once the
    /// dialog is closed.
    pub(super) fn take_open_choice(&mut self, ctx: &egui::Context) {
        use std::sync::mpsc::TryRecvError;
        let Some((rx, purpose)) = &self.open_choice else {
            return;
        };
        let purpose = *purpose;
        match rx.try_recv() {
            Ok(choice) => {
                self.open_choice = None;
                match (choice, purpose) {
                    (Some(path), OpenFor::Viewing) => self.open_and_offer(ctx, &path),
                    (Some(path), OpenFor::Compare) => self.start_compare(ctx, &path),
                    (None, _) => {}
                }
            }
            Err(TryRecvError::Disconnected) => self.open_choice = None,
            Err(TryRecvError::Empty) => {}
        }
    }
}

/// Write a copy atomically, or overwrite while keeping the original in the
/// trash; where there is no `trash`, the original is deleted (the user was
/// asked first).
pub(super) fn save_to(
    src: &Path,
    dst: &Path,
    mode: SaveMode,
    trash: bool,
    write: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Option<String>, String> {
    match mode {
        SaveMode::Overwrite if dst == src => replace_trashing_original(dst, trash, write),
        SaveMode::Overwrite => replace_with_new(src, dst, trash, write),
        SaveMode::Copy => library::write_atomic(dst, write).map(|_| None),
    }
}

/// Overwrite `src` with a file of another type at `dst` (a RAW saved as DNG):
/// write `dst`, then send `src` to the trash so it can be restored.
pub(super) fn replace_with_new(
    src: &Path,
    dst: &Path,
    trash: bool,
    write: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Option<String>, String> {
    library::write_atomic(dst, write)?;
    let name = src
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    if !trash {
        return Ok(Some(match std::fs::remove_file(src) {
            Ok(()) => format!("Saved. {name} is deleted"),
            Err(error) => format!("Saved, but couldn't delete {name}: {error}"),
        }));
    }
    Ok(Some(match trash::delete(src) {
        Ok(()) => format!("Saved. Original {name} is in the trash"),
        Err(error) => {
            // The error text is long and technical, so it goes to the log
            // and the note stays short.
            eprintln!("ommata: trash {}: {error}", src.display());
            format!("Saved. {name} couldn't go to the trash, so it's kept")
        }
    }))
}

/// Overwrite `dst` without destroying the original: write the new file to a
/// temp path, rename the original to `name-original.ext`, move the new file
/// into place, then send the original to the trash so it can be restored.
/// Returns a note for the user saying where the original went.
pub(super) fn replace_trashing_original(
    dst: &Path,
    trash: bool,
    write: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Option<String>, String> {
    let temp = library::temp_path(dst);
    if let Err(error) = write(&temp) {
        library::remove_temp(&temp);
        return Err(error);
    }
    let original = library::original_path(dst);
    if let Err(error) = std::fs::rename(dst, &original) {
        library::remove_temp(&temp);
        return Err(format!("couldn't move the original aside: {error}"));
    }
    if let Err(error) = std::fs::rename(&temp, dst) {
        // Put the original back; nothing has changed for the user.
        if let Err(restore) = std::fs::rename(&original, dst) {
            library::remove_temp(&temp);
            return Err(format!(
                "{error}; the original is kept as {}: {restore}",
                original.display()
            ));
        }
        library::remove_temp(&temp);
        return Err(error.to_string());
    }
    let name = original
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    if !trash {
        return match std::fs::remove_file(&original) {
            Ok(()) => Ok(None),
            Err(error) => Ok(Some(format!(
                "Saved, but couldn't delete the original {name}: {error}"
            ))),
        };
    }
    Ok(Some(match trash::delete(&original) {
        Ok(()) => format!("Saved. Original is in the trash as {name}"),
        Err(error) => {
            eprintln!("ommata: trash {}: {error}", original.display());
            format!("Saved. The original couldn't go to the trash; it's kept as {name}")
        }
    }))
}

/// The file to show after the one at `removed` left a folder of `count`
/// remaining files: the next one going `direction` (1 or -1), wrapping round
/// as stepping does.
pub(super) fn after_removal(removed: usize, count: usize, direction: isize) -> usize {
    if count == 0 {
        return 0;
    }
    let next = if direction < 0 {
        removed as isize - 1
    } else {
        removed as isize
    };
    next.rem_euclid(count as isize) as usize
}

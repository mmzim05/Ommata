//! Folder listing, metadata, tags and moving between files.

use super::*;

impl App {
    /// Show the file list of `start`, whose first image is already decoding.
    pub(super) fn open_start(&mut self, ctx: &egui::Context, start: Start) {
        if let Some(first) = start.files.get(start.index)
            && library::kind(first) == Some(Kind::Image)
        {
            self.images.insert(first.clone(), Slot::Loading);
        }
        let focus = start.files.get(start.index).cloned();
        self.set_listing(ctx, start.files, focus.as_deref());
    }

    /// Show the files of a folder, `focus` first, through the filter, and
    /// read their sidecars in the background.
    pub(super) fn set_listing(
        &mut self,
        ctx: &egui::Context,
        listing: Vec<PathBuf>,
        focus: Option<&Path>,
    ) {
        self.folder.listing = listing;
        self.load_meta(ctx);
        self.apply_filter(ctx, focus.map(Path::to_path_buf));
    }

    /// Read the sidecars of every file in the listing on a background thread.
    pub(super) fn load_meta(&mut self, ctx: &egui::Context) {
        let (files, sender, ctx) = (
            self.folder.listing.clone(),
            self.meta_sender.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let read = files
                .into_iter()
                .map(|file| {
                    let meta = sidecar::read(&file);
                    (file, meta)
                })
                .collect();
            // The receiver lives as long as the app; a closed one means exit.
            let _ = sender.send(read);
            ctx.request_repaint();
        });
    }

    pub(super) fn meta_of(&self, path: &Path) -> Meta {
        self.folder.meta_of(path)
    }

    /// Every tag in the folder's sidecars.
    pub(super) fn folder_tags(&self) -> std::collections::BTreeSet<String> {
        self.folder
            .listing
            .iter()
            .filter_map(|path| self.folder.meta.get(path))
            .flat_map(|meta| meta.tags.iter().cloned())
            .collect()
    }

    /// How many files the filter lets through, of how many.
    pub(super) fn filter_count(&self) -> (usize, usize) {
        let matching = self
            .folder
            .listing
            .iter()
            .filter(|path| self.folder.filter.matches(&self.meta_of(path)))
            .count();
        (matching, self.folder.listing.len())
    }

    /// Narrow `files` to the listing's matches, staying on `keep` (or the
    /// current file): it stays in the list even when it no longer matches,
    /// so tagging a file never jumps away from it. With no match at all the
    /// whole folder stays browsable.
    pub(super) fn apply_filter(&mut self, ctx: &egui::Context, keep: Option<PathBuf>) {
        let (files, index) = self.folder.narrowed(keep);
        let same = files.get(index) == self.current() && !self.folder.files.is_empty();
        self.folder.files = files;
        if same {
            self.folder.index = index;
        } else {
            self.go(ctx, index);
        }
    }

    /// Add `tags` to the tag list, saving it when it grew.
    pub(super) fn remember_tags(&mut self, tags: impl IntoIterator<Item = String>) {
        let before = self.tag_list.len();
        self.tag_list
            .extend(tags.into_iter().filter(|tag| !sidecar::is_internal(tag)));
        if self.tag_list.len() != before
            && let Err(error) = tags::save_list(&self.tag_list)
        {
            eprintln!("ommata: couldn't save the tag list: {error}");
        }
    }

    /// Take `tag` off the tag list.
    pub(super) fn forget_tag(&mut self, ctx: &egui::Context, tag: &str) {
        if self.tag_list.remove(tag)
            && let Err(error) = tags::save_list(&self.tag_list)
        {
            self.notify(ctx, format!("Couldn't save the tag list: {error}"));
        }
    }

    /// The tags to suggest while typing one: the tag list, the folder's
    /// tags and the quick tags.
    pub(super) fn known_tags(&self) -> std::collections::BTreeSet<String> {
        let quick = self
            .settings
            .quick_tags
            .iter()
            .map(|tag| tags::normalize(tag));
        let mut known = self.folder_tags();
        known.extend(self.tag_list.iter().cloned());
        known.extend(quick.filter(|tag| !tag.is_empty()));
        known
    }

    /// Store new tags for `path` in its sidecar.
    pub(super) fn set_meta(&mut self, ctx: &egui::Context, path: &Path, meta: Meta) {
        match sidecar::write(path, &meta) {
            Ok(()) => {
                self.folder.meta_written.insert(path.to_path_buf());
                self.folder.meta.insert(path.to_path_buf(), meta);
            }
            Err(error) => self.notify(ctx, format!("Couldn't save tags: {error}")),
        }
    }

    /// The file that tags go to: the open one, or one side of a comparison.
    pub(super) fn tagged(&self, ctx: &egui::Context) -> Option<PathBuf> {
        match &self.compare {
            Some(compare) => {
                let side = compare.tagged_side(ctx, self.page.is_some());
                Some(compare.paths[side.index()].clone())
            }
            None => self.current().cloned(),
        }
    }

    /// Read the sidecar of a file that may be from outside the folder, so
    /// that tagging it adds to what is there.
    pub(super) fn ensure_meta(&mut self, path: &Path) {
        if !self.folder.meta.contains_key(path) {
            let meta = sidecar::read(path);
            self.folder.meta.insert(path.to_path_buf(), meta);
        }
    }

    /// Change the tags of the file they go to with `change`.
    pub(super) fn edit_meta(&mut self, ctx: &egui::Context, change: impl FnOnce(&mut Meta)) {
        let Some(path) = self.tagged(ctx) else {
            return;
        };
        let mut meta = self.meta_of(&path);
        change(&mut meta);
        self.set_meta(ctx, &path, meta);
    }

    /// Add or remove quick tag `index` (keys 1 to 9 by default).
    pub(super) fn toggle_quick_tag(&mut self, ctx: &egui::Context, index: usize) {
        let tag = tags::normalize(&self.settings.quick_tags[index]);
        if tag.is_empty() {
            self.notify(
                ctx,
                format!("Quick tag {} isn't set yet (Settings)", index + 1),
            );
            return;
        }
        let mut added = false;
        self.edit_meta(ctx, |meta| {
            added = meta.tags.insert(tag.clone());
            if !added {
                meta.tags.remove(&tag);
            }
        });
        self.notify(
            ctx,
            if added {
                format!("Tagged {tag}")
            } else {
                format!("Removed {tag}")
            },
        );
    }

    /// Keep the current file's tags to paste onto others.
    pub(super) fn copy_tags(&mut self, ctx: &egui::Context) {
        let Some(path) = self.tagged(ctx) else {
            return;
        };
        let tags: std::collections::BTreeSet<String> = self
            .meta_of(&path)
            .tags
            .into_iter()
            .filter(|tag| !sidecar::is_internal(tag))
            .collect();
        let count = tags.len();
        // On the clipboard too: Ctrl+V only reaches Ommata while the
        // clipboard holds something, and the tags are handy as text.
        ctx.copy_text(tags.iter().cloned().collect::<Vec<_>>().join(", "));
        self.copied_tags = Some(tags);
        self.notify(
            ctx,
            format!("Copied {count} tag{}", if count == 1 { "" } else { "s" }),
        );
    }

    /// Put the copied tags on the current file: added to its own, or in
    /// place of them with `replace`.
    pub(super) fn paste_tags(&mut self, ctx: &egui::Context, replace: bool) {
        let Some(copied) = self.copied_tags.clone() else {
            self.notify(ctx, "No tags copied yet (Ctrl+C on a file copies its tags)");
            return;
        };
        self.edit_meta(ctx, |meta| {
            if replace {
                // Ommata's own markers stay; the tags people see are swapped.
                meta.tags.retain(|tag| sidecar::is_internal(tag));
            }
            meta.tags.extend(copied.iter().cloned());
        });
        let count = copied.len();
        let plural = if count == 1 { "" } else { "s" };
        self.notify(
            ctx,
            if replace {
                format!("Replaced the tags with {count} copied tag{plural}")
            } else {
                format!("Pasted {count} tag{plural}")
            },
        );
    }

    /// Ctrl+0 to 5: set the rating; the same rating again clears it.
    pub(super) fn rate(&mut self, ctx: &egui::Context, rating: i8) {
        let mut now = 0;
        self.edit_meta(ctx, |meta| {
            meta.rating = if meta.rating == rating { 0 } else { rating };
            now = meta.rating;
        });
        self.notify(
            ctx,
            match now {
                -1 => "Rejected".to_string(),
                0 => "No rating".to_string(),
                stars => format!("{stars} star{}", if stars == 1 { "" } else { "s" }),
            },
        );
    }

    /// Ctrl+6 to 9: set a colour label; the same one again clears it.
    pub(super) fn set_label(&mut self, ctx: &egui::Context, label: &str) {
        let mut now = None;
        self.edit_meta(ctx, |meta| {
            let same = meta
                .label
                .as_deref()
                .is_some_and(|own| own.eq_ignore_ascii_case(label));
            meta.label = (!same).then(|| label.to_string());
            now = meta.label.clone();
        });
        self.notify(
            ctx,
            match now {
                Some(label) => format!("{label} label"),
                None => "No label".to_string(),
            },
        );
    }

    pub(super) fn current(&self) -> Option<&PathBuf> {
        self.folder.current()
    }

    pub(super) fn current_kind(&self) -> Option<Kind> {
        self.current().and_then(|path| library::kind(path))
    }

    /// Take the files that later starts of ommata hand over.
    pub fn listen(&mut self, ctx: &egui::Context, instance: Option<Instance>) {
        if let Some(instance) = &instance {
            instance.attach(ctx);
        }
        self.instance = instance;
    }

    /// Open what later starts of ommata handed over, and have the desktop
    /// point out the window: it may be on another workspace.
    pub(super) fn take_handed_files(&mut self, ctx: &egui::Context) {
        let requests = self.instance.as_ref().map(Instance::requests);
        for files in requests.unwrap_or_default() {
            self.open_files(ctx, &files);
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
        }
    }

    /// Open files that came from outside the window: two are compared, one
    /// may be with the file it replaces.
    pub(super) fn open_files(&mut self, ctx: &egui::Context, files: &[PathBuf]) {
        match files {
            [path, other] => {
                self.open_path(ctx, path);
                self.start_compare(ctx, other);
            }
            [path, ..] => self.open_and_offer(ctx, path),
            [] => {}
        }
    }

    pub(super) fn open_path(&mut self, ctx: &egui::Context, path: &Path) {
        let start = resolve_start(path, &self.loader);
        self.open_start(ctx, start);
    }

    /// Show file `index`: start or reuse decodes, preload neighbours, drop the rest.
    pub(super) fn go(&mut self, ctx: &egui::Context, index: usize) {
        // Another file on screen ends a comparison.
        self.abandon_compare();
        self.compare_offer = None;
        if self.folder.files.is_empty() {
            self.player = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Title("Ommata".into()));
            return;
        }
        self.folder.index = index.min(self.folder.files.len() - 1);
        self.zoom = None;
        self.pan = Vec2::ZERO;
        self.crop = None;
        self.markup.cancel();
        self.drag = None;
        self.slideshow.transition = None;
        let path = self.folder.files[self.folder.index].clone();
        self.trim_mode = self.trims.contains_key(&path);

        let keep = self.neighbourhood();
        self.images.retain(|image, _| keep.contains(image));
        self.posters.retain(|video, _| keep.contains(video));
        if let Some(drawn) = self.drawn.take_if(|drawn| drawn.path != path) {
            self.held = Some(drawn);
        }
        if self.player.as_ref().is_some_and(|(open, _)| *open != path) {
            // A video being left keeps its frame alive while it is held on
            // screen; paused, so it stops sounding.
            if let Some((old_path, mut old)) = self.player.take()
                && let Some(held) = self.held.as_mut().filter(|held| held.path == old_path)
            {
                old.set_paused(true);
                held.player = Some(old);
            }
            self.sync_waveform(ctx);
        }
        // Skipping quickly: load only the file the skipping stops on, once
        // it stops, rather than every file passed on the way.
        let now = Instant::now();
        let skipping = self.last_go.is_some_and(|at| now - at < SKIP_SETTLE);
        self.last_go = Some(now);
        if skipping {
            self.loads_due = Some(now + SKIP_SETTLE);
            ctx.request_repaint_after(SKIP_SETTLE);
        } else {
            self.start_loads(ctx);
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("{name} — Ommata")));
    }

    /// The current file and the ones either side of it.
    pub(super) fn neighbourhood(&self) -> Vec<PathBuf> {
        let mut keep = self.folder.neighbourhood();
        // The slideshow's next file loads ahead like a neighbour.
        keep.extend(self.slideshow.upcoming.clone());
        keep
    }

    /// Start decoding the current file and preloading its neighbours: the
    /// photos, the first frames of the videos, and the player.
    pub(super) fn start_loads(&mut self, ctx: &egui::Context) {
        self.loads_due = None;
        let Some(path) = self.current().cloned() else {
            return;
        };
        let keep = self.neighbourhood();
        for image in &keep {
            if library::kind(image) == Some(Kind::Image) && !self.images.contains_key(image) {
                self.images.insert(image.clone(), Slot::Loading);
                self.loader.spawn(image.clone());
            }
        }
        let screen = ctx.content_rect().size() * ctx.pixels_per_point();
        for video in &keep {
            if library::kind(video) == Some(Kind::Video) && !self.posters.contains_key(video) {
                self.posters.insert(video.clone(), None);
                let (video, sender, ctx) = (video.clone(), self.poster_sender.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let image = video::poster(&video, screen.x as u32, screen.y as u32);
                    // The app may have quit meanwhile; nothing to update.
                    let _ = sender.send((video, image));
                    ctx.request_repaint();
                });
            }
        }
        // Compared videos have their own players.
        let plays = library::kind(&path).is_some_and(Kind::plays);
        if plays && self.player.is_none() && self.compared_videos().is_none() {
            let use_gpu = self.use_gpu();
            let player = Player::open(path.clone(), &screen::waker(ctx), use_gpu);
            self.player = Some((path, player));
        }
        self.sync_waveform(ctx);
    }

    /// Whether video decodes on the GPU.
    pub(super) fn use_gpu(&self) -> bool {
        self.gpu.as_ref().is_some_and(|gpu| !gpu.failed)
    }

    /// Keep a waveform scan running for the current video while the setting is on.
    pub(super) fn sync_waveform(&mut self, ctx: &egui::Context) {
        let want = self
            .player
            .as_ref()
            .filter(|_| self.settings.waveform)
            .map(|(path, _)| path.clone());
        if self.wave.as_ref().map(|(path, _)| path) != want.as_ref() {
            self.wave = want.map(|path| (path.clone(), Waveform::spawn(path, screen::waker(ctx))));
            self.wave_cache = None;
            self.wave_reveal = None;
        }
    }

    pub(super) fn wave_columns(&mut self, columns: usize, duration: f64) -> Option<&[f32]> {
        let (_, waveform) = self.wave.as_ref()?;
        // Nothing is drawn until the scan is done: a long file's stretches
        // are scanned side by side, and showing them as they arrive is odd to
        // look at. The bar shows that it is loading meanwhile.
        if waveform.none.load(Relaxed) || !waveform.done.load(Relaxed) {
            return None;
        }
        let smooth = self.settings.wave_smooth;
        let key = (columns, smooth.to_bits(), waveform.revision());
        if self
            .wave_cache
            .as_ref()
            .is_none_or(|(cached, _)| *cached != key)
        {
            self.wave_cache = Some((key, waveform.columns(columns, duration, smooth)));
        }
        self.wave_cache
            .as_ref()
            .map(|(_, values)| values.as_slice())
    }

    pub(super) fn step(&mut self, ctx: &egui::Context, delta: isize) {
        if self.compare.is_some() {
            self.step_compare(ctx, delta, self.settings.compare_step_both);
            return;
        }
        self.folder.last_step = delta.signum();
        // Tags may have changed since the filter last ran.
        if self.folder.filter.is_active() {
            self.apply_filter(ctx, None);
        }
        if let Some(index) = self.folder.step_target(delta) {
            self.go(ctx, index);
        }
    }

    pub(super) fn reload_listing(&mut self, ctx: &egui::Context, focus: &Path) {
        self.set_listing(ctx, library::siblings(focus), Some(focus));
    }
}

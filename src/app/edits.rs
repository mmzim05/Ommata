//! Crop, rotate, flip and trim.

use super::*;

/// The parts of the window that exclude one another.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Edit,
    Tags,
    Slideshow,
}

impl App {
    /// Whether the current file is a photo that annotations can be saved into.
    pub(super) fn can_annotate(&self) -> bool {
        self.current().is_some_and(|path| {
            library::kind(path) == Some(Kind::Image)
                && picture::can_save(path)
                && !picture::is_raw(path)
        })
    }

    /// Whether drawing is on: the tools are open on a photo that is not being
    /// cropped.
    pub(super) fn annotating(&self) -> bool {
        self.markup.on && self.edit_bar && self.crop.is_none() && self.can_annotate()
    }

    /// Close what is open besides `keep`: the edit bar (and its annotation
    /// tools and crop), the tag bar and the slideshow work one at a time.
    pub(super) fn only(&mut self, keep: Mode) {
        if keep != Mode::Edit {
            self.edit_bar = false;
            self.crop = None;
            self.markup.cancel();
            self.markup.on = false;
        }
        if keep != Mode::Tags {
            self.tag_bar = false;
        }
        if keep != Mode::Slideshow && self.slideshow.on {
            self.slideshow.stop();
        }
    }

    pub(super) fn toggle_markup(&mut self) {
        self.markup.cancel();
        self.markup.on = !self.markup.on;
    }

    /// Undo or redo the last annotation step of the current photo.
    pub(super) fn step_annotations(&mut self, ctx: &egui::Context, command: markup::Command) {
        let Some(layer) = self
            .current()
            .cloned()
            .and_then(|path| self.layers.get_mut(&path))
        else {
            return;
        };
        self.markup.cancel();
        let done = match command {
            markup::Command::Undo => layer.undo(),
            markup::Command::Redo => layer.redo(),
        };
        if !done {
            self.notify(ctx, "Nothing to undo or redo");
        }
    }

    /// The annotation tools, under the edit tools.
    pub(super) fn annotation_bar(&mut self, ui: &mut egui::Ui) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        let layer = self.layers.get(&path);
        let can_undo = layer.is_some_and(Layer::can_undo);
        let can_redo = layer.is_some_and(Layer::can_redo);
        if let Some(command) = self.markup.bar(ui, can_undo, can_redo) {
            self.step_annotations(ui.ctx(), command);
        }
    }

    pub(super) fn start_crop(&mut self) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        if self.current_kind() != Some(Kind::Image) {
            return;
        }
        self.markup.on = false;
        self.markup.cancel();
        let edit = self.edits.entry(path).or_default();
        let rect = edit
            .crop
            .take()
            .unwrap_or(Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)));
        self.crop = Some(CropTool::new(rect));
        self.zoom = None;
        self.pan = Vec2::ZERO;
    }

    /// Pixel size of what the crop rect is normalized to.
    pub(super) fn crop_space_size(&self) -> Option<[usize; 2]> {
        let path = self.current()?;
        let Slot::Ready { size, .. } = self.images.get(path)? else {
            return None;
        };
        Some(
            self.edits
                .get(path)
                .copied()
                .unwrap_or_default()
                .rotated_size(*size),
        )
    }

    pub(super) fn set_crop_aspect(&mut self, aspect: Option<f32>) {
        let size = self.crop_space_size();
        let Some(tool) = &mut self.crop else { return };
        match size {
            Some(size) => tool.set_aspect(aspect, size),
            None => tool.aspect = aspect,
        }
    }

    pub(super) fn apply_crop(&mut self) {
        let (Some(tool), Some(path)) = (self.crop.take(), self.current().cloned()) else {
            return;
        };
        self.edits.entry(path).or_default().crop = tool.cropped();
    }

    /// The current file's edit: a photo's, or a video's (which only turns).
    pub(super) fn edit_mut(&mut self) -> Option<&mut Edit> {
        let path = self.current().cloned()?;
        matches!(library::kind(&path), Some(Kind::Image | Kind::Video))
            .then(|| self.edits.entry(path).or_default())
    }

    /// Quarter turns clockwise the user has turned `path`, not yet saved.
    pub(super) fn turns_of(&self, path: &Path) -> u8 {
        self.edits.get(path).map_or(0, |edit| edit.turns)
    }

    /// Apply `change` to the current edit, moving the in-progress crop rect
    /// along with the image.
    pub(super) fn transform(&mut self, change: impl Fn(&mut Edit)) {
        let tool = self.crop.take();
        let Some(edit) = self.edit_mut() else {
            return;
        };
        let mut moved = Edit {
            crop: tool.as_ref().map(|tool| tool.rect),
            ..*edit
        };
        change(&mut moved);
        change(edit);
        self.crop = tool.zip(moved.crop).map(|(tool, rect)| tool.on(rect));
    }

    pub(super) fn rotate(&mut self, clockwise: bool) {
        self.transform(|edit| edit.rotate(clockwise));
        // A quarter turn swaps width and height.
        if let Some(tool) = &mut self.crop {
            tool.turn();
        }
    }

    pub(super) fn flip(&mut self) {
        // Videos turn but don't mirror.
        if self.current_kind() == Some(Kind::Image) {
            self.transform(Edit::flip_h);
        }
    }

    pub(super) fn toggle_trim(&mut self, ctx: &egui::Context) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        match library::kind(&path) {
            Some(Kind::Video) => {}
            Some(Kind::Audio) if trim::can_trim_audio(&path) => {}
            Some(Kind::Audio) => {
                self.notify(ctx, "This audio format can't be trimmed");
                return;
            }
            _ => return,
        }
        let Some((_, player)) = &self.player else {
            return;
        };
        if self.trim_mode {
            self.trim_mode = false;
            if self
                .trims
                .get(&path)
                .is_some_and(|trim| !self.trim_is_change(trim))
            {
                self.trims.remove(&path);
            }
        } else {
            let duration = player.duration();
            self.trims.entry(path).or_insert(Trim {
                start: 0.0,
                end: duration,
            });
            self.trim_mode = true;
        }
    }

    /// Move a trim point. Dragging pauses and scrubs to the exact frame; `done`
    /// (end of a drag, or the I/O keys) moves the start to where the export
    /// will really cut: the frame itself for H.264/HEVC, else the keyframe at
    /// or before it. Keys set during playback don't interrupt it.
    pub(super) fn set_trim_point(&mut self, start: bool, time: f64, done: bool) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        let Some((_, player)) = &mut self.player else {
            return;
        };
        let duration = player.duration();
        if !done {
            player.set_paused(true);
        }
        self.trim_mode = true;
        let trim = self.trims.entry(path.clone()).or_insert(Trim {
            start: 0.0,
            end: duration,
        });
        let shown = if start {
            trim.start = time.min(trim.end - 0.05).max(0.0);
            if done {
                let (sender, requested) = (self.snap_sender.clone(), trim.start);
                std::thread::spawn(move || {
                    if let Some(cut) = trim::cut_point(&path, requested) {
                        // The app may have quit meanwhile; nothing to update.
                        let _ = sender.send((path, cut));
                    }
                });
            }
            trim.start
        } else {
            trim.end = time.max(trim.start + 0.05).min(duration);
            trim.end
        };
        if player.paused {
            if done {
                // Releasing: refine to the full-resolution exact frame.
                player.seek(shown, true);
            } else {
                player.scrub(shown);
            }
        }
    }
}

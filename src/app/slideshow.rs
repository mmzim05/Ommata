//! The slideshow: which file comes next and when. The choosing is plain data
//! (unit-tested below); the rest only asks the app to move on.

use super::*;
use ommata_render::screen::KeptFrame;
use std::collections::HashSet;

/// How far from the top of the window the pointer shows the exit button.
const EXIT_ZONE: f32 = 72.0;

/// A slideshow's state while it runs.
pub(super) struct Slideshow {
    pub(super) on: bool,
    /// Files shown in this round: Random shows none twice before every file
    /// has been shown.
    played: HashSet<PathBuf>,
    /// The files in date order, for Sequential.
    sequence: Vec<PathBuf>,
    /// The file that follows the shown one, so it can load ahead.
    pub(super) upcoming: Option<PathBuf>,
    /// When the shown photo came up.
    since: Option<(PathBuf, f64)>,
    rng: u64,
    /// The change of files under way.
    pub(super) transition: Option<Transition>,
    /// The window was fullscreen before the slideshow made it so.
    was_fullscreen: bool,
    /// The file the slideshow started at, with its zoom and pan then.
    view_before: Option<(PathBuf, Option<f32>, Vec2)>,
}

/// The change from one file to the next, drawn over both of them.
pub(super) struct Transition {
    kind: SlideshowTransition,
    from: Drawn,
    /// Keeps the frame of a video being left from being drawn over by the
    /// next video.
    _frame: Option<KeptFrame>,
    /// When the next file had something to show; until then the old one stays.
    started: Option<f64>,
}

/// How a transition draws one of its two files.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Pose {
    opacity: f32,
    /// Shift to the right, in window widths.
    shift: f32,
}

/// The old and the new file `progress` (0 to 1) of the way through `kind`.
fn poses(kind: SlideshowTransition, progress: f32) -> (Pose, Pose) {
    let still = |opacity| Pose {
        opacity,
        shift: 0.0,
    };
    match kind {
        // The new file fades in over the old one, which only then fades out
        // where the new one doesn't cover it: the picture never dims halfway.
        SlideshowTransition::Fade => (
            still((2.0 - 2.0 * progress).min(1.0)),
            still((2.0 * progress).min(1.0)),
        ),
        SlideshowTransition::Slide => {
            let eased = progress * progress * (3.0 - 2.0 * progress);
            let moved = |shift| Pose {
                opacity: 1.0,
                shift,
            };
            (moved(-eased), moved(1.0 - eased))
        }
        SlideshowTransition::Cut | SlideshowTransition::Random => (still(0.0), still(1.0)),
    }
}

impl Default for Slideshow {
    fn default() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |time| time.as_nanos() as u64);
        Self {
            on: false,
            played: HashSet::new(),
            sequence: Vec::new(),
            upcoming: None,
            since: None,
            rng: seed | 1,
            transition: None,
            was_fullscreen: false,
            view_before: None,
        }
    }
}

/// Photos and videos take part; audio would hold a photo show for minutes.
fn takes_part(path: &Path) -> bool {
    matches!(library::kind(path), Some(Kind::Image | Kind::Video))
}

/// `files` from the oldest to the newest by modified time, by name among
/// equals.
fn by_date(files: &[PathBuf]) -> Vec<PathBuf> {
    let mut dated: Vec<(Option<std::time::SystemTime>, &PathBuf)> = files
        .iter()
        .map(|file| {
            let time = std::fs::metadata(file)
                .and_then(|meta| meta.modified())
                .ok();
            (time, file)
        })
        .collect();
    dated.sort_by(|(left_time, left), (right_time, right)| {
        left_time.cmp(right_time).then_with(|| left.cmp(right))
    });
    dated.into_iter().map(|(_, file)| file.clone()).collect()
}

impl Slideshow {
    /// xorshift64*: enough to shuffle photos, with no crate for it.
    fn random(&mut self, below: usize) -> usize {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        let value = self.rng.wrapping_mul(0x2545_f491_4f6c_dd1d);
        (value >> 33) as usize % below.max(1)
    }

    /// The transition to use for `chosen` this time.
    fn pick(&mut self, chosen: SlideshowTransition) -> SlideshowTransition {
        use SlideshowTransition::{Cut, Fade, Random, Slide};
        match chosen {
            Random => [Cut, Fade, Slide][self.random(3)],
            fixed => fixed,
        }
    }

    /// Begin a round at `current`.
    pub(super) fn start(&mut self, files: &[PathBuf], current: &Path, order: SlideshowOrder) {
        self.on = true;
        self.played.clear();
        self.played.insert(current.to_path_buf());
        self.sequence = match order {
            SlideshowOrder::Sequential => by_date(files),
            SlideshowOrder::Random => Vec::new(),
        };
        self.upcoming = None;
        self.since = None;
        self.plan(files, current, order);
    }

    pub(super) fn stop(&mut self) {
        self.on = false;
        self.upcoming = None;
        self.since = None;
        self.transition = None;
    }

    /// The file after `current`, kept in `upcoming`. A file already chosen
    /// stays chosen while it is still a file of the folder.
    pub(super) fn plan(&mut self, files: &[PathBuf], current: &Path, order: SlideshowOrder) {
        self.played.insert(current.to_path_buf());
        if self
            .upcoming
            .as_ref()
            .is_some_and(|next| next != current && files.contains(next))
        {
            return;
        }
        self.upcoming = match order {
            SlideshowOrder::Random => self.random_after(files, current),
            SlideshowOrder::Sequential => self.sequential_after(files, current),
        };
    }

    fn random_after(&mut self, files: &[PathBuf], current: &Path) -> Option<PathBuf> {
        let candidates = |played: &HashSet<PathBuf>| -> Vec<PathBuf> {
            files
                .iter()
                .filter(|file| file.as_path() != current && takes_part(file))
                .filter(|file| !played.contains(*file))
                .cloned()
                .collect()
        };
        let mut left = candidates(&self.played);
        if left.is_empty() {
            // Every file has been shown: a new round, this one excepted.
            self.played.clear();
            self.played.insert(current.to_path_buf());
            left = candidates(&self.played);
        }
        let at = self.random(left.len());
        (!left.is_empty()).then(|| left.swap_remove(at))
    }

    fn sequential_after(&mut self, files: &[PathBuf], current: &Path) -> Option<PathBuf> {
        // Files added, removed or filtered out since the round began.
        if self.sequence.len() != files.len() || !self.sequence.iter().any(|file| file == current) {
            self.sequence = by_date(files);
        }
        let at = self.sequence.iter().position(|file| file == current)?;
        (1..self.sequence.len())
            .map(|step| &self.sequence[(at + step) % self.sequence.len()])
            .find(|file| takes_part(file))
            .cloned()
    }

    /// The file to move on to now, with the one after it planned.
    pub(super) fn advance(
        &mut self,
        files: &[PathBuf],
        current: &Path,
        order: SlideshowOrder,
    ) -> Option<PathBuf> {
        self.plan(files, current, order);
        let next = self.upcoming.take()?;
        self.since = None;
        self.plan(files, &next, order);
        Some(next)
    }

    /// Seconds before the photo `path` has been up for `seconds`; `None`
    /// once they have passed. The clock starts the first time this is asked
    /// for the photo.
    pub(super) fn photo_left(&mut self, path: &Path, now: f64, seconds: f64) -> Option<f64> {
        let started = match &self.since {
            Some((shown, started)) if shown == path => *started,
            _ => {
                self.since = Some((path.to_path_buf(), now));
                now
            }
        };
        let left = started + seconds - now;
        (left > 0.0).then_some(left)
    }

    /// Hold the clock: the photo has been up for no time yet.
    pub(super) fn restart_photo(&mut self) {
        self.since = None;
    }
}

impl App {
    /// Start the slideshow at the shown file, or stop it.
    pub(super) fn toggle_slideshow(&mut self, ctx: &egui::Context) {
        if self.slideshow.on {
            self.stop_slideshow(ctx, "Slideshow stopped");
            return;
        }
        if self
            .folder
            .files
            .iter()
            .filter(|file| takes_part(file))
            .count()
            < 2
        {
            self.notify(ctx, "A slideshow needs at least two photos or videos");
            return;
        }
        self.enter(ctx, Mode::Slideshow);
        // A comparison goes at once: the show starts at the file it leaves open.
        self.finish_compare(ctx);
        let Some(current) = self.current().cloned() else {
            return;
        };
        self.rename = None;
        self.time_entry = None;
        self.toast = None;
        self.slideshow.was_fullscreen =
            ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
        if !self.slideshow.was_fullscreen {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        }
        // Every slide fits the screen (`zoom_view`).
        self.slideshow.view_before = Some((current.clone(), self.zoom.take(), self.pan));
        self.pan = Vec2::ZERO;
        let order = self.settings.slideshow_order;
        self.slideshow.start(&self.folder.files, &current, order);
        // The next file loads while this one shows.
        self.start_loads(ctx);
    }

    /// End the slideshow, say why, and give the window back its size and the
    /// file it started at, if that is the one shown, its zoom.
    pub(super) fn stop_slideshow(&mut self, ctx: &egui::Context, message: &str) {
        self.slideshow.stop();
        if let Some((path, zoom, pan)) = self.slideshow.view_before.take()
            && self.current() == Some(&path)
        {
            self.zoom = zoom;
            self.pan = pan;
        }
        if !self.slideshow.was_fullscreen {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        self.notify(ctx, message);
    }

    /// The button that ends the slideshow, at the top right. It shows while the
    /// pointer moves near the top of the window.
    pub(super) fn slideshow_exit(&mut self, ctx: &egui::Context) {
        let (now, near) = ctx.input(|input| {
            let pointer = input.pointer.hover_pos();
            let top = input.content_rect().top();
            (input.time, pointer.is_some_and(|at| at.y < top + EXIT_ZONE))
        });
        let shown = self.slideshow.on && self.page.is_none() && near && now < self.chrome_until;
        let opacity = ctx.animate_bool_with_time(Id::unique("slideshow exit"), shown, 0.15);
        if opacity == 0.0 {
            return;
        }
        let left = (self.chrome_until - now).max(0.0);
        ctx.request_repaint_after(Duration::from_secs_f64(left));
        let clicked = egui::Area::new(Id::unique("slideshow exit"))
            .anchor(Align2::RIGHT_TOP, vec2(-16.0, 16.0))
            .show(ctx, |ui| {
                ui.set_opacity(opacity);
                let (rect, response) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::click());
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, "Leave the slideshow")
                });
                // On a dark backing, so it reads on any picture.
                let backing = if response.hovered() { 210 } else { 150 };
                ui.painter()
                    .circle_filled(rect.center(), 20.0, Color32::from_black_alpha(backing));
                let stroke = Stroke::new(2.0, Color32::WHITE);
                for side in [-1.0, 1.0] {
                    let arm = vec2(6.0, 6.0 * side);
                    ui.painter()
                        .line_segment([rect.center() - arm, rect.center() + arm], stroke);
                }
                hand(response)
                    .on_hover_text("Leave the slideshow (Esc)")
                    .clicked()
            })
            .inner;
        if clicked && self.slideshow.on {
            self.stop_slideshow(ctx, "Slideshow stopped");
        }
    }

    /// Whether the current file has something to show, if only an error.
    fn picture_ready(&self) -> bool {
        let Some(path) = self.current() else {
            return true;
        };
        match library::kind(path) {
            Some(Kind::Image) => !matches!(self.images.get(path), None | Some(Slot::Loading)),
            _ => {
                self.posters.get(path).is_some_and(Option::is_some)
                    || self.player.as_ref().is_some_and(|(open, player)| {
                        open == path
                            && (player.has_frame()
                                || player.error.is_some()
                                || player.at_end()
                                || (player.info.is_some() && !player.has_video()))
                    })
            }
        }
    }

    /// The canvas, with the file just left on it during a transition.
    pub(super) fn show_canvas(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ready = self.picture_ready();
        let now = ui.input(|input| input.time);
        let seconds = f64::from(self.settings.slideshow_transition_seconds);
        let Some(transition) = &mut self.slideshow.transition else {
            self.canvas(ui, rect);
            return;
        };
        if ready && transition.started.is_none() {
            transition.started = Some(now);
        }
        let progress = transition
            .started
            .map_or(0.0, |started| (now - started) / seconds) as f32;
        ui.ctx().request_repaint();
        if progress >= 1.0 {
            self.slideshow.transition = None;
            self.canvas(ui, rect);
            return;
        }
        let (old, new) = poses(transition.kind, progress);
        let mut painter = ui.painter().clone();
        painter.set_opacity(old.opacity);
        let mut shape = transition.from.shape.clone();
        shape.translate(vec2(old.shift * rect.width(), 0.0));
        painter.add(shape);
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.set_opacity(new.opacity);
            self.canvas(ui, rect.translate(vec2(new.shift * rect.width(), 0.0)));
        });
    }

    /// Go from the picture just left to the new file with a transition.
    fn begin_transition(&mut self) {
        let kind = self.slideshow.pick(self.settings.slideshow_transition);
        if kind == SlideshowTransition::Cut {
            return;
        }
        self.slideshow.transition = self.held.take().map(|from| Transition {
            kind,
            _frame: from.player.is_some().then(|| self.view.keep_frame()),
            from,
            started: None,
        });
    }

    /// Whether the slideshow must wait: the user is working on the file.
    fn slideshow_held(&self, ctx: &egui::Context) -> bool {
        self.crop.is_some()
            || self.markup.drawing()
            || self.page.is_some()
            || self.rename.is_some()
            || self.confirm_trash.is_some()
            || self.confirm_delete.is_some()
            || self.confirm_overwrite.is_some()
            || text_field_focused(ctx)
    }

    /// Move to the next file when the shown photo has been up long enough or
    /// the shown video has ended.
    pub(super) fn drive_slideshow(&mut self, ctx: &egui::Context) {
        if !self.slideshow.on {
            return;
        }
        let Some(path) = self.current().cloned() else {
            self.stop_slideshow(ctx, "Slideshow stopped: no file to show");
            return;
        };
        // A photo's time starts once it is fully there.
        if self.slideshow_held(ctx) || self.slideshow.transition.is_some() {
            self.slideshow.restart_photo();
            return;
        }
        let now = ctx.input(|input| input.time);
        let seconds = f64::from(self.settings.slideshow_seconds);
        let due = match library::kind(&path) {
            Some(Kind::Image) => match self.images.get(&path) {
                // The clock starts when the photo can be seen.
                Some(Slot::Ready { .. } | Slot::Failed(_)) => {
                    match self.slideshow.photo_left(&path, now, seconds) {
                        Some(left) => {
                            ctx.request_repaint_after(Duration::from_secs_f64(left));
                            false
                        }
                        None => true,
                    }
                }
                _ => false,
            },
            Some(Kind::Video | Kind::Audio) => {
                // A trimmed video ends where its trim does, paused.
                let end = self.trims.get(&path).filter(|_| self.trim_mode);
                self.player.as_ref().is_some_and(|(open, player)| {
                    *open == path
                        && (player.at_end()
                            || end.is_some_and(|trim| {
                                player.paused && player.position >= trim.end - 0.05
                            }))
                })
            }
            None => true,
        };
        if !due {
            return;
        }
        let order = self.settings.slideshow_order;
        let Some(next) = self.slideshow.advance(&self.folder.files, &path, order) else {
            self.stop_slideshow(ctx, "Slideshow stopped: no other file to show");
            return;
        };
        if let Some(index) = self.folder.files.iter().position(|file| *file == next) {
            self.folder.last_step = 1;
            self.go(ctx, index);
            self.begin_transition();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photos(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|name| PathBuf::from(*name)).collect()
    }

    fn started(files: &[PathBuf], order: SlideshowOrder) -> Slideshow {
        let mut show = Slideshow::default();
        show.start(files, &files[0], order);
        show
    }

    #[test]
    fn random_shows_every_file_before_any_repeats() {
        let files = photos(&["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
        let mut show = started(&files, SlideshowOrder::Random);
        let mut current = files[0].clone();
        let mut seen = vec![current.clone()];
        for _ in 0..files.len() - 1 {
            current = show
                .advance(&files, &current, SlideshowOrder::Random)
                .unwrap();
            seen.push(current.clone());
        }
        seen.sort();
        assert_eq!(seen, files);
    }

    #[test]
    fn random_never_repeats_the_shown_file_across_rounds() {
        let files = photos(&["a.jpg", "b.jpg", "c.jpg"]);
        let mut show = started(&files, SlideshowOrder::Random);
        let mut current = files[0].clone();
        for _ in 0..40 {
            let next = show
                .advance(&files, &current, SlideshowOrder::Random)
                .unwrap();
            assert_ne!(next, current);
            current = next;
        }
    }

    #[test]
    fn the_planned_file_is_the_one_shown_next() {
        let files = photos(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
        let mut show = started(&files, SlideshowOrder::Random);
        let planned = show.upcoming.clone().unwrap();
        let next = show
            .advance(&files, &files[0], SlideshowOrder::Random)
            .unwrap();
        assert_eq!(next, planned);
    }

    #[test]
    fn sequential_goes_round_in_order_from_the_open_file() {
        // Files that do not exist share no date, so they sort by name.
        let files = photos(&["a.jpg", "b.jpg", "c.jpg"]);
        let mut show = Slideshow::default();
        show.start(&files, &files[1], SlideshowOrder::Sequential);
        let mut current = files[1].clone();
        let mut order = Vec::new();
        for _ in 0..4 {
            current = show
                .advance(&files, &current, SlideshowOrder::Sequential)
                .unwrap();
            order.push(current.to_string_lossy().into_owned());
        }
        assert_eq!(order, ["c.jpg", "a.jpg", "b.jpg", "c.jpg"]);
    }

    #[test]
    fn audio_is_skipped() {
        let files = photos(&["a.jpg", "song.mp3", "c.jpg"]);
        let mut show = started(&files, SlideshowOrder::Sequential);
        let next = show
            .advance(&files, &files[0], SlideshowOrder::Sequential)
            .unwrap();
        assert_eq!(next, PathBuf::from("c.jpg"));
    }

    #[test]
    fn one_file_has_no_next() {
        let files = photos(&["a.jpg"]);
        let mut show = started(&files, SlideshowOrder::Random);
        assert_eq!(
            show.advance(&files, &files[0], SlideshowOrder::Random),
            None
        );
    }

    #[test]
    fn a_planned_file_that_left_the_folder_is_replaced() {
        let files = photos(&["a.jpg", "b.jpg", "c.jpg"]);
        let mut show = started(&files, SlideshowOrder::Sequential);
        assert_eq!(show.upcoming, Some(PathBuf::from("b.jpg")));
        let fewer = photos(&["a.jpg", "c.jpg"]);
        let next = show
            .advance(&fewer, &fewer[0], SlideshowOrder::Sequential)
            .unwrap();
        assert_eq!(next, PathBuf::from("c.jpg"));
    }

    #[test]
    fn transitions_go_from_the_old_file_to_the_new() {
        for kind in [SlideshowTransition::Fade, SlideshowTransition::Slide] {
            let gone = |pose: Pose| pose.opacity == 0.0 || pose.shift.abs() >= 1.0;
            let full = Pose {
                opacity: 1.0,
                shift: 0.0,
            };
            let (old, new) = poses(kind, 0.0);
            assert!(old == full && gone(new), "{kind:?} start: {old:?} {new:?}");
            let (old, new) = poses(kind, 1.0);
            assert!(gone(old) && new == full, "{kind:?} end: {old:?} {new:?}");
            // One of the two always covers the background.
            for step in 0..=10 {
                let (old, new) = poses(kind, step as f32 / 10.0);
                assert!(old.opacity == 1.0 || new.opacity == 1.0, "{kind:?} {step}");
            }
        }
    }

    #[test]
    fn a_random_transition_is_one_of_the_others() {
        let mut show = Slideshow::default();
        let mut seen = Vec::new();
        for _ in 0..200 {
            let kind = show.pick(SlideshowTransition::Random);
            assert_ne!(kind, SlideshowTransition::Random);
            if !seen.contains(&kind) {
                seen.push(kind);
            }
        }
        assert_eq!(seen.len(), 3);
    }

    #[test]
    fn a_photo_stays_for_its_time_from_when_it_was_first_asked_about() {
        let mut show = Slideshow::default();
        let photo = Path::new("a.jpg");
        assert_eq!(show.photo_left(photo, 10.0, 5.0), Some(5.0));
        assert_eq!(show.photo_left(photo, 12.0, 5.0), Some(3.0));
        assert_eq!(show.photo_left(photo, 15.0, 5.0), None);
        // A new photo starts its own clock.
        assert_eq!(show.photo_left(Path::new("b.jpg"), 15.0, 5.0), Some(5.0));
        // Held, the clock starts again.
        show.restart_photo();
        assert_eq!(show.photo_left(Path::new("b.jpg"), 40.0, 5.0), Some(5.0));
    }
}

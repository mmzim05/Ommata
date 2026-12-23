//! Compare mode: the open file beside another of the same kind. Starting and
//! leaving it, its keys, and where each picture lies in its half of the
//! window. The drawing is in `compare_view`.

use super::*;
use ommata_player::pair::{Pair, Side};
use ommata_player::sync::{AutoSync, Basis, Found, Miss, NoMatch};

/// The furthest a picture zooms in, in points for each of its pixels.
const MAX_SCALE: f32 = 50.0;
/// Zoom out stops a little past fitting the pane.
const MIN_ZOOM: f32 = 0.85;

/// What part of a picture its pane shows. Relative to the picture, so the same
/// view frames the same part of two pictures of different sizes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct PaneView {
    /// 1 fits the picture in the pane.
    zoom: f32,
    /// The point of the picture in the middle of the pane, from 0 to 1.
    center: Vec2,
}

impl Default for PaneView {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            center: Vec2::splat(0.5),
        }
    }
}

/// A pane and the size of the picture in it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Pane {
    pub(super) rect: Rect,
    pub(super) picture: Vec2,
}

impl Pane {
    /// Points for each pixel of the picture when it fits the pane.
    fn fit(&self) -> f32 {
        let ratio = self.rect.size() / self.picture;
        ratio.x.min(ratio.y)
    }
}

impl PaneView {
    /// Every pixel of the picture one point large.
    fn actual_size(pane: &Pane) -> Self {
        Self::default().zoomed(pane, 1.0 / pane.fit())
    }

    /// The size the whole picture is drawn at.
    fn drawn_size(&self, pane: &Pane) -> Vec2 {
        pane.picture * pane.fit() * self.zoom
    }

    /// Where the whole picture goes, reaching past the pane when zoomed in. A
    /// picture never leaves a gap on one side only.
    pub(super) fn picture_rect(&self, pane: &Pane) -> Rect {
        let size = self.drawn_size(pane);
        let center = self.within(pane).center;
        Rect::from_min_size(pane.rect.center() - center * size, size)
    }

    /// The view with its centre moved so the pane is filled where it can be.
    fn within(self, pane: &Pane) -> Self {
        let half = pane.rect.size() / self.drawn_size(pane) / 2.0;
        let limit = |center: f32, half: f32| {
            if half >= 0.5 {
                0.5
            } else {
                center.clamp(half, 1.0 - half)
            }
        };
        Self {
            center: vec2(limit(self.center.x, half.x), limit(self.center.y, half.y)),
            ..self
        }
    }

    /// Zoomed by `factor` around the middle of the pane.
    fn zoomed(self, pane: &Pane, factor: f32) -> Self {
        self.zoomed_at(pane, pane.rect.center(), factor)
    }

    /// Zoomed by `factor`; the point of the picture under `pointer` stays.
    pub(super) fn zoomed_at(self, pane: &Pane, pointer: Pos2, factor: f32) -> Self {
        let before = self.picture_rect(pane);
        let point = (pointer - before.min) / before.size();
        let most = (MAX_SCALE / pane.fit()).max(1.0);
        let zoomed = Self {
            zoom: (self.zoom * factor).clamp(MIN_ZOOM, most),
            ..self
        };
        let center = point - (pointer - pane.rect.center()) / zoomed.drawn_size(pane);
        Self { center, ..zoomed }.within(pane)
    }

    /// Moved with a drag by `delta` points.
    pub(super) fn panned(self, pane: &Pane, delta: Vec2) -> Self {
        let from = self.within(pane);
        let center = from.center - delta / self.drawn_size(pane);
        Self { center, ..from }.within(pane)
    }

    /// Whether the picture is larger than the pane, so there is more to pan to.
    pub(super) fn overflows(&self, pane: &Pane) -> bool {
        let spare = self.drawn_size(pane) - pane.rect.size();
        spare.x > 0.5 || spare.y > 0.5
    }
}

/// Two videos being compared.
pub(super) struct Videos {
    pub(super) pair: Pair,
    /// Textures of each side's frames.
    pub(super) screens: [VideoView; 2],
    /// The search for the offset, while it runs.
    pub(super) sync: Option<AutoSync>,
    /// The sizes the videos were last decoded for, in pixels.
    pub(super) targets: [Option<(u32, u32)>; 2],
    /// When a paused video's size changed, to decode its frame again.
    pub(super) resized_at: Option<Instant>,
}

/// The menu that tags one side's file.
#[derive(Default)]
pub(super) struct TagMenu {
    pub(super) open: bool,
    /// Put the cursor in its field.
    pub(super) focus: bool,
    /// The tag being typed.
    pub(super) input: String,
}

/// How long the compare button flashes for a file that can be compared, and
/// how often in that time.
const FLASH_SECS: f64 = 3.0;
const FLASHES: f64 = 3.0;

/// The offer to compare the open file with the one open before it: the
/// compare button flashes, and starts that comparison while it does.
pub(super) struct CompareOffer {
    pub(super) before: PathBuf,
    /// When the button was first drawn flashing. The window may be on a hidden
    /// workspace until then.
    since: Option<f64>,
}

impl CompareOffer {
    /// How strong the flash is at `now`, from 0 to 1.
    pub(super) fn strength(&mut self, now: f64) -> f32 {
        let elapsed = now - *self.since.get_or_insert(now);
        let turns = (elapsed / FLASH_SECS).clamp(0.0, 1.0) * FLASHES;
        (0.5 - 0.5 * (turns * std::f64::consts::TAU).cos()) as f32
    }

    fn over(&self, now: f64) -> bool {
        self.since.is_some_and(|since| now - since >= FLASH_SECS)
    }
}

/// The open file (left) beside another.
pub(super) struct Compare {
    pub(super) paths: [PathBuf; 2],
    /// The files each side steps through: those of its folder of the same
    /// kind.
    files: [Vec<PathBuf>; 2],
    /// `None` for photos, which the app's own image slots hold.
    pub(super) videos: Option<Videos>,
    pub(super) views: [PaneView; 2],
    /// Both pictures zoom and pan together.
    pub(super) linked: bool,
    /// Where the pictures were last drawn, for zooming with keys.
    pub(super) panes: [Option<Pane>; 2],
    /// Each side's tag menu.
    pub(super) tags: [TagMenu; 2],
    /// The side whose tag field has the cursor.
    pub(super) typing: Option<Side>,
    /// The side that Edit tags was opened for.
    pub(super) edited: Side,
    /// Where the open video was and whether it was paused, to go back to.
    pub(super) resume: Option<(f64, bool)>,
    /// Over: it goes at the start of the next frame, since this one may
    /// already draw its textures.
    closing: bool,
    /// Another file took the screen: there is nothing to go back to.
    abandoned: bool,
}

/// The file `delta` places on from `path` in `files`, round and round.
/// `None` when there is no other.
fn stepped(files: &[PathBuf], path: &Path, delta: isize) -> Option<PathBuf> {
    let count = files.len() as isize;
    let at = files.iter().position(|file| file == path)? as isize;
    let next = &files[(at + delta).rem_euclid(count) as usize];
    (next != path).then(|| next.clone())
}

/// The side the pointer is over; the left one with no pointer in the window.
fn side_under_pointer(ctx: &egui::Context) -> Side {
    let pointer = ctx.input(|input| input.pointer.latest_pos());
    pointer.map_or(Side::Left, |pointer| {
        compare_view::side_at(ctx.content_rect(), pointer)
    })
}

impl Compare {
    /// The side whose file gets tags: with `editing`, the one Edit tags is
    /// open for, else the one being typed for, else the one under the pointer.
    pub(super) fn tagged_side(&self, ctx: &egui::Context, editing: bool) -> Side {
        if editing {
            self.edited
        } else {
            self.typing.unwrap_or_else(|| side_under_pointer(ctx))
        }
    }

    /// Show or hide `side`'s tag menu; shown, its field takes the cursor.
    pub(super) fn toggle_tags(&mut self, side: Side) {
        let menu = &mut self.tags[side.index()];
        menu.open = !menu.open;
        menu.focus = menu.open;
    }

    /// Whether `side` has another file to step to.
    pub(super) fn can_step(&self, side: Side) -> bool {
        self.files[side.index()].len() > 1
    }

    /// Show `side` as `view`, and the other side too when they are linked.
    pub(super) fn set_view(&mut self, side: Side, view: PaneView) {
        if self.linked {
            self.views = [view; 2];
        } else {
            self.views[side.index()] = view;
        }
    }

    /// Link or unlink the two views; linking shows both as the left one.
    pub(super) fn toggle_linked(&mut self) {
        self.linked = !self.linked;
        if self.linked {
            self.views = [self.views[0]; 2];
        }
    }

    /// Change the view of each side, or of the left one for both when linked.
    fn change_views(&mut self, change: impl Fn(PaneView, &Pane) -> PaneView) {
        let sides = if self.linked {
            &Side::BOTH[..1]
        } else {
            &Side::BOTH[..]
        };
        for &side in sides {
            if let Some(pane) = self.panes[side.index()] {
                self.set_view(side, change(self.views[side.index()], &pane));
            }
        }
    }
}

/// What to tell about the end of a search for the offset.
fn sync_message(found: Found) -> String {
    let found = match found {
        Ok(found) => found,
        Err(reason) => return format!("{}. The offset stays as it was.", no_match(reason)),
    };
    let by = match found.basis {
        Basis::Audio => "sound",
        Basis::Frames => "picture",
    };
    let when = if found.offset < 0.0 {
        "earlier"
    } else {
        "later"
    };
    let seconds = found.offset.abs();
    format!("Synced by {by}: the right video starts {seconds:.2} s {when}")
}

fn no_match(reason: NoMatch) -> String {
    let side = |side| match side {
        Side::Left => "left",
        Side::Right => "right",
    };
    match reason {
        NoMatch::TooShort => "Can't sync: a video is too short".into(),
        NoMatch::Failed => "Auto sync failed".into(),
        NoMatch::Missed { sound, picture } => {
            if [sound, picture].contains(&Miss::Unsure) {
                return "Not synced: a possible match is too weak to trust".into();
            }
            let sound = match sound {
                Miss::Nothing(which) => format!("the {} video has no sound", side(which)),
                _ => "the sounds don't match".into(),
            };
            let picture = match picture {
                Miss::Nothing(which) => {
                    format!("the {} video has no moving picture", side(which))
                }
                _ => "the pictures don't match".into(),
            };
            format!("Can't sync: {sound}, and {picture}")
        }
    }
}

impl App {
    /// Whether the open file is one that can be compared.
    pub(super) fn can_compare(&self) -> bool {
        matches!(self.current_kind(), Some(Kind::Image | Kind::Video))
    }

    /// Ask for the file to compare the open one with, or stop comparing.
    pub(super) fn toggle_compare(&mut self, ctx: &egui::Context) {
        if let Some(compare) = &mut self.compare {
            compare.closing = true;
            ctx.request_repaint();
        } else if self.compare_offered(ctx) {
            if let Some(offer) = self.compare_offer.take() {
                self.start_compare(ctx, &offer.before);
            }
        } else if self.can_compare() {
            self.open_dialog(ctx, OpenFor::Compare);
        }
    }

    /// Open a file into the window, and offer to compare it with the one it
    /// replaces.
    pub(super) fn open_and_offer(&mut self, ctx: &egui::Context, path: &Path) {
        let before = self.current().cloned();
        self.open_path(ctx, path);
        self.compare_offer = before
            .filter(|before| {
                self.can_compare()
                    && self.current() != Some(before)
                    && library::kind(before) == self.current_kind()
            })
            .map(|before| CompareOffer {
                before,
                since: None,
            });
    }

    /// Whether the offer to compare still stands; it goes once the button has
    /// flashed.
    pub(super) fn compare_offered(&mut self, ctx: &egui::Context) -> bool {
        let now = ctx.input(|input| input.time);
        self.compare_offer.take_if(|offer| offer.over(now));
        self.compare_offer.is_some()
    }

    /// The files a side showing `path` steps through: the open folder's, as
    /// filtered, or those beside a file from elsewhere.
    fn files_beside(&self, path: &Path) -> Vec<PathBuf> {
        let mut files = if self.folder.files.iter().any(|file| file == path) {
            self.folder.files.clone()
        } else {
            library::siblings(path)
        };
        let kind = library::kind(path);
        files.retain(|file| library::kind(file) == kind);
        files
    }

    /// Move the side under the pointer, or `both`, to its next file (`delta`
    /// 1) or the one before (-1). Videos start over from their beginnings.
    pub(super) fn step_compare(&mut self, ctx: &egui::Context, delta: isize, both: bool) {
        if both {
            self.step_sides(ctx, delta, &Side::BOTH);
        } else {
            self.step_sides(ctx, delta, &[side_under_pointer(ctx)]);
        }
    }

    /// Move `sides` to their next files, or the ones before.
    pub(super) fn step_sides(&mut self, ctx: &egui::Context, delta: isize, sides: &[Side]) {
        let use_gpu = self.use_gpu();
        let Some(compare) = &mut self.compare else {
            return;
        };
        for side in sides {
            let index = side.index();
            let Some(path) = stepped(&compare.files[index], &compare.paths[index], delta) else {
                continue;
            };
            compare.panes[index] = None;
            if let Some(videos) = &mut compare.videos {
                let player = Player::open(path.clone(), &screen::waker(ctx), use_gpu);
                videos.pair.replace(*side, player);
                videos.screens[index] = VideoView::default();
                videos.targets[index] = None;
                videos.sync = None;
            }
            compare.paths[index] = path;
        }
        for path in compare.paths.clone() {
            self.ensure_meta(&path);
        }
        // Only the photos on screen and those near the open file stay loaded.
        let photos = self
            .compare
            .as_ref()
            .filter(|compare| compare.videos.is_none())
            .map(|compare| compare.paths.clone());
        if let Some(photos) = photos {
            let keep = self.neighbourhood();
            self.images
                .retain(|image, _| keep.contains(image) || photos.contains(image));
            self.load_photos(&photos);
        }
    }

    /// Start loading the photos that aren't yet.
    fn load_photos(&mut self, paths: &[PathBuf]) {
        for path in paths {
            if !self.images.contains_key(path) {
                self.images.insert(path.clone(), Slot::Loading);
                self.loader.spawn(path.clone());
            }
        }
    }

    /// Show the open file beside the one at `path`.
    pub(super) fn start_compare(&mut self, ctx: &egui::Context, path: &Path) {
        let Some(current) = self.current().cloned() else {
            return;
        };
        let kind = library::kind(&current);
        if !self.can_compare() || library::kind(path) != kind {
            self.notify(ctx, "Only two photos or two videos can be compared");
            return;
        }
        // One mode at a time.
        if self.trim_mode {
            self.toggle_trim(ctx);
        }
        self.slideshow.stop();
        self.crop = None;
        self.markup.cancel();
        self.markup.on = false;
        self.edit_bar = false;
        self.tag_bar = false;
        self.rename = None;
        self.drag = None;
        self.resume_after_drag = None;

        self.compare_offer = None;

        // As the folder lists files, so stepping finds its place in it.
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let paths = [current, path];
        let files = paths.each_ref().map(|path| self.files_beside(path));
        let mut resume = self.compare.take().and_then(|compare| compare.resume);
        let videos = (kind == Some(Kind::Video)).then(|| {
            let use_gpu = self.use_gpu();
            let players = paths
                .clone()
                .map(|path| Player::open(path, &screen::waker(ctx), use_gpu));
            let mut pair = Pair::new(players);
            if let Some((_, player)) = self.player.take() {
                resume = Some((player.position, player.paused));
                pair.volume = player.volume;
                pair.muted = player.muted;
            }
            Videos {
                pair,
                screens: Default::default(),
                sync: None,
                targets: [None; 2],
                resized_at: None,
            }
        });
        if videos.is_none() {
            self.load_photos(&paths);
        }
        for path in &paths {
            self.ensure_meta(path);
        }
        self.compare = Some(Compare {
            paths,
            files,
            videos,
            views: Default::default(),
            linked: true,
            panes: [None; 2],
            tags: Default::default(),
            typing: None,
            edited: Side::Left,
            resume,
            closing: false,
            abandoned: false,
        });
        self.sync_waveform(ctx);
    }

    /// Another file takes the screen: the comparison ends, with nothing to go
    /// back to.
    pub(super) fn abandon_compare(&mut self) {
        if let Some(compare) = &mut self.compare {
            compare.closing = true;
            compare.abandoned = true;
        }
    }

    /// Clear away a comparison that was left, and go back to the open file.
    pub(super) fn finish_compare(&mut self, ctx: &egui::Context) {
        let Some(compare) = self.compare.take_if(|compare| compare.closing) else {
            return;
        };
        self.drag = None;
        self.resume_after_drag = None;
        // The left side stepped on to another file: that one is open now.
        let left = &compare.paths[0];
        if !compare.abandoned
            && self.current() != Some(left)
            && let Some(index) = self.folder.files.iter().position(|file| file == left)
        {
            self.go(ctx, index);
            return;
        }
        let keep = self.neighbourhood();
        self.images.retain(|image, _| keep.contains(image));
        if compare.resume.is_some() && !compare.abandoned {
            self.start_loads(ctx);
            self.resume(compare.resume);
        }
    }

    /// The videos being compared, if any.
    pub(super) fn compared_videos(&mut self) -> Option<&mut Pair> {
        self.compare
            .as_mut()
            .filter(|compare| !compare.closing)
            .and_then(|compare| compare.videos.as_mut())
            .map(|videos| &mut videos.pair)
    }

    /// Advance the compared videos and take in a finished search for their
    /// offset. Returns how long until the next frame is due.
    pub(super) fn update_compare(&mut self, ctx: &egui::Context) -> Option<Duration> {
        let videos = self.compare.as_mut()?.videos.as_mut()?;
        let found = videos.sync.as_ref().and_then(AutoSync::poll);
        if let Some(found) = found {
            videos.sync = None;
            if let Ok(found) = found {
                videos.pair.set_offset(found.offset);
            }
        }
        let (screens, gpu) = (&mut videos.screens, &mut self.gpu);
        let next = videos.pair.update(|side, player| {
            player.update(&mut screens[side.index()].screen(ctx, gpu.as_mut()))
        });
        if let Some(found) = found {
            self.notify(ctx, sync_message(found));
        }
        next
    }

    /// While comparing, do what `action` means there. Returns whether that is
    /// all: edits of the open file do nothing. Tags go to one of the sides
    /// (see `tagged`).
    pub(super) fn compare_takes(&mut self, ctx: &egui::Context, action: Action) -> bool {
        let Some(compare) = &mut self.compare else {
            return false;
        };
        let pair = compare.videos.as_mut().map(|videos| &mut videos.pair);
        match (action, pair) {
            (
                Action::PlayPause
                | Action::Back
                | Action::Forward
                | Action::FrameBack
                | Action::FrameForward
                | Action::Fullscreen
                | Action::Help
                | Action::Open
                | Action::Quit
                | Action::Previous
                | Action::Next
                | Action::Compare
                | Action::QuickTag(_)
                | Action::Rate(_)
                | Action::Reject
                | Action::Label(_)
                | Action::CopyTags
                | Action::PasteTags
                | Action::PasteTagsReplace,
                _,
            ) => return false,
            (Action::TagBar, _) => {
                let side = compare.tagged_side(ctx, false);
                compare.toggle_tags(side);
            }
            (Action::JumpToTime, Some(pair)) => {
                self.time_entry = pair.is_open().then(|| TimeEntry::at(shown_time(pair)));
            }
            (Action::Mute, Some(pair)) => pair.muted = !pair.muted,
            (Action::VolumeUp, Some(pair)) => change_volume(pair, 0.05),
            (Action::VolumeDown, Some(pair)) => change_volume(pair, -0.05),
            (Action::Fit, _) => compare.change_views(|_, _| PaneView::default()),
            (Action::ActualSize, _) => {
                compare.change_views(|_, pane| PaneView::actual_size(pane));
            }
            (Action::ZoomIn, _) => compare.change_views(|view, pane| view.zoomed(pane, 1.25)),
            (Action::ZoomOut, _) => compare.change_views(|view, pane| view.zoomed(pane, 0.8)),
            _ => {}
        }
        true
    }
}

/// Where the seek bar of two videos stands: it starts with the earlier one.
pub(super) fn shown_time(pair: &Pair) -> f64 {
    pair.time() - pair.span().0
}

fn change_volume(pair: &mut Pair, change: f32) {
    pair.volume = (pair.volume + change).clamp(0.0, 1.0);
    pair.muted = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(width: f32, height: f32, picture: Vec2) -> Pane {
        Pane {
            rect: Rect::from_min_size(pos2(100.0, 50.0), vec2(width, height)),
            picture,
        }
    }

    fn assert_near(left: Pos2, right: Pos2) {
        assert!((left - right).length() < 0.01, "{left:?} and {right:?}");
    }

    #[test]
    fn stepping_goes_round_the_files() {
        let files: Vec<PathBuf> = ["a", "b", "c"].map(PathBuf::from).to_vec();
        let step = |path: &str, delta| stepped(&files, Path::new(path), delta);
        assert_eq!(step("a", 1), Some("b".into()));
        assert_eq!(step("c", 1), Some("a".into()));
        assert_eq!(step("a", -1), Some("c".into()));
        assert_eq!(step("elsewhere", 1), None);
        assert_eq!(stepped(&files[..1], Path::new("a"), 1), None);
    }

    #[test]
    fn a_picture_fits_its_pane_whatever_its_size() {
        for picture in [vec2(4000.0, 2000.0), vec2(40.0, 20.0)] {
            let pane = pane(400.0, 400.0, picture);
            let rect = PaneView::default().picture_rect(&pane);
            assert_eq!(rect.size(), vec2(400.0, 200.0));
            assert_near(rect.center(), pane.rect.center());
        }
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer() {
        let pane = pane(400.0, 200.0, vec2(4000.0, 2000.0));
        let pointer = pos2(200.0, 100.0);
        let place = |view: PaneView| {
            let rect = view.picture_rect(&pane);
            ((pointer - rect.min) / rect.size()).to_pos2()
        };
        let view = PaneView::default().zoomed_at(&pane, pointer, 2.0);
        assert_near(place(view), place(PaneView::default()));
        assert_near(place(view.zoomed_at(&pane, pointer, 3.0)), place(view));
    }

    #[test]
    fn panning_stops_at_the_edge_of_the_picture() {
        let pane = pane(400.0, 200.0, vec2(4000.0, 2000.0));
        let view = PaneView::default().zoomed(&pane, 2.0);
        assert!(view.overflows(&pane));
        let moved = view.panned(&pane, vec2(30.0, 0.0)).picture_rect(&pane);
        assert_near(moved.min, view.picture_rect(&pane).min + vec2(30.0, 0.0));
        let far = view.panned(&pane, vec2(9999.0, 9999.0));
        assert_near(far.picture_rect(&pane).min, pane.rect.min);
        // One that fits doesn't move at all.
        let fitted = PaneView::default().panned(&pane, vec2(50.0, 50.0));
        assert_near(fitted.picture_rect(&pane).min, pane.rect.min);
    }

    #[test]
    fn one_view_frames_the_same_part_of_pictures_of_different_sizes() {
        let large = pane(400.0, 200.0, vec2(4000.0, 2000.0));
        let small = pane(400.0, 200.0, vec2(1000.0, 500.0));
        let view = PaneView::default().zoomed_at(&large, pos2(120.0, 60.0), 3.0);
        assert_eq!(view.picture_rect(&large), view.picture_rect(&small));
    }

    #[test]
    fn zoom_has_limits_even_for_a_tiny_picture() {
        let tiny = pane(400.0, 200.0, vec2(2.0, 1.0));
        assert_eq!(PaneView::default().zoomed(&tiny, 10.0).zoom, 1.0);
        assert_eq!(PaneView::default().zoomed(&tiny, 0.1).zoom, MIN_ZOOM);
        let large = pane(400.0, 200.0, vec2(4000.0, 2000.0));
        let actual = PaneView::actual_size(&large);
        assert_eq!(actual.picture_rect(&large).size(), large.picture);
    }
}

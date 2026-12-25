//! The window: state, the update loop and the glue between the modules below.
//! Edits stay in memory per file until the user saves (overwrite in place) or
//! saves a copy (`name-edit.ext`).

use crate::instance::Instance;
use crate::media::{self, MediaKeys};
use crate::update::{self, Updater};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Id, Key, Mesh, Pos2, Rect,
    Sense, Shape, Stroke, TextureHandle, TextureOptions, Vec2, pos2, vec2,
};
use ommata_core::annotate::Layer;
use ommata_core::bitmap::Bitmap;
use ommata_core::crop::{ASPECTS, CropTool};
use ommata_core::library::{self, Kind};
use ommata_core::picture::{self, Decoded, Edit};
use ommata_core::readahead;
use ommata_core::sidecar::{self, Meta};
use ommata_core::trim::{self, Progress};
use ommata_player::subtitle;
use ommata_player::video::{self, PictureArea, Player};
use ommata_player::waveform::Waveform;
use ommata_render::gpu::Gpu;
use ommata_render::screen::{self, VideoView, turned_image};
use ommata_ui::color::color_button;
use ommata_ui::crop_ui::{self, CropChoice, EditAction, EditTips};
use ommata_ui::eyedropper;
use ommata_ui::fonts;
use ommata_ui::keys::{self, Action, Chord, Keymap};
use ommata_ui::markup::{self, Markup};
use ommata_ui::settings::{Settings, SlideshowOrder, SlideshowTransition};
use ommata_ui::tags::{self, Filter};
use ommata_ui::theme::{Theme, lerp};
use ommata_ui::widgets::{
    ICON_SIZE, Icon, filled_button, focus_ring, hand, icon, icon_button, icon_toggle, label_button,
    paint_icon,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

mod bars;
mod canvas;
mod chrome;
mod compare;
mod compare_view;
mod dialogs;
mod edits;
mod files;
mod folder;
mod input;
mod keys_ui;
mod listing;
mod settings_ui;
mod slideshow;
mod timeline;

use self::canvas::edited_image;
use self::chrome::*;
use self::compare::{Compare, CompareOffer};
use self::folder::Folder;
use self::keys_ui::*;
use self::settings_ui::*;
use self::slideshow::Slideshow;
use self::timeline::*;
/// Idle time after which the bars fade out and the cursor hides.
const CHROME_SECS: f64 = 3.0;

type LoadResult = (PathBuf, Result<Decoded, String>);

/// Background image decoding. Created before the window so the first image
/// decodes while the GPU device is still starting up.
pub struct Loader {
    sender: Sender<LoadResult>,
    receiver: Receiver<LoadResult>,
    ctx: Arc<OnceLock<egui::Context>>,
    max_side: Arc<AtomicU32>,
}

impl Loader {
    /// A loader with no window yet; `App::new` connects it to the context.
    pub fn new() -> Self {
        let (sender, receiver) = channel();
        Self {
            sender,
            receiver,
            ctx: Default::default(),
            max_side: Arc::new(AtomicU32::new(8192)),
        }
    }

    fn spawn(&self, path: PathBuf) {
        let sender = self.sender.clone();
        let (ctx, max_side) = (self.ctx.clone(), self.max_side.clone());
        std::thread::spawn(move || {
            let result = picture::decode(&path, max_side.load(Relaxed));
            // The receiver lives as long as the app; a closed one means exit.
            let _ = sender.send((path, result));
            if let Some(ctx) = ctx.get() {
                ctx.request_repaint();
            }
        });
    }
}

/// The file list the app opens with, and which file to show first.
pub struct Start {
    files: Vec<PathBuf>,
    index: usize,
    /// The file to compare it with.
    compare: Option<PathBuf>,
}

impl Start {
    /// Open the first file compared with `path`.
    pub fn compared_with(self, path: PathBuf) -> Self {
        Self {
            compare: Some(path),
            ..self
        }
    }
}

/// What the file picked in the Open dialog is for.
#[derive(Clone, Copy, PartialEq)]
enum OpenFor {
    Viewing,
    /// To compare the open file with.
    Compare,
}

/// Turn a CLI path (file or folder) into a file list and start decoding.
pub fn resolve_start(path: &Path, loader: &Loader) -> Start {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let (files, index) = if path.is_dir() {
        (library::siblings(&path.join("x")), 0)
    } else {
        let files = library::siblings(&path);
        match files.iter().position(|file| *file == path) {
            Some(index) => (files, index),
            None => (vec![path], 0),
        }
    };
    if let Some(first) = files
        .get(index)
        .filter(|file| library::kind(file) == Some(Kind::Image))
    {
        loader.spawn(first.clone());
    }
    Start {
        files,
        index,
        compare: None,
    }
}

/// A picture the canvas drew, kept to draw again while the next file has
/// nothing to show yet.
struct Drawn {
    path: PathBuf,
    shape: Shape,
    /// Keeps a photo's texture alive.
    _image: Option<TextureHandle>,
    /// Keeps a video's frame alive, paused.
    player: Option<Player>,
}

enum Slot {
    Loading,
    Ready {
        texture: TextureHandle,
        size: [usize; 2],
    },
    Failed(String),
}

#[derive(Clone, Copy, PartialEq)]
struct Trim {
    start: f64,
    end: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Handle {
    Start,
    End,
    Seek,
}

/// Zoom out stops a little past fitting the window; zoom in at 50x.
fn clamp_zoom(zoom: f32, fit_scale: f32) -> f32 {
    zoom.clamp(fit_scale * 0.85, 50.0)
}

/// Padding inside the file name box, shown or edited.
const NAME_MARGIN: Vec2 = vec2(6.0, 4.0);

/// What can be open over a file, one at a time (see `App::enter`).
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// The edit bar and its tools: crop and annotate.
    Edit,
    /// The tag bar.
    Tags,
    Slideshow,
    /// Two files side by side, with a tag menu for each.
    Compare,
}

/// Typing a time to jump to, in place of the bottom bar's time.
struct TimeEntry {
    text: String,
    /// Focus the field and select the time in it.
    fresh: bool,
}

impl TimeEntry {
    /// The field as it opens, holding `time`.
    fn at(time: f64) -> Self {
        Self {
            text: fmt_time(time),
            fresh: true,
        }
    }
}

/// Renaming the current file in the top bar.
struct Rename {
    name: String,
    /// Focus the field and select the name without its extension.
    fresh: bool,
}

/// A window over everything, the same from the start screen and a file.
#[derive(Clone, Copy, PartialEq)]
enum Page {
    Settings(SettingsTab),
    Help(HelpTab),
    /// Edit tags: remove the current file's tags, or pick the folder's.
    Tags,
    /// Which files browsing stops on.
    Filter,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum SettingsTab {
    General,
    Tags,
    Video,
    Slideshow,
    Keybinds,
}

/// A key of the Keybinds list waiting for its new key.
#[derive(Clone, Copy, PartialEq)]
struct Rebind {
    action: Action,
    /// Which of the action's keys to replace; `None` adds one.
    slot: Option<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum HelpTab {
    /// The keys, quick tags included, to look up; they change in Settings.
    Keys,
    Version,
    Report,
}

#[derive(Clone, Copy, PartialEq)]
enum SaveMode {
    Overwrite,
    Copy,
}

struct Job {
    src: PathBuf,
    mode: SaveMode,
    progress: Arc<Progress>,
    /// Saved path, plus a note for the user if something needs their attention.
    handle: JoinHandle<Result<(PathBuf, Option<String>), String>>,
}

/// The edit buttons' hover texts, owned until the buttons are drawn.
struct OwnedEditTips {
    rotate_left: String,
    rotate_right: String,
    flip: String,
    crop: String,
}

impl OwnedEditTips {
    fn as_ref(&self) -> EditTips<'_> {
        EditTips {
            rotate_left: &self.rotate_left,
            rotate_right: &self.rotate_right,
            flip: &self.flip,
            crop: &self.crop,
        }
    }
}

/// The ommata window.
pub struct App {
    theme: Theme,
    loader: Loader,
    /// The folder being browsed: its files, the position in them, and the
    /// tags, rating and label of each.
    folder: Folder,
    images: HashMap<PathBuf, Slot>,
    player: Option<(PathBuf, Player)>,
    /// Textures of the player's frames and hover thumbnails.
    view: VideoView,
    /// What the canvas last drew for the current file.
    drawn: Option<Drawn>,
    /// When the shown file last changed, and when its loading starts if that
    /// waits for quick skipping to stop.
    last_go: Option<Instant>,
    loads_due: Option<Instant>,
    /// Bottom of the top bar when it was last drawn (none without a file),
    /// and the tag bar's height: pages open below both, whether or not the
    /// tag bar shows.
    top_bar_bottom: Option<f32>,
    /// Top of the bottom bar while it shows, for keeping subtitles above it.
    bottom_bar_top: Option<f32>,
    tag_bar_height: f32,
    /// What Help's key search holds.
    help_search: String,
    /// Tags copied with Ctrl+C, to paste onto other files.
    copied_tags: Option<std::collections::BTreeSet<String>>,
    /// What was drawn for the file just left: it stays on screen until the
    /// new file has a picture, instead of a blank screen.
    held: Option<Drawn>,
    /// Frame one of the current video and the ones either side of it, shown
    /// the moment one opens; `None` while decoding or when it has none.
    posters: HashMap<PathBuf, Option<egui::TextureHandle>>,
    poster_sender: Sender<(PathBuf, Option<Bitmap>)>,
    poster_receiver: Receiver<(PathBuf, Option<Bitmap>)>,
    edits: HashMap<PathBuf, Edit>,
    /// The annotations drawn on each photo, not yet saved.
    layers: HashMap<PathBuf, Layer>,
    markup: Markup,
    slideshow: Slideshow,
    /// The comparison of the open file with another, while it is on screen.
    compare: Option<Compare>,
    /// The offer to compare a file just opened with the one before it.
    compare_offer: Option<CompareOffer>,
    /// Files arrive here from ommatas started while this one runs.
    instance: Option<Instance>,
    /// The Open dialog while it is up: it runs on its own thread so the window
    /// keeps answering the compositor (a blocked one shows "not responding").
    open_choice: Option<(Receiver<Option<PathBuf>>, OpenFor)>,
    trims: HashMap<PathBuf, Trim>,
    trim_mode: bool,
    snap_sender: Sender<(PathBuf, f64)>,
    snap_receiver: Receiver<(PathBuf, f64)>,
    drag: Option<Handle>,
    zoom: Option<f32>,
    pan: Vec2,
    /// The scale that fits the current image in the window, from the last frame.
    fit_scale: f32,
    /// The size the video was last decoded for, in pixels.
    video_target: Option<(u32, u32)>,
    /// When a paused video's size changed, to decode its frame again.
    resized_at: Option<Instant>,
    /// The picture is drawn with its own pixels, unsmoothed, for the eyedropper.
    sharp: bool,
    /// The eyedropper paused a playing video.
    eyedrop_resumes: bool,
    crop: Option<CropTool>,
    job: Option<Job>,
    toast: Option<(String, f64)>,
    chrome_until: f64,
    confirm_quit: bool,
    /// The trash confirmation is open, with its "don't ask again" box.
    confirm_trash: Option<bool>,
    /// Trash without asking until ommata closes, for clearing out a folder.
    trash_without_asking: bool,
    /// Subtitles chosen with `Alt+S`: off, or on in a language (or the first
    /// track when it has none), carried to the next video.
    subtitle_choice: Option<Option<String>>,
    /// The video the choice was last applied to, once its tracks were known.
    subtitles_for: Option<PathBuf>,
    /// Textures of the picture subtitles on screen, by cue and part.
    subtitle_textures: HashMap<(u64, usize), TextureHandle>,
    /// The current file couldn't go to the trash (a network share has none):
    /// asking whether to delete it for good, with the trash's error.
    confirm_delete: Option<String>,
    /// A file to save over that has no trash to keep its original in.
    confirm_overwrite: Option<PathBuf>,
    /// Help or Settings, open over everything.
    page: Option<Page>,
    /// The Keybinds list is waiting for a key.
    rebinding: Option<Rebind>,
    /// The new name being typed for the current file.
    rename: Option<Rename>,
    time_entry: Option<TimeEntry>,
    meta_sender: Sender<Vec<(PathBuf, Meta)>>,
    meta_receiver: Receiver<Vec<(PathBuf, Meta)>>,
    /// Every tag used before, in any folder (see `tags::load_list`).
    tag_list: std::collections::BTreeSet<String>,
    /// The new tag being typed in the tag bar or Edit tags.
    tag_input: String,
    /// The tag being typed for the tag list in Settings.
    list_input: String,
    /// Whether Ommata opens photos and videos by default; checked when
    /// Settings shows it.
    is_default: Option<bool>,
    /// The tag bar under the top bar is shown.
    tag_bar: bool,
    /// The edit bar under the top bar is open, with a photo's tools.
    edit_bar: bool,
    /// The edit bar's height when last drawn: the tag bar sits below it.
    edit_bar_height: f32,
    /// The size of the edit bar's rows when last drawn, which places them.
    edit_rows: bars::EditRows,
    /// Put the cursor in the tag bar's field on the next frame.
    focus_tag_input: bool,
    /// The top bar is too wide for the window, so its controls take a
    /// second row.
    top_bar_wrap: bool,
    /// Natural widths of the top bar's name and controls, last frame.
    top_bar_widths: (f32, f32),
    /// Width of the save buttons last frame, and whether they fit beside the
    /// top bar (else they go in it).
    save_width: f32,
    save_beside: bool,
    quitting: bool,
    settings: Settings,
    /// Set while the playhead is dragged: whether to resume playing after.
    resume_after_drag: Option<bool>,
    wave: Option<(PathBuf, Arc<Waveform>)>,
    /// Seek-bar columns, cached by (columns, smoothing, levels decoded so far).
    wave_cache: Option<((usize, u32, usize), Vec<f32>)>,
    /// When a waveform loaded from the cache started sweeping in from the
    /// left; one being scanned shows as it grows instead.
    wave_reveal: Option<Instant>,
    /// The font egui's subtitle family holds.
    subtitle_font: SubtitleFont,
    /// The search in Settings' subtitle font list.
    font_search: String,
    /// Zero-copy video on the window's Vulkan device, when available.
    gpu: Option<Gpu>,
    updater: Updater,
    /// Media keys over MPRIS, registered when the first video opens.
    media: Option<MediaKeys>,
    /// Registering media keys was tried (it fails without a session bus).
    media_tried: bool,
    /// The update card was closed with Later.
    update_card_closed: bool,
    /// The GPU, as Vulkan names it, for problem reports.
    renderer: String,
    /// How video decodes, and why not on the GPU, for problem reports.
    video_decoding: String,
}

impl App {
    /// Set up the window and open `start`, if given.
    pub fn new(creation: &eframe::CreationContext, loader: Loader, start: Option<Start>) -> Self {
        let ctx = &creation.egui_ctx;
        // Set only here, once per loader.
        let _ = loader.ctx.set(ctx.clone());
        // egui reports the GPU's texture limit only from the first frame on
        // (2048 until then), so ask the device directly.
        if let Some(state) = &creation.wgpu_render_state {
            let side = state.device.limits().max_texture_dimension_2d;
            loader.max_side.store(side.max(2048), Relaxed);
        }
        ctx.all_styles_mut(|style| {
            style.spacing.button_padding = vec2(10.0, 6.0);
            style.spacing.item_spacing = vec2(6.0, 6.0);
            style.spacing.interact_size.y = 28.0;
            style.interaction.selectable_labels = false;
        });
        // Ctrl with + - 0 would scale the whole interface; Ctrl+0 to 5 rate.
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
        let renderer = creation
            .wgpu_render_state
            .as_ref()
            .map_or("no Vulkan".into(), |state| {
                let info = state.adapter.get_info();
                format!("{} ({})", info.name, info.driver_info)
            });
        let mut video_decoding = "CPU (no Vulkan)".to_string();
        let gpu = creation.wgpu_render_state.as_ref().and_then(|state| {
            Gpu::new(
                state.device.clone(),
                state.queue.clone(),
                Some(state.renderer.clone()),
            )
            .inspect(|_| video_decoding = "GPU (VA-API)".into())
            .inspect_err(|error| {
                eprintln!("ommata: video decodes on the CPU: {error}");
                video_decoding = format!("CPU ({error})");
            })
            .ok()
        });
        let (snap_sender, snap_receiver) = channel();
        let (poster_sender, poster_receiver) = channel();
        let (meta_sender, meta_receiver) = channel();
        let settings = Settings::load();
        let check_updates = settings.check_updates;
        let mut app = Self {
            theme: Theme::new(ctx),
            loader,
            folder: Folder::default(),
            images: HashMap::new(),
            player: None,
            view: VideoView::default(),
            drawn: None,
            last_go: None,
            loads_due: None,
            copied_tags: None,
            top_bar_bottom: None,
            bottom_bar_top: None,
            tag_bar_height: 46.0,
            help_search: String::new(),
            held: None,
            posters: HashMap::new(),
            poster_sender,
            poster_receiver,
            edits: HashMap::new(),
            layers: HashMap::new(),
            markup: Markup::default(),
            slideshow: Slideshow::default(),
            compare: None,
            compare_offer: None,
            instance: None,
            open_choice: None,
            trims: HashMap::new(),
            trim_mode: false,
            snap_sender,
            snap_receiver,
            drag: None,
            zoom: None,
            pan: Vec2::ZERO,
            fit_scale: 1.0,
            video_target: None,
            resized_at: None,
            sharp: false,
            eyedrop_resumes: false,
            crop: None,
            job: None,
            toast: None,
            chrome_until: CHROME_SECS,
            confirm_quit: false,
            confirm_trash: None,
            trash_without_asking: false,
            confirm_delete: None,
            confirm_overwrite: None,
            subtitle_choice: None,
            subtitles_for: None,
            subtitle_textures: HashMap::new(),
            page: None,
            rebinding: None,
            rename: None,
            time_entry: None,
            meta_sender,
            meta_receiver,
            tag_list: tags::load_list(),
            tag_input: String::new(),
            list_input: String::new(),
            is_default: None,
            tag_bar: false,
            edit_bar: false,
            edit_bar_height: 42.0,
            edit_rows: Default::default(),
            focus_tag_input: false,
            top_bar_wrap: false,
            top_bar_widths: (0.0, 0.0),
            save_width: 0.0,
            save_beside: true,
            quitting: false,
            settings,
            resume_after_drag: None,
            wave: None,
            wave_cache: None,
            wave_reveal: None,
            subtitle_font: SubtitleFont::default(),
            font_search: String::new(),
            gpu,
            updater: Updater::new(ctx, check_updates),
            update_card_closed: false,
            media: None,
            media_tried: false,
            renderer,
            video_decoding,
        };
        if let Some(mut start) = start {
            let compare = start.compare.take();
            app.open_start(ctx, start);
            if let Some(path) = compare {
                app.start_compare(ctx, &path);
            }
        }
        app
    }

    fn is_dirty(&self, path: &Path) -> bool {
        self.edits.get(path).is_some_and(|edit| !edit.is_identity())
            || self.layers.get(path).is_some_and(Layer::has_marks)
            || self
                .trims
                .get(path)
                .is_some_and(|trim| self.trim_is_change(trim))
    }

    fn trim_is_change(&self, trim: &Trim) -> bool {
        let duration = self
            .player
            .as_ref()
            .map_or(f64::INFINITY, |(_, player)| player.duration());
        trim.start > 0.01 || trim.end < duration - 0.01
    }

    fn any_dirty(&self) -> bool {
        self.edits.values().any(|edit| !edit.is_identity())
            || self.layers.values().any(Layer::has_marks)
            || !self.trims.is_empty()
    }

    fn notify(&mut self, ctx: &egui::Context, message: impl Into<String>) {
        self.toast = Some((message.into(), ctx.input(|input| input.time) + 2.5));
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let mut scanned = false;
        while let Ok(read) = self.meta_receiver.try_recv() {
            for (path, meta) in read {
                if !self.folder.meta_written.contains(&path) {
                    self.folder.meta.insert(path, meta);
                }
            }
            scanned = true;
        }
        if scanned && self.folder.filter.is_active() {
            self.apply_filter(ctx, None);
        }
        while let Ok((path, image)) = self.poster_receiver.try_recv() {
            if let Some(slot) = self.posters.get_mut(&path) {
                *slot = image.map(|image| {
                    let image = screen::color_image(image);
                    ctx.load_texture("poster", image, egui::TextureOptions::LINEAR)
                });
            }
        }
        while let Ok((path, result)) = self.loader.receiver.try_recv() {
            if !self.images.contains_key(&path) {
                continue;
            }
            let slot = match result {
                Ok(decoded) => Slot::Ready {
                    texture: ctx.load_texture(
                        path.to_string_lossy(),
                        screen::color_image(decoded.image),
                        TextureOptions::LINEAR,
                    ),
                    size: decoded.size,
                },
                Err(error) => Slot::Failed(error),
            };
            self.images.insert(path, slot);
        }
        while let Ok((path, cut)) = self.snap_receiver.try_recv() {
            if let Some(trim) = self.trims.get_mut(&path) {
                let moved = (cut.min(trim.end) - trim.start).abs() > 1e-4;
                trim.start = cut.min(trim.end);
                // Show the frame the trimmed video will actually start on,
                // if that isn't the one on screen already.
                if let Some((open, player)) = &mut self.player
                    && *open == path
                    && player.paused
                    && moved
                {
                    player.seek(trim.start, true);
                }
            }
        }
        let finished = self
            .job
            .as_ref()
            .is_some_and(|job| job.handle.is_finished());
        if let Some(job) = self.job.take_if(|_| finished) {
            match job
                .handle
                .join()
                .unwrap_or_else(|_| Err("save crashed".into()))
            {
                Ok((out, note)) => {
                    // A RAW saved over as name.dng: its tags move to the DNG.
                    if job.mode == SaveMode::Overwrite && out != job.src {
                        if let Err(error) = sidecar::follow_rename(&job.src, &out) {
                            eprintln!("ommata: tags of {}: {error}", job.src.display());
                        }
                        if let Some(meta) = self.folder.meta.remove(&job.src) {
                            self.folder.meta.insert(out.clone(), meta);
                        }
                    }
                    self.edits.remove(&job.src);
                    self.layers.remove(&job.src);
                    self.trims.remove(&job.src);
                    self.images.remove(&job.src);
                    if self
                        .player
                        .as_ref()
                        .is_some_and(|(open, _)| *open == job.src)
                    {
                        self.player = None;
                    }
                    let name = out
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    let message = match (job.mode, note) {
                        (_, Some(note)) => note,
                        (SaveMode::Overwrite, None) => format!("Saved {name}"),
                        (SaveMode::Copy, None) => format!("Saved copy {name}"),
                    };
                    self.notify(ctx, message);
                    self.reload_listing(ctx, &out);
                }
                Err(error) => {
                    self.notify(ctx, format!("Save failed: {error}"));
                    // Saving over closed the video; show it again.
                    self.start_loads(ctx);
                }
            }
        } else if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

enum BarAction {
    TogglePlay,
    Seek(f64, bool),
    /// Playhead drag in progress: show the exact frame under the pointer.
    Scrub(f64),
    /// Set a trim point (`start` or end). `done` moves the start to the real
    /// cut point; before that (mid-drag) it only scrubs.
    Trim {
        start: bool,
        time: f64,
        done: bool,
    },
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.theme.poll(&ctx);
        self.poll(&ctx);
        if let Some(gpu) = &self.gpu {
            gpu.collect_garbage();
        }
        self.subtitle_font
            .update(&ctx, &self.settings.subtitle_font);

        self.finish_compare(&ctx);
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            self.open_files(&ctx, &dropped);
        }
        self.take_handed_files(&ctx);
        self.keys(&ctx);

        // Video clock and trim-range preview.
        let trim = self
            .current()
            .and_then(|path| self.trims.get(path).copied())
            .filter(|_| self.trim_mode);
        let mut next = None;
        if let Some((_, player)) = &mut self.player {
            // Playback shows no frame past the out point.
            player.stop = trim.map(|trim| trim.end);
            next = player.update(&mut self.view.screen(&ctx, self.gpu.as_mut()));
            if let Some(trim) = trim
                && !player.paused
                && player.position >= trim.end
            {
                player.set_paused(true);
                player.seek(trim.end, true);
            }
            if !player.paused && player.at_end() {
                player.set_paused(true);
            }
        }

        next = next.or(self.update_compare(&ctx));

        // A video just opened: its tracks are known, so turn on the
        // subtitles chosen for the one before.
        if let Some((path, player)) = &self.player
            && player.info.is_some()
            && self.subtitles_for.as_ref() != Some(path)
        {
            self.subtitles_for = Some(path.clone());
            self.apply_subtitle_choice();
        }
        self.media_keys(&ctx);
        self.drive_slideshow(&ctx);
        self.take_open_choice(&ctx);
        if let Some(due) = self.loads_due {
            let now = Instant::now();
            if now >= due {
                self.start_loads(&ctx);
            } else {
                ctx.request_repaint_after(due - now);
            }
        }

        // Auto-hiding chrome: after CHROME_SECS without input the bars fade
        // out and the cursor hides, in every mode; any input brings them back.
        // They stay while the pointer rests on a bar or a dialog is open.
        let now = ctx.input(|input| input.time);
        let active = ctx.input(|input| {
            input.pointer.is_moving() || !input.events.is_empty() || input.pointer.any_down()
        });
        if active {
            self.chrome_until = now + CHROME_SECS;
        }
        // The compare button can't flash in a slideshow, which has no bars.
        let pinned = (self.compare_offered(&ctx) && !self.slideshow.on)
            || self.confirm_quit
            || self.confirm_trash.is_some()
            || self.confirm_delete.is_some()
            || self.confirm_overwrite.is_some()
            || egui::Popup::is_any_open(&ctx)
            || eyedropper::picking(&ctx)
            || self.page.is_some()
            || self.rename.is_some()
            || self.time_entry.is_some()
            || text_field_focused(&ctx)
            || ctx.is_pointer_over_egui();
        let awake = pinned || now < self.chrome_until;
        // A slideshow has no bars at all.
        let visible = awake && !self.slideshow.on;
        if !awake {
            ctx.set_cursor_icon(CursorIcon::None);
        } else if !pinned {
            let left = (self.chrome_until - now).max(0.0);
            ctx.request_repaint_after(Duration::from_secs_f64(left));
        }
        let opacity = ctx.animate_bool_with_time(Id::unique("chrome"), visible, 0.15);
        // Around a video, the background fades to black with the bars, so
        // only the picture is left (a widescreen film's bars disappear).
        let playing = self
            .current()
            .is_some_and(|path| library::kind(path) == Some(Kind::Video));
        let lit = ctx.animate_bool_with_time(Id::unique("lit borders"), visible || !playing, 0.6);
        let background = lerp(Color32::BLACK, self.theme.palette.bg, lit);
        let show = ctx.animate_bool_with_time(Id::unique("show"), self.slideshow.on, 0.6);
        let [red, green, blue] = self.settings.slideshow_background;
        let background = lerp(background, Color32::from_rgb(red, green, blue), show);
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, background);
        if self.compare.is_some() {
            self.compare_canvas(ui, rect);
        } else {
            self.show_canvas(ui, rect);
            self.step_arrows(ui, rect);
        }

        self.bottom_bar_top = None;
        if self.compare.is_some() {
            if opacity > 0.0 {
                self.compare_bars(&ctx, opacity);
            }
        } else if opacity > 0.0 {
            let top = self.top_bar(&ctx, opacity);
            self.top_bar_bottom = top;
            if let Some(bottom) = top {
                self.edit_bar(&ctx, bottom, opacity);
                if self.tag_bar {
                    self.tag_bar(&ctx, bottom, opacity);
                }
            }
            self.bottom_bar(&ctx, opacity);
        }
        self.slideshow_exit(&ctx);
        self.update_card(&ctx);
        self.toast(&ctx);
        self.quit_dialog(&ctx);
        self.trash_dialog(&ctx);
        self.overwrite_dialog(&ctx);
        self.delete_dialog(&ctx);
        // The eyedropper picks from what Settings would cover and dim.
        if !eyedropper::picking(&ctx) {
            self.page(&ctx);
        }
        self.eyedrop(&ctx, frame);

        if let Some(wait) = next {
            ctx.request_repaint_after(wait);
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.theme.palette.bg.to_normalized_gamma_f32()
    }
}

/// Whether a text field has the cursor. A clicked button keeps keyboard
/// focus too (egui lets Space press it again), which must not stop the keys.
fn text_field_focused(ctx: &egui::Context) -> bool {
    ctx.memory(|memory| memory.focused())
        .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
}

/// Files shown less than this apart count as skipping past: only the one the
/// skipping stops on is loaded.
const SKIP_SETTLE: Duration = Duration::from_millis(150);

/// Where the pointer shows a previous or next arrow, at each side edge.
const NAV_ZONE: Vec2 = vec2(80.0, 160.0);

#[cfg(test)]
mod save_tests {
    use super::files::*;
    use super::*;

    #[test]
    fn fuzzy_key_search() {
        assert!(fuzzy_score("", "Mute").is_some());
        assert!(fuzzy_score("rlab", "Red label").is_some());
        assert!(fuzzy_score("label red", "Red label").is_some());
        assert!(fuzzy_score("zz", "Red label").is_none());
        // Whole words and word starts beat scattered letters.
        assert!(fuzzy_score("mute", "Mute") > fuzzy_score("mute", "Move to trash, Alt+e"));
        assert!(
            fuzzy_score("ctrl+f", "Fullscreen Ctrl+F")
                > fuzzy_score("ctrl+f", "Filter Ctrl+Shift+F")
        );
        assert!(
            fuzzy_score("ctrl f", "Fullscreen Ctrl+F, F11 View")
                > fuzzy_score("ctrl f", "Open a file Ctrl+O Browse")
        );
    }

    #[test]
    fn trash_moves_on_in_the_last_direction() {
        // Five files, the third trashed: four remain.
        assert_eq!(after_removal(2, 4, 1), 2);
        assert_eq!(after_removal(2, 4, -1), 1);
        // Wrapping round at either end, as stepping does.
        assert_eq!(after_removal(4, 4, 1), 0);
        assert_eq!(after_removal(0, 4, -1), 3);
        assert_eq!(after_removal(0, 0, 1), 0);
    }

    /// A fresh folder for one test, inside a fake data home so the trash
    /// used is a test one, on the same disk as the files.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ommata-save-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("files")).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn failed_write_leaves_the_original_alone() {
        let dir = folder("fail");
        let clip = dir.join("files/clip.mp4");
        std::fs::write(&clip, b"original").unwrap();
        let result = replace_trashing_original(&clip, true, |temp| {
            std::fs::write(temp, b"half").unwrap();
            Err("encoder failed".into())
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&clip).unwrap(), b"original");
        assert_eq!(names(&dir.join("files")), ["clip.mp4"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_never_touches_the_original() {
        let dir = folder("copy");
        let clip = dir.join("files/clip.mp4");
        std::fs::write(&clip, b"original").unwrap();
        let copy = library::edit_copy_path(&clip, None);
        save_to(&clip, &copy, SaveMode::Copy, true, |temp| {
            std::fs::write(temp, b"trimmed").map_err(|error| error.to_string())
        })
        .unwrap();
        assert_eq!(std::fs::read(&clip).unwrap(), b"original");
        assert_eq!(std::fs::read(&copy).unwrap(), b"trimmed");
        assert_eq!(names(&dir.join("files")), ["clip-edit.mp4", "clip.mp4"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Overwriting puts the new file in place and the untouched original in
    /// the trash, without replacing a file already called `clip-original`.
    #[test]
    fn overwrite_keeps_the_original_in_the_trash() {
        let dir = folder("overwrite");
        // SAFETY: only this test uses the trash, which reads XDG_DATA_HOME.
        unsafe { std::env::set_var("XDG_DATA_HOME", &dir) };
        let clip = dir.join("files/clip.mp4");
        let other = dir.join("files/clip-original.mp4");
        std::fs::write(&clip, b"original").unwrap();
        std::fs::write(&other, b"someone else's").unwrap();
        let note = replace_trashing_original(&clip, true, |temp| {
            assert_eq!(std::fs::read(&clip).unwrap(), b"original");
            std::fs::write(temp, b"trimmed").map_err(|error| error.to_string())
        })
        .unwrap()
        .unwrap();
        assert!(note.contains("clip-original-2.mp4"), "{note}");
        assert_eq!(std::fs::read(&clip).unwrap(), b"trimmed");
        assert_eq!(std::fs::read(&other).unwrap(), b"someone else's");
        assert_eq!(names(&dir.join("files")), ["clip-original.mp4", "clip.mp4"]);
        let trashed = dir.join("Trash/files/clip-original-2.mp4");
        assert_eq!(std::fs::read(&trashed).unwrap(), b"original");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_without_a_trash_deletes_the_original() {
        let dir = folder("overwrite-no-trash");
        let clip = dir.join("files/clip.mp4");
        std::fs::write(&clip, b"original").unwrap();
        let note = replace_trashing_original(&clip, false, |temp| {
            std::fs::write(temp, b"trimmed").map_err(|error| error.to_string())
        })
        .unwrap();
        assert_eq!(note, None);
        assert_eq!(std::fs::read(&clip).unwrap(), b"trimmed");
        assert_eq!(names(&dir.join("files")), ["clip.mp4"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Save a trim over a copy of a clip on a network share, as Ctrl+S does
    /// there: OMMATA_TEST_SHARE_CLIP=/run/user/1000/gvfs/.../clip.mkv
    /// cargo test --release trim_over_a_share -- --ignored
    #[test]
    #[ignore]
    fn trim_over_a_share() {
        ffmpeg_next::init().unwrap();
        let source = PathBuf::from(std::env::var("OMMATA_TEST_SHARE_CLIP").unwrap());
        let name = source.file_name().unwrap().to_string_lossy();
        let clip = source.with_file_name(format!("ommata-test-{name}"));
        // fs::copy fails on GVFS (it sets permissions the share refuses).
        let mut reader = std::fs::File::open(&source).unwrap();
        std::io::copy(&mut reader, &mut std::fs::File::create(&clip).unwrap()).unwrap();
        assert!(!readahead::has_trash(&clip));
        let before = std::fs::metadata(&clip).unwrap().len();
        let progress = Arc::new(Progress::default());
        let result = save_to(&clip, &clip, SaveMode::Overwrite, false, |temp| {
            trim::export(&clip, temp, 1.0, 3.0, 0, progress)
        });
        let after = std::fs::metadata(&clip).map(|metadata| metadata.len());
        let siblings: Vec<String> = names(clip.parent().unwrap())
            .into_iter()
            .filter(|sibling| sibling.starts_with("ommata-test-"))
            .collect();
        let _ = std::fs::remove_file(&clip);
        assert_eq!(result, Ok(None));
        assert!(after.unwrap() < before);
        assert_eq!(siblings, [format!("ommata-test-{name}")]);
    }
}

#[cfg(test)]
#[path = "../../tools/screenshots.rs"]
mod screenshots;

#[cfg(test)]
#[path = "../../tools/smoke.rs"]
mod smoke;

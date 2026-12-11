//! Window, input, and the save flow. Edits stay in memory per file until the user
//! saves (overwrite in place) or saves a copy (`name-edit.ext`).

use crate::annotate::Layer;
use crate::fonts;
use crate::gpu::Gpu;
use crate::keys::{self, Action, Chord, Keymap};
use crate::library::{self, Kind};
use crate::markup::{self, Markup};
use crate::media::{self, MediaKeys};
use crate::picture::{self, Decoded, Edit};
use crate::readahead;
use crate::settings::Settings;
use crate::sidecar::{self, Meta};
use crate::subtitle;
use crate::tags::{self, Filter};
use crate::theme::{Theme, lerp};
use crate::trim::{self, Progress};
use crate::update::{self, Updater};
use crate::video::{self, Player};
use crate::waveform::Waveform;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Id, Key, Mesh, Pos2, Rect,
    Sense, Shape, Stroke, TextureHandle, TextureOptions, Vec2, pos2, vec2,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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
    Start { files, index }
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

#[derive(Clone, Copy, PartialEq)]
enum CropDrag {
    Move,
    Edge {
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
    },
    New(Pos2),
}

/// A press that hits no edge of the crop rect.
const NO_EDGE: CropDrag = CropDrag::Edge {
    left: false,
    right: false,
    top: false,
    bottom: false,
};

struct CropTool {
    rect: Rect,
    aspect: Option<f32>,
    /// Active drag: what it does, the rect when it began, and where it began
    /// (normalized).
    drag: Option<(CropDrag, Rect, Pos2)>,
}

/// Zoom out stops a little past fitting the window; zoom in at 50x.
fn clamp_zoom(zoom: f32, fit_scale: f32) -> f32 {
    zoom.clamp(fit_scale * 0.85, 50.0)
}

/// Padding inside the file name box, shown or edited.
const NAME_MARGIN: Vec2 = vec2(6.0, 4.0);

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

/// The ommata window.
pub struct App {
    theme: Theme,
    loader: Loader,
    files: Vec<PathBuf>,
    index: usize,
    /// Direction of the last step through the folder (1 or -1): trashing a
    /// file moves on the same way.
    last_step: isize,
    images: HashMap<PathBuf, Slot>,
    player: Option<(PathBuf, Player)>,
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
    poster_sender: Sender<(PathBuf, Option<egui::ColorImage>)>,
    poster_receiver: Receiver<(PathBuf, Option<egui::ColorImage>)>,
    edits: HashMap<PathBuf, Edit>,
    /// The annotations drawn on each photo, not yet saved.
    layers: HashMap<PathBuf, Layer>,
    markup: Markup,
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
    /// Every file in the folder; `files` is the part the filter lets through.
    listing: Vec<PathBuf>,
    /// Tags, rating and label per file, from the sidecars.
    meta: HashMap<PathBuf, Meta>,
    /// Files tagged this session: a folder scan still running must not
    /// overwrite them with what their sidecar said before.
    meta_written: std::collections::HashSet<PathBuf>,
    meta_sender: Sender<Vec<(PathBuf, Meta)>>,
    meta_receiver: Receiver<Vec<(PathBuf, Meta)>>,
    filter: Filter,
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
            files: Vec::new(),
            index: 0,
            last_step: 1,
            images: HashMap::new(),
            player: None,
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
            listing: Vec::new(),
            meta: HashMap::new(),
            meta_written: Default::default(),
            meta_sender,
            meta_receiver,
            filter: Filter::default(),
            tag_list: tags::load_list(),
            tag_input: String::new(),
            list_input: String::new(),
            is_default: None,
            tag_bar: false,
            edit_bar: false,
            edit_bar_height: 42.0,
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
        if let Some(start) = start {
            app.open_start(ctx, start);
        }
        app
    }

    /// Show the file list of `start`, whose first image is already decoding.
    fn open_start(&mut self, ctx: &egui::Context, start: Start) {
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
    fn set_listing(&mut self, ctx: &egui::Context, listing: Vec<PathBuf>, focus: Option<&Path>) {
        self.listing = listing;
        self.load_meta(ctx);
        self.apply_filter(ctx, focus.map(Path::to_path_buf));
    }

    /// Read the sidecars of every file in the listing on a background thread.
    fn load_meta(&mut self, ctx: &egui::Context) {
        let (files, sender, ctx) = (self.listing.clone(), self.meta_sender.clone(), ctx.clone());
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

    fn meta_of(&self, path: &Path) -> Meta {
        self.meta.get(path).cloned().unwrap_or_default()
    }

    /// Every tag in the folder's sidecars.
    fn folder_tags(&self) -> std::collections::BTreeSet<String> {
        self.listing
            .iter()
            .filter_map(|path| self.meta.get(path))
            .flat_map(|meta| meta.tags.iter().cloned())
            .collect()
    }

    /// How many files the filter lets through, of how many.
    fn filter_count(&self) -> (usize, usize) {
        let matching = self
            .listing
            .iter()
            .filter(|path| self.filter.matches(&self.meta_of(path)))
            .count();
        (matching, self.listing.len())
    }

    /// Narrow `files` to the listing's matches, staying on `keep` (or the
    /// current file): it stays in the list even when it no longer matches,
    /// so tagging a file never jumps away from it. With no match at all the
    /// whole folder stays browsable.
    fn apply_filter(&mut self, ctx: &egui::Context, keep: Option<PathBuf>) {
        let keep = keep.or_else(|| self.current().cloned());
        let (files, index) = tags::narrow(&self.listing, keep.as_deref(), &self.filter, |path| {
            self.meta_of(path)
        });
        let same = files.get(index) == self.current() && !self.files.is_empty();
        self.files = files;
        if same {
            self.index = index;
        } else {
            self.go(ctx, index);
        }
    }

    /// Add `tags` to the tag list, saving it when it grew.
    fn remember_tags(&mut self, tags: impl IntoIterator<Item = String>) {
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
    fn forget_tag(&mut self, ctx: &egui::Context, tag: &str) {
        if self.tag_list.remove(tag)
            && let Err(error) = tags::save_list(&self.tag_list)
        {
            self.notify(ctx, format!("Couldn't save the tag list: {error}"));
        }
    }

    /// The tags to suggest while typing one: the tag list, the folder's
    /// tags and the quick tags.
    fn known_tags(&self) -> std::collections::BTreeSet<String> {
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
    fn set_meta(&mut self, ctx: &egui::Context, path: &Path, meta: Meta) {
        match sidecar::write(path, &meta) {
            Ok(()) => {
                self.meta_written.insert(path.to_path_buf());
                self.meta.insert(path.to_path_buf(), meta);
            }
            Err(error) => self.notify(ctx, format!("Couldn't save tags: {error}")),
        }
    }

    /// Change the current file's tags with `change`.
    fn edit_meta(&mut self, ctx: &egui::Context, change: impl FnOnce(&mut Meta)) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        let mut meta = self.meta_of(&path);
        change(&mut meta);
        self.set_meta(ctx, &path, meta);
    }

    /// Add or remove quick tag `index` (keys 1 to 9 by default).
    fn toggle_quick_tag(&mut self, ctx: &egui::Context, index: usize) {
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
    fn copy_tags(&mut self, ctx: &egui::Context) {
        let Some(path) = self.current().cloned() else {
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
    fn paste_tags(&mut self, ctx: &egui::Context, replace: bool) {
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
    fn rate(&mut self, ctx: &egui::Context, rating: i8) {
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
    fn set_label(&mut self, ctx: &egui::Context, label: &str) {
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

    fn current(&self) -> Option<&PathBuf> {
        self.files.get(self.index)
    }

    fn current_kind(&self) -> Option<Kind> {
        self.current().and_then(|path| library::kind(path))
    }

    fn open_path(&mut self, ctx: &egui::Context, path: &Path) {
        let start = resolve_start(path, &self.loader);
        self.open_start(ctx, start);
    }

    /// Show file `index`: start or reuse decodes, preload neighbours, drop the rest.
    fn go(&mut self, ctx: &egui::Context, index: usize) {
        if self.files.is_empty() {
            self.player = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Title("Ommata".into()));
            return;
        }
        self.index = index.min(self.files.len() - 1);
        self.zoom = None;
        self.pan = Vec2::ZERO;
        self.crop = None;
        self.markup.cancel();
        self.drag = None;
        let path = self.files[self.index].clone();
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
    fn neighbourhood(&self) -> Vec<PathBuf> {
        let count = self.files.len();
        [count - 1, 0, 1]
            .iter()
            .map(|offset| self.files[(self.index + offset) % count].clone())
            .collect()
    }

    /// Start decoding the current file and preloading its neighbours: the
    /// photos, the first frames of the videos, and the player.
    fn start_loads(&mut self, ctx: &egui::Context) {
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
        if library::kind(&path).is_some_and(Kind::plays) && self.player.is_none() {
            let gpu = self.gpu.as_ref().filter(|gpu| !gpu.failed);
            self.player = Some((path.clone(), Player::open(path, ctx, gpu)));
        }
        self.sync_waveform(ctx);
    }

    /// Keep a waveform scan running for the current video while the setting is on.
    fn sync_waveform(&mut self, ctx: &egui::Context) {
        let want = self
            .player
            .as_ref()
            .filter(|_| self.settings.waveform)
            .map(|(path, _)| path.clone());
        if self.wave.as_ref().map(|(path, _)| path) != want.as_ref() {
            self.wave = want.map(|path| (path.clone(), Waveform::spawn(path, ctx.clone())));
            self.wave_cache = None;
            self.wave_reveal = None;
        }
    }

    fn wave_columns(&mut self, columns: usize, duration: f64) -> Option<&[f32]> {
        let (_, waveform) = self.wave.as_ref()?;
        // A waveform being scanned shows the parts scanned so far.
        if waveform.none.load(Relaxed) || waveform.len() == 0 {
            return None;
        }
        let smooth = self.settings.wave_smooth;
        let key = (columns, smooth.to_bits(), waveform.len());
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

    fn step(&mut self, ctx: &egui::Context, delta: isize) {
        self.last_step = delta.signum();
        // Tags may have changed since the filter last ran.
        if self.filter.is_active() {
            self.apply_filter(ctx, None);
        }
        if self.files.len() > 1 {
            let count = self.files.len() as isize;
            self.go(
                ctx,
                (self.index as isize + delta).rem_euclid(count) as usize,
            );
        }
    }

    fn reload_listing(&mut self, ctx: &egui::Context, focus: &Path) {
        self.set_listing(ctx, library::siblings(focus), Some(focus));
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

    // ---- background results -------------------------------------------------

    fn poll(&mut self, ctx: &egui::Context) {
        let mut scanned = false;
        while let Ok(read) = self.meta_receiver.try_recv() {
            for (path, meta) in read {
                if !self.meta_written.contains(&path) {
                    self.meta.insert(path, meta);
                }
            }
            scanned = true;
        }
        if scanned && self.filter.is_active() {
            self.apply_filter(ctx, None);
        }
        while let Ok((path, image)) = self.poster_receiver.try_recv() {
            if let Some(slot) = self.posters.get_mut(&path) {
                *slot = image
                    .map(|image| ctx.load_texture("poster", image, egui::TextureOptions::LINEAR));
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
                        decoded.image,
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
                        if let Some(meta) = self.meta.remove(&job.src) {
                            self.meta.insert(out.clone(), meta);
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

    // ---- saving -------------------------------------------------------------

    fn save(&mut self, ctx: &egui::Context, mode: SaveMode) {
        self.start_save(ctx, mode, false);
    }

    /// Save the current file's edits. Saving over a file whose drive has no
    /// trash (a network share) loses the original for good, so it waits for
    /// `confirmed`, asked in `overwrite_dialog`.
    fn start_save(&mut self, ctx: &egui::Context, mode: SaveMode, confirmed: bool) {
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

    fn revert(&mut self, ctx: &egui::Context) {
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

    fn start_rename(&mut self) {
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
    fn rename_field(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, size: Vec2) {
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
    fn rename_current(&mut self, ctx: &egui::Context, name: &str) {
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
        if let Some(meta) = self.meta.remove(&old) {
            self.meta.insert(new.clone(), meta);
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
    fn ask_trash(&mut self, ctx: &egui::Context) {
        if self.current().is_none() {
            return;
        }
        if self.trash_without_asking {
            self.trash_current(ctx);
        } else {
            self.confirm_trash = Some(false);
        }
    }

    fn trash_current(&mut self, ctx: &egui::Context) {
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
                self.go(ctx, self.index);
            }
        }
    }

    /// Delete the current file for good, with its tags: for a file that
    /// can't go to the trash.
    fn delete_current(&mut self, ctx: &egui::Context) {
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
                self.go(ctx, self.index);
            }
        }
    }

    /// Drop everything held for `path`, which is gone, and move on.
    fn forget_removed(&mut self, ctx: &egui::Context, path: &Path, message: String) {
        self.edits.remove(path);
        self.layers.remove(path);
        self.trims.remove(path);
        self.images.remove(path);
        self.meta.remove(path);
        self.listing.retain(|file| file != path);
        self.files.remove(self.index);
        self.notify(ctx, message);
        self.go(
            ctx,
            after_removal(self.index, self.files.len(), self.last_step),
        );
    }

    /// Close everything reading `path` (player, hover previews, waveform)
    /// and wait, up to 3 s, until the file is closed: a network share (SMB)
    /// refuses to rename or delete a file that is still open. Returns where
    /// a video was and whether it was paused, for `resume`.
    fn release_file(&mut self, path: &Path) -> Option<(f64, bool)> {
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
    fn resume(&mut self, resume: Option<(f64, bool)>) {
        if let (Some((position, paused)), Some((_, player))) = (resume, &mut self.player) {
            player.seek(position, true);
            player.set_paused(paused);
        }
    }

    fn open_dialog(&mut self, ctx: &egui::Context) {
        let start = self
            .current()
            .and_then(|path| path.parent().map(Path::to_path_buf));
        let mut dialog = rfd::FileDialog::new().set_title("Open");
        if let Some(dir) = start {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_path(ctx, &path);
        }
    }

    // ---- crop ---------------------------------------------------------------

    fn start_crop(&mut self) {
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
        self.crop = Some(CropTool {
            rect,
            aspect: None,
            drag: None,
        });
        self.zoom = None;
        self.pan = Vec2::ZERO;
    }

    /// Pixel size of what the crop rect is normalized to.
    fn crop_space_size(&self) -> Option<[usize; 2]> {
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

    fn set_crop_aspect(&mut self, aspect: Option<f32>) {
        let size = self.crop_space_size();
        let Some(tool) = &mut self.crop else { return };
        tool.aspect = aspect;
        if let (Some(aspect), Some(size)) = (aspect, size) {
            tool.rect = fit_aspect_centered(tool.rect, aspect, size);
        }
    }

    fn apply_crop(&mut self) {
        let (Some(tool), Some(path)) = (self.crop.take(), self.current().cloned()) else {
            return;
        };
        let full = tool.rect.width() > 0.999 && tool.rect.height() > 0.999;
        self.edits.entry(path).or_default().crop = (!full).then_some(tool.rect);
    }

    /// The current file's edit: a photo's, or a video's (which only turns).
    fn edit_mut(&mut self) -> Option<&mut Edit> {
        let path = self.current().cloned()?;
        matches!(library::kind(&path), Some(Kind::Image | Kind::Video))
            .then(|| self.edits.entry(path).or_default())
    }

    /// Quarter turns clockwise the user has turned `path`, not yet saved.
    fn turns_of(&self, path: &Path) -> u8 {
        self.edits.get(path).map_or(0, |edit| edit.turns)
    }

    /// Apply `change` to the current edit, moving the in-progress crop rect
    /// along with the image.
    fn transform(&mut self, change: impl Fn(&mut Edit)) {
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
        self.crop = tool
            .zip(moved.crop)
            .map(|(tool, rect)| CropTool { rect, ..tool });
    }

    fn rotate(&mut self, clockwise: bool) {
        self.transform(|edit| edit.rotate(clockwise));
        // A quarter turn swaps width and height.
        if let Some(tool) = &mut self.crop {
            tool.aspect = tool.aspect.map(|aspect| 1.0 / aspect);
            tool.drag = None;
        }
    }

    fn flip(&mut self) {
        // Videos turn but don't mirror.
        if self.current_kind() == Some(Kind::Image) {
            self.transform(Edit::flip_h);
        }
    }

    // ---- annotations --------------------------------------------------------

    /// Whether the current file is a photo that annotations can be saved into.
    fn can_annotate(&self) -> bool {
        self.current().is_some_and(|path| {
            library::kind(path) == Some(Kind::Image)
                && picture::can_save(path)
                && !picture::is_raw(path)
        })
    }

    /// Whether drawing is on: the tools are open on a photo that is not being
    /// cropped.
    fn annotating(&self) -> bool {
        self.markup.on && self.edit_bar && self.crop.is_none() && self.can_annotate()
    }

    fn toggle_markup(&mut self) {
        self.markup.cancel();
        self.markup.on = !self.markup.on;
    }

    /// Undo or redo the last annotation step of the current photo.
    fn step_annotations(&mut self, ctx: &egui::Context, command: markup::Command) {
        let Some(layer) = self.current().cloned().and_then(|path| self.layers.get_mut(&path))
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

    // ---- trim ---------------------------------------------------------------

    fn toggle_trim(&mut self, ctx: &egui::Context) {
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
    fn set_trim_point(&mut self, start: bool, time: f64, done: bool) {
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

    // ---- input --------------------------------------------------------------

    fn keys(&mut self, ctx: &egui::Context) {
        // The tag bar's keys close it even while its field has the cursor.
        if self.tag_bar && self.page.is_none() {
            let toggle = self.settings.keys.keys(Action::TagBar);
            let closed = ctx.input_mut(|input| {
                toggle
                    .iter()
                    .any(|chord| input.consume_key(chord.modifiers(), chord.key))
            });
            if closed {
                self.tag_bar = false;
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
            if self.tag_bar && self.rename.is_none() {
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
        for (key, modifiers) in pressed {
            if self.mode_key(ctx, key, modifiers) {
                handled = true;
                continue;
            }
            if let Some(action) = self.settings.keys.action(Chord::pressed(key, modifiers)) {
                handled = true;
                self.run(ctx, action);
            }
        }
        // Typing that no key took starts a tag: the tag bar opens with the
        // text in its field, and typing carries on there.
        if !handled && self.current().is_some() && self.crop.is_none() {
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
            if !typed.trim().is_empty() {
                self.tag_bar = true;
                self.focus_tag_input = true;
                self.tag_input.push_str(&typed);
            }
        }
    }

    /// While the tag field has the cursor: run the keymap's Ctrl and Alt
    /// keys, and keep them (and what they type) from the field until the
    /// modifier is released. Text editing keeps its own: copy, cut, paste,
    /// select all, undo, and Ctrl with the arrows, Backspace or Delete.
    fn modified_keys(&mut self, ctx: &egui::Context) {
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
    fn mode_key(&mut self, ctx: &egui::Context, key: Key, modifiers: egui::Modifiers) -> bool {
        let plain = modifiers.is_none();
        match key {
            Key::Escape => {
                if self.crop.is_some() {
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
    fn run(&mut self, ctx: &egui::Context, action: Action) {
        let has_file = self.current().is_some();
        match action {
            Action::QuickTag(index) if has_file => self.toggle_quick_tag(ctx, usize::from(index)),
            Action::Rate(stars) if has_file => self.rate(ctx, stars as i8),
            Action::Reject if has_file => self.rate(ctx, -1),
            Action::Label(index) if has_file => {
                let label = tags::LABELS[usize::from(index)].0;
                self.set_label(ctx, label);
            }
            Action::TagBar if has_file => self.toggle_tag_bar(),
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
            Action::Open => self.open_dialog(ctx),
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
            Action::Help => self.page = Some(Page::Help(HelpTab::Keys)),
            Action::Trash => self.ask_trash(ctx),
            Action::Rename => self.start_rename(),
            Action::Crop if self.crop.is_some() => self.apply_crop(),
            Action::Crop => self.start_crop(),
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
    fn media_keys(&mut self, ctx: &egui::Context) {
        if self.media.is_none() && self.player.is_some() && !self.media_tried {
            self.media_tried = true;
            self.media = MediaKeys::new(ctx);
        }
        let Some(keys) = &self.media else {
            return;
        };
        for request in keys.requests() {
            let paused = self.player.as_ref().map(|(_, player)| player.paused);
            match request {
                media::Request::Play if paused == Some(true) => self.toggle_play(),
                media::Request::Pause if paused == Some(false) => self.toggle_play(),
                media::Request::PlayPause => self.toggle_play(),
                media::Request::Next => self.step(ctx, 1),
                media::Request::Previous => self.step(ctx, -1),
                media::Request::SeekBy(seconds) => self.seek_by(seconds),
                media::Request::SeekTo(time) => {
                    if let Some((_, player)) = &mut self.player {
                        player.seek(time, true);
                    }
                }
                media::Request::Play | media::Request::Pause => {}
            }
        }
        let now = self.player.as_ref().map(|(path, player)| media::Now {
            title: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            duration: player.duration(),
            playing: !player.paused,
            position: player.position,
        });
        if let Some(keys) = &mut self.media {
            keys.show(now.as_ref());
        }
    }

    fn zoom_by(&mut self, factor: f32) {
        if self.crop.is_none() {
            let zoom = self.zoom.unwrap_or(self.fit_scale);
            self.zoom = Some(clamp_zoom(zoom * factor, self.fit_scale));
        }
    }

    /// Next subtitle track of the video, then off; the choice (by language)
    /// carries over to the videos opened after.
    fn cycle_subtitles(&mut self, ctx: &egui::Context) {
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
    fn pick_subtitles(&mut self, index: Option<usize>) {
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
    fn apply_subtitle_choice(&mut self) {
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

    fn toggle_play(&mut self) {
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

    fn seek_by(&mut self, offset: f64) {
        if let Some((_, player)) = &mut self.player {
            let time = player.position + offset;
            player.seek(time, true);
        }
    }

    fn frame_step(&mut self, frames: i32) {
        if let Some((_, player)) = &mut self.player {
            player.step(frames);
        }
    }

    // ---- drawing ------------------------------------------------------------

    fn canvas(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let palette = self.theme.palette;
        let response = ui.interact(rect, Id::unique("canvas"), Sense::click_and_drag());
        // Double-click fits the picture to the window again after zooming.
        if response.double_clicked() && self.crop.is_none() && !self.annotating() {
            self.zoom = None;
            self.pan = Vec2::ZERO;
        }
        let Some(path) = self.current().cloned() else {
            self.empty_state(ui, rect);
            return;
        };
        match library::kind(&path) {
            Some(Kind::Image) => self.image_canvas(ui, rect, &response, &path),
            Some(Kind::Video | Kind::Audio) => {
                let Some((_, player)) = &self.player else {
                    // Not opened yet (skipping past).
                    self.video_stand_in(ui, rect, &response, &path);
                    return;
                };
                if let Some(error) = &player.error {
                    centered_text(
                        ui,
                        rect,
                        &format!("Can't play this file\n{error}"),
                        palette.muted,
                    );
                    self.held = None;
                    return;
                }
                if player.info.is_some() && !player.has_video() {
                    self.held = None;
                    // Audio alone: an empty screen that still plays and pauses.
                    if response.clicked() {
                        self.toggle_play();
                    }
                    return;
                }
                let (Some(texture), Some(info)) = (player.texture(), &player.info) else {
                    // Not started yet: its first frame if decoded ahead,
                    // else the frame of the video just left.
                    self.video_stand_in(ui, rect, &response, &path);
                    return;
                };
                // The file's own turn (phone video) and the user's.
                let turns = (info.turns + self.turns_of(&path)) % 4;
                let video_size = vec2(info.size[0] as f32, info.size[1] as f32);
                // Black bars baked into the frame are cropped away, so the
                // window shows around the picture as around any other.
                // Unturned only: the bars are rows of the decoded frame.
                let (top, bottom) = player
                    .picture_area()
                    .filter(|_| turns == 0)
                    .unwrap_or((0.0, 1.0));
                let mut size = vec2(video_size.x, video_size.y * (bottom - top));
                if turns % 2 == 1 {
                    size = vec2(size.y, size.x);
                }
                let shown_rect = self.zoom_view(ui, rect, rect, &response, size, f32::INFINITY);
                // The whole frame, bars included, reaching past the picture.
                let full_height = shown_rect.height() / (bottom - top);
                let frame_rect = Rect::from_min_size(
                    pos2(shown_rect.left(), shown_rect.top() - top * full_height),
                    vec2(shown_rect.width(), full_height),
                );
                // Decode at the size shown, zoomed in or not; the decoder
                // never goes past the video's own resolution. It decodes
                // before turning, so a quarter turn swaps the sides.
                let scale = ui.ctx().pixels_per_point();
                let mut target = (
                    (frame_rect.width() * scale) as u32,
                    (frame_rect.height() * scale) as u32,
                );
                if turns % 2 == 1 {
                    target = (target.1, target.0);
                }
                if let Some((_, player)) = &mut self.player {
                    player.set_target(target.0, target.1);
                    // A paused frame was decoded for the old size: decode it
                    // again once the zoom settles, so zooming in shows detail.
                    if player.paused && self.video_target.is_some_and(|old| old != target) {
                        self.resized_at = Some(Instant::now());
                    }
                    if let Some(at) = self.resized_at {
                        let settle = Duration::from_millis(250);
                        if !player.paused {
                            self.resized_at = None;
                        } else if at.elapsed() >= settle {
                            self.resized_at = None;
                            let position = player.position;
                            player.seek(position, true);
                        } else {
                            ui.ctx().request_repaint_after(settle - at.elapsed());
                        }
                    }
                }
                self.video_target = Some(target);
                let shape = turned_image(texture, frame_rect, turns);
                let shape = if (top, bottom) == (0.0, 1.0) {
                    shape
                } else {
                    cropped_rows(texture, shown_rect, top, bottom)
                };
                ui.painter().add(shape.clone());
                self.drew(&path, shape, None);
                if turns == 0 {
                    self.draw_subtitles(ui, rect, frame_rect, video_size);
                }
                // A network file catching up: say so over the held frame.
                if let Some(done) = self
                    .player
                    .as_ref()
                    .and_then(|(_, player)| player.buffering())
                {
                    let text = format!("Buffering… {:.0}%", done * 100.0);
                    let painter = ui.painter();
                    let galley =
                        painter.layout_no_wrap(text, FontId::proportional(15.0), palette.fg);
                    let pill =
                        Rect::from_center_size(rect.center(), galley.size() + vec2(28.0, 14.0));
                    painter.rect_filled(
                        pill,
                        CornerRadius::same(14),
                        palette.surface.gamma_multiply(0.9),
                    );
                    painter.galley(pill.center() - galley.size() / 2.0, galley, palette.fg);
                }
                if response.clicked() {
                    self.toggle_play();
                }
            }
            None => {}
        }
    }

    /// Draw the subtitles due at the frame on screen over `frame`, the
    /// picture's rect inside the canvas `area`. A line that fits in the empty
    /// space below the picture (above, for a line at the top) moves there,
    /// off the film; one that doesn't stays on it.
    fn draw_subtitles(&mut self, ui: &egui::Ui, area: Rect, frame: Rect, video_size: Vec2) {
        let Some((_, player)) = &self.player else {
            return;
        };
        let cues = player.subtitles().due(player.shown_time());
        // The film itself: the frame without bars baked into it.
        let film = player.picture_area().map_or(frame, |(top, bottom)| {
            let y = |fraction: f32| frame.top() + fraction * frame.height();
            Rect::from_x_y_ranges(frame.x_range(), y(top)..=y(bottom))
        });
        // Textures live only while their cue shows.
        self.subtitle_textures
            .retain(|(id, _), _| cues.iter().any(|cue| cue.id == *id));
        if cues.is_empty() {
            return;
        }
        let margin = (film.height() * 0.03).clamp(6.0, 24.0);
        // Above the bars while they show (last frame's, as the canvas is
        // drawn first).
        let area = Rect::from_x_y_ranges(
            area.x_range(),
            area.top()
                ..=self
                    .bottom_bar_top
                    .map_or(area.bottom(), |top| top.min(area.bottom())),
        );
        let below = Rect::from_x_y_ranges(film.x_range(), film.bottom()..=area.bottom());
        let above = Rect::from_x_y_ranges(film.x_range(), area.top()..=film.top());
        let settings = &self.settings;
        // Where a block of `size`, naturally at `natural`, goes.
        let place = |natural: Rect| -> Rect {
            let lower = natural.center().y > film.center().y;
            let space = if lower { below } else { above };
            // Inside a bar a line needs only a little air above and below.
            let fits = space.height() >= natural.height() + 2.0 * BAR_PADDING;
            let moved = fits;
            let mut placed = if moved {
                natural.translate(vec2(0.0, space.center().y - natural.center().y))
            } else {
                natural
            };
            // Never off the window.
            if placed.bottom() > area.bottom() - margin {
                placed = placed.translate(vec2(0.0, area.bottom() - margin - placed.bottom()));
            }
            if placed.top() < area.top() + margin {
                placed = placed.translate(vec2(0.0, area.top() + margin - placed.top()));
            }
            placed
        };
        let painter = ui.painter();
        let mut lines = Vec::new();
        for cue in &cues {
            // Picture cues: their canvas, scaled to cover the video and
            // centred on it (a 1080p track on 4K video, or on a cropped
            // encode), then to the screen.
            let [canvas_w, canvas_h] = cue.canvas;
            let to_video = (video_size.x / canvas_w.max(1.0)).max(video_size.y / canvas_h.max(1.0));
            let offset = (video_size - vec2(canvas_w, canvas_h) * to_video) / 2.0;
            let to_screen = frame.width() / video_size.x.max(1.0);
            let mut parts = Vec::new();
            for (index, part) in cue.parts.iter().enumerate() {
                match part {
                    crate::subtitle::Part::Bitmap { image, rect } => {
                        let min = frame.min + (offset + rect.min.to_vec2() * to_video) * to_screen;
                        let shown = Rect::from_min_size(min, rect.size() * to_video * to_screen);
                        parts.push((index, image, shown));
                    }
                    crate::subtitle::Part::Text(text) => lines.push(text.as_str()),
                }
            }
            let Some(union) = parts
                .iter()
                .map(|(_, _, rect)| *rect)
                .reduce(|a, b| a.union(b))
            else {
                continue;
            };
            // Resize about the block's centre, then place it.
            let scale = settings.subtitle_size;
            let sized = Rect::from_center_size(union.center(), union.size() * scale);
            let placed = place(sized);
            for (index, image, shown) in parts {
                let texture = self
                    .subtitle_textures
                    .entry((cue.id, index))
                    .or_insert_with(|| {
                        ui.ctx()
                            .load_texture("subtitle", (**image).clone(), TextureOptions::LINEAR)
                    });
                let rect = Rect::from_min_size(
                    placed.min + (shown.min - union.min) * scale,
                    shown.size() * scale,
                );
                painter.image(
                    texture.id(),
                    rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
        }
        if lines.is_empty() {
            return;
        }
        // Text cues: one centred block, styled.
        let size = (film.height() * 0.05 * settings.subtitle_size).max(12.0);
        let family = self.subtitle_font.family(&settings.subtitle_font);
        let galley = subtitle_galley(
            painter,
            &lines.join("\n"),
            size,
            frame.width() * 0.85,
            settings,
            family,
        );
        let natural = Rect::from_center_size(
            pos2(
                film.center().x,
                film.bottom() - film.height() * 0.06 - galley.size().y / 2.0,
            ),
            galley.size(),
        );
        paint_subtitle(painter, place(natural), galley, size, settings);
    }

    /// Note what the canvas drew for `path`: the file left before it needs
    /// holding on screen no longer.
    fn drew(&mut self, path: &Path, shape: Shape, image: Option<TextureHandle>) {
        self.held = None;
        self.drawn = Some(Drawn {
            path: path.to_path_buf(),
            shape,
            _image: image,
            player: None,
        });
    }

    /// The first key of `action`, as shown in tips.
    fn key_name(&self, action: Action) -> Option<String> {
        self.settings
            .keys
            .keys(action)
            .first()
            .map(ToString::to_string)
    }

    /// `text` with the first key of `action` after it, for a tooltip.
    fn tip(&self, text: &str, action: Action) -> String {
        match self.key_name(action) {
            Some(key) => format!("{text} ({key})"),
            None => text.to_string(),
        }
    }

    /// Previous and next buttons on the left and right edges, halfway down.
    /// Each shows only while the pointer is over it, on a dark backing so it
    /// reads on any picture.
    fn nav_arrows(&mut self, ui: &mut egui::Ui, rect: Rect) {
        if self.files.len() < 2 || self.crop.is_some() || self.page.is_some() {
            return;
        }
        let ctx = ui.ctx().clone();
        for (delta, side) in [(-1, rect.left()), (1, rect.right())] {
            let zone = Rect::from_center_size(
                pos2(side - delta as f32 * NAV_ZONE.x / 2.0, rect.center().y),
                NAV_ZONE,
            );
            let response = ui
                .interact(zone, Id::unique(("nav arrow", delta)), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let shown = ctx.animate_bool_with_time(response.id, response.hovered(), 0.15);
            if shown > 0.0 {
                let backing = Rect::from_center_size(zone.center(), vec2(44.0, 88.0));
                let alpha = |full: f32| (full * shown) as u8;
                ui.painter()
                    .rect_filled(backing, 22.0, Color32::from_black_alpha(alpha(150.0)));
                // A chevron pointing the way it steps.
                let (center, reach) = (backing.center(), 7.0 * delta as f32);
                let points = vec![
                    center + vec2(-reach, -14.0),
                    center + vec2(reach, 0.0),
                    center + vec2(-reach, 14.0),
                ];
                let color = Color32::from_white_alpha(alpha(235.0));
                ui.painter()
                    .add(Shape::line(points, Stroke::new(3.0, color)));
            }
            if response.clicked() {
                self.step(&ctx, delta);
            }
        }
    }

    /// A video with no frame of its own yet: its first frame if decoded
    /// ahead, else the picture of the file just left.
    fn video_stand_in(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        response: &egui::Response,
        path: &Path,
    ) {
        let Some(poster) = self.posters.get(path).and_then(Option::as_ref).cloned() else {
            self.draw_held(ui);
            return;
        };
        // The poster is turned as the file asks; the user's turn is added here.
        let turns = self.turns_of(path);
        let mut size = poster.size_vec2();
        if turns % 2 == 1 {
            size = vec2(size.y, size.x);
        }
        let frame_rect = self.zoom_view(ui, rect, rect, response, size, f32::INFINITY);
        let shape = turned_image(poster.id(), frame_rect, turns);
        ui.painter().add(shape.clone());
        // Held in turn if the next file isn't ready either, rather than a
        // frame from files ago.
        self.drew(path, shape, Some(poster));
    }

    /// The picture of the file just left, while the current one has none yet.
    fn draw_held(&self, ui: &egui::Ui) {
        if let Some(held) = &self.held {
            ui.painter().add(held.shape.clone());
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let palette = self.theme.palette;
        let center = rect.center();
        ui.painter().text(
            center - vec2(0.0, 30.0),
            Align2::CENTER_CENTER,
            "Ommata",
            FontId::proportional(28.0),
            palette.fg,
        );
        ui.painter().text(
            center + vec2(0.0, 4.0),
            Align2::CENTER_CENTER,
            "Drop a photo, video or audio file here",
            FontId::proportional(14.0),
            palette.muted,
        );
        let button = Rect::from_center_size(center + vec2(0.0, 48.0), vec2(120.0, 32.0));
        if ui.put(button, egui::Button::new("Open…")).clicked() {
            self.open_dialog(ui.ctx());
        }
        let settings = Rect::from_center_size(center + vec2(-56.0, 92.0), vec2(104.0, 32.0));
        if icon_label_button(ui, settings, Icon::Settings, "Settings", &palette).clicked() {
            self.page = Some(Page::Settings(SettingsTab::General));
        }
        let help = Rect::from_center_size(center + vec2(56.0, 92.0), vec2(104.0, 32.0));
        if icon_label_button(ui, help, Icon::Help, "Help", &palette).clicked() {
            self.page = Some(Page::Help(HelpTab::Keys));
        }
    }

    /// Zoom at the pointer and pan by dragging, for a picture or video frame
    /// of `out` pixels shown in `area` of the canvas `rect`. Fitting scales
    /// it up to at most `max_fit`. Returns where it goes on screen.
    fn zoom_view(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        area: Rect,
        response: &egui::Response,
        out: Vec2,
        max_fit: f32,
    ) -> Rect {
        let fit_scale = (area.width() / out.x)
            .min(area.height() / out.y)
            .min(max_fit);
        self.fit_scale = fit_scale;
        // A window grown since the zoom was set may now need more.
        self.zoom = self.zoom.map(|zoom| clamp_zoom(zoom, fit_scale));
        let scale = self.zoom.unwrap_or(fit_scale);

        // How far the image may move on each axis: only as far as it is larger
        // than the view, so it can't be dragged off screen or away from the
        // centre when it fits.
        let overflow = |scale: f32| ((out * scale - area.size()) / 2.0).max(Vec2::ZERO);

        // Zoom at the cursor, pan by dragging an image larger than the view.
        if self.crop.is_none() {
            let (scroll, pinch, hover) = ui.input(|input| {
                (
                    input.smooth_scroll_delta.y,
                    input.zoom_delta(),
                    input.pointer.hover_pos(),
                )
            });
            let factor = (scroll * 0.0025).exp() * pinch;
            // Only when the picture is what the pointer is over, not a menu,
            // dialog or bar on top of it.
            if (factor - 1.0).abs() > 1e-4
                && response.contains_pointer()
                && let Some(pointer) = hover
            {
                let zoom = clamp_zoom(scale * factor, fit_scale);
                let anchor = pointer - rect.center() - self.pan;
                self.pan -= anchor * (zoom / scale - 1.0);
                self.zoom = Some(zoom);
            }
            let scale = self.zoom.unwrap_or(fit_scale);
            if overflow(scale) != Vec2::ZERO {
                // Drawing owns the primary button: pan with the middle one.
                let panning = if self.annotating() {
                    response.dragged_by(egui::PointerButton::Middle)
                } else {
                    response.dragged()
                };
                if panning {
                    self.pan += response.drag_delta();
                    self.zoom.get_or_insert(scale);
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                } else if response.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                }
            }
        }
        let scale = self.zoom.unwrap_or(fit_scale);
        let limit = overflow(scale);
        self.pan = self.pan.clamp(-limit, limit);
        Rect::from_center_size(area.center() + self.pan, out * scale)
    }

    fn image_canvas(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        response: &egui::Response,
        path: &Path,
    ) {
        let palette = self.theme.palette;
        let (texture, size) = match self.images.get(path) {
            Some(Slot::Ready { texture, size }) => (texture.clone(), *size),
            Some(Slot::Failed(error)) => {
                let error = error.clone();
                centered_text(
                    ui,
                    rect,
                    &format!("Can't open this image\n{error}"),
                    palette.muted,
                );
                self.held = None;
                return;
            }
            _ => {
                self.draw_held(ui);
                return;
            }
        };
        let edit = self.edits.get(path).copied().unwrap_or_default();
        // While cropping, show the whole rotated image with the crop overlaid.
        let shown = Edit {
            crop: if self.crop.is_some() { None } else { edit.crop },
            ..edit
        };
        let out = shown.output_size(size);
        let out = vec2(out[0] as f32, out[1] as f32);
        let area = rect.shrink(if self.crop.is_some() { 48.0 } else { 0.0 });

        let image_rect = self.zoom_view(ui, rect, area, response, out, 1.0);

        let crop = shown
            .crop
            .unwrap_or(Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)));
        let mut mesh = Mesh::with_texture(texture.id());
        let corners = [
            image_rect.left_top(),
            image_rect.right_top(),
            image_rect.right_bottom(),
            image_rect.left_bottom(),
        ];
        let normalized = [
            crop.left_top(),
            crop.right_top(),
            crop.right_bottom(),
            crop.left_bottom(),
        ];
        for (corner, point) in corners.into_iter().zip(normalized) {
            mesh.vertices.push(egui::epaint::Vertex {
                pos: corner,
                uv: shown.to_uv(point),
                color: Color32::WHITE,
            });
        }
        mesh.indices.extend([0, 1, 2, 0, 2, 3]);
        let shape = Shape::mesh(mesh);
        ui.painter().with_clip_rect(rect).add(shape.clone());
        self.drew(path, shape, Some(texture));

        let view = markup::View {
            rect: image_rect,
            crop,
            edit: shown,
            size,
        };
        let layer = self.layers.get(path);
        self.markup.paint(ui, path, layer, &view, rect);
        if self.annotating() {
            let layer = self.layers.entry(path.to_path_buf()).or_default();
            self.markup.handle(ui, response, &view, layer);
        }

        if self.crop.is_some() {
            self.crop_overlay(ui, image_rect, response, size, &edit);
        }
    }

    fn crop_overlay(
        &mut self,
        ui: &mut egui::Ui,
        image: Rect,
        response: &egui::Response,
        size: [usize; 2],
        edit: &Edit,
    ) {
        let palette = self.theme.palette;
        let Some(tool) = self.crop.as_mut() else {
            return;
        };
        let rotated = edit.rotated_size(size);
        let pixel_aspect = rotated[0] as f32 / rotated[1] as f32;
        let to_screen =
            |point: Pos2| image.min + vec2(point.x * image.width(), point.y * image.height());
        let to_norm = |point: Pos2| {
            pos2(
                (point.x - image.min.x) / image.width(),
                (point.y - image.min.y) / image.height(),
            )
        };
        let screen = Rect::from_min_max(to_screen(tool.rect.min), to_screen(tool.rect.max));

        let hit = 12.0;
        // egui reports a drag only after the pointer has moved a few pixels;
        // decide what it grabs from where the button went down, which is
        // where the hover cursor was showing.
        let press = ui.input(|input| input.pointer.press_origin());
        if response.drag_started()
            && let Some(pointer) = press.or(response.interact_pointer_pos())
        {
            let edges = crop_edges(screen, pointer, hit);
            let kind = if edges != NO_EDGE {
                edges
            } else if screen.contains(pointer) {
                CropDrag::Move
            } else {
                CropDrag::New(to_norm(pointer))
            };
            tool.drag = Some((kind, tool.rect, to_norm(pointer)));
        }
        if let (Some((kind, original, origin)), Some(pointer)) =
            (tool.drag, response.interact_pointer_pos())
        {
            let unit = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
            let point = to_norm(pointer);
            let point = pos2(point.x.clamp(0.0, 1.0), point.y.clamp(0.0, 1.0));
            let mut moved = match kind {
                CropDrag::Move => {
                    let delta = point - origin;
                    let delta = vec2(
                        delta.x.clamp(-original.min.x, 1.0 - original.max.x),
                        delta.y.clamp(-original.min.y, 1.0 - original.max.y),
                    );
                    original.translate(delta)
                }
                CropDrag::New(anchor) => Rect::from_two_pos(anchor, point),
                CropDrag::Edge {
                    left,
                    right,
                    top,
                    bottom,
                } => {
                    let mut resized = original;
                    if left {
                        resized.min.x = point.x.min(resized.max.x - 0.01);
                    }
                    if right {
                        resized.max.x = point.x.max(resized.min.x + 0.01);
                    }
                    if top {
                        resized.min.y = point.y.min(resized.max.y - 0.01);
                    }
                    if bottom {
                        resized.max.y = point.y.max(resized.min.y + 0.01);
                    }
                    resized
                }
            };
            if let (Some(aspect), false) = (tool.aspect, kind == CropDrag::Move) {
                moved = constrain_aspect(moved, aspect / pixel_aspect, kind);
            }
            tool.rect = moved.intersect(unit);
        }
        if response.drag_stopped() {
            tool.drag = None;
        }

        // Dim outside, frame, thirds, handles.
        let screen = Rect::from_min_max(to_screen(tool.rect.min), to_screen(tool.rect.max));
        let dim = Color32::from_black_alpha(150);
        let clipped = ui.painter().with_clip_rect(image);
        let outside = [
            Rect::from_min_max(image.min, pos2(image.max.x, screen.min.y)),
            Rect::from_min_max(pos2(image.min.x, screen.max.y), image.max),
            Rect::from_min_max(
                pos2(image.min.x, screen.min.y),
                pos2(screen.min.x, screen.max.y),
            ),
            Rect::from_min_max(
                pos2(screen.max.x, screen.min.y),
                pos2(image.max.x, screen.max.y),
            ),
        ];
        for band in outside {
            clipped.rect_filled(band, 0.0, dim);
        }
        let thin = Stroke::new(1.0, Color32::from_white_alpha(70));
        for third in [1.0 / 3.0, 2.0 / 3.0] {
            let x = screen.min.x + screen.width() * third;
            let y = screen.min.y + screen.height() * third;
            clipped.line_segment([pos2(x, screen.min.y), pos2(x, screen.max.y)], thin);
            clipped.line_segment([pos2(screen.min.x, y), pos2(screen.max.x, y)], thin);
        }
        let painter = ui.painter();
        painter.rect_stroke(
            screen,
            0.0,
            Stroke::new(1.5, palette.accent),
            egui::StrokeKind::Middle,
        );
        for corner in [
            screen.left_top(),
            screen.right_top(),
            screen.left_bottom(),
            screen.right_bottom(),
        ] {
            painter.circle_filled(corner, 5.0, palette.accent);
        }
        let label = format!(
            "{} × {}",
            (tool.rect.width() * rotated[0] as f32).round(),
            (tool.rect.height() * rotated[1] as f32).round()
        );
        painter.text(
            screen.center_bottom() + vec2(0.0, 14.0),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(12.0),
            palette.fg,
        );
        // While dragging, keep the cursor of what the drag does.
        let hover = match tool.drag {
            Some((kind, ..)) => Some(kind),
            None => response.hover_pos().map(|pointer| {
                let edges = crop_edges(screen, pointer, hit);
                if edges != NO_EDGE {
                    edges
                } else if screen.contains(pointer) {
                    CropDrag::Move
                } else {
                    CropDrag::New(Pos2::ZERO)
                }
            }),
        };
        if let Some(kind) = hover {
            let icon = match kind {
                CropDrag::Move => CursorIcon::Grab,
                CropDrag::New(_) => CursorIcon::Crosshair,
                CropDrag::Edge {
                    left,
                    right,
                    top,
                    bottom,
                } => match (left || right, top || bottom) {
                    (true, true) if (left && top) || (right && bottom) => CursorIcon::ResizeNwSe,
                    (true, true) => CursorIcon::ResizeNeSw,
                    (true, false) => CursorIcon::ResizeHorizontal,
                    _ => CursorIcon::ResizeVertical,
                },
            };
            ui.ctx().set_cursor_icon(icon);
        }
    }

    /// The top bar; returns its bottom edge, or `None` with no file open.
    fn top_bar(&mut self, ctx: &egui::Context, opacity: f32) -> Option<f32> {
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
    /// none while it is closed or the file is not a photo.
    fn edit_bar_extent(&self) -> f32 {
        let photo = self
            .current()
            .is_some_and(|path| library::kind(path) == Some(Kind::Image));
        if self.edit_bar && photo {
            self.edit_bar_height + 6.0
        } else {
            0.0
        }
    }

    /// The edit bar, just under the top bar at `top`: the tools that change a
    /// photo. Only open for photos.
    fn edit_bar(&mut self, ctx: &egui::Context, top: f32, opacity: f32) {
        if self.edit_bar_extent() == 0.0 {
            return;
        }
        let palette = self.theme.palette;
        let shown = egui::Area::new(Id::unique("edit bar"))
            .anchor(Align2::CENTER_TOP, vec2(0.0, top + 6.0))
            .show(ctx, |ui| {
                ui.set_opacity(opacity);
                bar_frame(&palette).show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            self.rotate_buttons(ui);
                            if icon(ui, Icon::Flip, &self.tip("Flip", Action::Flip)).clicked() {
                                self.flip();
                            }
                            let cropping = self.crop.is_some();
                            let tip = self.tip("Crop", Action::Crop);
                            if icon_toggle(ui, Icon::Crop, cropping, &tip).clicked() {
                                if cropping {
                                    self.apply_crop();
                                } else {
                                    self.start_crop();
                                }
                            }
                            if self.can_annotate() {
                                let tip = "Annotate: draw, write arrows and shapes";
                                if icon_toggle(ui, Icon::Markup, self.annotating(), tip).clicked() {
                                    self.toggle_markup();
                                }
                            }
                        });
                        if self.annotating() {
                            self.annotation_bar(ui);
                        }
                    });
                });
            });
        self.edit_bar_height = shown.response.rect.height();
    }

    /// The annotation tools, under the edit tools.
    fn annotation_bar(&mut self, ui: &mut egui::Ui) {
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

    /// Show or hide the tag bar; shown, its field takes the cursor.
    fn toggle_tag_bar(&mut self) {
        self.tag_bar = !self.tag_bar;
        self.focus_tag_input = self.tag_bar;
    }

    /// The tag bar, just under the top bar at `top`: rating, label, a field
    /// to add tags, and Edit tags for removing them.
    fn tag_bar(&mut self, ctx: &egui::Context, top: f32, opacity: f32) {
        let Some(path) = self.current().cloned() else {
            return;
        };
        let palette = self.theme.palette;
        let mut meta = self.meta_of(&path);
        let mut input = std::mem::take(&mut self.tag_input);
        let focus = std::mem::take(&mut self.focus_tag_input);
        let mut result = (false, false);
        let known = self.known_tags();
        let reject_key = self.key_name(Action::Reject);
        let shown = egui::Area::new(Id::unique("tag bar"))
            .anchor(Align2::CENTER_TOP, vec2(0.0, top + 6.0))
            .show(ctx, |ui| {
                ui.set_opacity(opacity);
                bar_frame(&palette).show(ui, |ui| {
                    let reject = reject_key.as_deref();
                    result = tags::bar(ui, &mut meta, &mut input, focus, &known, reject, &palette);
                });
            });
        self.tag_bar_height = shown.response.rect.height();
        self.tag_input = input;
        let (changed, edit) = result;
        if changed {
            self.set_meta(ctx, &path, meta);
        }
        if edit {
            self.page = Some(Page::Tags);
        }
    }

    /// The file name (click to rename), the unsaved dot and the position.
    fn top_name(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        path: &Path,
        dirty: bool,
        palette: &crate::theme::Palette,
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
        if self.files.len() > 1 {
            ui.label(
                egui::RichText::new(format!("{} / {}", self.index + 1, self.files.len()))
                    .color(palette.muted),
            );
        }
        if self.filter.is_active() {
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
            Some(tags::SummaryClick::TagBar) => self.toggle_tag_bar(),
            Some(tags::SummaryClick::EditTags) => self.page = Some(Page::Tags),
            None => {}
        }
    }

    /// Saving's progress, or Revert, Save copy and Save; measured for
    /// `save_width`.
    fn save_row(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        kind: Option<Kind>,
        palette: &crate::theme::Palette,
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
                if filled_button(ui, "Save", palette.accent, &palette)
                    .on_hover_text("Overwrite the original (Ctrl+S)")
                    .clicked()
                {
                    self.save(ctx, SaveMode::Overwrite);
                }
            }
        });
        self.save_width = row.response.rect.width();
    }

    /// Rotate left and right, for photos and videos.
    fn rotate_buttons(&mut self, ui: &mut egui::Ui) {
        if icon(
            ui,
            Icon::RotateLeft,
            &self.tip("Rotate left", Action::RotateLeft),
        )
        .clicked()
        {
            self.rotate(false);
        }
        if icon(
            ui,
            Icon::RotateRight,
            &self.tip("Rotate right", Action::RotateRight),
        )
        .clicked()
        {
            self.rotate(true);
        }
    }

    /// The tools for the current file, saving, and the window buttons.
    fn top_controls(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        kind: Option<Kind>,
        dirty: bool,
        palette: &crate::theme::Palette,
    ) {
        if let Some(current) = self.crop.as_ref().map(|tool| tool.aspect) {
            for (label, aspect) in ASPECTS {
                if hand(ui.selectable_label(current == aspect, label)).clicked() {
                    self.set_crop_aspect(aspect);
                }
            }
            ui.separator();
            if ui.button("Cancel").clicked() {
                self.crop = None;
            }
            if filled_button(ui, "Done", palette.accent, &palette).clicked() {
                self.apply_crop();
            }
            return;
        }
        match kind {
            Some(Kind::Image) => {
                if icon_toggle(ui, Icon::Edit, self.edit_bar, "Edit").clicked() {
                    self.edit_bar = !self.edit_bar;
                }
            }
            Some(Kind::Video | Kind::Audio) => {
                if kind == Some(Kind::Video) {
                    self.rotate_buttons(ui);
                }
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
            None => {}
        }
        if icon_toggle(ui, Icon::Tag, self.tag_bar, "Tags and rating (Ctrl+K)").clicked() {
            self.toggle_tag_bar();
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

    fn bottom_bar(&mut self, ctx: &egui::Context, opacity: f32) {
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
        let time_width = ctx.fonts_mut(|fonts| {
            let text = format!("{0} / {0}", fmt_time(duration));
            fonts
                .layout_no_wrap(text, FontId::monospace(12.0), Color32::WHITE)
                .size()
                .x
        });
        let icons = if has_subtitles { 3.0 } else { 2.0 };
        let gaps = icons + 2.0;
        let others = time_width + icons * ICON_SIZE + VOLUME_WIDTH + gaps * BAR_GAP;
        let timeline_width = (width - 24.0 - others).max(40.0);
        let step = wave_step(ctx.pixels_per_point());
        let columns = ((timeline_width - 12.0) / step).max(1.0) as usize;
        let scanning = self
            .wave
            .as_ref()
            .is_some_and(|(_, waveform)| !waveform.done.load(Relaxed));
        let levels = self.wave_columns(columns, duration).map(<[f32]>::to_vec);
        // A waveform from the cache sweeps in from the left, easing out; one
        // still being scanned is drawn as it grows, with no sweep.
        let levels = levels.map(|mut levels| {
            let started = *self.wave_reveal.get_or_insert_with(|| {
                let reveal = Duration::from_secs_f32(WAVE_REVEAL_SECS);
                let now = Instant::now();
                if scanning {
                    now.checked_sub(reveal).unwrap_or(now)
                } else {
                    now
                }
            });
            let progress = (started.elapsed().as_secs_f32() / WAVE_REVEAL_SECS).min(1.0);
            if progress < 1.0 {
                let eased = 1.0 - (1.0 - progress).powi(2);
                levels.truncate((levels.len() as f32 * eased).ceil() as usize);
                ctx.request_repaint();
            }
            levels
        });
        let settings = self.settings.clone();
        let wave = levels
            .as_deref()
            .filter(|_| settings.waveform)
            .map(|levels| Wave {
                levels,
                min: settings.wave_min,
                max: settings.wave_max,
                filled: settings.wave_filled,
            });
        let mute_tip = self.tip("Mute", Action::Mute);
        let subtitles_tip = self.tip("Subtitles", Action::Subtitles);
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
                        ui.label(
                            egui::RichText::new(format!(
                                "{} / {}",
                                fmt_time(player.shown_time()),
                                fmt_time(duration)
                            ))
                            .monospace()
                            .size(12.0),
                        );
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
                            hover_preview(ctx, player, time, at, turns, &palette);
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
    fn update_controls(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        palette: &crate::theme::Palette,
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

    /// Help or Settings: the same window from the start screen and from a
    /// file. Esc or a click outside closes it.
    fn page(&mut self, ctx: &egui::Context) {
        let Some(page) = self.page else {
            return;
        };
        let palette = self.theme.palette;
        let settings = self.settings.clone();
        let mut new_settings = settings.clone();
        let mut next = Some(page);
        let current = self.current().cloned();
        let known = self.folder_tags();
        let mut meta = current.as_deref().map(|path| self.meta_of(path));
        let mut panel_change = None;
        let mut settings_change = None;
        let mut filter = self.filter.clone();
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
                                        &self.tag_list,
                                        &known,
                                        &mut self.list_input,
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
            self.filter = filter;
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

    fn version_ui(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        palette: &crate::theme::Palette,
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

    fn report_ui(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        palette: &crate::theme::Palette,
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
    fn restart(&mut self, ctx: &egui::Context) {
        if self.any_dirty() || self.job.is_some() {
            self.notify(ctx, "Save or revert your edits first");
            return;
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
    fn update_card(&mut self, ctx: &egui::Context) {
        let version = match self.updater.state() {
            update::State::Available(version)
            | update::State::Downloading(version)
            | update::State::Installed(version)
            | update::State::Failed(version, _) => version,
            _ => return,
        };
        if self.update_card_closed || self.page.is_some() {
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

    fn toast(&mut self, ctx: &egui::Context) {
        let Some((message, until)) = &self.toast else {
            return;
        };
        let now = ctx.input(|input| input.time);
        if now > *until {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_secs_f64(until - now));
        let palette = self.theme.palette;
        let offset = if self.player.is_some() { -84.0 } else { -24.0 };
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

    fn trash_dialog(&mut self, ctx: &egui::Context) {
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
    fn overwrite_dialog(&mut self, ctx: &egui::Context) {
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
    fn delete_dialog(&mut self, ctx: &egui::Context) {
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

    fn quit_dialog(&mut self, ctx: &egui::Context) {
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
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.theme.poll(&ctx);
        self.poll(&ctx);
        if let Some(gpu) = &mut self.gpu {
            gpu.register();
            gpu.collect_garbage();
        }
        self.subtitle_font
            .update(&ctx, &self.settings.subtitle_font);

        let dropped = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .first()
                .map(|file| file.path().to_path_buf())
                .filter(|path| !path.as_os_str().is_empty())
        });
        if let Some(path) = dropped {
            self.open_path(&ctx, &path);
        }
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
            next = player.update(&ctx, self.gpu.as_mut());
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
        let pinned = self.confirm_quit
            || self.confirm_trash.is_some()
            || self.confirm_delete.is_some()
            || self.confirm_overwrite.is_some()
            || egui::Popup::is_any_open(&ctx)
            || self.page.is_some()
            || self.rename.is_some()
            || text_field_focused(&ctx)
            || ctx.is_pointer_over_egui();
        let visible = pinned || now < self.chrome_until;
        if !visible {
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
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, background);
        self.canvas(ui, rect);
        self.nav_arrows(ui, rect);

        self.bottom_bar_top = None;
        if opacity > 0.0 {
            let top = self.top_bar(&ctx, opacity);
            self.top_bar_bottom = top;
            if let Some(bottom) = top {
                self.edit_bar(&ctx, bottom, opacity);
                if self.tag_bar {
                    let below = bottom + self.edit_bar_extent();
                    self.tag_bar(&ctx, below, opacity);
                }
            }
            self.bottom_bar(&ctx, opacity);
        }
        self.update_card(&ctx);
        self.toast(&ctx);
        self.quit_dialog(&ctx);
        self.trash_dialog(&ctx);
        self.overwrite_dialog(&ctx);
        self.delete_dialog(&ctx);
        self.page(&ctx);

        if let Some(wait) = next {
            ctx.request_repaint_after(wait);
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.theme.palette.bg.to_normalized_gamma_f32()
    }
}

/// Write a copy atomically, or overwrite while keeping the original in the
/// trash; where there is no `trash`, the original is deleted (the user was
/// asked first).
fn save_to(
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
fn replace_with_new(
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
fn replace_trashing_original(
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
fn after_removal(removed: usize, count: usize, direction: isize) -> usize {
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

/// Seek-bar waveform: column levels and the bar heights they map to.
#[derive(Clone, Copy)]
struct Wave<'a> {
    levels: &'a [f32],
    min: f32,
    max: f32,
    filled: bool,
}

/// Height of the seek bar: taller when it shows a waveform.
fn timeline_height(wave: Option<&Wave>) -> f32 {
    wave.map_or(24.0, |wave| (wave.max + 8.0).max(24.0))
}

/// The seek bar. Returns what the pointer did, and the hovered time with the
/// point above the bar where its preview goes.
#[allow(clippy::too_many_arguments)]
fn timeline(
    ui: &mut egui::Ui,
    width: f32,
    position: f64,
    duration: f64,
    trim: Option<Trim>,
    wave: Option<Wave>,
    drag: &mut Option<Handle>,
    palette: &crate::theme::Palette,
) -> (Option<BarAction>, Option<(f64, Pos2)>) {
    let height = timeline_height(wave.as_ref());
    let (rect, response) =
        ui.allocate_exact_size(vec2(width.max(40.0), height), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 12.0, 4.0));
    let x_of = |time: f64| {
        track.left() + (time / duration.max(1e-6)).clamp(0.0, 1.0) as f32 * track.width()
    };
    let time_of = |x: f32| ((x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * duration;
    let mut action = None;

    // Trim handle under `x`, if any: the nearer one within the grab zone.
    const HANDLE_HIT: f32 = 14.0;
    let handle_at = |x: f32| {
        let trim = trim?;
        let to_start = (x - x_of(trim.start)).abs();
        let to_end = (x - x_of(trim.end)).abs();
        if to_start.min(to_end) > HANDLE_HIT {
            None
        } else if to_start <= to_end {
            Some(Handle::Start)
        } else {
            Some(Handle::End)
        }
    };
    // The parts a trim cuts off are dead: no seeking into them.
    let cut_off = |x: f32| trim.is_some_and(|trim| x < x_of(trim.start) || x > x_of(trim.end));
    // Decide from where the button went down (a drag registers only after
    // the pointer has moved a few pixels), matching the hover cursor.
    let press = ui.input(|input| input.pointer.press_origin());
    if (response.drag_started() || response.clicked())
        && let Some(pointer) = press.or(response.interact_pointer_pos())
    {
        *drag = handle_at(pointer.x).or_else(|| (!cut_off(pointer.x)).then_some(Handle::Seek));
    }
    if let (Some(handle), Some(pointer)) = (*drag, response.interact_pointer_pos()) {
        let time = match (handle, trim) {
            // A seek dragged past an end stops at it.
            (Handle::Seek, Some(trim)) => time_of(pointer.x).clamp(trim.start, trim.end),
            _ => time_of(pointer.x),
        };
        let released = response.drag_stopped() || response.clicked();
        action = Some(match handle {
            Handle::Seek if released => BarAction::Seek(time, true),
            Handle::Seek => BarAction::Scrub(time),
            Handle::Start | Handle::End => BarAction::Trim {
                start: handle == Handle::Start,
                time,
                done: released,
            },
        });
        if released {
            *drag = None;
        }
    }
    let over_handle = match *drag {
        Some(handle) => handle != Handle::Seek,
        None => response
            .hover_pos()
            .and_then(|pointer| handle_at(pointer.x))
            .is_some(),
    };
    let over_cut = drag.is_none()
        && response
            .hover_pos()
            .is_some_and(|pointer| cut_off(pointer.x));
    if over_handle {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeColumn);
    } else if over_cut {
        // Nothing happens here.
    } else if response.hovered() || drag.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    // Hovered time and the point above the bar where its preview goes.
    // Hidden while any drag is underway (or about to start) and over a trim
    // handle, where the main view already shows the exact frame.
    let pressed = ui.input(|input| input.pointer.any_down());
    let hover = response
        .hover_pos()
        .filter(|pointer| {
            drag.is_none() && !pressed && handle_at(pointer.x).is_none() && !cut_off(pointer.x)
        })
        .map(|pointer| {
            (
                time_of(pointer.x),
                pos2(pointer.x.clamp(track.left(), track.right()), rect.top()),
            )
        });
    let painter = ui.painter();
    let base = lerp(palette.surface, palette.fg, 0.18);
    // What a trim cuts off the front shows as unplayed, like the cut tail.
    let kept_from = trim.map_or(f32::NEG_INFINITY, |trim| x_of(trim.start));
    // Grey out the parts the trim will cut, over whatever the bar shows.
    let shade_clipped = || {
        let Some(trim) = trim else {
            return;
        };
        let veil = palette.surface.gamma_multiply(0.8);
        let (start, end) = (x_of(trim.start), x_of(trim.end));
        for (left, right) in [(rect.left(), start), (end, rect.right())] {
            if right > left {
                let band = Rect::from_x_y_ranges(left..=right, rect.y_range());
                painter.rect_filled(band, 0.0, veil);
            }
        }
    };
    // Each handle is a bar just outside the kept part: square on the side
    // facing it, so the cut point is a straight edge, rounded on the outside,
    // with a grip line down the middle.
    let trim_handles = |width: f32, height: f32, color: Color32| {
        let Some(trim) = trim else {
            return;
        };
        for (x, start) in [(x_of(trim.start), true), (x_of(trim.end), false)] {
            let (left, right) = if start {
                (x - width, x)
            } else {
                (x, x + width)
            };
            let top = rect.center().y - height / 2.0;
            let handle = Rect::from_x_y_ranges(left..=right, top..=top + height);
            let round = (width / 2.0).min(6.0) as u8;
            let corners = if start {
                CornerRadius {
                    nw: round,
                    sw: round,
                    ne: 0,
                    se: 0,
                }
            } else {
                CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: round,
                    se: round,
                }
            };
            painter.rect_filled(handle, corners, color);
            let inset = height * 0.28;
            painter.line_segment(
                [
                    pos2(handle.center().x, handle.top() + inset),
                    pos2(handle.center().x, handle.bottom() - inset),
                ],
                Stroke::new(1.5, palette.surface),
            );
        }
    };
    let playhead_x = x_of(position);
    if let Some(wave) = wave {
        // Waveform, accent up to the playhead.
        let unplayed = lerp(palette.surface, palette.fg, 0.32);
        let color_at = |x: f32| {
            if x <= playhead_x && x >= kept_from {
                palette.accent
            } else {
                unplayed
            }
        };
        let center_y = rect.center().y;
        // Columns start on a whole pixel and are a whole number of pixels
        // apart, so every bar comes out the same width on any display scale.
        let pixels = ui.ctx().pixels_per_point();
        let step = wave_step(pixels);
        let left = (track.left() * pixels).round() / pixels;
        let column = |index: usize| {
            let x = left + (index as f32 + 0.5) * step;
            (x, wave.min + (wave.max - wave.min) * wave.levels[index])
        };
        if wave.filled {
            // One continuous shape: a quad between each pair of columns,
            // coloured per segment so the playhead split stays sharp.
            let mut mesh = Mesh::default();
            for index in 1..wave.levels.len() {
                let ((left_x, left_height), (right_x, right_height)) =
                    (column(index - 1), column(index));
                let color = color_at((left_x + right_x) * 0.5);
                let first = mesh.vertices.len() as u32;
                for (x, bar_height) in [(left_x, left_height), (right_x, right_height)] {
                    mesh.colored_vertex(pos2(x, center_y - bar_height * 0.5), color);
                    mesh.colored_vertex(pos2(x, center_y + bar_height * 0.5), color);
                }
                mesh.add_triangle(first, first + 1, first + 2);
                mesh.add_triangle(first + 1, first + 3, first + 2);
            }
            painter.add(Shape::mesh(mesh));
        } else {
            // A third of each step (at least a pixel) is the gap.
            let step_pixels = (step * pixels).round();
            let bar_width = (step_pixels - (step_pixels / 3.0).round().max(1.0)) / pixels;
            for index in 0..wave.levels.len() {
                let (x, bar_height) = column(index);
                let bar_left = left + index as f32 * step;
                let bar = Rect::from_x_y_ranges(
                    bar_left..=bar_left + bar_width,
                    center_y - bar_height * 0.5..=center_y + bar_height * 0.5,
                );
                painter.rect_filled(bar, CornerRadius::same(1), color_at(x));
            }
        }
        shade_clipped();
        trim_handles(7.0, height, palette.fg);
        painter.rect_filled(
            Rect::from_center_size(pos2(playhead_x, rect.center().y), vec2(2.0, height)),
            CornerRadius::same(1),
            palette.fg,
        );
        return (action, hover);
    }
    painter.rect_filled(track, CornerRadius::same(2), base);
    let played_from = kept_from.max(track.left());
    if playhead_x > played_from {
        let played = Rect::from_x_y_ranges(played_from..=playhead_x, track.y_range());
        painter.rect_filled(played, CornerRadius::same(2), palette.accent);
    }
    shade_clipped();
    trim_handles(8.0, 22.0, palette.accent);
    painter.circle_filled(
        pos2(playhead_x, track.center().y),
        if response.hovered() { 6.0 } else { 5.0 },
        palette.fg,
    );
    (action, hover)
}

const WAVE_STEP: f32 = 3.0;

/// Distance between waveform columns in points: WAVE_STEP rounded to whole
/// pixels at `pixels_per_point`.
fn wave_step(pixels_per_point: f32) -> f32 {
    (WAVE_STEP * pixels_per_point).round().max(2.0) / pixels_per_point
}

/// `texture` drawn to fill `rect`, turned `turns` quarter turns clockwise.
fn turned_image(texture: egui::TextureId, rect: Rect, turns: u8) -> Shape {
    let edit = Edit {
        turns: turns % 4,
        ..Edit::default()
    };
    let mut mesh = Mesh::with_texture(texture);
    let corners = [
        (rect.left_top(), pos2(0.0, 0.0)),
        (rect.right_top(), pos2(1.0, 0.0)),
        (rect.right_bottom(), pos2(1.0, 1.0)),
        (rect.left_bottom(), pos2(0.0, 1.0)),
    ];
    for (pos, point) in corners {
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv: edit.to_uv(point),
            color: Color32::WHITE,
        });
    }
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    Shape::mesh(mesh)
}

/// The rows `top..bottom` (fractions of its height) of an unturned frame,
/// filling `rect`.
fn cropped_rows(texture: egui::TextureId, rect: Rect, top: f32, bottom: f32) -> Shape {
    let mut mesh = Mesh::with_texture(texture);
    mesh.add_rect_with_uv(
        rect,
        Rect::from_min_max(pos2(0.0, top), pos2(1.0, bottom)),
        Color32::WHITE,
    );
    Shape::mesh(mesh)
}

/// YouTube-style thumbnail above the hovered timeline point: the nearest
/// keyframe at or before `time`, with the hovered time under it.
fn hover_preview(
    ctx: &egui::Context,
    player: &mut Player,
    time: f64,
    at: Pos2,
    turns: u8,
    palette: &crate::theme::Palette,
) {
    let thumbnail = player
        .preview_at(time, ctx)
        .map(|texture| (texture.id(), texture.size_vec2()));
    let mut size = thumbnail.map_or(vec2(0.0, 0.0), |(_, size)| size * 0.75);
    if turns % 2 == 1 {
        size = vec2(size.y, size.x);
    }
    egui::Area::new(Id::unique("hover-preview"))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(at - vec2(0.0, 18.0))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(palette.surface)
                .stroke(Stroke::new(1.0, lerp(palette.surface, palette.fg, 0.15)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::same(4))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        if let Some((id, _)) = thumbnail {
                            if turns == 0 {
                                let image = egui::Image::new((id, size))
                                    .corner_radius(CornerRadius::same(7));
                                ui.add(image);
                            } else {
                                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                                ui.painter().add(turned_image(id, rect, turns));
                            }
                        }
                        ui.label(egui::RichText::new(fmt_time(time)).monospace().size(11.0));
                    });
                });
        });
}

/// What a click on the Settings page asks for.
enum SettingsChange {
    MakeDefault,
    List(tags::ListChange),
}

/// A tab of Settings other than Keybinds. `list` is the tag list,
/// `folder` the current folder's tags, `list_input` the tag being typed for
/// the list.
fn settings_ui(
    ui: &mut egui::Ui,
    tab: SettingsTab,
    settings: &mut Settings,
    list: &std::collections::BTreeSet<String>,
    folder: &std::collections::BTreeSet<String>,
    list_input: &mut String,
    is_default: bool,
    subtitles: SubtitleUi<'_>,
    palette: &crate::theme::Palette,
) -> Option<SettingsChange> {
    ui.spacing_mut().interact_size.y = 20.0;
    ui.spacing_mut().slider_width = 160.0;
    let hint = |ui: &mut egui::Ui, text: &str| {
        ui.label(egui::RichText::new(text).color(palette.muted).size(12.0));
    };
    let mut change = None;
    match tab {
        SettingsTab::General => {
            ui.label(egui::RichText::new("Default app").strong());
            if is_default {
                ui.horizontal(|ui| {
                    // Drawn, since not every font has a check mark.
                    let (rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                    paint_icon(ui.painter(), Icon::Check, rect.center(), palette.accent);
                    ui.label("Ommata is default");
                });
            } else {
                ui.horizontal(|ui| {
                    ui.label("Ommata is not default");
                    if hand(ui.button("Set Ommata as default")).clicked() {
                        change = Some(SettingsChange::MakeDefault);
                    }
                });
            }
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Updates").strong());
            hand(ui.checkbox(
                &mut settings.check_updates,
                "Check for updates when Ommata opens",
            ));
            hint(
                ui,
                "Asks GitHub for the newest version number; nothing else is sent.",
            );
        }
        SettingsTab::Tags => {
            ui.label(egui::RichText::new("Quick tags").strong());
            hint(
                ui,
                "Its key adds or removes the tag; / to nest. Change keys in Keybinds.",
            );
            egui::Grid::new("quick-tags")
                .num_columns(4)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    let names = quick_tag_keys(&settings.keys);
                    // Numbered down the left column, then down the right.
                    let rows = settings.quick_tags.len().div_ceil(2);
                    let order = (0..rows).flat_map(|row| [row, row + rows]);
                    for (cell, index) in order.enumerate() {
                        let Some(tag) = settings.quick_tags.get_mut(index) else {
                            ui.end_row();
                            continue;
                        };
                        let key = egui::RichText::new(&names[index])
                            .monospace()
                            .color(palette.accent);
                        ui.add_sized([48.0, 24.0], egui::Label::new(key));
                        let field = tags::TagField {
                            width: 170.0,
                            focus: false,
                            hint: "",
                            clear: false,
                        };
                        let id = Id::unique(("quick tag", index));
                        field.show(ui, id, tag, list, &Default::default());
                        if cell % 2 == 1 {
                            ui.end_row();
                        }
                    }
                });
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Tag list").strong());
            if let Some(list_change) = tags::list_editor(ui, list, list_input, palette) {
                change = Some(SettingsChange::List(list_change));
            }
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Folder tags").strong());
            tags::folder_list(ui, folder, palette);
        }
        SettingsTab::Video => {
            ui.label(egui::RichText::new("Seek bar").strong());
            hand(ui.checkbox(&mut settings.waveform, "Show audio waveform"));
            ui.add_enabled_ui(settings.waveform, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Style");
                    hand(ui.selectable_value(&mut settings.wave_filled, false, "Bars"));
                    hand(ui.selectable_value(&mut settings.wave_filled, true, "Filled"));
                });
                egui::Grid::new("wave-settings")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Min height");
                        ui.add(
                            egui::Slider::new(&mut settings.wave_min, 1.0..=40.0)
                                .suffix(" px")
                                .max_decimals(0),
                        );
                        ui.end_row();
                        ui.label("Max height");
                        ui.add(
                            egui::Slider::new(&mut settings.wave_max, 2.0..=40.0)
                                .suffix(" px")
                                .max_decimals(0),
                        );
                        ui.end_row();
                        ui.label("Smoothing");
                        ui.add(
                            egui::Slider::new(&mut settings.wave_smooth, 0.0..=1.0).max_decimals(2),
                        );
                        ui.end_row();
                    });
            });
            ui.add_space(12.0);
            ui.label(egui::RichText::new("Subtitles").strong());
            subtitle_settings(ui, settings, subtitles, palette);
        }
        SettingsTab::Keybinds => {}
    }
    change
}

/// What Settings' subtitle section needs besides the settings.
struct SubtitleUi<'a> {
    /// The font family the chosen subtitle font draws in now.
    family: FontFamily,
    /// The search in the font list.
    search: &'a mut String,
}

/// The font egui's subtitle family (`fonts::FAMILY`) holds. A font set in
/// one pass is usable from the next, so drawing keeps to the font it had
/// until then.
#[derive(Default)]
struct SubtitleFont {
    /// The font the family holds now.
    active: Option<String>,
    /// The font set this pass.
    pending: Option<String>,
    /// A font that couldn't be loaded, not tried again.
    failed: Option<String>,
}

impl SubtitleFont {
    /// Load `wanted` (a fontconfig family; empty for egui's own) into the
    /// subtitle family once the font list is in.
    fn update(&mut self, ctx: &egui::Context, wanted: &str) {
        if let Some(font) = self.pending.take() {
            self.active = Some(font);
        }
        if wanted.is_empty()
            || self.active.as_deref() == Some(wanted)
            || self.failed.as_deref() == Some(wanted)
        {
            return;
        }
        let Some(installed) = fonts::installed(ctx) else {
            return;
        };
        let loaded = installed
            .iter()
            .find(|font| font.family == wanted)
            .ok_or_else(|| "not installed".to_string())
            .and_then(|font| fonts::definitions(font).map_err(|error| error.to_string()));
        match loaded {
            Ok(definitions) => {
                ctx.set_fonts(definitions);
                self.pending = Some(wanted.to_string());
            }
            Err(error) => {
                eprintln!("ommata: subtitle font {wanted}: {error}");
                self.failed = Some(wanted.to_string());
            }
        }
    }

    /// The family to draw subtitles set in `wanted` with this pass.
    fn family(&self, wanted: &str) -> FontFamily {
        if !wanted.is_empty() && self.active.as_deref() == Some(wanted) {
            FontFamily::Name(fonts::FAMILY.into())
        } else {
            FontFamily::Proportional
        }
    }
}

/// `[r, g, b]` as a colour.
fn rgb([red, green, blue]: [u8; 3]) -> Color32 {
    Color32::from_rgb(red, green, blue)
}

/// Text subtitle `text` laid out at `size` px in `family`, centred, wrapping
/// at `wrap`.
fn subtitle_galley(
    painter: &egui::Painter,
    text: &str,
    size: f32,
    wrap: f32,
    settings: &Settings,
    family: FontFamily,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(
        text.to_string(),
        FontId::new(size, family),
        rgb(settings.subtitle_color),
        wrap,
    );
    job.halign = egui::Align::Center;
    painter.layout_job(job)
}

/// Paint a subtitle `galley` of `size` px into `placed`: its box, its
/// outline, then the text.
fn paint_subtitle(
    painter: &egui::Painter,
    placed: Rect,
    galley: Arc<egui::Galley>,
    size: f32,
    settings: &Settings,
) {
    // A centred job lays out around x = 0.
    let origin = pos2(placed.center().x, placed.top());
    if settings.subtitle_background > 0.0 {
        let pad = size * 0.25;
        painter.rect_filled(
            placed.expand2(vec2(pad * 1.6, pad)),
            CornerRadius::same(4),
            Color32::from_black_alpha((settings.subtitle_background * 255.0).round() as u8),
        );
    }
    if settings.subtitle_outline > 0.0 {
        let width = (size * 0.08).clamp(1.5, 3.5) * settings.subtitle_outline;
        let outline = rgb(settings.subtitle_outline_color);
        for step in 0..12 {
            let angle = step as f32 * std::f32::consts::TAU / 12.0;
            let shift = vec2(angle.cos(), angle.sin()) * width;
            painter.galley_with_override_text_color(origin + shift, galley.clone(), outline);
        }
    }
    painter.galley(origin, galley, Color32::WHITE);
}

/// Settings' subtitle section: font, size, colours, outline and box, with
/// a preview of a line drawn the way the player draws it.
fn subtitle_settings(
    ui: &mut egui::Ui,
    settings: &mut Settings,
    subtitles: SubtitleUi<'_>,
    palette: &crate::theme::Palette,
) {
    egui::Grid::new("subtitle-settings")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            ui.label("Font");
            font_picker(ui, &mut settings.subtitle_font, subtitles.search);
            ui.end_row();
            ui.label("Size");
            ui.add(
                egui::Slider::new(&mut settings.subtitle_size, 0.5..=2.0)
                    .custom_formatter(|size, _| format!("{:.0}%", size * 100.0)),
            );
            ui.end_row();
            ui.label("Colour");
            let mut color = rgb(settings.subtitle_color);
            if ui.color_edit_button_srgba(&mut color).changed() {
                settings.subtitle_color = [color.r(), color.g(), color.b()];
            }
            ui.end_row();
            ui.label("Outline");
            ui.horizontal(|ui| {
                let mut color = rgb(settings.subtitle_outline_color);
                if ui.color_edit_button_srgba(&mut color).changed() {
                    settings.subtitle_outline_color = [color.r(), color.g(), color.b()];
                }
                ui.add(
                    egui::Slider::new(&mut settings.subtitle_outline, 0.0..=3.0)
                        .custom_formatter(|width, _| format!("{:.0}%", width * 100.0)),
                );
            });
            ui.end_row();
            ui.label("Background");
            ui.add(
                egui::Slider::new(&mut settings.subtitle_background, 0.0..=1.0)
                    .custom_formatter(|opacity, _| format!("{:.0}%", opacity * 100.0)),
            );
            ui.end_row();
        });
    // The preview: a line on a stand-in for a film frame, at the size it
    // would have on a picture shown 540 px tall.
    let width = ui.available_width().min(460.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 140.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let mut sky = Mesh::default();
    let (top, bottom) = (
        Color32::from_rgb(92, 128, 170),
        Color32::from_rgb(214, 186, 150),
    );
    sky.colored_vertex(rect.left_top(), top);
    sky.colored_vertex(rect.right_top(), top);
    sky.colored_vertex(rect.right_bottom(), bottom);
    sky.colored_vertex(rect.left_bottom(), bottom);
    sky.add_triangle(0, 1, 2);
    sky.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(sky));
    let size = (540.0 * 0.05 * settings.subtitle_size).max(12.0);
    let galley = subtitle_galley(
        &painter,
        "The quick brown fox jumps\nover the lazy dog",
        size,
        width * 0.85,
        settings,
        subtitles.family,
    );
    let placed = Rect::from_center_size(rect.center(), galley.size());
    paint_subtitle(&painter, placed, galley, size, settings);
    ui.label(
        egui::RichText::new(
            "Subtitles move into the black bars when they fit there. Font, colour, outline \
             and background apply to text subtitles (SubRip, ASS, WebVTT); picture \
             subtitles (Blu-ray, DVD) keep their own look and only change size.",
        )
        .color(palette.muted),
    );
}

/// A button showing the subtitle font that opens a searchable list of the
/// installed fonts. The preview below shows the font picked.
fn font_picker(ui: &mut egui::Ui, font: &mut String, search: &mut String) {
    let label = if font.is_empty() {
        "Ommata's font"
    } else {
        font.as_str()
    };
    let button = hand(ui.button(label));
    egui::Popup::menu(&button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(260.0);
            ui.add(egui::TextEdit::singleline(search).hint_text("Search fonts"));
            let Some(installed) = fonts::installed(ui.ctx()) else {
                ui.label("Listing fonts…");
                return;
            };
            let query = search.to_lowercase();
            egui::ScrollArea::vertical()
                .max_height(280.0)
                .show(ui, |ui| {
                    if query.is_empty()
                        && hand(ui.selectable_label(font.is_empty(), "Ommata's font")).clicked()
                    {
                        font.clear();
                    }
                    for candidate in installed
                        .iter()
                        .filter(|candidate| candidate.family.to_lowercase().contains(&query))
                    {
                        let selected = *font == candidate.family;
                        if hand(ui.selectable_label(selected, &candidate.family)).clicked() {
                            *font = candidate.family.clone();
                        }
                    }
                });
        });
}

/// The memory key of the subtitles button's place, for the screenshot tool.
#[cfg(test)]
const SUBTITLES_BUTTON: &str = "subtitles button";

/// The menu under the player's subtitles button: off or a track; how they
/// look is in Settings. Returns the track picked (`Some(None)` for off), if
/// any.
fn subtitles_menu(
    button: &egui::Response,
    tracks: &[subtitle::Track],
    chosen: Option<usize>,
) -> Option<Option<usize>> {
    let mut picked = None;
    egui::Popup::menu(button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(220.0);
            ui.label(egui::RichText::new("Subtitles").strong());
            if hand(ui.selectable_label(chosen.is_none(), "Off")).clicked() {
                picked = Some(None);
            }
            for (index, track) in tracks.iter().enumerate() {
                let selected = chosen == Some(index);
                if hand(ui.selectable_label(selected, &track.label)).clicked() {
                    picked = Some(Some(index));
                }
            }
        });
    picked
}

/// The first key of each quick tag, or a dash when it has none.
pub(crate) fn quick_tag_keys(keymap: &Keymap) -> [String; 9] {
    std::array::from_fn(|index| {
        keymap
            .keys(Action::QuickTag(index as u8))
            .first()
            .map_or("–".to_string(), ToString::to_string)
    })
}

/// One row of Help's key search: the keys, what they do, their group, and
/// the colour dot of a label action.
struct KeyRow {
    keys: String,
    label: String,
    group: &'static str,
    dot: Option<Color32>,
}

/// Help's key search: every shortcut on a row of its own, filtered and
/// ranked by a fuzzy match of `query` against the keys, the action and its
/// group. Quick tags are listed by their tag, and only when set.
fn keys_overview(
    ui: &mut egui::Ui,
    settings: &Settings,
    query: &mut String,
    room: f32,
    palette: &crate::theme::Palette,
) {
    let keymap = &settings.keys;
    let mut rows = Vec::new();
    for group in keys::GROUPS {
        for action in Action::all().into_iter().filter(|a| a.group() == group) {
            let keys = keymap.keys(action);
            if keys.is_empty() {
                continue;
            }
            let label = match action {
                Action::QuickTag(index) => {
                    let tag = tags::normalize(&settings.quick_tags[usize::from(index)]);
                    if tag.is_empty() {
                        continue;
                    }
                    format!("Quick tag: {tag}")
                }
                _ => action.label(),
            };
            let dot = match action {
                Action::Label(index) => tags::LABELS.get(usize::from(index)).map(|(_, c)| *c),
                _ => None,
            };
            let keys = keys.iter().map(ToString::to_string).collect::<Vec<_>>();
            rows.push(KeyRow {
                keys: keys.join(", "),
                label,
                group,
                dot,
            });
        }
        // Keys that work only in a mode, and can't be changed.
        let fixed: &[(&str, &str)] = match group {
            "Video" => &[("Esc", "Leave trim")],
            "Tags" => &[("Esc", "Close the tag bar")],
            "Photo" => &[("Enter", "Apply crop"), ("Esc", "Leave crop")],
            "View" => &[("Esc", "Leave fullscreen")],
            _ => &[],
        };
        rows.extend(fixed.iter().map(|(keys, label)| KeyRow {
            keys: keys.to_string(),
            label: label.to_string(),
            group,
            dot: None,
        }));
        if group == "Photo" {
            rows.extend(ASPECTS.iter().enumerate().map(|(index, (name, _))| KeyRow {
                keys: (index + 1).to_string(),
                label: format!("Crop shape {name}, while cropping"),
                group,
                dot: None,
            }));
        }
    }
    let search = ui.add(
        egui::TextEdit::singleline(query)
            .hint_text("Search keys")
            .desired_width(f32::INFINITY),
    );
    // Typing on the open page searches straight away.
    if ui.memory(|memory| memory.focused().is_none()) {
        search.request_focus();
    }
    let mut shown: Vec<(i32, &KeyRow)> = rows
        .iter()
        .filter_map(|row| {
            let text = format!("{} {} {}", row.label, row.keys, row.group);
            fuzzy_score(query, &text).map(|score| (score, row))
        })
        .collect();
    // Best match first; ties keep the groups' order.
    shown.sort_by_key(|(score, _)| -score);
    ui.add_space(4.0);
    egui::ScrollArea::vertical()
        .id_salt("key search")
        .max_height(room)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            if shown.is_empty() {
                ui.label(egui::RichText::new("No keys match.").color(palette.muted));
            }
            egui::Grid::new("key search rows")
                .num_columns(3)
                .spacing([14.0, 4.0])
                .striped(false)
                .show(ui, |ui| {
                    for (_, row) in &shown {
                        ui.label(
                            egui::RichText::new(&row.keys)
                                .monospace()
                                .size(11.5)
                                .color(palette.accent),
                        );
                        ui.horizontal(|ui| {
                            if let Some(color) = row.dot {
                                let (dot, _) =
                                    ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                                ui.painter().circle_filled(dot.center(), 5.0, color);
                            }
                            ui.label(egui::RichText::new(&row.label).size(12.5));
                        });
                        ui.label(
                            egui::RichText::new(row.group)
                                .size(11.5)
                                .color(palette.muted),
                        );
                        ui.end_row();
                    }
                });
        });
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new("Change keys and quick tags in Settings.")
            .color(palette.muted)
            .size(12.0),
    );
}

/// How well `query` fuzzily matches `text`, or `None` when it doesn't: each
/// word of the query must appear in order, letters may be skipped. Runs of
/// letters and matches at the start of a word score higher. Case is ignored.
fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut total = 0;
    // Where the previous query word's match ended, to reward words that
    // follow on in the text ("ctrl f" finds "Ctrl+F" first).
    let mut previous_end: Option<usize> = None;
    for word in query.to_lowercase().split_whitespace() {
        let word: Vec<char> = word.chars().collect();
        let mut best: Option<(i32, usize)> = None;
        // Try each place the word's first letter appears, keep the best.
        for start in (0..text.len()).filter(|&i| text[i] == word[0]) {
            let mut score = 0;
            let mut at = start;
            let mut last: Option<usize> = None;
            let mut matched = true;
            for &letter in &word {
                let Some(found) = (at..text.len()).find(|&i| text[i] == letter) else {
                    matched = false;
                    break;
                };
                score += 1;
                match last {
                    Some(p) if p + 1 == found => score += 5,
                    Some(p) => score -= (found - p - 1).min(5) as i32,
                    None => {}
                }
                if found == 0 || !text[found - 1].is_alphanumeric() {
                    score += 8;
                }
                last = Some(found);
                at = found + 1;
            }
            if !matched {
                continue;
            }
            // A whole word, not the start of a longer one.
            if text.get(at).is_none_or(|c| !c.is_alphanumeric()) {
                score += 3;
            }
            if previous_end.is_some_and(|end| start == end + 1) {
                score += 10;
            }
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, at));
            }
        }
        let (score, end) = best?;
        total += score;
        previous_end = Some(end);
    }
    Some(total)
}

/// Every keyboard shortcut, grouped. Clicking a key waits for the new one
/// (`rebinding`); right-clicking takes it away; + adds another key.
/// The keybind list's height: twice the category tabs beside it. Longer
/// categories (Tags) scroll within it, so the page stays small.
fn keybinds_list_height(ui: &egui::Ui) -> f32 {
    let tabs = keys::GROUPS
        .iter()
        .filter(|group| **group != "Save")
        .count() as f32;
    let tab_pane = tabs * KEYBIND_TAB_HEIGHT + (tabs - 1.0) * ui.spacing().item_spacing.y + 8.0;
    2.0 * tab_pane
}

/// Height of a category tab on the Keybinds page.
const KEYBIND_TAB_HEIGHT: f32 = 26.0;

fn keybinds_ui(
    ui: &mut egui::Ui,
    keymap: &mut Keymap,
    rebinding: &mut Option<Rebind>,
    quick_tags: &[String; 9],
    palette: &crate::theme::Palette,
) {
    ui.label(
        egui::RichText::new("Click a key to change it, right-click to remove it.")
            .color(palette.muted)
            .size(12.0),
    );
    // The category picked on the left, kept while Settings is open.
    let id = Id::unique("keybind group");
    let height = keybinds_list_height(ui);
    let mut picked: &str = ui
        .data(|data| data.get_temp(id))
        .filter(|group| *group != "Save")
        .unwrap_or(keys::GROUPS[0]);
    ui.horizontal_top(|ui| {
        // The tab pane on its own background, set apart from the keys.
        egui::Frame::new()
            .fill(palette.surface)
            .corner_radius(6.0)
            .inner_margin(4.0)
            .show(ui, |ui| {
                ui.set_width(90.0);
                ui.set_min_height(height - 8.0);
                ui.vertical(|ui| {
                    // Fixed keys (saving, quitting, Esc) are listed in Help.
                    let editable = keys::GROUPS.into_iter().filter(|group| *group != "Save");
                    for group in editable {
                        let tab = egui::Button::selectable(picked == group, group)
                            .min_size(vec2(90.0, KEYBIND_TAB_HEIGHT));
                        if hand(ui.add(tab)).clicked() {
                            picked = group;
                        }
                    }
                });
            });
        // A separator would take the modal's whole height, which is last
        // frame's size plus spacing, and the window would grow every frame.
        let (line, _) = ui.allocate_exact_size(vec2(17.0, height), Sense::hover());
        let stroke = Stroke::new(1.0, palette.muted.gamma_multiply(0.5));
        ui.painter().vline(line.center().x, line.y_range(), stroke);
        // A fixed height, so the page keeps its size between categories;
        // the list scrolls within it.
        egui::ScrollArea::vertical()
            .id_salt("keybind list")
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([true, false])
            // The row lays out sideways; the list inside runs down.
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    egui::Grid::new(picked)
                        .num_columns(2)
                        .spacing([10.0, 3.0])
                        .min_col_width(150.0)
                        .show(ui, |ui| {
                            for action in Action::all().into_iter().filter(|a| a.group() == picked)
                            {
                                let label = match action {
                                    Action::QuickTag(index) => {
                                        let tag = tags::normalize(&quick_tags[usize::from(index)]);
                                        if tag.is_empty() {
                                            format!("Quick tag {} (not set)", index + 1)
                                        } else {
                                            format!("Tag {tag} on / off")
                                        }
                                    }
                                    _ => action.label(),
                                };
                                ui.label(egui::RichText::new(label).size(12.5));
                                ui.horizontal(|ui| {
                                    keybind_buttons(ui, keymap, rebinding, action, palette);
                                });
                                ui.end_row();
                            }
                        });
                })
            });
    });
    ui.data_mut(|data| data.insert_temp(id, picked));
    ui.add_space(6.0);
    if ui
        .add_enabled(
            !keymap.is_default(),
            egui::Button::new("Restore default keys"),
        )
        .clicked()
    {
        *keymap = Keymap::default();
        *rebinding = None;
    }
}

/// Take the next key press out of this frame's input, so nothing else
/// (like Esc closing the window it's typed in) reacts to it.
fn take_key_press(ctx: &egui::Context) -> Option<(Key, egui::Modifiers)> {
    ctx.input_mut(|input| {
        let index = input
            .events
            .iter()
            .position(|event| matches!(event, egui::Event::Key { pressed: true, .. }))?;
        match input.events.remove(index) {
            egui::Event::Key { key, modifiers, .. } => Some((key, modifiers)),
            _ => None,
        }
    })
}

/// The keys of `action` as buttons, and + to add one.
fn keybind_buttons(
    ui: &mut egui::Ui,
    keymap: &mut Keymap,
    rebinding: &mut Option<Rebind>,
    action: Action,
    palette: &crate::theme::Palette,
) {
    let keys = keymap.keys(action);
    let current = *rebinding;
    let waiting = |slot: Option<usize>| current == Some(Rebind { action, slot });
    for (index, chord) in keys.iter().enumerate() {
        let text = if waiting(Some(index)) {
            egui::RichText::new("Press a key…").color(palette.fg)
        } else {
            egui::RichText::new(chord.to_string())
                .monospace()
                .color(palette.accent)
        };
        let button = hand(ui.button(text)).on_hover_text("Click to change, right-click to remove");
        if button.clicked() {
            *rebinding = Some(Rebind {
                action,
                slot: Some(index),
            });
        }
        if button.secondary_clicked() {
            let mut kept = keys.clone();
            kept.remove(index);
            keymap.set(action, kept);
            *rebinding = None;
        }
    }
    let add = if waiting(None) { "Press a key…" } else { "+" };
    if hand(ui.button(add)).on_hover_text("Add a key").clicked() {
        *rebinding = Some(Rebind { action, slot: None });
    }
}

/// A quiet button at `rect`: an icon and a label, muted until hovered.
fn icon_label_button(
    ui: &mut egui::Ui,
    rect: Rect,
    icon: Icon,
    label: &str,
    palette: &crate::theme::Palette,
) -> egui::Response {
    let response = ui.interact(rect, Id::unique(("icon-label", label)), Sense::click());
    let color = if response.hovered() {
        let fill = ui.visuals().widgets.hovered.weak_bg_fill;
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        palette.fg
    } else {
        palette.muted
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(14.0), color);
    let width = 16.0 + 8.0 + galley.size().x;
    let left = rect.center().x - width / 2.0;
    paint_icon(ui.painter(), icon, pos2(left + 8.0, rect.center().y), color);
    let text_pos = pos2(left + 24.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, color);
    focus_ring(ui, &response);
    hand(response)
}

/// A dialog over the dimmed window, in the start screen's background colour
/// rather than egui's brighter window fill.
fn modal(name: &str, ctx: &egui::Context, palette: &crate::theme::Palette) -> egui::Modal {
    let frame = egui::Frame::popup(&ctx.global_style())
        .fill(palette.bg)
        .inner_margin(20.0);
    egui::Modal::new(Id::unique(name)).frame(frame)
}

/// Show the pointing hand over a clickable widget egui leaves at the arrow.
pub(crate) fn hand(response: egui::Response) -> egui::Response {
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Outline a hand-drawn widget while it has keyboard focus (Tab), as egui
/// does for its own.
pub(crate) fn focus_ring(ui: &egui::Ui, response: &egui::Response) {
    if response.has_focus() {
        let stroke = Stroke::new(1.5, ui.visuals().selection.stroke.color);
        ui.painter().rect_stroke(
            response.rect.expand(2.0),
            CornerRadius::same(8),
            stroke,
            egui::StrokeKind::Outside,
        );
    }
}

/// A button filled with `fill` (accent or danger). egui keeps a custom fill
/// the same on hover, so this one lightens on hover and darkens when pressed.
fn filled_button(
    ui: &mut egui::Ui,
    text: impl Into<String>,
    fill: Color32,
    palette: &crate::theme::Palette,
) -> egui::Response {
    let text = egui::RichText::new(text.into()).color(palette.bg);
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let padding = ui.spacing().button_padding;
    let size = vec2(
        galley.size().x + 2.0 * padding.x,
        (galley.size().y + 2.0 * padding.y).max(ui.spacing().interact_size.y),
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fill = if response.is_pointer_button_down_on() {
        lerp(fill, Color32::BLACK, 0.15)
    } else if response.hovered() {
        lerp(fill, Color32::WHITE, 0.15)
    } else {
        fill
    };
    let radius = ui.visuals().widgets.inactive.corner_radius;
    ui.painter().rect_filled(rect, radius, fill);
    let text_pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(text_pos, galley, palette.bg);
    focus_ring(ui, &response);
    hand(response)
}

fn volume_bar(
    ui: &mut egui::Ui,
    width: f32,
    volume: &mut f32,
    muted: bool,
    palette: &crate::theme::Palette,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 24.0), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 8.0, 4.0));
    let mut changed = false;
    if let Some(pointer) = response
        .interact_pointer_pos()
        .filter(|_| response.dragged() || response.clicked())
    {
        *volume = ((pointer.x - track.left()) / track.width()).clamp(0.0, 1.0);
        changed = true;
    }
    let shown = if muted { 0.0 } else { *volume };
    let x = track.left() + shown * track.width();
    let painter = ui.painter();
    painter.rect_filled(
        track,
        CornerRadius::same(2),
        lerp(palette.surface, palette.fg, 0.18),
    );
    painter.rect_filled(
        Rect::from_x_y_ranges(track.left()..=x, track.y_range()),
        CornerRadius::same(2),
        palette.fg,
    );
    if response.hovered() || response.dragged() {
        painter.circle_filled(pos2(x, track.center().y), 5.0, palette.fg);
    }
    changed
}

/// The largest size with width/height `aspect` that fits in `rect`.
fn aspect_size(rect: Rect, aspect: f32) -> Vec2 {
    let (width, height) = (rect.width(), rect.height());
    if width / height > aspect {
        vec2(height * aspect, height)
    } else {
        vec2(width, width / aspect)
    }
}

/// Shrink `rect` to width/height `aspect` (normalized units), keeping the
/// corner the drag is anchored to fixed.
fn constrain_aspect(rect: Rect, aspect: f32, kind: CropDrag) -> Rect {
    let size = aspect_size(rect, aspect);
    let (anchor_right, anchor_bottom) = match kind {
        CropDrag::Edge { left, top, .. } => (left, top),
        CropDrag::New(anchor) => (anchor.x > rect.center().x, anchor.y > rect.center().y),
        CropDrag::Move => (false, false),
    };
    let x = if anchor_right {
        rect.max.x - size.x
    } else {
        rect.min.x
    };
    let y = if anchor_bottom {
        rect.max.y - size.y
    } else {
        rect.min.y
    };
    Rect::from_min_size(pos2(x, y), size)
}

/// Which crop edges a pointer at `pointer` grabs: within `hit` px of an edge
/// line, and along that edge's extent. Two edges at once means a corner.
fn crop_edges(screen: Rect, pointer: Pos2, hit: f32) -> CropDrag {
    let near = |position: f32, edge: f32| (position - edge).abs() < hit;
    let inside_y = pointer.y > screen.top() - hit && pointer.y < screen.bottom() + hit;
    let inside_x = pointer.x > screen.left() - hit && pointer.x < screen.right() + hit;
    CropDrag::Edge {
        left: near(pointer.x, screen.left()) && inside_y,
        right: near(pointer.x, screen.right()) && inside_y,
        top: near(pointer.y, screen.top()) && inside_x,
        bottom: near(pointer.y, screen.bottom()) && inside_x,
    }
}

const ASPECTS: [(&str, Option<f32>); 5] = [
    ("Free", None),
    ("1:1", Some(1.0)),
    ("4:3", Some(4.0 / 3.0)),
    ("3:2", Some(1.5)),
    ("16:9", Some(16.0 / 9.0)),
];

/// Largest centered rect inside `rect` with pixel aspect `aspect`, for an
/// image of pixel size `size` (`rect` is normalized).
fn fit_aspect_centered(rect: Rect, aspect: f32, size: [usize; 2]) -> Rect {
    let normalized = aspect / (size[0] as f32 / size[1] as f32);
    Rect::from_center_size(rect.center(), aspect_size(rect, normalized))
}

/// `size` scaled to fit centered in `area`, at most `max_scale`.
fn centered_text(ui: &egui::Ui, rect: Rect, text: &str, color: Color32) {
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(15.0),
        color,
    );
}

/// Horizontal padding inside the bars.
const BAR_MARGIN: f32 = 10.0;

/// Space kept above and below subtitles moved into a letterbox bar.
const BAR_PADDING: f32 = 6.0;

/// How long a waveform from the cache takes to sweep across the seek bar.
const WAVE_REVEAL_SECS: f32 = 1.2;

/// The side of an icon button.
const ICON_SIZE: f32 = 28.0;
/// The width of the player's volume bar.
const VOLUME_WIDTH: f32 = 80.0;
/// The gap between items on the player's bar.
const BAR_GAP: f32 = 6.0;

fn bar_frame(palette: &crate::theme::Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.surface.gamma_multiply(0.94))
        .stroke(Stroke::new(1.0, lerp(palette.surface, palette.fg, 0.10)))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::symmetric(BAR_MARGIN as i8, 6))
        .shadow(egui::Shadow {
            offset: [0, 4],
            blur: 16,
            spread: 0,
            color: Color32::from_black_alpha(60),
        })
}

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    Play,
    Pause,
    RotateLeft,
    RotateRight,
    Flip,
    Crop,
    /// A pencil: the edit tools.
    Edit,
    Trash,
    Fullscreen,
    ExitFullscreen,
    Volume,
    Muted,
    Settings,
    Trim,
    Tag,
    /// A circle with a slash: the file is rejected.
    Reject,
    Help,
    /// A tick: something is already done.
    Check,
    /// A screen with two lines of text: subtitles.
    Subtitles,
    /// A scribbled line ending in an arrowhead: the annotation tools.
    Markup,
    /// A pencil: the freehand tool.
    Pencil,
    Highlighter,
    /// A diagonal line with an arrowhead.
    LineTool,
    /// A square and a circle.
    ShapeTool,
    /// An eraser block: removes whole marks.
    Eraser,
    /// A dashed circle, the brush that rubs out part of a mark.
    Rub,
}

/// Icons are drawn as vector paths: no icon font to ship, crisp at any scale.
fn icon(ui: &mut egui::Ui, icon: Icon, tip: &str) -> egui::Response {
    icon_toggle(ui, icon, false, tip)
}

/// Icon button that stays highlighted while `selected` (a mode is on).
pub(crate) fn icon_toggle(
    ui: &mut egui::Ui,
    icon: Icon,
    selected: bool,
    tip: &str,
) -> egui::Response {
    icon_button(ui, icon, selected, None, tip)
}

/// Icon button drawn in `color` instead of the text colour, when given.
pub(crate) fn icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    selected: bool,
    color: Option<Color32>,
    tip: &str,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(ICON_SIZE), Sense::click());
    let visuals = ui.style().interact(&response);
    if selected {
        let fill = ui.visuals().selection.bg_fill;
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), visuals.weak_bg_fill);
    }
    let color = color.unwrap_or(visuals.fg_stroke.color);
    paint_icon(ui.painter(), icon, rect.center(), color);
    focus_ring(ui, &response);
    hand(response).on_hover_text(tip)
}

/// Draw `icon` centred on `center`, about 16 px across.
pub(crate) fn paint_icon(painter: &egui::Painter, icon: Icon, center: Pos2, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    let at = |x: f32, y: f32| center + vec2(x, y);
    let arc = |clockwise: bool| {
        // 270° arc with an arrowhead at its open end.
        let radius = 6.0_f32;
        let (first, last) = (-0.25 * std::f32::consts::PI, 1.25 * std::f32::consts::PI);
        let points: Vec<Pos2> = (0..=24)
            .map(|i| {
                let angle = first + (last - first) * i as f32 / 24.0;
                let x = if clockwise { -angle.cos() } else { angle.cos() };
                at(x * radius, -angle.sin() * radius)
            })
            .collect();
        let end = points[0];
        painter.add(Shape::line(points, stroke));
        let side = if clockwise { 1.0 } else { -1.0 };
        painter.add(Shape::convex_polygon(
            vec![
                end + vec2(-3.5 * side, -3.5),
                end + vec2(1.5 * side, -0.5),
                end + vec2(-3.0 * side, 1.5),
            ],
            color,
            Stroke::NONE,
        ));
    };
    match icon {
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![at(-4.0, -6.5), at(6.5, 0.0), at(-4.0, 6.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Pause => {
            for x in [-3.5, 3.5] {
                painter.rect_filled(
                    Rect::from_center_size(at(x, 0.0), vec2(3.0, 12.0)),
                    CornerRadius::same(1),
                    color,
                );
            }
        }
        Icon::RotateLeft => arc(true),
        Icon::RotateRight => arc(false),
        Icon::Flip => {
            painter.add(Shape::convex_polygon(
                vec![at(-1.8, -6.0), at(-1.8, 6.0), at(-7.5, 6.0)],
                color,
                Stroke::NONE,
            ));
            painter.add(Shape::closed_line(
                vec![at(1.8, -6.0), at(1.8, 6.0), at(7.5, 6.0)],
                stroke,
            ));
            painter.add(Shape::dashed_line(
                &[at(0.0, -8.0), at(0.0, 8.0)],
                Stroke::new(1.0, color),
                2.0,
                2.0,
            ));
        }
        Icon::Crop => {
            painter.add(Shape::line(
                vec![at(-4.0, -8.0), at(-4.0, 4.0), at(8.0, 4.0)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![at(-8.0, -4.0), at(4.0, -4.0), at(4.0, 8.0)],
                stroke,
            ));
        }
        Icon::Edit | Icon::Pencil => {
            // A pencil on the diagonal, with the line where its tip begins.
            let outline = vec![
                at(-7.0, 7.0),
                at(-3.3, 6.4),
                at(3.8, -0.6),
                at(0.6, -3.8),
                at(-6.4, 3.3),
            ];
            painter.add(Shape::closed_line(outline, stroke));
            painter.line_segment([at(-3.3, 6.4), at(-6.4, 3.3)], stroke);
        }
        Icon::Markup => {
            let curve: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let x = -7.0 + 12.0 * i as f32 / 16.0;
                    at(x, 2.0 + 3.5 * (i as f32 * 0.8).sin())
                })
                .collect();
            let end = curve[curve.len() - 1];
            painter.add(Shape::line(curve, stroke));
            painter.add(Shape::convex_polygon(
                vec![end + vec2(2.0, -4.0), end + vec2(5.5, 0.5), end + vec2(1.0, 3.5)],
                color,
                Stroke::NONE,
            ));
            painter.circle_filled(at(-5.0, -5.0), 1.6, color);
        }
        Icon::Highlighter => {
            // A slanted marker over the line it drew.
            painter.add(Shape::closed_line(
                vec![at(-1.0, -7.5), at(5.5, -1.0), at(1.0, 3.5), at(-5.5, -3.0)],
                stroke,
            ));
            painter.add(Shape::line(vec![at(-5.5, -3.0), at(-5.5, 1.0), at(-1.0, 3.5)], stroke));
            painter.rect_filled(
                Rect::from_min_size(at(-7.5, 5.5), vec2(15.0, 3.0)),
                CornerRadius::same(1),
                color.gamma_multiply(0.55),
            );
        }
        Icon::LineTool => {
            painter.line_segment([at(-7.0, 7.0), at(4.0, -4.0)], stroke);
            painter.add(Shape::convex_polygon(
                vec![at(7.5, -7.5), at(1.5, -6.0), at(6.0, -1.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::ShapeTool => {
            painter.rect_stroke(
                Rect::from_min_size(at(-8.0, -8.0), vec2(10.0, 10.0)),
                CornerRadius::same(1),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.circle_stroke(at(3.0, 3.0), 5.0, stroke);
        }
        Icon::Eraser => {
            painter.add(Shape::closed_line(
                vec![at(-7.0, 2.0), at(0.0, -6.0), at(7.0, 1.0), at(0.0, 8.0)],
                stroke,
            ));
            painter.line_segment([at(-3.2, 5.0), at(3.4, -1.8)], stroke);
            painter.line_segment([at(-1.0, 8.0), at(7.5, 8.0)], Stroke::new(1.2, color));
        }
        Icon::Rub => {
            painter.add(Shape::dashed_line(
                &(0..=24)
                    .map(|i| {
                        let angle = std::f32::consts::TAU * i as f32 / 24.0;
                        at(angle.cos() * 6.5, angle.sin() * 6.5)
                    })
                    .collect::<Vec<_>>(),
                stroke,
                2.5,
                2.0,
            ));
            painter.circle_filled(at(0.0, 0.0), 1.4, color);
        }
        Icon::Trash => {
            painter.line_segment([at(-6.5, -4.5), at(6.5, -4.5)], stroke);
            painter.add(Shape::line(
                vec![at(-2.5, -4.5), at(-2.5, -7.0), at(2.5, -7.0), at(2.5, -4.5)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![at(-5.0, -4.5), at(-4.0, 7.0), at(4.0, 7.0), at(5.0, -4.5)],
                stroke,
            ));
            for x in [-1.5, 1.5] {
                painter.line_segment([at(x, -1.5), at(x, 4.0)], Stroke::new(1.2, color));
            }
        }
        Icon::ExitFullscreen => {
            // The corners turned inward.
            for (x_sign, y_sign) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let corner = at(3.0 * x_sign, 3.0 * y_sign);
                painter.add(Shape::line(
                    vec![
                        corner + vec2(0.0, 4.0 * y_sign),
                        corner,
                        corner + vec2(4.0 * x_sign, 0.0),
                    ],
                    stroke,
                ));
            }
        }
        Icon::Fullscreen => {
            for (x_sign, y_sign) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let corner = at(7.0 * x_sign, 7.0 * y_sign);
                painter.add(Shape::line(
                    vec![
                        corner - vec2(0.0, 4.0 * y_sign),
                        corner,
                        corner - vec2(4.0 * x_sign, 0.0),
                    ],
                    stroke,
                ));
            }
        }
        Icon::Trim => {
            // Scissors: two finger loops, blades crossing above them.
            for side in [-1.0, 1.0] {
                painter.circle_stroke(at(4.0 * side, 5.0), 2.6, stroke);
                painter.line_segment([at(2.4 * side, 3.0), at(-4.5 * side, -7.5)], stroke);
            }
        }
        Icon::Tag => {
            // A luggage tag: pointed on the right, with its hole.
            let outline = vec![
                at(-7.0, -5.0),
                at(2.0, -5.0),
                at(7.5, 0.0),
                at(2.0, 5.0),
                at(-7.0, 5.0),
            ];
            painter.add(Shape::closed_line(outline, stroke));
            painter.circle_stroke(at(2.0, 0.0), 1.4, stroke);
        }
        Icon::Reject => {
            painter.circle_stroke(center, 7.0, stroke);
            painter.line_segment([at(-4.9, 4.9), at(4.9, -4.9)], stroke);
        }
        Icon::Check => {
            let stroke = Stroke::new(2.2, color);
            painter.add(Shape::line(
                vec![at(-5.5, 0.5), at(-1.5, 4.5), at(6.0, -4.5)],
                stroke,
            ));
        }
        Icon::Help => {
            painter.circle_stroke(center, 7.5, stroke);
            // A drawn "?" in the same stroke as the ring: a hook over the
            // top, a short stem, and a dot.
            let hook: Vec<Pos2> = (0..=10)
                .map(|step| {
                    let angle = -std::f32::consts::PI * (1.0 - 1.25 * step as f32 / 10.0);
                    at(2.6 * angle.cos(), -2.0 + 2.6 * angle.sin())
                })
                .chain([at(0.0, 1.4), at(0.0, 2.0)])
                .collect();
            painter.add(Shape::line(hook, stroke));
            painter.circle_filled(at(0.0, 4.4), 1.1, color);
        }
        Icon::Settings => {
            painter.circle_stroke(center, 3.0, stroke);
            for i in 0..8 {
                let angle = i as f32 * std::f32::consts::FRAC_PI_4;
                let direction = vec2(angle.cos(), angle.sin());
                let tooth = [center + direction * 5.5, center + direction * 8.0];
                painter.line_segment(tooth, Stroke::new(2.4, color));
            }
            painter.circle_stroke(center, 6.0, stroke);
        }
        Icon::Subtitles => {
            painter.rect_stroke(
                Rect::from_center_size(center, vec2(17.0, 13.0)),
                2.5,
                stroke,
                egui::StrokeKind::Middle,
            );
            for (y, gap) in [(0.5, 1.5), (3.5, -1.5)] {
                painter.line_segment([at(-5.0, y), at(gap - 1.0, y)], stroke);
                painter.line_segment([at(gap + 1.0, y), at(5.0, y)], stroke);
            }
        }
        Icon::Volume | Icon::Muted => {
            painter.add(Shape::convex_polygon(
                vec![
                    at(-7.5, -2.5),
                    at(-4.5, -2.5),
                    at(0.0, -6.5),
                    at(0.0, 6.5),
                    at(-4.5, 2.5),
                    at(-7.5, 2.5),
                ],
                color,
                Stroke::NONE,
            ));
            if matches!(icon, Icon::Muted) {
                painter.line_segment([at(3.0, -3.0), at(8.0, 3.0)], stroke);
                painter.line_segment([at(3.0, 3.0), at(8.0, -3.0)], stroke);
            } else {
                for radius in [4.0_f32, 7.5] {
                    let points: Vec<Pos2> = (0..=12)
                        .map(|i| {
                            let angle = -0.9 + 1.8 * i as f32 / 12.0;
                            at(angle.cos() * radius, angle.sin() * radius)
                        })
                        .collect();
                    painter.add(Shape::line(points, stroke));
                }
            }
        }
    }
}

fn toggle_fullscreen(ctx: &egui::Context) {
    let fullscreen = ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
}

/// Shorten `text` to `max` characters by cutting out its middle.
pub(crate) fn ellipsize(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max / 2).collect();
    let tail: String = text
        .chars()
        .rev()
        .take(max / 2 - 1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

/// `m:ss.t`, or `h:mm:ss` from an hour up.
fn fmt_time(time: f64) -> String {
    let total = time.max(0.0) as u64;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod save_tests {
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
#[path = "../tools/screenshots.rs"]
mod screenshots;

//! Video playback: one FFmpeg decode thread feeds RGBA frames and f32 audio to the
//! UI thread and a cpal output stream. The decoder sleeps on a condvar whenever
//! its queues are full, so a paused video costs no CPU.

use crate::grain::Grain;
use crate::hwaccel;
use crate::nvdec::{self, NvdecDevice};
use crate::subtitle::{StreamDecoder, Subtitles};
use crate::vaapi::{self, VaDevice, VaDisplay, VaFrame};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ffmpeg_next as ff;
use ommata_core::bitmap::Bitmap;
use ommata_core::ffmpeg::{
    AudioConverter, Scaler, display_turns, start_time, to_bitmap, turn_image, video_stream,
};
use ommata_core::lock;
use ommata_core::readahead::{self, Fill, ReadAhead};
use ommata_core::waker::Waker;
use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

mod audio;
mod cache;
mod decode;
mod length;
mod letterbox;
use self::audio::*;
use self::cache::*;
pub(crate) use self::decode::Hardware;
pub use self::decode::poster;
use self::decode::*;
use self::length::*;
pub use self::letterbox::PictureArea;
use self::letterbox::*;

/// Decode threads of dropped players that may still be closing their decoder.
static CLOSING: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// Wait up to `limit` for the decoders of dropped players to close. Call this
/// before the process exits: exiting runs the GPU driver's own cleanup, which
/// crashes when a decode thread is still closing its decoder (#70).
pub fn finish_closing(limit: Duration) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline && lock(&CLOSING).iter().any(|thread| !thread.is_finished()) {
        std::thread::sleep(Duration::from_millis(2));
    }
}

const MAX_FRAMES: usize = 4;
/// Memory the video queue may grow to while audio is starving. Cameras
/// interleave audio in large chunks, so reaching the next audio can mean
/// decoding well ahead in the video; capping at MAX_FRAMES there would starve
/// the audio clock and stall playback.
const MAX_QUEUE_BYTES: usize = 320 << 20;
const MAX_AUDIO_SECS: f64 = 0.5;
/// A video on a network share that runs dry pauses until this much of it is
/// buffered, then plays on smoothly; each time it runs dry again, it buffers
/// twice as long, up to `MAX_BUFFER_SECS`, so a slow link pauses less often.
const BUFFER_SECS: f64 = 6.0;
const MAX_BUFFER_SECS: f64 = 30.0;
/// Buffering starts only when less than this is buffered: playback that is
/// late with plenty buffered is waiting on the decoder, not the network.
const LOW_BUFFER_SECS: f64 = 1.0;

/// Stream facts known once the file is open.
pub struct Info {
    pub duration: f64,
    pub size: [usize; 2],
    pub fps: f64,
    /// Quarter turns clockwise the file asks its picture to be shown at.
    pub turns: u8,
    audio_rate: Option<u32>,
    /// Average bytes per second of the file, for turning buffered bytes
    /// into seconds.
    byte_rate: f64,
}

impl Picture {
    fn bytes(&self) -> usize {
        match self {
            Self::Cpu(image) => image.bytes(),
            Self::Gpu(frame) => frame.bytes(),
        }
    }
}

#[derive(Clone, Copy)]
struct Seek {
    time: f64,
    exact: bool,
}

/// Active drag decodes this far past the pointer, so small steps right are
/// already in the cache.
const LOOKAHEAD: f64 = 0.5;
/// While catching up to a far drag target, frames this far behind it are only
/// converted for display every CATCHUP_EVERY (the rest are decoded, not shown).
const CATCHUP_WINDOW: f64 = 0.5;
const CATCHUP_EVERY: Duration = Duration::from_millis(33);
/// A pointer unchanged this long has stopped: the screen then holds its frame
/// until the exact one for the pointer is decoded.
const DRAG_SETTLE: Duration = Duration::from_millis(150);
/// A forward jump shorter than this keeps decoding instead of seeking.
const CONTINUE_WITHIN: f64 = 3.0;
/// Packets this far before the drag target skip non-reference frames: nothing
/// shows them, and nothing else needs them to decode.
const NONREF_BEFORE: f64 = 0.3;
/// Drag cache budget; freed when playback resumes.
const CACHE_BYTES: usize = 768 << 20;
/// Active-drag frames are cached at most this wide: on a HiDPI screen a
/// window-size 4K frame is ~19 MB, which would leave room for under a second.
/// Releasing the drag re-decodes the frame at full size.
const DRAG_MAX_WIDTH: u32 = 1280;
/// When idle during a drag, fill uncached frames this far before the pointer
/// so dragging left is served from the cache too.
const PREFETCH_BACK: f64 = 4.0;
/// VA-API surfaces the decoder allocates beyond its own references: every
/// GPU frame queued for playback or waiting in the drag cache holds one, and
/// running out stops decoding. The two limits below stay under it.
const EXTRA_SURFACES: i32 = 32;
const MAX_GPU_QUEUE: usize = 12;
const MAX_PENDING: usize = 12;

/// Active-drag state the UI hands the decoder: no serials or flushes, just
/// where the pointer is now.
#[derive(Clone, Copy, Default)]
struct Drag {
    active: bool,
    target: f64,
}

/// A cached frame ready to show.
enum Shown {
    Cpu(Arc<Bitmap>),
    Texture(Texture),
}

/// A texture a `Screen` made for one cached frame. The player only stores
/// it and hands it back; the screen knows what is inside.
pub type Texture = Arc<dyn Any + Send + Sync>;

/// Where a player's frames are drawn: implemented by whatever owns the
/// window and the graphics device, so decoding needs neither.
pub trait Screen {
    /// Draw a picture from system memory.
    fn show_image(&mut self, image: &Bitmap);
    /// Draw a decoded surface straight from the GPU. An error means the GPU
    /// path cannot be used for this file.
    fn show_surface(&mut self, frame: VaFrame) -> Result<(), String>;
    /// Draw a texture made by `new_texture` and filled by `convert`.
    fn show_texture(&mut self, texture: &Texture);
    /// An empty texture of `width`×`height` for `convert` to fill, and the
    /// bytes it takes. An error means there is no GPU to make one on.
    fn new_texture(&mut self, width: u32, height: u32) -> Result<(Texture, usize), String>;
    /// Convert `frame` to RGB into `target`, then free the surface.
    fn convert(&mut self, frame: VaFrame, target: &Texture) -> Result<(), String>;
    /// The GPU path failed: stop offering it.
    fn gpu_failed(&mut self);
}

#[derive(Default)]
/// What the player and its decoder thread share, behind `Shared::state`.
///
/// The protocol: the player asks for a seek (`Shared::request_seek`), which
/// raises `serial`, drops the queued frames and wakes the decoder. The
/// decoder takes the request, decodes frames stamped with that serial and
/// queues them; frames of an older serial are dropped on both sides. The
/// queue stays a mutex and a condition variable because its limits count
/// bytes and audio, which a channel can't express. Everything else goes
/// through the methods on `Shared` below, so the locking lives here.
struct State {
    frames: VecDeque<VideoFrame>,
    seek: Option<Seek>,
    serial: u64,
    quit: bool,
    eof: bool,
    info: Option<Result<Arc<Info>, String>>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    audio: Audio,
    /// On-screen size in physical pixels (width << 32 | height); frames are scaled down
    /// to it so 4K video doesn't upload 33 MB per frame into a small window.
    target: AtomicU64,
    drag: Mutex<Drag>,
    cache: Mutex<FrameCache>,
    /// Set when the GPU path failed: the decoder then copies VA-API frames
    /// into system memory instead of handing over surfaces.
    cpu_only: AtomicBool,
    /// Length in seconds as f64 bits, counted by reading the whole file when
    /// the container doesn't say (raw streams) or only guesses from the
    /// bitrate (ADTS AAC); 0 until known.
    length: AtomicU64,
    /// The read-ahead buffer of a file on a network share.
    fill: Mutex<Option<Arc<Fill>>>,
    /// Set when the player closes, so a read waiting on the network gives up.
    closing: Arc<AtomicBool>,
    subtitles: Arc<Subtitles>,
    /// The film's part of the frame, once found: a letterboxed or
    /// pillarboxed film's picture without its bars.
    area: Mutex<Option<PictureArea>>,
    /// The frame on screen (or the seek target), for measuring the bars.
    playhead: AtomicU64,
    /// Set by a seek: the bars are measured again at once.
    sought: AtomicBool,
}

impl Shared {
    /// Ask the decoder for a seek: a new serial, no queued frames, and the
    /// decoder woken. Returns the serial the new frames will carry.
    fn request_seek(&self, time: f64, exact: bool) -> u64 {
        let mut state = lock(&self.state);
        state.serial += 1;
        state.seek = Some(Seek { time, exact });
        state.frames.clear();
        state.eof = false;
        let serial = state.serial;
        drop(state);
        self.wake.notify_all();
        serial
    }

    /// Tell the decoder to stop, and give up any wait on the network.
    fn quit(&self) {
        lock(&self.state).quit = true;
        self.closing.store(true, Relaxed);
        self.wake.notify_all();
    }

    /// Drop the frames nobody will show. The last GPU frame closes the driver,
    /// so it must not wait for the letterbox thread, which can outlive the
    /// decoder and is not waited for on exit (`finish_closing`).
    fn drop_frames(&self) {
        let frames = std::mem::take(&mut lock(&self.state).frames);
        drop(frames);
        lock(&self.cache).clear();
    }

    /// Whether the decoder has read to the end of the file.
    fn at_eof(&self) -> bool {
        lock(&self.state).eof
    }

    /// The decoder has read to the end of the file.
    fn mark_eof(&self) {
        lock(&self.state).eof = true;
    }

    /// The decoder opened the file: its stream details, or why it couldn't.
    fn set_info(&self, info: Result<Arc<Info>, String>) {
        lock(&self.state).info = Some(info);
    }

    /// The stream details, once, when the decoder has set them.
    fn take_info(&self) -> Option<Result<Arc<Info>, String>> {
        lock(&self.state).info.take()
    }
}

/// One open video: decode thread, audio output and the frame on screen.
pub struct Player {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    stream: Option<cpal::Stream>,
    pub info: Option<Arc<Info>>,
    pub error: Option<String>,
    /// A frame has been drawn on the screen.
    shown: bool,
    /// Copy of the last CPU frame shown, for comparing paths in tests.
    #[cfg(test)]
    last_cpu: Option<Bitmap>,
    serial: u64,
    pub position: f64,
    pub paused: bool,
    /// Wall clock: media time `base` at instant `since` (None while paused).
    base: f64,
    since: Option<Instant>,
    /// The time a `pair::Pair` told the player; its own clock is out of use then.
    driven: Option<f64>,
    /// Show the next frame even while paused (after a seek or frame step).
    want_frame: bool,
    /// Active drag in progress (paused): show the cached frame for `scrub_time`.
    scrubbing: bool,
    scrub_time: f64,
    /// When `scrub_time` last changed.
    scrub_moved: Instant,
    /// Time of the frame currently on screen.
    pub frame_pts: f64,
    pub volume: f32,
    pub muted: bool,
    /// Playback holds frames past this time back (a trim's out point).
    pub stop: Option<f64>,
    /// Held still while a file on a network share buffers.
    buffering: bool,
    /// The file is on a network share: no extra readers beside the decoder.
    remote: bool,
    /// Seconds to buffer before playing on.
    buffer_goal: f64,
    /// Where playback last started from (open or seek).
    played_from: f64,
    path: PathBuf,
    preview: Option<crate::preview::Preview>,
}

impl Player {
    /// Open `path` and start decoding; `waker` is called as frames arrive.
    /// With `use_gpu`, frames decode on the GPU and stay there.
    pub fn open(path: PathBuf, waker: &Waker, use_gpu: bool) -> Self {
        let path_for_preview = path.clone();
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            audio: Audio::default(),
            target: AtomicU64::new(0),
            drag: Mutex::default(),
            cache: Mutex::default(),
            cpu_only: AtomicBool::new(false),
            length: AtomicU64::new(0),
            fill: Mutex::default(),
            closing: Arc::default(),
            subtitles: Arc::default(),
            area: Mutex::default(),
            playhead: AtomicU64::new(0),
            sought: AtomicBool::new(true),
        });
        let (thread_shared, thread_waker) = (shared.clone(), waker.clone());
        let thread = std::thread::Builder::new()
            .name("decode".into())
            .spawn(move || {
                if let Err(error) = decode(&path, &thread_shared, &thread_waker, use_gpu) {
                    eprintln!("ommata: decode {}: {error}", path.display());
                    let mut state = lock(&thread_shared.state);
                    if state.info.is_none() {
                        state.info = Some(Err(error.to_string()));
                    }
                    state.eof = true;
                }
                if lock(&thread_shared.state).quit {
                    thread_shared.drop_frames();
                }
                thread_waker.wake();
            });
        // Find a letterbox's bars on the side; a network share is spared
        // the extra reads.
        let remote = readahead::is_remote(&path_for_preview);
        if !remote {
            let (area_shared, area_path) = (shared.clone(), path_for_preview.clone());
            let _ = std::thread::Builder::new()
                .name("letterbox".into())
                .spawn(move || {
                    watch_letterbox(&area_path, &area_shared);
                });
        }
        let (thread, error) = match thread {
            Ok(handle) => (Some(handle), None),
            Err(error) => (None, Some(format!("can't start decoder: {error}"))),
        };
        Self {
            shared,
            thread,
            stream: None,
            info: None,
            error,
            shown: false,
            #[cfg(test)]
            last_cpu: None,
            serial: 0,
            position: 0.0,
            paused: false,
            base: 0.0,
            since: None,
            driven: None,
            want_frame: true,
            scrubbing: false,
            scrub_time: 0.0,
            scrub_moved: Instant::now(),
            frame_pts: 0.0,
            volume: 1.0,
            muted: false,
            stop: None,
            buffering: false,
            remote,
            buffer_goal: BUFFER_SECS,
            played_from: 0.0,
            path: path_for_preview,
            preview: None,
        }
    }

    /// Stop playback and return the threads still reading the file (decoder
    /// and hover previews). They exit on their own; a caller about to rename
    /// or delete the file waits for them, since a network share (SMB) refuses
    /// to while the file is open.
    pub fn close(mut self) -> Vec<std::thread::JoinHandle<()>> {
        let mut threads: Vec<_> = self.thread.take().into_iter().collect();
        threads.extend(
            self.preview
                .as_mut()
                .and_then(crate::preview::Preview::take_thread),
        );
        // Dropping `self` here tells both threads to stop.
        threads
    }

    /// The film's part of the frame without baked-in black bars, once found.
    pub fn picture_area(&self) -> Option<PictureArea> {
        *lock(&self.shared.area)
    }

    /// The video's subtitle tracks (known once it is open) and their cues.
    pub fn subtitles(&self) -> &Arc<Subtitles> {
        &self.shared.subtitles
    }

    /// Show subtitle track `index`, or none. A track of the file itself fills
    /// in as it is read, so playback steps back to the last keyframe to pick
    /// up the line already showing.
    pub fn choose_subtitles(&mut self, index: Option<usize>) {
        self.shared.subtitles.choose(index);
        if self.shared.subtitles.stream().is_some() {
            let (position, paused) = (self.shown_time(), self.paused);
            self.seek(position, true);
            self.set_paused(paused);
        }
    }

    /// Set the on-screen size in physical pixels that frames are scaled to.
    pub fn set_target(&self, width: u32, height: u32) {
        self.shared
            .target
            .store((u64::from(width) << 32) | u64::from(height), Relaxed);
    }

    /// Hover thumbnail (nearest earlier keyframe) for `time`. The preview
    /// decoder starts on first use.
    pub fn preview_at(&mut self, time: f64, waker: &Waker) -> Option<crate::preview::Thumb> {
        if !self.has_video() {
            return None;
        }
        let path = &self.path;
        self.preview
            .get_or_insert_with(|| crate::preview::Preview::spawn(path.clone(), waker.clone()))
            .at(time)
    }

    /// Whether a frame has been drawn yet.
    pub fn has_frame(&self) -> bool {
        self.shown
    }

    fn clock(&self) -> f64 {
        self.driven.unwrap_or_else(|| {
            self.base
                + self
                    .since
                    .map_or(0.0, |since| since.elapsed().as_secs_f64())
        })
    }

    /// Follow someone else's clock from now on: it is `time`, which may lie
    /// before the video's start or past its end. The audio plays only while
    /// `sounding`; it never moves the clock.
    pub(crate) fn drive(&mut self, time: f64, paused: bool, sounding: bool) {
        if self.paused && !paused {
            // Watching doesn't need the drag cache; don't hold its memory.
            lock(&self.shared.cache).clear();
        }
        self.paused = paused;
        self.driven = Some(time);
        let silent = !sounding || self.buffering;
        self.shared.audio.paused.store(silent, Relaxed);
    }

    /// Whether a driven player can keep up with its clock. One that ran dry
    /// (`resuming`) must first have its queue filled again, so playback
    /// doesn't stop and go with every frame.
    pub(crate) fn is_ready(&self, resuming: bool) -> bool {
        if self.want_frame || self.buffering {
            return false;
        }
        let state = lock(&self.shared.state);
        let queued = state
            .frames
            .iter()
            .filter(|frame| frame.serial == self.serial)
            .count();
        if state.eof {
            return true;
        }
        if resuming {
            // The decoder also stops ahead of a full queue when it has read
            // plenty of audio.
            return queued >= MAX_FRAMES
                || (queued > 0 && self.shared.audio.queued_secs() > MAX_AUDIO_SECS);
        }
        let fps = self.info.as_ref().map_or(30.0, |info| info.fps);
        queued > 0 || self.clock() < self.frame_pts + 1.5 / fps
    }

    /// Where the audio output is in the file, while it has audio to play.
    pub(crate) fn audio_time(&self) -> Option<f64> {
        let audio = &self.shared.audio;
        (self.stream.is_some() && audio.queued.load(Relaxed) > 0).then(|| audio.pos())
    }

    fn set_clock(&mut self, time: f64) {
        self.base = time;
        self.since = (!self.paused && !self.buffering).then(Instant::now);
    }

    /// Hold playback still while a network file buffers, or let it go on.
    fn set_buffering(&mut self, buffering: bool) {
        let now = self.clock();
        self.buffering = buffering;
        self.set_clock(now);
        let silent = self.paused || buffering;
        self.shared.audio.paused.store(silent, Relaxed);
    }

    /// How far a network file has buffered toward playing on, 0 to 1, while
    /// playback waits for it.
    pub fn buffering(&self) -> Option<f32> {
        if !self.buffering {
            return None;
        }
        Some((self.buffered_secs().0 / self.buffer_goal).clamp(0.0, 1.0) as f32)
    }

    /// Seconds of a network file buffered past what the decoder has read,
    /// and whether the buffer can't grow (it reaches the end of the file or
    /// is full). A local file has no buffer: always enough.
    fn buffered_secs(&self) -> (f64, bool) {
        let Some(fill) = lock(&self.shared.fill).clone() else {
            return (f64::INFINITY, true);
        };
        let (bytes, complete) = fill.ahead();
        let rate = self.info.as_ref().map_or(0.0, |info| info.byte_rate);
        let secs = if rate > 0.0 { bytes as f64 / rate } else { 0.0 };
        (secs, complete)
    }

    /// Whether the file has pictures to show; false for audio alone (and
    /// until the file is open).
    pub fn has_video(&self) -> bool {
        self.info.as_ref().is_some_and(|info| info.size[0] > 0)
    }

    /// Where the playhead shows: the time of the frame on screen, so it
    /// never runs ahead of the picture. Audio alone, and a drag along the
    /// bar, show the playback position.
    pub fn shown_time(&self) -> f64 {
        if self.has_video() && !self.scrubbing && self.shown {
            self.frame_pts
        } else {
            self.position
        }
    }

    /// Length in seconds, 0 until the file is open.
    pub fn duration(&self) -> f64 {
        let counted = f64::from_bits(self.shared.length.load(Relaxed));
        if counted > 0.0 {
            return counted;
        }
        self.info.as_ref().map_or(0.0, |info| info.duration)
    }

    /// Pause or resume playback and audio.
    pub fn set_paused(&mut self, paused: bool) {
        if !paused && self.scrubbing {
            // The drag decoder skipped audio and holds lookahead frames;
            // restart normal decoding from the frame on screen.
            self.seek(self.position, true);
        }
        if !paused {
            // Watching doesn't need the drag cache; don't hold its memory.
            lock(&self.shared.cache).clear();
        }
        let now = self.clock();
        self.paused = paused;
        self.set_clock(now);
        self.shared
            .audio
            .paused
            .store(paused || self.buffering, Relaxed);
    }

    /// Active drag to `time` (pauses). The screen shows the frame for `time`
    /// as soon as it is decoded; see `update_drag`.
    pub fn scrub(&mut self, time: f64) {
        if !self.paused {
            self.set_paused(true);
        }
        if self.info.is_some() && !self.has_video() {
            // No frames to cache: just move the playhead.
            self.seek(time, true);
            return;
        }
        let time = time.clamp(0.0, self.duration().max(0.0));
        self.scrubbing = true;
        if time != self.scrub_time {
            self.scrub_moved = Instant::now();
        }
        self.scrub_time = time;
        self.position = time;
        *lock(&self.shared.drag) = Drag {
            active: true,
            target: time,
        };
        self.shared.wake.notify_all();
    }

    /// Step `frames` frames (negative = back) from the frame on screen.
    pub fn step(&mut self, frames: i32) {
        let fps = self.info.as_ref().map_or(30.0, |info| info.fps);
        let from = if self.scrubbing {
            self.scrub_time
        } else {
            self.frame_pts
        };
        self.scrub(from + f64::from(frames) / fps);
    }

    /// `exact` decodes forward from the previous keyframe to `time`; inexact
    /// seeks land on the keyframe.
    pub fn seek(&mut self, time: f64, exact: bool) {
        self.go_to(time, exact);
        self.shared.sought.store(true, Relaxed);
    }

    /// Decode the frame for `time`, the moment on screen already, again: a
    /// paused one after `set_target` changed. The black bars stay as they were
    /// measured, since from this frame alone a dark shot looks letterboxed.
    pub fn refresh(&mut self, time: f64) {
        self.go_to(time, true);
    }

    fn go_to(&mut self, time: f64, exact: bool) {
        if self.scrubbing {
            self.scrubbing = false;
            lock(&self.shared.drag).active = false;
        }
        // No further than the last frame: past it nothing is decoded, and the
        // frame from before the seek would stay. The length isn't known before
        // the file is open.
        let end = match &self.info {
            Some(info) if self.has_video() && info.fps > 0.0 => {
                (self.duration() - 1.0 / info.fps).max(0.0)
            }
            Some(_) => self.duration().max(0.0),
            None => f64::INFINITY,
        };
        self.send_seek(time.clamp(0.0, end), exact);
        self.want_frame = true;
    }

    fn send_seek(&mut self, time: f64, exact: bool) {
        self.serial = self.shared.request_seek(time, exact);
        self.shared.audio.serial.store(self.serial, Relaxed);
        self.shared.audio.clear();
        self.shared.audio.pos.store(time.to_bits(), Relaxed);
        self.position = time;
        self.played_from = time;
        self.set_clock(time);
        // A network share is spared the extra read; its lines fill in from
        // the next keyframe on.
        self.shared.playhead.store(time.to_bits(), Relaxed);
        if !self.remote {
            self.shared.subtitles.look_back(&self.path, time);
        }
    }

    /// Whether playback has shown the last frame.
    pub fn at_end(&self) -> bool {
        let state = lock(&self.shared.state);
        if self.info.is_some() && !self.has_video() {
            // Decoding ends half a second before playback does, so the end
            // is when the queue runs dry. Without an output device nothing
            // drains it; the clock tells then.
            return state.eof
                && if self.stream.is_some() {
                    self.shared.audio.queued.load(Relaxed) == 0
                } else {
                    self.position >= self.duration()
                };
        }
        state.eof && state.frames.iter().all(|frame| frame.serial != self.serial)
    }

    /// Advance playback and draw on `screen`; returns how long until the next
    /// frame is due.
    pub fn update(&mut self, screen: &mut dyn Screen) -> Option<Duration> {
        if self.info.is_none() && self.error.is_none() {
            match self.shared.take_info() {
                Some(Ok(info)) => {
                    if let Some(rate) = info.audio_rate {
                        self.shared.audio.rate.store(rate, Relaxed);
                        self.stream = start_audio(&self.shared, rate);
                    }
                    self.info = Some(info);
                }
                Some(Err(error)) => self.error = Some(error),
                None => return None,
            }
        }
        let volume = if self.muted { 0.0 } else { self.volume };
        self.shared.audio.volume.store(volume.to_bits(), Relaxed);
        self.convert_cache(screen);

        if self.info.is_some() && !self.has_video() {
            return self.update_audio();
        }
        if self.scrubbing {
            return self.update_drag(screen);
        }

        // Audio is the master clock whenever it's flowing.
        let audio = &self.shared.audio;
        if self.stream.is_some() && !self.paused && audio.queued.load(Relaxed) > 0 {
            let audio_time = audio.pos();
            if (audio_time - self.clock()).abs() > 0.04 {
                self.set_clock(audio_time);
            }
        }

        let now = self.clock();
        let mut state = lock(&self.shared.state);
        let mut shown = None;
        let mut synced = false;
        while let Some(frame) = state.frames.front() {
            let past_stop = self.stop.is_some_and(|stop| frame.pts > stop + 1e-3);
            let due = self.want_frame || (!self.paused && frame.pts <= now && !past_stop);
            if frame.serial == self.serial && !due {
                break;
            }
            let Some(frame) = state.frames.pop_front() else {
                break;
            };
            if frame.serial != self.serial {
                continue;
            }
            if frame.still {
                // Keep waiting for the first real frame to start the clock.
                shown = Some(frame);
                break;
            }
            let first = self.want_frame;
            self.want_frame = false;
            shown = Some(frame);
            if first {
                synced = true;
                break;
            }
        }
        let next_due = state.frames.front().map(|frame| frame.pts - now);
        let starving = state.frames.is_empty() && !state.eof;
        // A seek past the last frame never delivers one; don't wait on it.
        if self.want_frame && state.eof && state.frames.is_empty() {
            self.want_frame = false;
        }
        drop(state);
        self.update_buffering(starving);
        self.shared
            .playhead
            .store(self.frame_pts.to_bits(), Relaxed);
        if let Some(frame) = shown {
            self.shared.wake.notify_all();
            // Paused, or the first frame after opening/seeking: the clock starts
            // from this frame, so playback begins here instead of skipping
            // ahead by however long the decode took.
            if self.paused || synced {
                self.position = frame.pts;
                self.set_clock(frame.pts);
            }
            self.show_picture(screen, frame.pts, frame.picture);
        }
        if !self.paused && !synced {
            self.position = self.clock().min(self.duration());
        }

        if self.buffering {
            // Repaint for the buffering progress.
            Some(Duration::from_millis(100))
        } else if self.paused && !self.want_frame {
            None
        } else if let Some(wait) = next_due {
            Some(Duration::from_secs_f64(wait.clamp(0.0, 0.25)))
        } else if starving || self.want_frame {
            Some(Duration::from_millis(4))
        } else {
            None
        }
    }
}

impl Player {
    /// A network file whose playback has run dry (`starving`, and late)
    /// holds still until `buffer_goal` seconds are buffered, instead of
    /// showing each frame as it trickles in.
    fn update_buffering(&mut self, starving: bool) {
        if self.buffering {
            let (secs, complete) = self.buffered_secs();
            if self.paused || complete || secs >= self.buffer_goal {
                self.set_buffering(false);
            }
            return;
        }
        let fps = self.info.as_ref().map_or(30.0, |info| info.fps);
        let late = self.clock() > self.frame_pts + 1.5 / fps;
        if !starving || self.paused || self.want_frame || !late {
            return;
        }
        let (secs, complete) = self.buffered_secs();
        if !complete && secs < LOW_BUFFER_SECS {
            if self.frame_pts - self.played_from > self.buffer_goal {
                // Ran dry after playing through a whole buffer, not just
                // after opening or seeking: the link is slower than the
                // video, so buffer longer this time.
                self.buffer_goal = (self.buffer_goal * 2.0).min(MAX_BUFFER_SECS);
            }
            self.set_buffering(true);
        }
    }

    /// Audio alone: the audio clock moves the playhead; nothing to show.
    fn update_audio(&mut self) -> Option<Duration> {
        self.want_frame = false;
        let audio = &self.shared.audio;
        if self.stream.is_some() && !self.paused && audio.queued.load(Relaxed) > 0 {
            let audio_time = audio.pos();
            if (audio_time - self.clock()).abs() > 0.04 {
                self.set_clock(audio_time);
            }
        }
        if self.paused {
            return None;
        }
        // Some raw streams (MLP, Shorten) have no known length, and an ADTS
        // AAC's is only estimated: then the playhead runs on past it.
        self.position = if self.duration() > 0.0 {
            self.clock().min(self.duration())
        } else {
            self.clock()
        };
        if let Some(stop) = self.stop {
            self.position = self.position.min(stop);
        }
        // Repaint for the moving playhead.
        Some(Duration::from_millis(33))
    }

    fn show_cpu(&mut self, screen: &mut dyn Screen, pts: f64, image: &Bitmap) {
        self.frame_pts = pts;
        #[cfg(test)]
        {
            self.last_cpu = Some(image.clone());
        }
        screen.show_image(image);
        self.shown = true;
    }

    fn show_picture(&mut self, screen: &mut dyn Screen, pts: f64, picture: Picture) {
        match picture {
            Picture::Cpu(image) => self.show_cpu(screen, pts, &image),
            Picture::Gpu(frame) => match screen.show_surface(frame) {
                Ok(()) => {
                    self.frame_pts = pts;
                    self.shown = true;
                }
                Err(error) => self.gpu_failed(screen, &error),
            },
        }
    }

    fn show_cached(&mut self, screen: &mut dyn Screen, pts: f64, shown: Shown) {
        match shown {
            Shown::Cpu(image) => self.show_cpu(screen, pts, &image),
            Shown::Texture(texture) => {
                screen.show_texture(&texture);
                self.frame_pts = pts;
                self.shown = true;
            }
        }
    }

    /// Convert surfaces the decoder left in the cache, freeing them for
    /// further decoding.
    fn convert_cache(&mut self, screen: &mut dyn Screen) {
        let mut cache = lock(&self.shared.cache);
        if cache.pending == 0 {
            return;
        }
        let result = cache.convert_pending(screen);
        drop(cache);
        self.shared.wake.notify_all();
        if let Err(error) = result {
            self.gpu_failed(screen, &error);
        }
    }

    /// Give up on the GPU path for this file: the decoder switches to copying
    /// frames into system memory and the current position is decoded again.
    fn gpu_failed(&mut self, screen: &mut dyn Screen, error: &str) {
        eprintln!("ommata: GPU video path failed, using the CPU: {error}");
        screen.gpu_failed();
        self.shared.cpu_only.store(true, Relaxed);
        lock(&self.shared.cache).clear();
        if self.scrubbing {
            // The drag decoder refills the cache from the CPU now.
            self.shared.wake.notify_all();
        } else {
            self.seek(self.position, true);
        }
    }

    /// Active drag: show the frame under the pointer once it is cached. While
    /// the pointer moves, cached frames on the way to it show too; once it
    /// rests the screen holds until the exact frame is decoded, so catching up
    /// through a long GOP never plays out on screen.
    fn update_drag(&mut self, screen: &mut dyn Screen) -> Option<Duration> {
        let at_end = self.shared.at_eof();
        let moving = self.scrub_moved.elapsed() < DRAG_SETTLE;
        let cache = lock(&self.shared.cache);
        let best = cache.best(self.scrub_time);
        let best_exact = cache.covers(self.scrub_time, best.as_ref().map(|(pts, _)| *pts));
        let next = if best_exact || at_end || !self.shown {
            best
        } else if moving {
            cache.toward(self.frame_pts, self.scrub_time)
        } else {
            None
        };
        drop(cache);
        if let Some((pts, shown)) = next
            && pts != self.frame_pts
        {
            self.show_cached(screen, pts, shown);
        }
        (!best_exact && !at_end).then_some(Duration::from_millis(4))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.quit();
        self.shared.drop_frames();
        self.stream = None;
        // Not joined here: closing a file must never stall the UI.
        if let Some(thread) = self.thread.take() {
            let mut closing = lock(&CLOSING);
            closing.retain(|thread| !thread.is_finished());
            closing.push(thread);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Screen, Texture};
    use crate::vaapi::VaFrame;
    use ommata_core::bitmap::Bitmap;
    use ommata_core::lock;
    use ommata_core::waker::Waker;

    /// A screen that draws nothing: the CPU path keeps its last frame in the
    /// player (`last_cpu`). The GPU path is tested in `ommata-render`.
    struct CpuScreen;

    impl Screen for CpuScreen {
        fn show_image(&mut self, _image: &Bitmap) {}

        fn show_surface(&mut self, _frame: VaFrame) -> Result<(), String> {
            Err("tests have no GPU".into())
        }

        fn show_texture(&mut self, _texture: &Texture) {}

        fn new_texture(&mut self, _width: u32, _height: u32) -> Result<(Texture, usize), String> {
            Err("tests have no GPU".into())
        }

        fn convert(&mut self, _frame: VaFrame, _target: &Texture) -> Result<(), String> {
            Err("tests have no GPU".into())
        }

        fn gpu_failed(&mut self) {}
    }

    fn update(player: &mut super::Player) {
        player.update(&mut CpuScreen);
    }

    /// Every file in a folder of audio samples opens without video, plays,
    /// seeks and reaches its end (muted):
    /// OMMATA_TEST_AUDIO_DIR=dir cargo test --release plays_audio -- --ignored --nocapture
    #[test]
    #[ignore]
    fn plays_audio_files() {
        let dir = std::env::var("OMMATA_TEST_AUDIO_DIR").unwrap();
        ffmpeg_next::init().unwrap();
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        files.sort();
        let mut failed = Vec::new();
        for path in files {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let mut player = super::Player::open(path, &Waker::silent(), false);
            player.muted = true;
            let started = std::time::Instant::now();
            while player.info.is_none() && player.error.is_none() && started.elapsed().as_secs() < 5
            {
                update(&mut player);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let result = (|| {
                if let Some(error) = &player.error {
                    return Err(format!("error: {error}"));
                }
                if player.has_video() {
                    return Err("opened as video".into());
                }
                pump(&mut player, 1.0);
                // Lengths the container doesn't give are counted meanwhile.
                let duration = player.duration();
                let played = player.shared.audio.pos();
                if played < 0.3f64.min(duration * 0.5) {
                    return Err(format!("audio only reached {played:.2}s of {duration:.2}s"));
                }
                // An estimated length (ADTS) can be seconds short.
                player.seek((duration - 1.0).max(0.0), true);
                let started = std::time::Instant::now();
                while !player.at_end() {
                    if started.elapsed().as_secs() > 15 {
                        return Err(format!(
                            "no end, at {:.2}s of {duration:.2}s",
                            player.position
                        ));
                    }
                    pump(&mut player, 0.05);
                }
                Ok(format!(
                    "{duration:.2}s, {} Hz",
                    player.info.as_ref().unwrap().audio_rate.unwrap_or(0)
                ))
            })();
            match result {
                Ok(note) => eprintln!("ok   {name}: {note}"),
                Err(error) => {
                    eprintln!("FAIL {name}: {error}");
                    failed.push(name);
                }
            }
        }
        assert!(failed.is_empty(), "failed: {failed:?}");
    }

    /// Decodes a first frame headlessly: OMMATA_TEST_VIDEO=a.webm cargo test first_frame -- --ignored
    #[test]
    #[ignore]
    fn first_frame() {
        let path = std::path::PathBuf::from(std::env::var("OMMATA_TEST_VIDEO").unwrap());
        ffmpeg_next::init().unwrap();
        let mut player = super::Player::open(path, &Waker::silent(), false);
        let started = std::time::Instant::now();
        while !player.has_frame() && player.error.is_none() && started.elapsed().as_secs() < 5 {
            update(&mut player);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(player.error.is_none(), "{:?}", player.error);
        let info = player.info.as_ref().expect("no stream info");
        eprintln!(
            "{:?} {:.2}s, first frame after {:?}",
            info.size,
            info.duration,
            started.elapsed()
        );
        assert!(player.has_frame(), "no frame decoded");
    }

    fn open_test_player() -> super::Player {
        let path = std::path::PathBuf::from(std::env::var("OMMATA_TEST_VIDEO").unwrap());
        ffmpeg_next::init().unwrap();
        let player = super::Player::open(path, &Waker::silent(), false);
        // A large window on this HiDPI screen, in physical pixels.
        player.set_target(2800, 1600);
        player
    }

    fn pump(player: &mut super::Player, secs: f64) {
        let started = std::time::Instant::now();
        while started.elapsed().as_secs_f64() < secs {
            update(player);
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
    }

    /// Plays OMMATA_TEST_VIDEO (a file on a slow network share) for
    /// OMMATA_TEST_SECS seconds, muted, and counts the freezes: stretches of
    /// over 200 ms with no new frame. Stuttering shows as many short ones,
    /// buffering as a few long ones. OMMATA_TEST_NO_READAHEAD=1 plays it
    /// without the read-ahead, as before.
    /// OMMATA_TEST_VIDEO=/run/user/1000/gvfs/.../clip.mkv cargo test --release slow_link -- --ignored --nocapture
    #[test]
    #[ignore]
    fn plays_over_a_slow_link() {
        let secs: f64 = std::env::var("OMMATA_TEST_SECS")
            .ok()
            .and_then(|secs| secs.parse().ok())
            .unwrap_or(20.0);
        let mut player = open_test_player();
        player.muted = true;
        let started = std::time::Instant::now();
        let (mut last_pts, mut last_change) = (f64::NAN, started);
        let (mut freezes, mut frozen, mut buffering) = (Vec::new(), 0.0, 0.0);
        let mut tick = started;
        while started.elapsed().as_secs_f64() < secs && !player.at_end() {
            update(&mut player);
            let now = std::time::Instant::now();
            if player.buffering().is_some() {
                buffering += (now - tick).as_secs_f64();
            }
            tick = now;
            if player.frame_pts != last_pts {
                let gap = (now - last_change).as_secs_f64();
                if gap > 0.2 && !last_pts.is_nan() {
                    freezes.push(gap);
                    frozen += gap;
                }
                (last_pts, last_change) = (player.frame_pts, now);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let longest = freezes.iter().copied().fold(0.0, f64::max);
        eprintln!(
            "played to {:.1}s in {:.1}s: {} freezes, {frozen:.1}s frozen, longest {longest:.1}s, \
             {buffering:.1}s buffering",
            player.frame_pts,
            started.elapsed().as_secs_f64(),
            freezes.len(),
        );
        assert!(player.error.is_none(), "{:?}", player.error);
    }

    /// The frame shown after an exact seek is the one FFmpeg decodes for that
    /// time, with matching colours (CPU path; the GPU path is tested in
    /// `ommata-render`).
    /// OMMATA_TEST_VIDEO=clip.mp4 cargo test --release seek_frame -- --ignored --nocapture
    #[test]
    #[ignore]
    fn seek_frame_matches_ffmpeg() {
        let mut player = open_test_player();
        pump(&mut player, 0.5);
        player.set_paused(true);
        player.seek(2.0, true);
        pump(&mut player, 1.5);
        let image = player.last_cpu.clone().expect("no CPU frame shown");
        let [width, height] = [image.size[0] as u32, image.size[1] as u32];
        let pixels: Vec<u8> = image.pixels.iter().flatten().copied().collect();
        let path = std::env::var("OMMATA_TEST_VIDEO").unwrap();
        let reference = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-ss",
                &format!("{:.6}", player.frame_pts - 0.001),
            ])
            .args(["-i", &path, "-frames:v", "1", "-vf"])
            // An untagged clip is BT.709 to the player when it is HD (#78),
            // but not to swscale. A tagged HD clip must be BT.709 here.
            .arg(format!(
                "scale={width}:{height}:flags=bilinear:in_color_matrix={}",
                if player.info.as_ref().unwrap().size[1] >= 720 {
                    "bt709"
                } else {
                    "auto"
                }
            ))
            .args(["-pix_fmt", "rgba", "-f", "rawvideo", "-"])
            .output()
            .unwrap()
            .stdout;
        assert_eq!(reference.len(), pixels.len(), "reference frame size");
        if let Some(dir) = std::env::var_os("OMMATA_TEST_DUMP") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::write(dir.join("gpu.rgba"), &pixels).unwrap();
            std::fs::write(dir.join("cpu.rgba"), &reference).unwrap();
        }
        let difference: u64 = pixels
            .iter()
            .zip(&reference)
            .enumerate()
            .filter(|(index, _)| index % 4 != 3)
            .map(|(_, (gpu, cpu))| u64::from(gpu.abs_diff(*cpu)))
            .sum();
        let mean = difference as f64 / (pixels.len() / 4 * 3) as f64;
        eprintln!(
            "{width}x{height} at {:.3}: mean difference {mean:.2}",
            player.frame_pts
        );
        assert!(
            mean < 4.0,
            "colours differ from FFmpeg by {mean:.2} on average"
        );
    }

    /// Playback must advance on its own (regression: the clock never started
    /// until the first pause/resume when there was no audio to drive it).
    #[test]
    #[ignore]
    fn plays_without_pause_toggle() {
        let mut player = open_test_player();
        let started = std::time::Instant::now();
        while !player.has_frame() && started.elapsed().as_secs() < 5 {
            pump(&mut player, 0.01);
        }
        let start = player.position;
        pump(&mut player, 1.5);
        let audio = player.shared.audio.pos();
        eprintln!(
            "first frame after {:?}; advanced {:.2}s in 1.5s; audio clock {audio:.2}",
            started.elapsed() - std::time::Duration::from_secs_f64(1.5),
            player.position - start
        );
        assert!(
            player.position - start > 1.3,
            "advanced only {:.2}",
            player.position - start
        );
    }

    /// Decoding a paused frame again after a zoom doesn't take a dark shot for
    /// a letterbox (#76). The clip: 2 s of a bright frame, then black around a
    /// bright middle.
    /// OMMATA_TEST_VIDEO=dark.mp4 cargo test refresh_keeps -- --ignored
    #[test]
    #[ignore]
    fn refresh_keeps_the_measured_bars() {
        let mut player = open_test_player();
        player.muted = true;
        pump(&mut player, 3.0);
        player.set_paused(true);
        assert_eq!(player.picture_area(), None, "bright frame measured");
        player.refresh(player.position);
        pump(&mut player, 1.0);
        assert_eq!(player.picture_area(), None, "after a refresh");
        player.seek(player.position, true);
        pump(&mut player, 1.0);
        assert!(player.picture_area().is_some(), "after a seek");
    }

    /// A fast drag shows intermediate frames and lands on the last target.
    #[test]
    #[ignore]
    fn scrub_shows_frames_and_settles() {
        let mut player = open_test_player();
        pump(&mut player, 0.5);
        player.set_paused(true);
        let mut seen = std::collections::HashSet::new();
        for i in 0..60 {
            player.scrub(0.5 + i as f64 * 0.05);
            pump(&mut player, 0.02);
            seen.insert((player.frame_pts * 1000.0) as i64);
        }
        pump(&mut player, 1.0);
        eprintln!(
            "distinct frames while dragging: {}, on screen {:.3}",
            seen.len(),
            player.frame_pts
        );
        assert!(seen.len() > 5, "drag showed only {} frames", seen.len());
        // Give a slow (long-GOP 4K) decode time to land on the last target.
        pump(&mut player, 1.5);
        eprintln!("settled on {:.3}", player.frame_pts);
        assert!(
            (player.frame_pts - 3.45).abs() < 0.05,
            "settled at {:.3}",
            player.frame_pts
        );
        // Dragging back must seek back, not continue forward.
        for i in 0..10 {
            player.scrub(3.0 - i as f64 * 0.2);
            pump(&mut player, 0.02);
        }
        pump(&mut player, 3.0);
        eprintln!("after dragging back: {:.3}", player.frame_pts);

        assert!(
            (player.frame_pts - 1.2).abs() < 0.05,
            "settled at {:.3}",
            player.frame_pts
        );
        // Latency of a backward jump into the middle of a GOP.
        let before = player.frame_pts;
        let start_offset = std::time::Instant::now();
        player.scrub(before + 1.7);
        let mut first = None;
        while start_offset.elapsed().as_secs() < 5
            && (player.frame_pts - (before + 1.7)).abs() > 0.02
        {
            pump(&mut player, 0.002);
            if first.is_none() && player.frame_pts != before {
                first = Some(start_offset.elapsed());
            }
        }
        let fwd = start_offset.elapsed();
        let t1 = std::time::Instant::now();
        player.scrub(before + 0.9);
        let mut first_back = None;
        while t1.elapsed().as_secs() < 5 && (player.frame_pts - (before + 0.9)).abs() > 0.02 {
            pump(&mut player, 0.002);
            if first_back.is_none() && (player.frame_pts - (before + 1.7)).abs() > 0.02 {
                first_back = Some(t1.elapsed());
            }
        }
        eprintln!(
            "jump +1.7s: first frame {first:?}, exact {fwd:?} | jump back 0.8s: first frame {first_back:?}, exact {:?}",
            t1.elapsed()
        );
    }

    /// Active-drag benchmark: a 60 Hz UI pointer moving like a real trim
    /// session; reports how far the frame on screen trails the pointer.
    /// OMMATA_TEST_VIDEO=clip.mkv cargo test --release bench_drag -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_drag() {
        let mut player = open_test_player();
        pump(&mut player, 0.6);
        player.set_paused(true);
        pump(&mut player, 0.2);
        let duration = player.duration();
        let base = (duration * 0.3).min(4.0);
        // A click far away first (timed on its own), then drags from there.
        let started = std::time::Instant::now();
        player.scrub(base);
        let mut first = None;
        let start_pts = player.frame_pts;
        while player.frame_pts.to_bits() != base.to_bits()
            && !lock(&player.shared.cache).covers(base, Some(player.frame_pts))
            && started.elapsed().as_secs() < 10
        {
            pump(&mut player, 0.001);
            if first.is_none() && player.frame_pts != start_pts {
                first = Some(started.elapsed());
            }
        }
        eprintln!(
            "BENCH jump to {base:.1}s: first frame {:.0} ms, exact {:.0} ms",
            first.map_or(f64::NAN, |elapsed| elapsed.as_secs_f64() * 1000.0),
            started.elapsed().as_secs_f64() * 1000.0
        );
        // (name, seconds, target(time))
        type Path = Box<dyn Fn(f64) -> f64>;
        let phases: Vec<(&str, f64, Path)> = vec![
            ("fwd 1x", 2.0, Box::new(move |time| base + time)),
            ("fwd 3x", 1.0, Box::new(move |time| base + 2.0 + 3.0 * time)),
            ("back 1x", 2.0, Box::new(move |time| base + 5.0 - time)),
            (
                "back 3x",
                1.0,
                Box::new(move |time| base + 3.0 - 3.0 * time),
            ),
            (
                "jiggle",
                3.0,
                Box::new(move |time| base + 1.0 + 0.4 * (time * std::f64::consts::TAU * 0.7).sin()),
            ),
        ];
        let mut total = Vec::new();
        for (name, secs, path) in &phases {
            let start = std::time::Instant::now();
            let mut errors = Vec::new();
            let mut frames = std::collections::HashSet::new();
            while start.elapsed().as_secs_f64() < *secs {
                let target = path(start.elapsed().as_secs_f64()).clamp(0.0, duration);
                player.scrub(target);
                let tick = std::time::Instant::now();
                while tick.elapsed().as_millis() < 16 {
                    update(&mut player);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                errors.push((player.frame_pts - target).abs());
                frames.insert((player.frame_pts * 1000.0) as i64);
            }
            errors.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let mean = errors.iter().sum::<f64>() / errors.len() as f64;
            let p95 = errors[errors.len() * 95 / 100];
            let exact = errors.iter().filter(|error| **error < 0.02).count() * 100 / errors.len();
            eprintln!(
                "BENCH {name:8} mean lag {:6.0} ms  p95 {:6.0} ms  exact {exact:3}%  frames {}",
                mean * 1000.0,
                p95 * 1000.0,
                frames.len()
            );
            total.extend(errors);
        }
        let target = base + 1.0;
        player.scrub(target);
        let started = std::time::Instant::now();
        while (player.frame_pts - target).abs() > 0.02 && started.elapsed().as_secs() < 10 {
            pump(&mut player, 0.002);
        }
        let mean = total.iter().sum::<f64>() / total.len() as f64;
        eprintln!(
            "BENCH TOTAL mean lag {:.0} ms, settle {:.0} ms",
            mean * 1000.0,
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
}

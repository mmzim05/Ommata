//! Subtitles: the tracks a video carries (PGS and DVD pictures, SubRip, ASS,
//! WebVTT, mov_text) and SubRip, ASS or WebVTT files beside it. The decode
//! thread decodes the chosen track's packets as it reads past them; a file
//! beside the video is read whole when chosen. The UI asks for the cues due
//! at the frame on screen and draws them.

use crate::lock;
use eframe::egui::{self, Color32, ColorImage};
use ffmpeg_next as ff;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Picture subtitles further than this from the newest one are dropped: a
/// film's worth of them would hold hundreds of megabytes.
const KEEP_SECS: f64 = 120.0;
/// A cue that doesn't say when it ends (PGS waits for the next one) is
/// cleared after this long anyway.
const LONGEST_SECS: f64 = 10.0;
/// After a seek, the subtitle track is read back this far before the new
/// position, for the line already showing there: the decoder starts at a
/// keyframe, which may come after that line began.
const LOOK_BACK_SECS: f64 = 10.0;
/// Files beside a video read as its subtitles.
const FILE_EXTENSIONS: &[&str] = &["srt", "ass", "ssa", "vtt"];

#[derive(Clone)]
pub enum Source {
    /// A stream of the video file, by index.
    Stream(usize),
    File(PathBuf),
}

#[derive(Clone)]
pub struct Track {
    pub source: Source,
    /// "English", "English (SDH)", "French, file".
    pub label: String,
    /// Language code from the file's tags, for picking the same language in
    /// the next video.
    pub language: Option<String>,
}

#[derive(Clone)]
pub enum Part {
    /// A picture and where it goes, in pixels of the cue's canvas.
    Bitmap {
        image: Arc<ColorImage>,
        rect: egui::Rect,
    },
    /// Lines of text, joined by newlines; the UI styles and places them.
    Text(String),
}

#[derive(Clone)]
pub struct Cue {
    /// Unique per cue, for caching its textures.
    pub id: u64,
    pub start: f64,
    pub end: f64,
    pub parts: Vec<Part>,
    /// Size of the frame the cue was authored for, in pixels (0 for text).
    pub canvas: [f32; 2],
}

impl Cue {
    fn is_bitmap(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, Part::Bitmap { .. }))
    }
}

#[derive(Default)]
struct State {
    tracks: Vec<Track>,
    /// The video's size, a picture track's canvas when it doesn't say.
    video_size: [f32; 2],
    /// Bumped by each look-back, so only the newest keeps reading.
    looks: u64,
    chosen: Option<usize>,
    cues: Vec<Cue>,
    next_id: u64,
    /// Bumped when the choice changes, so a file still loading for the old
    /// choice doesn't add its cues.
    generation: u64,
}

/// The subtitles of one open video, shared by the decode thread and the UI.
#[derive(Default)]
pub struct Subtitles {
    state: Mutex<State>,
}

impl Subtitles {
    /// Set the tracks, once the file is open.
    pub fn set_tracks(&self, tracks: Vec<Track>, video_size: [f32; 2]) {
        let mut state = lock(&self.state);
        state.tracks = tracks;
        state.video_size = video_size;
    }

    /// Read the chosen stream of `path` from `LOOK_BACK_SECS` before `time`
    /// to just past it, on a thread of its own, for the line already showing
    /// at `time`. Only the subtitle stream is decoded.
    pub fn look_back(self: &Arc<Self>, path: &Path, time: f64) {
        let Some(index) = self.stream() else {
            return;
        };
        let (look, generation, video_size) = {
            let mut state = lock(&self.state);
            state.looks += 1;
            (state.looks, state.generation, state.video_size)
        };
        let (subtitles, path) = (self.clone(), path.to_path_buf());
        let current = move || {
            let state = lock(&subtitles.state);
            state.looks == look && state.generation == generation
        };
        let target = self.clone();
        let spawned = std::thread::Builder::new()
            .name("subtitles".into())
            .spawn(move || {
                if let Err(error) = read_back(&path, index, time, video_size, &target, current) {
                    eprintln!("ommata: subtitles {}: {error}", path.display());
                }
            });
        if let Err(error) = spawned {
            eprintln!("ommata: subtitles thread: {error}");
        }
    }

    pub fn tracks(&self) -> Vec<Track> {
        lock(&self.state).tracks.clone()
    }

    pub fn chosen(&self) -> Option<usize> {
        lock(&self.state).chosen
    }

    /// Show track `index` (of `tracks`), or none. A file beside the video is
    /// read on a thread of its own; a stream fills in as the video plays.
    pub fn choose(self: &Arc<Self>, index: Option<usize>) {
        let mut state = lock(&self.state);
        state.chosen = index.filter(|index| *index < state.tracks.len());
        state.cues.clear();
        state.generation += 1;
        let generation = state.generation;
        let Some(Source::File(path)) = state.chosen.map(|index| state.tracks[index].source.clone())
        else {
            return;
        };
        drop(state);
        let subtitles = self.clone();
        let spawned = std::thread::Builder::new()
            .name("subtitles".into())
            .spawn(move || match read_file(&path) {
                Ok(cues) => {
                    let mut state = lock(&subtitles.state);
                    if state.generation == generation {
                        for mut cue in cues {
                            cue.id = state.next_id;
                            state.next_id += 1;
                            state.cues.push(cue);
                        }
                        state.cues.sort_by(|a, b| a.start.total_cmp(&b.start));
                    }
                }
                Err(error) => eprintln!("ommata: subtitles {}: {error}", path.display()),
            });
        if let Err(error) = spawned {
            eprintln!("ommata: subtitles thread: {error}");
        }
    }

    /// The stream the decode thread should decode, if a stream is chosen.
    pub fn stream(&self) -> Option<usize> {
        let state = lock(&self.state);
        match state.chosen.map(|index| &state.tracks[index].source) {
            Some(Source::Stream(index)) => Some(*index),
            _ => None,
        }
    }

    /// The cues showing at `time`.
    pub fn due(&self, time: f64) -> Vec<Cue> {
        lock(&self.state)
            .cues
            .iter()
            .filter(|cue| cue.start <= time && time < cue.end)
            .cloned()
            .collect()
    }

    /// Add a cue decoded from the chosen stream. One already there (decoded
    /// again after a seek back) is kept as it is.
    fn push(&self, mut cue: Cue, replaces: bool) {
        let mut state = lock(&self.state);
        if state
            .cues
            .iter()
            .any(|old| (old.start - cue.start).abs() < 1e-3)
        {
            return;
        }
        if replaces {
            // A picture track shows one cue at a time: this one ends the last.
            Self::end_open(&mut state, cue.start);
        }
        cue.id = state.next_id;
        state.next_id += 1;
        let at = cue.start;
        let position = state.cues.partition_point(|old| old.start < at);
        state.cues.insert(position, cue);
        state
            .cues
            .retain(|old| !old.is_bitmap() || (old.start - at).abs() < KEEP_SECS);
    }

    /// End every cue still showing at `time` (a picture track's clear).
    fn end_open(state: &mut State, time: f64) {
        for cue in &mut state.cues {
            if cue.start < time && time < cue.end {
                cue.end = time;
            }
        }
    }
}

/// The subtitle tracks of an open video, then any files beside it.
pub fn tracks(input: &ff::format::context::Input, path: &Path) -> Vec<Track> {
    let mut tracks = Vec::new();
    for stream in input.streams() {
        let parameters = stream.parameters();
        if parameters.medium() != ff::media::Type::Subtitle {
            continue;
        }
        let metadata = stream.metadata();
        let language = metadata
            .get("language")
            .filter(|code| !code.is_empty() && *code != "und")
            .map(str::to_string);
        let title = metadata.get("title").filter(|title| !title.is_empty());
        let name = language.as_deref().map_or("Unknown", language_name);
        let mut label = match title {
            Some(title) if !title.eq_ignore_ascii_case(name) => format!("{name} ({title})"),
            _ => name.to_string(),
        };
        if stream
            .disposition()
            .contains(ff::format::stream::Disposition::FORCED)
        {
            label.push_str(", forced");
        }
        tracks.push(Track {
            source: Source::Stream(stream.index()),
            label,
            language,
        });
    }
    tracks.extend(files_beside(path));
    tracks
}

/// SubRip, ASS and WebVTT files named after the video: `Film.srt`,
/// `Film.en.srt`, `Film.English.forced.ass`.
fn files_beside(path: &Path) -> Vec<Track> {
    let (Some(dir), Some(stem)) = (
        path.parent(),
        path.file_stem().and_then(|stem| stem.to_str()),
    ) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|file| {
            let name = file
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            let ext = file.extension().and_then(|ext| ext.to_str()).unwrap_or("");
            FILE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
                && name.starts_with(stem)
                && name[stem.len()..].starts_with('.')
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|file| {
            let name = file
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            let ext = file.extension().and_then(|ext| ext.to_str()).unwrap_or("");
            // What sits between the video's name and the extension.
            let middle = name[stem.len()..name.len() - ext.len()].trim_matches('.');
            let language = middle.split('.').next().filter(|code| !code.is_empty());
            let label = match language {
                Some(code) => format!("{}, file", language_name(code)),
                None => "File".to_string(),
            };
            Track {
                source: Source::File(file.clone()),
                label,
                language: language.map(str::to_string),
            }
        })
        .collect()
}

/// A readable name for a language code; the code itself when unknown.
fn language_name(code: &str) -> &str {
    match code.to_ascii_lowercase().as_str() {
        "en" | "eng" => "English",
        "fr" | "fre" | "fra" => "French",
        "es" | "spa" => "Spanish",
        "pt" | "por" => "Portuguese",
        "de" | "ger" | "deu" => "German",
        "it" | "ita" => "Italian",
        "nl" | "dut" | "nld" => "Dutch",
        "ja" | "jpn" => "Japanese",
        "ko" | "kor" => "Korean",
        "zh" | "chi" | "zho" => "Chinese",
        "ru" | "rus" => "Russian",
        "ar" | "ara" => "Arabic",
        "hi" | "hin" => "Hindi",
        "sv" | "swe" => "Swedish",
        "da" | "dan" => "Danish",
        "no" | "nor" | "nob" => "Norwegian",
        "fi" | "fin" => "Finnish",
        "pl" | "pol" => "Polish",
        "tr" | "tur" => "Turkish",
        "el" | "gre" | "ell" => "Greek",
        "he" | "heb" => "Hebrew",
        "cs" | "cze" | "ces" => "Czech",
        "hu" | "hun" => "Hungarian",
        "th" | "tha" => "Thai",
        "vi" | "vie" => "Vietnamese",
        "la" | "lat" => "Latin",
        _ => code,
    }
}

/// Decodes the chosen subtitle stream inside the video's decode thread.
pub struct StreamDecoder {
    pub index: usize,
    decoder: ff::decoder::Subtitle,
    time_base: f64,
    start_offset: f64,
    /// The video's size, the canvas when the track doesn't give one.
    video_size: [f32; 2],
}

impl StreamDecoder {
    pub fn open(
        input: &ff::format::context::Input,
        index: usize,
        start_offset: f64,
        video_size: [f32; 2],
    ) -> Result<Self, ff::Error> {
        let stream = input.stream(index).ok_or(ff::Error::StreamNotFound)?;
        let decoder = ff::codec::Context::from_parameters(stream.parameters())?
            .decoder()
            .subtitle()?;
        Ok(Self {
            index,
            decoder,
            time_base: f64::from(stream.time_base()),
            start_offset,
            video_size,
        })
    }

    /// Decode one packet of the stream into `subtitles`.
    pub fn decode(&mut self, packet: &ff::Packet, subtitles: &Subtitles) {
        let Some(pts) = packet.pts().or(packet.dts()) else {
            return;
        };
        let at = pts as f64 * self.time_base - self.start_offset;
        let duration = packet.duration() as f64 * self.time_base;
        // SAFETY: the decoder context is open; its size is plain fields.
        let canvas = unsafe {
            let context = self.decoder.as_ptr();
            [(*context).width as f32, (*context).height as f32]
        };
        let canvas = if canvas[0] > 0.0 && canvas[1] > 0.0 {
            canvas
        } else {
            self.video_size
        };
        if let Some(cue) = decode_packet(&mut self.decoder, packet, at, duration, canvas) {
            let replaces = cue.is_bitmap() || cue.parts.is_empty();
            if cue.parts.is_empty() {
                // An empty picture set clears the screen.
                Self::clear(subtitles, cue.start);
            } else {
                subtitles.push(cue, replaces);
            }
        }
    }

    fn clear(subtitles: &Subtitles, time: f64) {
        Subtitles::end_open(&mut lock(&subtitles.state), time);
    }
}

/// Decode `packet` (shown from `at` seconds, lasting `duration` if the
/// container says) into a cue; `None` when the decoder has nothing yet.
fn decode_packet(
    decoder: &mut ff::decoder::Subtitle,
    packet: &ff::Packet,
    at: f64,
    duration: f64,
    canvas: [f32; 2],
) -> Option<Cue> {
    let mut subtitle = ff::Subtitle::new();
    let got = decoder.decode(packet, &mut subtitle).unwrap_or(false);
    let cue = got.then(|| {
        let start = at + f64::from(subtitle.start()) / 1000.0;
        // 0 or u32::MAX: until the next cue clears it.
        let shown = subtitle.end();
        let end = if shown != 0 && shown != u32::MAX {
            at + f64::from(shown) / 1000.0
        } else if duration > 0.0 {
            at + duration
        } else {
            start + LONGEST_SECS
        };
        let parts = subtitle.rects().filter_map(convert_rect).collect();
        Cue {
            id: 0,
            start,
            end: end.max(start),
            parts,
            canvas,
        }
    });
    // SAFETY: frees what the decoder allocated into `subtitle` (ffmpeg-next
    // doesn't); it isn't used again.
    unsafe { ff::ffi::avsubtitle_free(subtitle.as_mut_ptr()) };
    cue
}

fn convert_rect(rect: ff::subtitle::Rect) -> Option<Part> {
    match rect {
        ff::subtitle::Rect::Bitmap(bitmap) => {
            let (width, height) = (bitmap.width() as usize, bitmap.height() as usize);
            if width == 0 || height == 0 {
                return None;
            }
            // SAFETY: a bitmap rect holds `height` rows of `width` palette
            // indices in data[0] (linesize[0] apart) and its palette of
            // `nb_colors` native-endian ARGB words in data[1].
            let pixels = unsafe {
                let raw = bitmap.as_ptr();
                let (indices, palette) = ((*raw).data[0], (*raw).data[1].cast::<u32>());
                if indices.is_null() || palette.is_null() {
                    return None;
                }
                let stride = (*raw).linesize[0] as usize;
                let colors = (*raw).nb_colors.max(0) as usize;
                let palette = std::slice::from_raw_parts(palette, colors);
                let mut pixels = Vec::with_capacity(width * height);
                for row in 0..height {
                    let line = std::slice::from_raw_parts(indices.add(row * stride), width);
                    pixels.extend(line.iter().map(|index| {
                        let argb = palette.get(usize::from(*index)).copied().unwrap_or(0);
                        let [b, g, r, a] = argb.to_le_bytes();
                        Color32::from_rgba_unmultiplied(r, g, b, a)
                    }));
                }
                pixels
            };
            let rect = egui::Rect::from_min_size(
                egui::pos2(bitmap.x() as f32, bitmap.y() as f32),
                egui::vec2(width as f32, height as f32),
            );
            Some(Part::Bitmap {
                image: Arc::new(ColorImage::new([width, height], pixels)),
                rect,
            })
        }
        ff::subtitle::Rect::Text(text) => plain(text.get()).map(Part::Text),
        ff::subtitle::Rect::Ass(ass) => plain(ass_text(ass.get())).map(Part::Text),
        ff::subtitle::Rect::None(_) => None,
    }
}

/// The text field of an ASS event line: `ReadOrder,Layer,Style,Name,
/// MarginL,MarginR,MarginV,Effect,Text` (FFmpeg's decoders' form), or a
/// `Dialogue:` line with its start and end too.
fn ass_text(line: &str) -> &str {
    let (body, fields) = match line.strip_prefix("Dialogue:") {
        Some(body) => (body, 10),
        None => (line, 9),
    };
    body.splitn(fields, ',').nth(fields - 1).unwrap_or("")
}

/// Text without ASS override tags (`{\i1}`), with `\N` line breaks and `\h`
/// hard spaces; `None` when nothing is left to show.
fn plain(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut depth = 0;
    while let Some(c) = chars.next() {
        match c {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            '\\' => match chars.peek() {
                Some('N' | 'n') => {
                    chars.next();
                    out.push('\n');
                }
                Some('h') => {
                    chars.next();
                    out.push(' ');
                }
                _ => out.push('\\'),
            },
            '\r' => {}
            _ => out.push(c),
        }
    }
    let lines: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn read_back(
    path: &Path,
    index: usize,
    time: f64,
    video_size: [f32; 2],
    subtitles: &Subtitles,
    current: impl Fn() -> bool,
) -> Result<(), ff::Error> {
    let mut input = ff::format::input(path)?;
    let start_offset = crate::video::start_time(&input);
    for mut stream in input.streams_mut() {
        if stream.index() != index {
            // SAFETY: setting the discard flag on a stream of an open context.
            unsafe { (*stream.as_mut_ptr()).discard = ff::ffi::AVDiscard::AVDISCARD_ALL };
        }
    }
    let mut decoder = StreamDecoder::open(&input, index, start_offset, video_size)?;
    let from = (time - LOOK_BACK_SECS).max(0.0) + start_offset;
    crate::video::seek_discarded(&mut input, from)?;
    for (stream, packet) in input.packets() {
        if !current() {
            break;
        }
        if stream.index() != index {
            continue;
        }
        let at = packet.pts().map_or(f64::NEG_INFINITY, |pts| {
            pts as f64 * decoder.time_base - start_offset
        });
        if at > time + 1.0 {
            break;
        }
        decoder.decode(&packet, subtitles);
    }
    Ok(())
}

/// Every cue of a subtitle file.
fn read_file(path: &Path) -> Result<Vec<Cue>, ff::Error> {
    let mut input = ff::format::input(path)?;
    let stream = input
        .streams()
        .best(ff::media::Type::Subtitle)
        .ok_or(ff::Error::StreamNotFound)?;
    let (index, time_base) = (stream.index(), f64::from(stream.time_base()));
    let mut decoder = ff::codec::Context::from_parameters(stream.parameters())?
        .decoder()
        .subtitle()?;
    let mut cues = Vec::new();
    for (stream, packet) in input.packets() {
        if stream.index() != index {
            continue;
        }
        let Some(pts) = packet.pts().or(packet.dts()) else {
            continue;
        };
        let at = pts as f64 * time_base;
        let duration = packet.duration() as f64 * time_base;
        if let Some(cue) = decode_packet(&mut decoder, &packet, at, duration, [0.0, 0.0])
            .filter(|cue| !cue.parts.is_empty())
        {
            cues.push(cue);
        }
    }
    Ok(cues)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ass_markup() {
        assert_eq!(
            plain(ass_text("0,0,Default,,0,0,0,,{\\i1}Hello,{\\i0}\\Nworld")).as_deref(),
            Some("Hello,\nworld")
        );
        assert_eq!(plain("{\\an8}").as_deref(), None);
        assert_eq!(plain("a\\hb").as_deref(), Some("a b"));
    }

    #[test]
    fn finds_files_beside_the_video() {
        let dir = std::env::temp_dir().join(format!("ommata-subs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "Film.mkv",
            "Film.srt",
            "Film.en.srt",
            "Film.fr.forced.ass",
            "Filmic.srt",
        ] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        let labels: Vec<String> = files_beside(&dir.join("Film.mkv"))
            .into_iter()
            .map(|track| track.label)
            .collect();
        assert_eq!(labels, ["English, file", "French, file", "File"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Decodes the first picture subtitles of OMMATA_TEST_VIDEO's first
    /// subtitle track:
    /// OMMATA_TEST_VIDEO=film.mkv cargo test --release subtitle_cues -- --ignored --nocapture
    #[test]
    #[ignore]
    fn subtitle_cues() {
        let path = PathBuf::from(std::env::var("OMMATA_TEST_VIDEO").unwrap());
        ff::init().unwrap();
        let mut input = ff::format::input(&path).unwrap();
        let tracks = tracks(&input, &path);
        for track in &tracks {
            eprintln!("track: {}", track.label);
        }
        let Source::Stream(index) = tracks[0].source else {
            panic!("no stream track");
        };
        let subtitles = Subtitles::default();
        subtitles.set_tracks(tracks, [1920.0, 1080.0]);
        lock(&subtitles.state).chosen = Some(0);
        let mut decoder = StreamDecoder::open(&input, index, 0.0, [1920.0, 1080.0]).unwrap();
        let target = 600.0 * f64::from(ff::ffi::AV_TIME_BASE);
        input.seek(target as i64, ..target as i64).unwrap();
        for (stream, packet) in input.packets() {
            if stream.index() == index {
                decoder.decode(&packet, &subtitles);
            }
            if lock(&subtitles.state).cues.len() >= 4 {
                break;
            }
        }
        for cue in &lock(&subtitles.state).cues {
            let sizes: Vec<String> = cue
                .parts
                .iter()
                .map(|part| match part {
                    Part::Bitmap { rect, .. } => format!("{:?}", rect),
                    Part::Text(text) => text.clone(),
                })
                .collect();
            eprintln!(
                "{:.2}-{:.2} on {:?}: {sizes:?}",
                cue.start, cue.end, cue.canvas
            );
        }
        assert!(!lock(&subtitles.state).cues.is_empty());
    }
}

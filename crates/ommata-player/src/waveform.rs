//! Audio loudness overview for the seek bar. Background threads decode only
//! the audio stream into fixed-length RMS buckets; the seek bar draws each
//! part as soon as it is scanned. A long file is
//! split into stretches scanned side by side, one per core, so a film's
//! waveform takes seconds rather than most of a minute. On a network share,
//! where reading the whole file would take minutes, a long file gets a rough
//! waveform from short samples spread across it instead.
//! A finished waveform is kept in ~/.cache/ommata/waveforms, so opening the
//! file again shows it at once.

use ffmpeg_next as ff;
use ommata_core::ffmpeg::{AudioConverter, seek_discarded, start_time};
use ommata_core::lock;
use ommata_core::waker::Waker;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

const BUCKET_SECS: f64 = 0.02;
/// Files shorter than this are scanned by one thread: splitting them gains
/// little and costs a file open and seek per stretch.
const SPLIT_SECS: f64 = 120.0;
const MAX_THREADS: usize = 8;
/// Waveforms kept in the cache; the least recently written go first.
const CACHED: usize = 100;
const CACHE_MAGIC: &[u8; 4] = b"OWV1";
/// Samples in the rough waveform of a long file on a network share (each
/// costs seconds of video read over the connection), and the audio decoded
/// for each.
const REMOTE_SAMPLES: usize = 120;
const SAMPLE_SECS: f64 = 0.5;

/// Loudness per bucket of a file's audio, filled in by a background scan.
pub struct Waveform {
    /// How much audio each level stands for.
    bucket_secs: f64,
    levels: Mutex<Vec<f32>>,
    /// Buckets scanned so far, by all threads.
    scanned: AtomicUsize,
    /// The rough waveform on the same grid: each sample's level fills the
    /// buckets around it, until a finer sample arrives.
    rough: Mutex<Vec<f32>>,
    /// The width (see `width`) of the sample each rough bucket came from.
    rough_widths: Mutex<Vec<u8>>,
    sampled: AtomicUsize,
    pub done: AtomicBool,
    /// Set when the file has no decodable audio.
    pub none: AtomicBool,
    cancel: Arc<AtomicBool>,
}

impl Default for Waveform {
    fn default() -> Self {
        Self::new(BUCKET_SECS, Arc::default())
    }
}

/// The loudness (RMS) of each `bucket_secs` of the audio of `path`. Blocks
/// until the whole file is read, or `cancel` is set: then the levels stop
/// short.
pub(crate) fn levels(
    path: &std::path::Path,
    bucket_secs: f64,
    cancel: &Arc<AtomicBool>,
) -> Result<Vec<f32>, ff::Error> {
    let waveform = Waveform::new(bucket_secs, cancel.clone());
    scan_whole(path, &waveform, &Waker::silent())?;
    Ok(std::mem::take(&mut lock(&waveform.levels)))
}

/// Samples that show whether a long file's audio is silent.
const SILENCE_SAMPLES: usize = 24;

/// Whether short samples across a long file are all quieter than `limit`.
/// Never for a short file: reading it whole is as quick, and sure.
pub(crate) fn sampled_silent(
    path: &std::path::Path,
    limit: f32,
    cancel: &Arc<AtomicBool>,
) -> Result<bool, ff::Error> {
    let input = ff::format::input(path)?;
    if (input.duration() as f64) < SPLIT_SECS * f64::from(ff::ffi::AV_TIME_BASE) {
        return Ok(false);
    }
    drop(input);
    let waveform = Waveform::new(BUCKET_SECS, cancel.clone());
    let all: Vec<usize> = (0..SILENCE_SAMPLES).collect();
    sample(path, &waveform, &Waker::silent(), SILENCE_SAMPLES, &all)?;
    // Samples that couldn't be read prove nothing.
    let complete = waveform.sampled.load(Relaxed) == SILENCE_SAMPLES;
    Ok(complete && lock(&waveform.rough).iter().all(|level| *level < limit))
}

impl Waveform {
    fn new(bucket_secs: f64, cancel: Arc<AtomicBool>) -> Self {
        Self {
            bucket_secs,
            levels: Mutex::default(),
            scanned: AtomicUsize::new(0),
            rough: Mutex::default(),
            rough_widths: Mutex::default(),
            sampled: AtomicUsize::new(0),
            done: AtomicBool::new(false),
            none: AtomicBool::new(false),
            cancel,
        }
    }

    /// Start scanning the audio of `path`; `waker` is called as levels arrive.
    pub fn spawn(path: PathBuf, waker: Waker) -> Arc<Self> {
        let waveform = Arc::new(Self::default());
        let scanned = waveform.clone();
        let spawned = std::thread::Builder::new()
            .name("waveform".into())
            .spawn(move || {
                let cache = cache_path(&path);
                if let Some(levels) = cache.as_deref().and_then(load) {
                    scanned.scanned.store(levels.len(), Relaxed);
                    *lock(&scanned.levels) = levels;
                } else {
                    let result = scan_all(&path, &scanned, &waker);
                    if result.is_err() && lock(&scanned.levels).is_empty() {
                        scanned.none.store(true, Relaxed);
                    } else if result.is_ok()
                        && !scanned.cancel.load(Relaxed)
                        && let Some(cache) = &cache
                        && let Err(error) = save(cache, &lock(&scanned.levels))
                    {
                        eprintln!("ommata: waveform cache {}: {error}", cache.display());
                    }
                }
                scanned.done.store(true, Relaxed);
                waker.wake();
            });
        if let Err(error) = spawned {
            eprintln!("ommata: waveform thread: {error}");
            waveform.none.store(true, Relaxed);
            waveform.done.store(true, Relaxed);
        }
        waveform
    }

    /// Stop the scan; `done` is set once its thread has closed the file.
    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
    }

    /// Number of buckets scanned and samples taken so far, which changes
    /// whenever the drawn waveform would.
    pub fn revision(&self) -> usize {
        self.scanned.load(Relaxed) + self.sampled.load(Relaxed)
    }

    /// `columns` values in 0..=1 spanning `duration`: the loudest bucket per
    /// column, smoothed with a moving average, normalized to the loudest column.
    /// While a network file is sampled, the rough waveform stands in.
    pub fn columns(&self, columns: usize, duration: f64, smooth: f32) -> Vec<f32> {
        let full = lock(&self.levels);
        let rough;
        let levels = if full.is_empty() {
            rough = lock(&self.rough);
            &rough
        } else {
            &full
        };
        let total = ((duration / self.bucket_secs).ceil() as usize).max(1);
        let loudest = |levels: &[f32], first: usize, last: usize| {
            levels
                .get(first..last.min(levels.len()))
                .map_or(0.0, |span| span.iter().copied().fold(0.0, f32::max))
        };
        let mut out: Vec<f32> = (0..columns)
            .map(|column| {
                let first = column * total / columns;
                let last = ((column + 1) * total / columns).max(first + 1);
                loudest(levels, first, last)
            })
            .collect();
        let radius = (smooth * smooth * columns as f32 * 0.08).round() as usize;
        if radius > 0 {
            let src = out.clone();
            for (i, value) in out.iter_mut().enumerate() {
                let (low, high) = (i.saturating_sub(radius), (i + radius + 1).min(columns));
                *value = src[low..high].iter().sum::<f32>() / (high - low) as f32;
            }
        }
        let max = out.iter().copied().fold(0.0, f32::max);
        if max > 0.0 {
            out.iter_mut().for_each(|value| *value /= max);
        }
        out
    }
}

/// Where the waveform of `path` is cached: named after its path, size and
/// modification time, so an edited file is scanned again.
fn cache_path(path: &std::path::Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let mut hasher = std::hash::DefaultHasher::new();
    (std::path::absolute(path).ok()?, meta.len(), modified).hash(&mut hasher);
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".cache")))?;
    Some(base.join(format!("ommata/waveforms/{:016x}.bin", hasher.finish())))
}

/// A cached waveform: the magic, then each level as a little-endian f32.
fn load(cache: &std::path::Path) -> Option<Vec<f32>> {
    let bytes = std::fs::read(cache).ok()?;
    let body = bytes.strip_prefix(CACHE_MAGIC)?;
    let (levels, rest) = body.as_chunks::<4>();
    rest.is_empty().then(|| {
        levels
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect()
    })
}

/// Write a finished waveform to the cache (through a temp file, so a
/// half-written one is never read), then drop the oldest beyond `CACHED`.
fn save(cache: &std::path::Path, levels: &[f32]) -> std::io::Result<()> {
    let dir = cache.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    let mut bytes = Vec::with_capacity(4 + levels.len() * 4);
    bytes.extend_from_slice(CACHE_MAGIC);
    for level in levels {
        bytes.extend_from_slice(&level.to_le_bytes());
    }
    let temp = cache.with_extension("tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, cache)?;
    let mut entries: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "bin"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    if entries.len() > CACHED {
        entries.sort();
        for (_, old) in &entries[..entries.len() - CACHED] {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(())
}

/// Fold one bucket's sum of squares into its RMS level. A bucket on the
/// line between two stretches gets a level from each; the louder stays.
fn flush(waveform: &Waveform, levels: &mut Vec<f32>, bucket: usize, sum: f64, count: usize) {
    if levels.len() <= bucket {
        levels.resize(bucket + 1, 0.0);
    }
    let rms = (sum / count.max(1) as f64).sqrt() as f32;
    levels[bucket] = levels[bucket].max(rms);
    waveform.scanned.fetch_add(1, Relaxed);
}

/// Lossless film soundtracks (TrueHD, DTS-HD) take several times longer to
/// decode than a lossy track of the same mix.
fn slow_to_decode(id: ff::codec::Id) -> bool {
    matches!(
        id,
        ff::codec::Id::TRUEHD | ff::codec::Id::MLP | ff::codec::Id::DTS
    )
}

/// The audio to draw: the track that plays, or a quicker-to-decode track of
/// the same language beside a lossless one (a Blu-ray's AC-3 copy of its
/// TrueHD mix has the same loudness over time). Commentary is never used.
fn audio_stream(input: &ff::format::context::Input) -> Option<ff::format::stream::Stream<'_>> {
    let best = input.streams().best(ff::media::Type::Audio)?;
    if !slow_to_decode(best.parameters().id()) {
        return Some(best);
    }
    let language = best.metadata().get("language").map(str::to_owned);
    input
        .streams()
        .find(|stream| {
            let parameters = stream.parameters();
            parameters.medium() == ff::media::Type::Audio
                && !slow_to_decode(parameters.id())
                && !stream
                    .disposition()
                    .contains(ff::format::stream::Disposition::COMMENT)
                && stream.metadata().get("language").map(str::to_owned) == language
        })
        .or(Some(best))
}

/// Take the rough waveform of a long file on a network share: short
/// stretches spread evenly across it, read by one thread, as the
/// connection is the limit.
fn sample_all(path: &std::path::Path, waveform: &Waveform, waker: &Waker) -> Result<(), ff::Error> {
    // Widest first: one sample in 16 across the whole bar, then the ones
    // between them.
    let mut order: Vec<usize> = (0..REMOTE_SAMPLES).collect();
    order.sort_by_key(|&index| (std::cmp::Reverse(width(index)), index));
    sample(path, waveform, waker, REMOTE_SAMPLES, &order)
}

/// How many sample spacings sample `index` stands for until its neighbours
/// arrive: 16 for every 16th, 8 for the ones halfway between, down to 1.
fn width(index: usize) -> usize {
    if index == 0 {
        16
    } else {
        (1 << index.trailing_zeros()).min(16)
    }
}

/// Take the samples numbered `indices` (of `samples`) for the rough
/// waveform. Each seek in Matroska starts from the cluster before, reading
/// seconds of video for half a second of sound, so samples are few.
fn sample(
    path: &std::path::Path,
    waveform: &Waveform,
    waker: &Waker,
    samples: usize,
    indices: &[usize],
) -> Result<(), ff::Error> {
    let mut input = ff::format::input(path)?;
    let stream = audio_stream(&input).ok_or(ff::Error::StreamNotFound)?;
    let (audio_index, time_base) = (stream.index(), f64::from(stream.time_base()));
    let start_offset = start_time(&input);
    let mut decoder = ff::codec::Context::from_parameters(stream.parameters())?
        .decoder()
        .audio()?;
    for mut other in input.streams_mut() {
        if other.index() != audio_index {
            // SAFETY: setting the discard flag on a stream of an open context.
            unsafe { (*other.as_mut_ptr()).discard = ff::ffi::AVDiscard::AVDISCARD_ALL };
        }
    }
    let duration = input.duration().max(0) as f64 / f64::from(ff::ffi::AV_TIME_BASE);
    if duration <= 0.0 {
        return Err(ff::Error::StreamNotFound);
    }
    let total = (duration / waveform.bucket_secs).ceil() as usize;
    let spacing = duration / samples as f64;
    let mut frame = ff::frame::Audio::empty();
    let mut converter = AudioConverter::new(ff::ChannelLayout::MONO, 1);
    let mut last_repaint = std::time::Instant::now();
    for &index in indices {
        if waveform.cancel.load(Relaxed) {
            return Ok(());
        }
        let from = spacing * (index as f64 + 0.5);
        if seek_discarded(&mut input, from + start_offset).is_err() {
            continue;
        }
        decoder.flush();
        // The loudest BUCKET_SECS in the sample, as the full scan measures.
        let (mut sum, mut count, mut level) = (0.0f64, 0usize, 0.0f32);
        let mut bucket = None;
        'packets: for (stream, packet) in input.packets() {
            if stream.index() != audio_index {
                continue;
            }
            let _ = decoder.send_packet(&packet);
            while decoder.receive_frame(&mut frame).is_ok() {
                let Some(pts) = frame.timestamp().or(frame.pts()) else {
                    continue;
                };
                let rate = f64::from(frame.rate().max(1));
                let Some(samples) = converter.run(&mut frame) else {
                    continue;
                };
                let start = pts as f64 * time_base - start_offset;
                for (i, sample) in samples.iter().enumerate() {
                    let time = start + i as f64 / rate;
                    if time < from {
                        continue;
                    }
                    if time >= from + SAMPLE_SECS {
                        break 'packets;
                    }
                    let here = (time / waveform.bucket_secs) as usize;
                    if bucket != Some(here) && count > 0 {
                        level = level.max((sum / count as f64).sqrt() as f32);
                        (sum, count) = (0.0, 0);
                    }
                    bucket = Some(here);
                    sum += f64::from(*sample) * f64::from(*sample);
                    count += 1;
                }
            }
        }
        if bucket.is_none() {
            continue;
        }
        if count > 0 {
            level = level.max((sum / count as f64).sqrt() as f32);
        }
        // The level stands for the stretch around it until finer samples
        // (narrower widths) arrive; it never covers a finer one.
        let wide = width(index);
        let half = spacing * wide as f64 / 2.0;
        let first = ((from - half) / waveform.bucket_secs).max(0.0) as usize;
        let last = (((from + half) / waveform.bucket_secs) as usize).min(total);
        {
            let mut rough = lock(&waveform.rough);
            let mut widths = lock(&waveform.rough_widths);
            if rough.len() < total {
                rough.resize(total, 0.0);
                widths.resize(total, u8::MAX);
            }
            for bucket in first..last {
                if usize::from(widths[bucket]) >= wide {
                    rough[bucket] = level;
                    widths[bucket] = wide as u8;
                }
            }
        }
        waveform.sampled.fetch_add(1, Relaxed);
        if last_repaint.elapsed().as_millis() > 100 {
            last_repaint = std::time::Instant::now();
            waker.wake();
        }
    }
    waker.wake();
    Ok(())
}

/// The length in seconds of `path`, which must have audio.
fn audio_duration(path: &std::path::Path) -> Result<f64, ff::Error> {
    let input = ff::format::input(path)?;
    audio_stream(&input).ok_or(ff::Error::StreamNotFound)?;
    Ok(input.duration().max(0) as f64 / f64::from(ff::ffi::AV_TIME_BASE))
}

/// Scan the file for its waveform: all of it, but a long one on a network
/// share only roughly.
fn scan_all(path: &std::path::Path, waveform: &Waveform, waker: &Waker) -> Result<(), ff::Error> {
    if ommata_core::readahead::is_remote(path) && audio_duration(path)? >= SPLIT_SECS {
        // Reading a whole film over the network would take minutes, so the
        // rough waveform is the one it keeps.
        sample_all(path, waveform, waker)?;
        let rough = lock(&waveform.rough).clone();
        waveform.scanned.store(rough.len(), Relaxed);
        *lock(&waveform.levels) = rough;
        return Ok(());
    }
    scan_whole(path, waveform, waker)
}

/// Scan the whole file: a long one in stretches side by side; a short one in
/// one go.
fn scan_whole(path: &std::path::Path, waveform: &Waveform, waker: &Waker) -> Result<(), ff::Error> {
    let duration = audio_duration(path)?;
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let threads = if duration < SPLIT_SECS {
        1
    } else {
        cores.clamp(1, MAX_THREADS)
    };
    if threads == 1 {
        return scan(path, waveform, waker, 0.0, f64::INFINITY);
    }
    let stretch = duration / threads as f64;
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|index| {
                let from = stretch * index as f64;
                // The last stretch runs on past an underestimated duration.
                let to = if index + 1 == threads {
                    f64::INFINITY
                } else {
                    from + stretch
                };
                scope.spawn(move || scan(path, waveform, waker, from, to))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or(Err(ff::Error::Bug)))
            .collect()
    });
    // Some audio is a waveform; only report a failure if every stretch failed.
    results
        .into_iter()
        .find(Result::is_ok)
        .unwrap_or(Err(ff::Error::StreamNotFound))
}

/// Scan the audio shown from `from` to `to` seconds.
fn scan(
    path: &std::path::Path,
    waveform: &Waveform,
    waker: &Waker,
    from: f64,
    to: f64,
) -> Result<(), ff::Error> {
    let mut input = ff::format::input(path)?;
    let stream = audio_stream(&input).ok_or(ff::Error::StreamNotFound)?;
    let (audio_index, time_base) = (stream.index(), f64::from(stream.time_base()));
    let start_offset = start_time(&input);
    let mut decoder = ff::codec::Context::from_parameters(stream.parameters())?
        .decoder()
        .audio()?;
    // Skip non-audio streams in the demuxer so we don't read video packets' data.
    for mut other in input.streams_mut() {
        if other.index() != audio_index {
            // SAFETY: setting the discard flag on a stream of an open context.
            unsafe { (*other.as_mut_ptr()).discard = ff::ffi::AVDiscard::AVDISCARD_ALL };
        }
    }
    if from > 0.0 {
        // Lands on the packet at or before `from`; earlier samples are skipped.
        seek_discarded(&mut input, from + start_offset)?;
    }
    let mut frame = ff::frame::Audio::empty();
    let mut converter = AudioConverter::new(ff::ChannelLayout::MONO, 1);
    let (mut bucket, mut sum, mut count) = (0usize, 0.0f64, 0usize);
    let mut last_repaint = std::time::Instant::now();

    let mut eof = false;
    while !eof {
        if waveform.cancel.load(Relaxed) {
            return Ok(());
        }
        // A corrupt packet only loses its own samples, so decode errors are
        // skipped rather than ending the scan.
        match input.packets().next() {
            Some((stream, packet)) if stream.index() == audio_index => {
                let _ = decoder.send_packet(&packet);
            }
            Some(_) => continue,
            None => {
                let _ = decoder.send_eof();
                eof = true;
            }
        }
        while decoder.receive_frame(&mut frame).is_ok() {
            let Some(pts) = frame.timestamp().or(frame.pts()) else {
                continue;
            };
            let rate = f64::from(frame.rate().max(1));
            let Some(samples) = converter.run(&mut frame) else {
                continue;
            };
            let start = pts as f64 * time_base - start_offset;
            if start >= to {
                eof = true;
                break;
            }
            let mut levels = lock(&waveform.levels);
            for (i, sample) in samples.iter().enumerate() {
                let time = start + i as f64 / rate;
                if time < from {
                    continue;
                }
                let index = (time / waveform.bucket_secs).max(0.0) as usize;
                if index != bucket && count > 0 {
                    flush(waveform, &mut levels, bucket, sum, count);
                    (sum, count) = (0.0, 0);
                }
                bucket = index;
                sum += f64::from(*sample) * f64::from(*sample);
                count += 1;
            }
        }
        if last_repaint.elapsed().as_millis() > 250 {
            last_repaint = std::time::Instant::now();
            waker.wake();
        }
    }
    if count > 0 {
        flush(waveform, &mut lock(&waveform.levels), bucket, sum, count);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Scan speed on a long file, in seconds of audio per second:
    /// OMMATA_TEST_VIDEO=movie.mkv cargo test --release waveform_speed -- --ignored --nocapture
    #[test]
    #[ignore]
    fn waveform_speed() {
        let path = std::path::PathBuf::from(std::env::var("OMMATA_TEST_VIDEO").unwrap());
        ffmpeg_next::init().unwrap();
        let started = std::time::Instant::now();
        let waveform = super::Waveform::spawn(path, super::Waker::silent());
        let limit: f64 = std::env::var("OMMATA_TEST_SECS")
            .ok()
            .and_then(|secs| secs.parse().ok())
            .unwrap_or(f64::INFINITY);
        while !waveform.done.load(std::sync::atomic::Ordering::Relaxed)
            && started.elapsed().as_secs_f64() < limit
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let audio =
            waveform.scanned.load(std::sync::atomic::Ordering::Relaxed) as f64 * super::BUCKET_SECS;
        let wall = started.elapsed().as_secs_f64();
        eprintln!("{audio:.0}s of audio in {wall:.1}s: {:.0}x", audio / wall);
        waveform.cancel();
    }

    /// Two stretches side by side give the same levels as one pass over
    /// both: OMMATA_TEST_VIDEO=movie.mkv cargo test --release stretches -- --ignored
    #[test]
    #[ignore]
    fn stretches_match_one_pass() {
        let path = std::path::PathBuf::from(std::env::var("OMMATA_TEST_VIDEO").unwrap());
        ffmpeg_next::init().unwrap();
        let waker = super::Waker::silent();
        let (whole, split) = (super::Waveform::default(), super::Waveform::default());
        super::scan(&path, &whole, &waker, 0.0, 240.0).unwrap();
        super::scan(&path, &split, &waker, 0.0, 120.0).unwrap();
        super::scan(&path, &split, &waker, 120.0, 240.0).unwrap();
        let (whole, split) = (super::lock(&whole.levels), super::lock(&split.levels));
        assert_eq!(whole.len(), split.len());
        let worst = whole
            .iter()
            .zip(split.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        let loudest = whole.iter().copied().fold(0.0f32, f32::max);
        eprintln!(
            "{} buckets, worst difference {worst} of {loudest}",
            whole.len()
        );
        assert!(worst <= loudest * 0.05, "worst {worst}");
    }
}

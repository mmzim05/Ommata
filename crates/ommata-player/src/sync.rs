//! Finds how far two videos of the same moment are apart in time, by their
//! audio, or by how their pictures change when the audio doesn't tell.
//!
//! Each file becomes a curve on a fixed time grid (loudness, or the amount of
//! change between frames). The shift with the best normalized
//! cross-correlation of the two curves is the offset between the files.

use crate::hwaccel;
use crate::nvdec;
use crate::pair::Side;
use crate::vaapi;
use crate::video::Hardware;
use crate::waveform;
use cross_correlate::{Correlate, CrossCorrelationMode};
use ffmpeg_next as ff;
use ommata_core::bitmap::Bitmap;
use ommata_core::ffmpeg::{Scaler, start_time, to_bitmap, video_stream};
use ommata_core::waker::Waker;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// The grid of the loudness curves: well under a frame, so the audio lines the
/// pictures up to the frame.
const AUDIO_STEP: f64 = 0.005;
/// The grid of the picture curves. Finer than a frame, since the two videos'
/// frames rarely fall on the same instants.
const FRAME_STEP: f64 = 0.01;
/// How much of each video the picture curves cover: unlike audio, frames take
/// long to read.
const FRAME_SECS: f64 = 180.0;
/// The size frames are compared at.
const THUMB: [u32; 2] = [64, 36];
/// Slower changes than this are dropped from a curve: the level of a
/// recording says nothing about when it was made.
const TREND_SECS: f64 = 1.0;
/// Sound quieter than this (RMS, -60 dB) is the noise of an unused track.
const SILENCE: f32 = 0.001;
/// Changes that add up to less than this in a second are noise in a still.
const STILL_PER_SEC: f64 = 0.1;
/// How alike two pictures of the same thing are at least, from -1 to 1.
const MIN_LIKENESS: f64 = 0.7;
/// Keyframes tell whether two videos differ when there are this many, with no
/// longer gap between them.
const MIN_KEYS: usize = 3;
const MAX_KEY_GAP_SECS: f64 = 12.0;
/// The videos must overlap at least this long for a shift to count.
const MIN_OVERLAP_SECS: f64 = 3.0;
/// The correlation of the best shift, from 0 to 1, below which it is a guess.
const MIN_CORRELATION: f64 = 0.2;
/// How far the best shift must stand out from any other.
const MIN_LEAD: f64 = 1.5;
/// Standing out this far is no chance, but too little to act on.
const MIN_HINT: f64 = 1.25;
/// Shifts this close to the best one are the same peak.
const PEAK_SECS: f64 = 0.5;

/// What an offset was found by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Basis {
    Audio,
    Frames,
}

/// Where the second video lies on the first one's timeline.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Match {
    /// How much later the second video starts, in seconds.
    pub offset: f64,
    pub basis: Basis,
}

/// Why the sound, or the picture, gave no offset.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Miss {
    /// This side has none: no such track, silence, or a still picture.
    Nothing(Side),
    /// The two have nothing in common.
    Different,
    /// One shift fits better than the rest, but it may be chance.
    Unsure,
}

/// Why two videos could not be lined up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoMatch {
    /// One of them is too short to be recognized in the other.
    TooShort,
    Missed {
        sound: Miss,
        picture: Miss,
    },
    /// The search broke down.
    Failed,
}

/// The end of a search.
pub type Found = Result<Match, NoMatch>;

/// A search for the offset, on a background thread. Dropping it stops it.
pub struct AutoSync {
    receiver: Receiver<Found>,
    cancel: Arc<AtomicBool>,
}

impl AutoSync {
    /// Compare `left` and `right`; `waker` is called when the search is done.
    /// With `use_gpu`, frames decode on the GPU.
    pub fn spawn(left: PathBuf, right: PathBuf, waker: Waker, use_gpu: bool) -> Self {
        let (sender, receiver) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("auto sync".into())
            .spawn(move || {
                let found = find(&left, &right, &stop, use_gpu);
                // The comparison may have been closed meanwhile.
                let _ = sender.send(found);
                waker.wake();
            });
        if let Err(error) = spawned {
            eprintln!("ommata: auto sync thread: {error}");
        }
        Self { receiver, cancel }
    }

    /// The result once the search is done.
    pub fn poll(&self) -> Option<Found> {
        match self.receiver.try_recv() {
            Ok(found) => Some(found),
            Err(TryRecvError::Disconnected) => Some(Err(NoMatch::Failed)),
            Err(TryRecvError::Empty) => None,
        }
    }
}

impl Drop for AutoSync {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}

/// The offset by audio, else by frames. What can't work is found out from a
/// few samples of each file, before the curves are made.
fn find(left: &Path, right: &Path, cancel: &Arc<AtomicBool>, use_gpu: bool) -> Found {
    let paths = [left, right];
    let short = |path: &&Path| duration(path).is_some_and(|secs| secs < MIN_OVERLAP_SECS);
    if paths.iter().any(short) {
        return Err(NoMatch::TooShort);
    }
    let sound = match by_audio(paths, cancel) {
        Ok(offset) => {
            return Ok(Match {
                offset,
                basis: Basis::Audio,
            });
        }
        Err(miss) => miss,
    };
    match by_frames(paths, cancel, use_gpu) {
        Ok(offset) => Ok(Match {
            offset,
            basis: Basis::Frames,
        }),
        Err(picture) => Err(NoMatch::Missed { sound, picture }),
    }
}

fn by_audio(paths: [&Path; 2], cancel: &Arc<AtomicBool>) -> Result<f64, Miss> {
    let silent = both(paths, |path| {
        waveform::sampled_silent(path, SILENCE, cancel).unwrap_or(false)
    });
    if let Some(side) = first_side(silent) {
        return Err(Miss::Nothing(side));
    }
    let curves = both(paths, |path| {
        let levels = waveform::levels(path, AUDIO_STEP, cancel).inspect_err(report);
        loudness(&levels.unwrap_or_default())
    });
    shift_of(&curves, AUDIO_STEP)
}

fn by_frames(paths: [&Path; 2], cancel: &AtomicBool, use_gpu: bool) -> Result<f64, Miss> {
    let keys = both(paths, |path| {
        key_pictures(path, cancel, use_gpu)
            .inspect_err(report)
            .unwrap_or_default()
    });
    if look_different(&keys) {
        return Err(Miss::Different);
    }
    let curves = both(paths, |path| {
        changes(path, cancel, use_gpu)
            .inspect_err(report)
            .unwrap_or_default()
    });
    shift_of(&curves, FRAME_STEP)
}

fn report(error: &ff::Error) {
    // Cancelled, or without a sound or picture track: nothing went wrong.
    if !matches!(error, ff::Error::Exit | ff::Error::StreamNotFound) {
        eprintln!("ommata: auto sync: {error}");
    }
}

/// `work` on both files at once.
fn both<T: Default + Send>(paths: [&Path; 2], work: impl Fn(&Path) -> T + Sync) -> [T; 2] {
    let [left, right] = paths;
    std::thread::scope(|scope| {
        let right = scope.spawn(|| work(right));
        [work(left), right.join().unwrap_or_default()]
    })
}

fn first_side(is: [bool; 2]) -> Option<Side> {
    Side::BOTH.into_iter().find(|side| is[side.index()])
}

/// The best shift of the right curve against the left one, if both tell
/// anything at all.
fn shift_of(curves: &[Vec<f64>; 2], step: f64) -> Result<f64, Miss> {
    if let Some(side) = first_side([curves[0].is_empty(), curves[1].is_empty()]) {
        return Err(Miss::Nothing(side));
    }
    best_shift(&curves[0], &curves[1], step)
}

/// The length the file states, without reading it through.
fn duration(path: &Path) -> Option<f64> {
    let input = ff::format::input(path).ok()?;
    let duration = input.duration();
    (duration > 0).then(|| duration as f64 / f64::from(ff::ffi::AV_TIME_BASE))
}

type Curve = Result<Vec<f64>, ff::Error>;

/// Levels as heard: on a log scale, so a quiet and a loud recording of the
/// same sound have the same shape. The floor keeps silence from dominating.
/// Empty for a silent recording.
fn loudness(levels: &[f32]) -> Vec<f64> {
    if levels.iter().all(|level| *level < SILENCE) {
        return Vec::new();
    }
    let total: f64 = levels.iter().map(|level| f64::from(*level)).sum();
    let floor = total / levels.len() as f64 * 0.05;
    levels
        .iter()
        .map(|level| (f64::from(*level) + floor).ln())
        .collect()
}

/// How fast the picture of the video at `path` changes, per `FRAME_STEP`, over
/// its first `FRAME_SECS`. Empty for a picture that stands still.
fn changes(path: &Path, cancel: &AtomicBool, use_gpu: bool) -> Curve {
    let mut curve = Vec::new();
    let mut last: Option<(f64, Bitmap)> = None;
    each_picture(path, false, cancel, use_gpu, |time, thumb| {
        if let Some((before, old)) = &last {
            spread(&mut curve, *before, time, difference(old, &thumb));
        }
        last = Some((time, thumb));
    })?;
    let total: f64 = curve.iter().sum();
    if total < STILL_PER_SEC * curve.len() as f64 * FRAME_STEP {
        curve.clear();
    }
    Ok(curve)
}

/// A few pictures of the video at `path`, quick to get: its keyframes decode
/// without the frames between them.
fn key_pictures(
    path: &Path,
    cancel: &AtomicBool,
    use_gpu: bool,
) -> Result<Vec<KeyPicture>, ff::Error> {
    let mut pictures = Vec::new();
    each_picture(path, true, cancel, use_gpu, |time, thumb| {
        pictures.push(KeyPicture {
            time,
            pattern: pattern(&thumb),
        });
    })?;
    Ok(pictures)
}

/// Hand each frame of the first `FRAME_SECS` of the video at `path`, or only
/// its keyframes, to `visit`: when it shows, and the frame at `THUMB` size.
fn each_picture(
    path: &Path,
    only_keys: bool,
    cancel: &AtomicBool,
    use_gpu: bool,
    mut visit: impl FnMut(f64, Bitmap),
) -> Result<(), ff::Error> {
    let mut input = ff::format::input(path)?;
    let start_offset = start_time(&input);
    let stream = video_stream(&input).ok_or(ff::Error::StreamNotFound)?;
    let (index, time_base) = (stream.index(), f64::from(stream.time_base()));
    let parameters = stream.parameters();
    let codec = ff::codec::Context::from_parameters(stream.parameters())?;
    let hardware = Hardware::for_stream(&parameters, codec.id(), use_gpu);
    let mut decoder = hardware.open(codec, 0)?;
    let mut scaler = Scaler::new().ok_or(ff::Error::Bug)?;
    let (mut frame, mut downloaded) = (ff::frame::Video::empty(), ff::frame::Video::empty());
    let mut rgba = ff::frame::Video::empty();
    let mut ended = false;
    while !ended {
        if cancel.load(Relaxed) {
            return Err(ff::Error::Exit);
        }
        // A corrupt packet only loses its own frame.
        match input.packets().next() {
            Some((stream, packet)) if stream.index() == index => {
                let time = packet
                    .pts()
                    .map(|pts| pts as f64 * time_base - start_offset);
                if only_keys && time.is_some_and(|time| time > FRAME_SECS) {
                    let _ = decoder.send_eof();
                    ended = true;
                } else if only_keys && !packet.is_key() {
                    continue;
                } else {
                    let _ = decoder.send_packet(&packet);
                }
            }
            Some(_) => continue,
            None => {
                let _ = decoder.send_eof();
                ended = true;
            }
        }
        while decoder.receive_frame(&mut frame).is_ok() {
            let Some(pts) = frame.timestamp().or(frame.pts()) else {
                continue;
            };
            let time = pts as f64 * time_base - start_offset;
            if time > FRAME_SECS {
                ended = true;
                break;
            }
            let on_gpu = vaapi::is_hardware(&frame) || nvdec::is_hardware(&frame);
            if on_gpu && !hwaccel::download(&frame, &mut downloaded) {
                continue;
            }
            let picture = if on_gpu { &downloaded } else { &frame };
            if scaler.run(picture, &mut rgba, THUMB[0], THUMB[1]) {
                visit(time, to_bitmap(&rgba));
            }
        }
    }
    Ok(())
}

/// A keyframe, for telling whether two videos show the same things.
struct KeyPicture {
    time: f64,
    pattern: Vec<f64>,
}

/// The light and dark of a picture around its mean, scaled to length 1, so
/// that exposure and contrast don't count. Empty for a blank picture.
fn pattern(picture: &Bitmap) -> Vec<f64> {
    let light: Vec<f64> = picture
        .pixels
        .iter()
        .map(|pixel| pixel[..3].iter().map(|value| f64::from(*value)).sum())
        .collect();
    let count = light.len().max(1) as f64;
    let mean = light.iter().sum::<f64>() / count;
    let length = light
        .iter()
        .map(|value| (value - mean).powi(2))
        .sum::<f64>()
        .sqrt();
    // Three channels, two steps of brightness: less is noise in a black frame.
    if length < 6.0 * count.sqrt() {
        return Vec::new();
    }
    light.iter().map(|value| (value - mean) / length).collect()
}

/// Whether no keyframe of one video looks like any of the other. Not when
/// either has too few to tell: the same moment may then lie between them.
fn look_different(keys: &[Vec<KeyPicture>; 2]) -> bool {
    let tells = |keys: &Vec<KeyPicture>| {
        let mut last = 0.0;
        let close = keys.iter().all(|key| {
            let gap = key.time - last;
            last = key.time;
            gap <= MAX_KEY_GAP_SECS
        });
        close && keys.iter().filter(|key| !key.pattern.is_empty()).count() >= MIN_KEYS
    };
    let alike = |left: &KeyPicture, right: &KeyPicture| {
        let product: f64 = left
            .pattern
            .iter()
            .zip(&right.pattern)
            .map(|(left, right)| left * right)
            .sum();
        product >= MIN_LIKENESS
    };
    keys.iter().all(tells)
        && !keys[0]
            .iter()
            .any(|left| keys[1].iter().any(|right| alike(left, right)))
}

/// The mean difference between two pictures of the same size.
fn difference(left: &Bitmap, right: &Bitmap) -> f64 {
    let total: u64 = left
        .pixels
        .iter()
        .flatten()
        .zip(right.pixels.iter().flatten())
        .map(|(left, right)| u64::from(left.abs_diff(*right)))
        .sum();
    total as f64 / left.pixels.len().max(1) as f64
}

/// Add a change of `amount` that happened somewhere between `from` and `to`
/// seconds to `curve`, evenly.
fn spread(curve: &mut Vec<f64>, from: f64, to: f64, amount: f64) {
    if to <= from || from < 0.0 {
        return;
    }
    let (first, end) = (from / FRAME_STEP, to / FRAME_STEP);
    curve.resize(curve.len().max(end.ceil() as usize), 0.0);
    for (index, value) in curve.iter_mut().enumerate().skip(first as usize) {
        let covered = (index as f64 + 1.0).min(end) - (index as f64).max(first);
        *value += amount * covered.max(0.0) / (end - first);
    }
}

/// `curve` without its slow changes: each value less the mean around it.
fn detrended(curve: &[f64], step: f64) -> Vec<f64> {
    let radius = (TREND_SECS / step / 2.0) as usize;
    let sums = running_sums(curve.iter().copied());
    curve
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let low = index.saturating_sub(radius);
            let high = (index + radius + 1).min(curve.len());
            value - (sums[high] - sums[low]) / (high - low) as f64
        })
        .collect()
}

/// The sum of the first 0, 1, 2 … values.
fn running_sums(values: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut total = 0.0;
    std::iter::once(0.0)
        .chain(values.map(|value| {
            total += value;
            total
        }))
        .collect()
}

/// How many seconds later than `left` the curve `right` starts, both on a grid
/// of `step` seconds, if one shift stands out.
fn best_shift(left: &[f64], right: &[f64], step: f64) -> Result<f64, Miss> {
    let min_overlap = (MIN_OVERLAP_SECS / step) as usize;
    if left.len().min(right.len()) < min_overlap {
        return Err(Miss::Different);
    }
    let (left, right) = (detrended(left, step), detrended(right, step));
    let products = Correlate::create_real_f64(left.len(), right.len(), CrossCorrelationMode::Full)
        .and_then(|correlate| correlate.correlate_managed(&left, &right))
        .inspect_err(|error| eprintln!("ommata: auto sync: {error}"))
        .map_err(|_| Miss::Different)?;
    let left_energy = running_sums(left.iter().map(|value| value * value));
    let right_energy = running_sums(right.iter().map(|value| value * value));
    // Entry `index` has the right curve start `index - (right.len() - 1)`
    // steps after the left one. Its score is the correlation of the part where
    // both are on, weighted by its length: a short overlap matches by chance.
    let zero = right.len() - 1;
    let overlap = |index: usize| {
        let (left_from, right_from) = (index.saturating_sub(zero), zero.saturating_sub(index));
        let length = (left.len() - left_from).min(right.len() - right_from);
        (left_from, right_from, length)
    };
    let correlation = |index: usize| {
        let (left_from, right_from, length) = overlap(index);
        let energy = (left_energy[left_from + length] - left_energy[left_from])
            * (right_energy[right_from + length] - right_energy[right_from]);
        if length < min_overlap || energy <= f64::EPSILON {
            0.0
        } else {
            products[index] / energy.sqrt()
        }
    };
    let scores: Vec<f64> = (0..products.len())
        .map(|index| correlation(index) * (overlap(index).2 as f64).sqrt())
        .collect();
    let highest = |range: std::ops::Range<usize>| {
        range.max_by(|&first, &second| scores[first].total_cmp(&scores[second]))
    };
    let best = highest(0..scores.len()).ok_or(Miss::Different)?;
    let peak = (PEAK_SECS / step) as usize;
    let runner_up = highest(0..best.saturating_sub(peak))
        .into_iter()
        .chain(highest((best + peak).min(scores.len())..scores.len()))
        .map(|index| scores[index])
        .fold(0.0, f64::max);
    if scores[best] <= 0.0 || scores[best] < runner_up * MIN_HINT {
        return Err(Miss::Different);
    }
    if correlation(best) < MIN_CORRELATION || scores[best] < runner_up * MIN_LEAD {
        return Err(Miss::Unsure);
    }
    // The top of the parabola through the peak and its neighbours lies
    // between the grid's steps.
    let around = |index: usize| scores.get(index).copied().unwrap_or(0.0);
    let (before, after) = (around(best.wrapping_sub(1)), around(best + 1));
    let bend = before - 2.0 * scores[best] + after;
    let nudge = if bend < 0.0 {
        ((before - after) / (2.0 * bend)).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    Ok((best as f64 - zero as f64 + nudge) * step)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: f64 = 0.01;

    /// `count` values that never repeat, the same for the same `seed`.
    fn noise(count: usize, seed: u64) -> Vec<f64> {
        let mut state = seed;
        (0..count)
            .map(|_| {
                // xorshift64*
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as f64 / f64::from(u32::MAX)
            })
            .collect()
    }

    fn assert_near(found: Result<f64, Miss>, expected: f64) {
        let found = found.expect("a shift");
        assert!((found - expected).abs() < STEP, "{found} for {expected}");
    }

    #[test]
    fn a_right_video_that_starts_later_has_a_positive_offset() {
        let scene = noise(3000, 7);
        // The right camera started 4 s after the left one.
        assert_near(best_shift(&scene[..2500], &scene[400..], STEP), 4.0);
        assert_near(best_shift(&scene[400..], &scene[..2500], STEP), -4.0);
    }

    #[test]
    fn a_noisier_and_quieter_copy_still_matches() {
        let scene = noise(3000, 7);
        let copy: Vec<f64> = scene[250..]
            .iter()
            .zip(noise(3000, 99))
            .map(|(value, noise)| value * 0.2 + noise * 0.2 + 5.0)
            .collect();
        assert_near(best_shift(&scene, &copy, STEP), 2.5);
    }

    #[test]
    fn unrelated_curves_give_no_offset() {
        assert_eq!(
            best_shift(&noise(3000, 7), &noise(3000, 8), STEP),
            Err(Miss::Different)
        );
    }

    #[test]
    fn a_steady_beat_gives_no_offset() {
        // It matches itself at every beat, so no shift stands out.
        let beat: Vec<f64> = (0..3000)
            .map(|index| f64::from(u8::from(index % 80 < 5)))
            .collect();
        assert_eq!(best_shift(&beat, &beat, STEP), Err(Miss::Different));
    }

    #[test]
    fn silence_and_short_clips_give_no_offset() {
        assert_eq!(
            best_shift(&[0.0; 3000], &[0.0; 3000], STEP),
            Err(Miss::Different)
        );
        assert_eq!(
            best_shift(&noise(100, 7), &noise(100, 7), STEP),
            Err(Miss::Different)
        );
        assert!(loudness(&[0.0; 10]).is_empty());
        assert!(loudness(&[SILENCE / 2.0; 10]).is_empty());
    }

    #[test]
    fn a_faint_likeness_is_not_trusted() {
        let scene = noise(3000, 7);
        let faint = |share: f64| -> Vec<f64> {
            let other = noise(3000, 99);
            scene
                .iter()
                .zip(other)
                .map(|(value, noise)| value * share + noise)
                .collect()
        };
        assert_near(best_shift(&scene, &faint(0.5), STEP), 0.0);
        assert_eq!(best_shift(&scene, &faint(0.11), STEP), Err(Miss::Unsure));
    }

    #[test]
    fn a_copy_that_runs_faster_gives_no_offset() {
        // A film sped up from 24 to 25 frames per second drifts apart.
        let scene = noise(12000, 7);
        let faster: Vec<f64> = (0..11520).map(|index| scene[index * 25 / 24]).collect();
        assert!(best_shift(&scene, &faster, STEP).is_err());
    }

    /// A mono 8 kHz WAV of `levels`, each held for `AUDIO_STEP` seconds.
    fn wav(name: &str, levels: &[f64]) -> PathBuf {
        let hold = (8000.0 * AUDIO_STEP) as usize;
        let samples: Vec<u8> = levels
            .iter()
            .flat_map(|level| (0..hold).map(move |index| (level, index)))
            .flat_map(|(level, index)| {
                let sign = if index % 8 < 4 { 1.0 } else { -1.0 };
                ((level * sign * 20000.0) as i16).to_le_bytes()
            })
            .collect();
        let size = samples.len() as u32;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + size).to_le_bytes());
        bytes.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        bytes.extend(8000u32.to_le_bytes());
        bytes.extend(16000u32.to_le_bytes());
        bytes.extend(b"\x02\0\x10\0data");
        bytes.extend(size.to_le_bytes());
        bytes.extend(samples);
        let path = std::env::temp_dir().join(format!("ommata-{}-{name}.wav", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn sound_files_match_or_say_why_not() {
        ffmpeg_next::init().unwrap();
        // 150 s: long enough for the look at samples.
        let scene = noise(30000, 7);
        let missed = |sound| {
            Err(NoMatch::Missed {
                sound,
                picture: Miss::Nothing(Side::Left),
            })
        };
        let left = wav("scene", &scene);
        let find = |name: &str, levels: &[f64]| {
            let right = wav(name, levels);
            let found = find(&left, &right, &Arc::default(), false);
            std::fs::remove_file(right).unwrap();
            found
        };
        let found = find("later", &scene[840..8000]).unwrap();
        assert!((found.offset - 4.2).abs() < AUDIO_STEP, "{found:?}");
        assert_eq!(found.basis, Basis::Audio);
        assert_eq!(find("other", &noise(30000, 8)), missed(Miss::Different));
        let hiss = vec![0.0005; 30000];
        assert_eq!(find("hiss", &hiss), missed(Miss::Nothing(Side::Right)));
        assert_eq!(find("brief", &scene[..400]), Err(NoMatch::TooShort));
        std::fs::remove_file(left).unwrap();
    }

    #[test]
    fn keyframes_tell_only_when_there_are_enough() {
        let keys = |seed: u64, gap: f64| -> Vec<KeyPicture> {
            (0..5)
                .map(|index| {
                    let light = noise(64 * 36, seed + index);
                    let pixels = light
                        .iter()
                        .map(|value| [(value * 255.0) as u8; 4])
                        .collect();
                    KeyPicture {
                        time: index as f64 * gap,
                        pattern: pattern(&Bitmap {
                            size: [64, 36],
                            pixels,
                        }),
                    }
                })
                .collect()
        };
        assert!(look_different(&[keys(1, 2.0), keys(100, 2.0)]));
        // They share a scene.
        assert!(!look_different(&[keys(1, 2.0), keys(4, 2.0)]));
        assert!(!look_different(&[keys(1, 2.0), keys(100, 60.0)]));
        assert!(!look_different(&[keys(1, 2.0), Vec::new()]));
    }

    #[test]
    fn a_change_between_frames_is_spread_over_the_time_between_them() {
        let mut curve = Vec::new();
        spread(&mut curve, 0.0, 2.0 * FRAME_STEP, 6.0);
        spread(&mut curve, 2.0 * FRAME_STEP, 2.5 * FRAME_STEP, 1.0);
        assert_eq!(curve.len(), 3);
        for (value, expected) in curve.iter().zip([3.0, 3.0, 1.0]) {
            assert!((value - expected).abs() < 1e-6, "{curve:?}");
        }
    }

    /// Two real files, the second starting OMMATA_TEST_OFFSET seconds after
    /// the first: OMMATA_TEST_VIDEO=a.mp4 OMMATA_TEST_VIDEO_2=b.mp4
    /// OMMATA_TEST_OFFSET=4.2 cargo test auto_sync -- --ignored --nocapture
    #[test]
    #[ignore]
    fn auto_sync_finds_the_offset_of_two_files() {
        let var = |name: &str| std::env::var(name).unwrap();
        let expected: f64 = var("OMMATA_TEST_OFFSET").parse().unwrap();
        ffmpeg_next::init().unwrap();
        let started = std::time::Instant::now();
        let found = find(
            var("OMMATA_TEST_VIDEO").as_ref(),
            var("OMMATA_TEST_VIDEO_2").as_ref(),
            &Arc::default(),
            true,
        );
        eprintln!("{found:?} after {:?}", started.elapsed());
        let found = found.expect("a match");
        assert!((found.offset - expected).abs() < 0.02, "{found:?}");
    }
}

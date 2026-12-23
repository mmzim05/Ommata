//! Finds how far two videos of the same moment are apart in time, by their
//! audio, or by how their pictures change when the audio doesn't tell.
//!
//! Each file becomes a curve on a fixed time grid (loudness, or the amount of
//! change between frames). The shift with the best normalized
//! cross-correlation of the two curves is the offset between the files.

use crate::hwaccel;
use crate::nvdec;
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
/// The videos must overlap at least this long for a shift to count.
const MIN_OVERLAP_SECS: f64 = 3.0;
/// The correlation of the best shift, from 0 to 1, below which it is a guess.
const MIN_CORRELATION: f64 = 0.2;
/// How far the best shift must stand out from any other.
const MIN_LEAD: f64 = 1.5;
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

/// A search for the offset, on a background thread. Dropping it stops it.
pub struct AutoSync {
    receiver: Receiver<Option<Match>>,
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

    /// The result once the search is done: the offset, or `None` inside when
    /// the videos don't match.
    pub fn poll(&self) -> Option<Option<Match>> {
        match self.receiver.try_recv() {
            Ok(found) => Some(found),
            Err(TryRecvError::Disconnected) => Some(None),
            Err(TryRecvError::Empty) => None,
        }
    }
}

impl Drop for AutoSync {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}

/// The offset by audio, else by frames, else none.
fn find(left: &Path, right: &Path, cancel: &Arc<AtomicBool>, use_gpu: bool) -> Option<Match> {
    let by = |basis: Basis, step: f64, curve: &(dyn Fn(&Path) -> Curve + Sync)| {
        let (left, right) = std::thread::scope(|scope| {
            let right = scope.spawn(|| curve(right));
            (curve(left), right.join().unwrap_or(Err(ff::Error::Bug)))
        });
        if cancel.load(Relaxed) {
            return None;
        }
        let curves = left.and_then(|left| Ok((left, right?)));
        let (left, right) = curves
            .inspect_err(|error| eprintln!("ommata: auto sync by {basis:?}: {error}"))
            .ok()?;
        let offset = best_shift(&left, &right, step)?;
        Some(Match { offset, basis })
    };
    by(Basis::Audio, AUDIO_STEP, &|path| {
        waveform::levels(path, AUDIO_STEP, cancel).map(|levels| loudness(&levels))
    })
    .or_else(|| {
        by(Basis::Frames, FRAME_STEP, &|path| {
            changes(path, cancel, use_gpu)
        })
    })
}

type Curve = Result<Vec<f64>, ff::Error>;

/// Levels as heard: on a log scale, so a quiet and a loud recording of the
/// same sound have the same shape. The floor keeps silence from dominating.
fn loudness(levels: &[f32]) -> Vec<f64> {
    let total: f64 = levels.iter().map(|level| f64::from(*level)).sum();
    let floor = total / levels.len().max(1) as f64 * 0.05;
    if floor <= 0.0 {
        return Vec::new();
    }
    levels
        .iter()
        .map(|level| (f64::from(*level) + floor).ln())
        .collect()
}

/// How fast the picture of the video at `path` changes, per `FRAME_STEP`, over
/// its first `FRAME_SECS`.
fn changes(path: &Path, cancel: &AtomicBool, use_gpu: bool) -> Curve {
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
    let mut curve = Vec::new();
    let mut last: Option<(f64, Bitmap)> = None;
    let mut ended = false;
    while !ended {
        if cancel.load(Relaxed) {
            return Err(ff::Error::Exit);
        }
        // A corrupt packet only loses its own frame.
        match input.packets().next() {
            Some((stream, packet)) if stream.index() == index => {
                let _ = decoder.send_packet(&packet);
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
            if !scaler.run(picture, &mut rgba, THUMB[0], THUMB[1]) {
                continue;
            }
            let thumb = to_bitmap(&rgba);
            if let Some((before, old)) = &last {
                spread(&mut curve, *before, time, difference(old, &thumb));
            }
            last = Some((time, thumb));
        }
    }
    Ok(curve)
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
/// of `step` seconds. `None` when no shift stands out.
fn best_shift(left: &[f64], right: &[f64], step: f64) -> Option<f64> {
    let min_overlap = (MIN_OVERLAP_SECS / step) as usize;
    if left.len().min(right.len()) < min_overlap {
        return None;
    }
    let (left, right) = (detrended(left, step), detrended(right, step));
    let products = Correlate::create_real_f64(left.len(), right.len(), CrossCorrelationMode::Full)
        .and_then(|correlate| correlate.correlate_managed(&left, &right))
        .inspect_err(|error| eprintln!("ommata: auto sync: {error}"))
        .ok()?;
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
    let best = highest(0..scores.len())?;
    let peak = (PEAK_SECS / step) as usize;
    let runner_up = highest(0..best.saturating_sub(peak))
        .into_iter()
        .chain(highest((best + peak).min(scores.len())..scores.len()))
        .map(|index| scores[index])
        .fold(0.0, f64::max);
    if correlation(best) < MIN_CORRELATION || scores[best] < runner_up * MIN_LEAD {
        return None;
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
    Some((best as f64 - zero as f64 + nudge) * step)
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

    fn assert_near(found: Option<f64>, expected: f64) {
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
        assert_eq!(best_shift(&noise(3000, 7), &noise(3000, 8), STEP), None);
    }

    #[test]
    fn a_steady_beat_gives_no_offset() {
        // It matches itself at every beat, so no shift stands out.
        let beat: Vec<f64> = (0..3000)
            .map(|index| f64::from(u8::from(index % 80 < 5)))
            .collect();
        assert_eq!(best_shift(&beat, &beat, STEP), None);
    }

    #[test]
    fn silence_and_short_clips_give_no_offset() {
        assert_eq!(best_shift(&[0.0; 3000], &[0.0; 3000], STEP), None);
        assert_eq!(best_shift(&noise(100, 7), &noise(100, 7), STEP), None);
        assert!(loudness(&[0.0; 10]).is_empty());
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

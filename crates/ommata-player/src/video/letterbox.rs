//! Finding black bars around the picture.

use super::*;

/// Frame one from a quick slice-threaded decoder, scaled to fit the packed
/// on-screen `target`.
/// How often the bars are measured again while the video plays.
pub(super) const LETTERBOX_EVERY: Duration = Duration::from_secs(2);

/// Measurements combined: a bar is the thinnest of these, so a dark shot
/// (black rows that are picture) doesn't count as a bar.
pub(super) const LETTERBOX_KEEP: usize = 4;

/// The rows of `image` the picture fills, as fractions of its height from
/// the top: (top, bottom). `None` for a frame that is black all over.
pub(super) fn lit_rows(image: &Bitmap) -> Option<(f32, f32)> {
    // Brightest value (of 255) a bar's row may reach: video black with noise.
    const BLACK: u8 = 28;
    let [width, height] = image.size;
    let lit = |row: usize| {
        image.pixels[row * width..(row + 1) * width]
            .iter()
            .any(|[red, green, blue, _]| *red.max(green).max(blue) > BLACK)
    };
    let first = (0..height).find(|row| lit(*row))?;
    let last = (0..height).rfind(|row| lit(*row))?;
    Some((
        first as f32 / height as f32,
        (last + 1) as f32 / height as f32,
    ))
}

/// Keep `shared.area` on the black bars baked into the frame near the
/// playhead: a widescreen film on a 16:9 disc has them, and some (IMAX
/// scenes) come and go. A small frame is decoded every `LETTERBOX_EVERY`
/// while playing, and after each seek.
pub(super) fn watch_letterbox(path: &std::path::Path, shared: &Shared) -> Option<()> {
    let mut input = ff::format::input(path).ok()?;
    let start_offset = start_time(&input);
    let stream = video_stream(&input)?;
    let (index, time_base) = (stream.index(), f64::from(stream.time_base()));
    let mut seen: VecDeque<(f32, f32)> = VecDeque::new();
    let mut measured = f64::NAN;
    loop {
        let waited = Instant::now();
        while waited.elapsed() < LETTERBOX_EVERY {
            if shared.closing.load(Relaxed) {
                return Some(());
            }
            if shared.sought.swap(false, Relaxed) {
                seen.clear();
                measured = f64::NAN;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let at = f64::from_bits(shared.playhead.load(Relaxed));
        // Paused, or barely moved: nothing new to see.
        if (at - measured).abs() < 1.0 {
            continue;
        }
        measured = at;
        if !seek_to(&mut input, at, start_offset) {
            continue;
        }
        let target = (320u64 << 32) | 180;
        let Some((_, image)) = first_frame(&mut input, index, time_base, start_offset, target)
        else {
            continue;
        };
        let Some(rows) = lit_rows(&image) else {
            continue;
        };
        seen.push_back(rows);
        if seen.len() > LETTERBOX_KEEP {
            seen.pop_front();
        }
        let top = seen.iter().map(|rows| rows.0).fold(1.0, f32::min);
        let bottom = seen.iter().map(|rows| rows.1).fold(0.0, f32::max);
        // Bars under 3% are an encode's edge, not a letterbox.
        *lock(&shared.area) = (top > 0.03 || bottom < 0.97).then_some((top, bottom));
    }
}

//! Finding black bars around the picture: above and below it (a widescreen
//! film on a 16:9 disc) or beside it (a 4:3 show on one).

use super::*;

/// Frame one from a quick slice-threaded decoder, scaled to fit the packed
/// on-screen `target`.
/// How often the bars are measured again while the video plays.
pub(super) const LETTERBOX_EVERY: Duration = Duration::from_secs(2);

/// Measurements combined: a bar is the thinnest of these, so a dark shot
/// (black rows that are picture) doesn't count as a bar.
pub(super) const LETTERBOX_KEEP: usize = 4;

/// The part of a frame its picture fills, each side as a fraction of the
/// frame's width (left, right) or height (top, bottom) from its top left.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PictureArea {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl PictureArea {
    /// The whole frame.
    pub const FULL: Self = Self {
        left: 0.0,
        top: 0.0,
        right: 1.0,
        bottom: 1.0,
    };

    /// The largest of `areas`: a bar is the thinnest of the bars seen.
    fn widest<'a>(areas: impl Iterator<Item = &'a Self>) -> Self {
        areas.fold(
            Self {
                left: 1.0,
                top: 1.0,
                right: 0.0,
                bottom: 0.0,
            },
            |sum, area| Self {
                left: sum.left.min(area.left),
                top: sum.top.min(area.top),
                right: sum.right.max(area.right),
                bottom: sum.bottom.max(area.bottom),
            },
        )
    }

    /// Whether any bar is thick enough to be a letterbox: under 3% is an
    /// encode's edge.
    fn has_bars(self) -> bool {
        self.left > 0.03 || self.top > 0.03 || self.right < 0.97 || self.bottom < 0.97
    }
}

/// The rows and columns of `image` the picture fills. `None` for a frame
/// that is black all over.
pub(super) fn lit_area(image: &Bitmap) -> Option<PictureArea> {
    // Brightest value (of 255) a bar's pixel may reach: video black with noise.
    const BLACK: u8 = 28;
    let [width, height] = image.size;
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for (row, pixels) in image.pixels.chunks_exact(width).enumerate() {
        let lit = |pixel: &[u8; 4]| pixel[0].max(pixel[1]).max(pixel[2]) > BLACK;
        let (Some(first), Some(last)) = (pixels.iter().position(lit), pixels.iter().rposition(lit))
        else {
            continue;
        };
        left = left.min(first);
        right = right.max(last + 1);
        top = top.min(row);
        bottom = row + 1;
    }
    (right > 0).then(|| PictureArea {
        left: left as f32 / width as f32,
        top: top as f32 / height as f32,
        right: right as f32 / width as f32,
        bottom: bottom as f32 / height as f32,
    })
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
    let mut seen: VecDeque<PictureArea> = VecDeque::new();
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
        let Some(area) = lit_area(&image) else {
            continue;
        };
        seen.push_back(area);
        if seen.len() > LETTERBOX_KEEP {
            seen.pop_front();
        }
        let area = PictureArea::widest(seen.iter());
        *lock(&shared.area) = area.has_bars().then_some(area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 100×50 frame, black except `lit` (left, top, right, bottom) in pixels.
    fn frame(lit: [usize; 4]) -> Bitmap {
        let pixels = (0..50 * 100)
            .map(|index| {
                let (x, y) = (index % 100, index / 100);
                let inside = (lit[0]..lit[2]).contains(&x) && (lit[1]..lit[3]).contains(&y);
                if inside {
                    [200, 180, 160, 255]
                } else {
                    [4, 4, 4, 255]
                }
            })
            .collect();
        Bitmap::new([100, 50], pixels)
    }

    #[test]
    fn finds_bars_beside_the_picture() {
        let area = lit_area(&frame([12, 0, 88, 50])).unwrap();
        assert_eq!(
            area,
            PictureArea {
                left: 0.12,
                top: 0.0,
                right: 0.88,
                bottom: 1.0
            }
        );
        assert!(area.has_bars());
    }

    #[test]
    fn finds_bars_above_and_below_the_picture() {
        let area = lit_area(&frame([0, 6, 100, 44])).unwrap();
        assert_eq!(
            area,
            PictureArea {
                left: 0.0,
                top: 0.12,
                right: 1.0,
                bottom: 0.88
            }
        );
        assert!(area.has_bars());
    }

    #[test]
    fn a_full_frame_has_no_bars() {
        assert!(!lit_area(&frame([0, 0, 100, 50])).unwrap().has_bars());
        assert_eq!(lit_area(&frame([0, 0, 0, 0])), None);
    }

    #[test]
    fn the_thinnest_bars_seen_count() {
        let dark = PictureArea {
            left: 0.3,
            top: 0.0,
            right: 0.7,
            bottom: 1.0,
        };
        let lit = PictureArea {
            left: 0.1,
            top: 0.0,
            right: 0.9,
            bottom: 1.0,
        };
        let area = PictureArea::widest([dark, lit].iter());
        assert_eq!((area.left, area.right), (0.1, 0.9));
    }
}

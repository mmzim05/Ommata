//! Decoded frames and the cache of them.

use super::*;

/// Pixels of a decoded frame: in system memory, or still in a VA-API
/// surface that the UI thread draws straight from.
pub(super) enum Picture {
    Cpu(Arc<Bitmap>),
    Gpu(VaFrame),
}

pub(super) struct VideoFrame {
    pub(super) serial: u64,
    pub(super) pts: f64,
    pub(super) picture: Picture,
    /// Shown right away but doesn't start the clock (the fast first frame
    /// while the main decoder warms up).
    pub(super) still: bool,
}

/// A drag-cache entry: CPU pixels, or (GPU path) a decoded surface waiting
/// for the UI thread, then the texture it was converted into.
pub(super) enum Cached {
    Cpu(Arc<Bitmap>),
    Pending(VaFrame),
    Texture(Texture, usize),
}

impl Cached {
    pub(super) fn bytes(&self) -> usize {
        match self {
            Self::Cpu(image) => image.bytes(),
            Self::Pending(_) => 0,
            Self::Texture(_, bytes) => *bytes,
        }
    }

    /// What the screen can show of this entry; pending surfaces need
    /// converting first.
    pub(super) fn shown(&self) -> Option<Shown> {
        match self {
            Self::Cpu(image) => Some(Shown::Cpu(image.clone())),
            Self::Pending(_) => None,
            Self::Texture(texture, _) => Some(Shown::Texture(texture.clone())),
        }
    }
}

/// Frames decoded during active drag, already scaled for display and keyed by
/// time in microseconds. The screen shows the best one for the pointer, so
/// going back over frames already seen needs no decoding.
pub(super) struct FrameCache {
    pub(super) frames: BTreeMap<i64, Cached>,
    pub(super) bytes: usize,
    /// Entries still holding a decoder surface.
    pub(super) pending: usize,
    /// One frame's duration: a frame covers [pts, pts + frame).
    pub(super) frame: f64,
}

impl Default for FrameCache {
    fn default() -> Self {
        Self {
            frames: BTreeMap::new(),
            bytes: 0,
            pending: 0,
            frame: 1.0 / 30.0,
        }
    }
}

pub(super) fn micros(time: f64) -> i64 {
    (time * 1e6).round() as i64
}

impl FrameCache {
    pub(super) fn insert(&mut self, pts: f64, entry: Cached, focus: f64) {
        self.bytes += entry.bytes();
        if matches!(entry, Cached::Pending(_)) {
            self.pending += 1;
        }
        if let Some(old) = self.frames.insert(micros(pts), entry) {
            self.forget(old);
        }
        // Over budget: drop whichever end is further from the pointer.
        let focus = micros(focus);
        while self.bytes > CACHE_BYTES {
            let (Some((&first, _)), Some((&last, _))) =
                (self.frames.first_key_value(), self.frames.last_key_value())
            else {
                break;
            };
            if first == last {
                break;
            }
            let evict = if focus - first > last - focus {
                first
            } else {
                last
            };
            if let Some(entry) = self.frames.remove(&evict) {
                self.forget(entry);
            }
        }
    }

    /// Account for an entry leaving the cache.
    pub(super) fn forget(&mut self, entry: Cached) {
        self.bytes -= entry.bytes();
        match entry {
            Cached::Pending(_) => self.pending -= 1,
            Cached::Texture(..) | Cached::Cpu(_) => {}
        }
    }

    pub(super) fn clear(&mut self) {
        for entry in std::mem::take(&mut self.frames).into_values() {
            self.forget(entry);
        }
    }

    /// Average bytes per entry, for sizing prefetch.
    pub(super) fn frame_bytes(&self) -> usize {
        (self.bytes / self.frames.len().max(1)).max(1)
    }

    /// Convert pending surfaces into textures; the surfaces go back to the
    /// decoder once the GPU has read them.
    pub(super) fn convert_pending(&mut self, screen: &mut dyn Screen) -> Result<(), String> {
        for entry in self.frames.values_mut() {
            let Cached::Pending(frame) = entry else {
                continue;
            };
            let (texture, bytes) = screen.new_texture(frame.width, frame.height)?;
            let Cached::Pending(frame) =
                std::mem::replace(entry, Cached::Texture(texture.clone(), bytes))
            else {
                continue;
            };
            self.pending -= 1;
            self.bytes += bytes;
            screen.convert(frame, &texture)?;
        }
        Ok(())
    }

    /// Time of the cached frame showing at `time` (latest at or before it),
    /// else of the next one.
    pub(super) fn key_at(&self, time: f64) -> Option<i64> {
        let key = micros(time + self.frame * 0.5);
        self.frames
            .range(..=key)
            .next_back()
            .or_else(|| self.frames.range(key..).next())
            .map(|(&key, _)| key)
    }

    /// The frame showing at `time`, if it is ready to show.
    pub(super) fn best(&self, time: f64) -> Option<(f64, Shown)> {
        let key = self.key_at(time)?;
        let shown = self.frames.get(&key)?.shown()?;
        Some((key as f64 / 1e6, shown))
    }

    /// The cached frame nearest `to` strictly between the frame at `from` and
    /// `to`: a step toward the pointer that never overshoots it.
    pub(super) fn toward(&self, from: f64, to: f64) -> Option<(f64, Shown)> {
        let half = self.frame * 0.5;
        let ready =
            |(&key, entry): (&i64, &Cached)| entry.shown().map(|shown| (key as f64 / 1e6, shown));
        if to >= from {
            self.frames
                .range(micros(from + half)..=micros(to + half))
                .rev()
                .find_map(ready)
        } else {
            self.frames
                .range(micros(to - half)..micros(from - half))
                .find_map(ready)
        }
    }

    /// Whether the frame showing at `time` is cached (or being converted).
    pub(super) fn has(&self, time: f64) -> bool {
        let key = self.key_at(time).map(|key| key as f64 / 1e6);
        self.covers(time, key)
    }

    /// Whether the frame at `pts` is the one showing at `time`.
    pub(super) fn covers(&self, time: f64, pts: Option<f64>) -> bool {
        pts.is_some_and(|pts| pts <= time + self.frame * 0.5 && pts > time - self.frame * 1.01)
    }
}

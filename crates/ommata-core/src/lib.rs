//! Ommata's core: pictures, sidecars, trimming and the other parts that need
//! neither a window nor a graphics device.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Lock `mutex`, recovering the data if another thread panicked while holding
/// it: every shared value here stays consistent between statements, so a
/// panic elsewhere never leaves it half-written.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub mod annotate;
pub mod bitmap;
pub mod crop;
pub mod ffmpeg;
pub mod heif;
pub mod library;
pub mod picture;
pub mod readahead;
pub mod sidecar;
pub mod trim;
pub mod waker;

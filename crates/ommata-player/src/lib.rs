//! Ommata's player: decodes video, audio, subtitles, waveforms and hover
//! thumbnails, and hands the frames to whatever draws them (see
//! `video::Screen`). It needs no window and no UI toolkit.

pub mod grain;
mod hwaccel;
pub mod nvdec;
pub mod pair;
pub mod preview;
pub mod subtitle;
pub mod sync;
pub mod vaapi;
pub mod video;
pub mod waveform;

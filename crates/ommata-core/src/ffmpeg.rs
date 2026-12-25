//! Small FFmpeg helpers the decoders share: stream lookup, timing, colour
//! conversion and audio conversion.

use crate::bitmap::Bitmap;
use ffmpeg_next as ff;

/// Media time of the first packet in seconds: streams' timestamps are offset
/// by it, and every time this app shows starts at zero.
pub fn start_time(input: &ff::format::context::Input) -> f64 {
    // SAFETY: plain field read on a live, opened context.
    let start = unsafe { (*input.as_ptr()).start_time };
    if start == ff::ffi::AV_NOPTS_VALUE {
        0.0
    } else {
        start as f64 / f64::from(ff::ffi::AV_TIME_BASE)
    }
}

/// The matrix that turns a video frame's YUV into RGB, on the CPU and on the
/// GPU: the one it is tagged with. Without a tag, or with one neither can
/// convert, HD video is BT.709 and SD is BT.601, as players assume.
pub fn video_matrix(frame: &ff::frame::Video) -> ff::ffi::AVColorSpace {
    use ff::ffi::AVColorSpace::*;
    // SAFETY: plain field read on a valid frame.
    match unsafe { (*frame.as_ptr()).colorspace } {
        AVCOL_SPC_BT2020_NCL | AVCOL_SPC_BT2020_CL => AVCOL_SPC_BT2020_NCL,
        AVCOL_SPC_BT470BG | AVCOL_SPC_SMPTE170M => AVCOL_SPC_BT470BG,
        tag @ (AVCOL_SPC_BT709 | AVCOL_SPC_SMPTE240M) => tag,
        _ if frame.height() >= 720 => AVCOL_SPC_BT709,
        _ => AVCOL_SPC_BT470BG,
    }
}

/// Frame converter to RGBA at display size. Uses swscale's frame API, which
/// spreads the work over all cores (a 4K frame is too slow on one) and reads
/// colour range/space from the frames themselves.
pub struct Scaler(*mut ff::ffi::SwsContext);

impl Scaler {
    /// A bilinear converter using all cores; `None` if allocation fails.
    pub fn new() -> Option<Self> {
        // SAFETY: plain allocation; fields are set before first use and the
        // context is freed in Drop.
        unsafe {
            let context = ff::ffi::sws_alloc_context();
            if context.is_null() {
                return None;
            }
            // Without the last two, colours are off by up to 3 of 255.
            (*context).flags = ff::ffi::SwsFlags::SWS_BILINEAR as u32
                | ff::ffi::SwsFlags::SWS_ACCURATE_RND as u32
                | ff::ffi::SwsFlags::SWS_FULL_CHR_H_INT as u32;
            (*context).threads = 0; // automatic
            Some(Self(context))
        }
    }

    /// Convert a video's frame `src` into `dst` as RGBA at `width`×`height`;
    /// false on failure.
    pub fn run(
        &mut self,
        src: &ff::frame::Video,
        dst: &mut ff::frame::Video,
        width: u32,
        height: u32,
    ) -> bool {
        let mut tagged = ff::frame::Video::empty();
        // SAFETY: `tagged` is an empty frame that becomes a new reference to
        // the pixels of `src`, and lets go of it when dropped. Only its own
        // tag changes, not that of `src`.
        unsafe {
            if ff::ffi::av_frame_ref(tagged.as_mut_ptr(), src.as_ptr()) < 0 {
                return false;
            }
            (*tagged.as_mut_ptr()).colorspace = video_matrix(src);
        }
        self.run_still(&tagged, dst, width, height)
    }

    /// `run` for a still picture, whose size says nothing about its matrix:
    /// an untagged one is BT.601.
    pub fn run_still(
        &mut self,
        src: &ff::frame::Video,
        dst: &mut ff::frame::Video,
        width: u32,
        height: u32,
    ) -> bool {
        if dst.width() != width || dst.height() != height {
            *dst = ff::frame::Video::new(ff::format::Pixel::RGBA, width, height);
        }
        // SAFETY: plain field reads and writes on valid frames. An HDR
        // source with an SDR BT.709 output makes swscale tone-map it; SDR
        // stays as it was, untagged, so its colours aren't converted.
        unsafe {
            use ff::ffi::{AVColorPrimaries, AVColorTransferCharacteristic as Trc};
            let hdr = matches!(
                (*src.as_ptr()).color_trc,
                Trc::AVCOL_TRC_SMPTE2084 | Trc::AVCOL_TRC_ARIB_STD_B67
            );
            let frame = dst.as_mut_ptr();
            (*frame).color_trc = if hdr {
                Trc::AVCOL_TRC_BT709
            } else {
                Trc::AVCOL_TRC_UNSPECIFIED
            };
            (*frame).color_primaries = if hdr {
                AVColorPrimaries::AVCOL_PRI_BT709
            } else {
                AVColorPrimaries::AVCOL_PRI_UNSPECIFIED
            };
        }
        // SAFETY: both frames are valid; dst is allocated with matching size.
        unsafe { ff::ffi::sws_scale_frame(self.0, dst.as_mut_ptr(), src.as_ptr()) >= 0 }
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        // SAFETY: frees the context from new().
        unsafe { ff::ffi::sws_free_context(&mut self.0) };
    }
}

/// Seek to the packet at or before `seconds` (with the start offset) when
/// the video stream is discarded. A plain seek then goes by the audio stream, which a Matroska file's index (its
/// cues, video keyframes only) doesn't cover, so FFmpeg would read every
/// byte up to the target. Seeking by the video stream uses the index.
pub fn seek_discarded(
    input: &mut ff::format::context::Input,
    seconds: f64,
) -> Result<(), ff::Error> {
    let video = input
        .streams()
        .best(ff::media::Type::Video)
        .map(|stream| (stream.index(), f64::from(stream.time_base())));
    let Some((index, time_base)) = video.filter(|(_, time_base)| *time_base > 0.0) else {
        let target = (seconds * f64::from(ff::ffi::AV_TIME_BASE)) as i64;
        return input.seek(target, ..target);
    };
    let target = (seconds / time_base) as i64;
    // SAFETY: seeking an open context by one of its own streams.
    let result = unsafe {
        ff::ffi::avformat_seek_file(
            input.as_mut_ptr(),
            index as i32,
            i64::MIN,
            target,
            target,
            0,
        )
    };
    if result < 0 {
        Err(ff::Error::from(result))
    } else {
        Ok(())
    }
}

/// The video stream to play: not a cover picture (an MP3's or M4A's album
/// art comes as a one-frame video stream), so such files play as audio.
pub fn video_stream(input: &ff::format::context::Input) -> Option<ff::Stream<'_>> {
    let picture = |stream: &ff::Stream| {
        stream
            .disposition()
            .contains(ff::format::stream::Disposition::ATTACHED_PIC)
    };
    input
        .streams()
        .best(ff::media::Type::Video)
        .filter(|stream| !picture(stream))
        .or_else(|| {
            input.streams().find(|stream| {
                stream.parameters().medium() == ff::media::Type::Video && !picture(stream)
            })
        })
}

/// Quarter turns clockwise `stream` asks its picture to be shown at, from its
/// display matrix (phones store portrait video sideways with one). Turns that
/// aren't a quarter, and mirroring, are ignored.
pub fn display_turns(stream: &ff::Stream) -> u8 {
    // SAFETY: reads side data owned by the stream's codec parameters, which
    // outlive this call; a display matrix is nine i32s.
    let angle = unsafe {
        let parameters = (*stream.as_ptr()).codecpar;
        let side = ff::ffi::av_packet_side_data_get(
            (*parameters).coded_side_data,
            (*parameters).nb_coded_side_data,
            ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
        );
        if side.is_null() || (*side).size < 36 {
            return 0;
        }
        ff::ffi::av_display_rotation_get((*side).data as *const i32)
    };
    if angle.is_finite() {
        // The matrix holds the turn counter-clockwise.
        ((-angle / 90.0).round() as i64).rem_euclid(4) as u8
    } else {
        0
    }
}

/// `image` turned `turns` quarter turns clockwise.
pub fn turn_image(image: Bitmap, turns: u8) -> Bitmap {
    let [width, height] = image.size;
    let turns = turns % 4;
    if turns == 0 {
        return image;
    }
    let size = if turns == 2 {
        [width, height]
    } else {
        [height, width]
    };
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for y in 0..size[1] {
        for x in 0..size[0] {
            // Where the output pixel (x, y) comes from in the source.
            let (from_x, from_y) = match turns {
                1 => (y, height - 1 - x),
                2 => (width - 1 - x, height - 1 - y),
                _ => (width - 1 - y, x),
            };
            pixels.push(image.pixels[from_y * width + from_x]);
        }
    }
    Bitmap::new(size, pixels)
}

/// Give the frame the default layout for its channel count when the file
/// doesn't specify one (common for PCM in camera MOVs): swresample rejects
/// unspecified layouts, both when configured and per frame. Returns the layout.
fn known_layout(frame: &mut ff::frame::Audio) -> ff::ChannelLayout {
    if frame.channel_layout().bits() == 0 {
        let channels = i32::from(frame.channels()).max(1);
        frame.set_channel_layout(ff::ChannelLayout::default(channels));
    }
    frame.channel_layout()
}

/// Input format a resampler was built for: sample format, layout, rate.
type AudioFormat = (ff::format::Sample, u64, u32);

/// Converts decoded audio of any format to interleaved f32 in a fixed
/// channel layout at the source rate. Rebuilt when the input format changes.
pub struct AudioConverter {
    layout: ff::ChannelLayout,
    channels: usize,
    resampler: Option<(ff::software::resampling::Context, AudioFormat)>,
}

impl AudioConverter {
    /// A converter to `layout`, which has `channels` channels.
    pub fn new(layout: ff::ChannelLayout, channels: usize) -> Self {
        Self {
            layout,
            channels,
            resampler: None,
        }
    }

    /// The samples of `frame`, or `None` if its format can't be converted.
    pub fn run(&mut self, frame: &mut ff::frame::Audio) -> Option<Vec<f32>> {
        let layout = known_layout(frame);
        let format = (frame.format(), layout.bits(), frame.rate());
        if self
            .resampler
            .as_ref()
            .is_none_or(|(_, current)| *current != format)
        {
            // Same rate in and out: the output device runs at the source rate.
            self.resampler = ff::software::resampling::Context::get(
                format.0,
                layout,
                format.2,
                ff::format::Sample::F32(ff::format::sample::Type::Packed),
                self.layout,
                format.2,
            )
            .ok()
            .map(|resampler| (resampler, format));
        }
        let (resampler, _) = self.resampler.as_mut()?;
        let mut out = ff::frame::Audio::empty();
        resampler.run(frame, &mut out).ok()?;
        let bytes = &out.data(0)[..out.samples() * self.channels * 4];
        let samples = bytes.as_chunks::<4>().0;
        Some(
            samples
                .iter()
                .map(|sample| f32::from_ne_bytes(*sample))
                .collect(),
        )
    }
}

/// Copy an RGBA frame from the scaler into a bitmap. swscale's RGBA output
/// is opaque, so it is already premultiplied.
pub fn to_bitmap(frame: &ff::frame::Video) -> Bitmap {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let stride = frame.stride(0);
    let data = frame.data(0);
    let mut pixels = vec![[0, 0, 0, 255]; width * height];
    for (dst, src) in pixels.chunks_exact_mut(width).zip(data.chunks(stride)) {
        dst.copy_from_slice(src[..width * 4].as_chunks::<4>().0);
    }
    Bitmap::new([width, height], pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ff::ffi::AVColorSpace;

    /// A 4:2:0 frame of one limited range colour.
    fn flat(yuv: [u8; 3], [width, height]: [u32; 2], tag: AVColorSpace) -> ff::frame::Video {
        let mut frame = ff::frame::Video::new(ff::format::Pixel::YUV420P, width, height);
        for (plane, value) in yuv.into_iter().enumerate() {
            frame.data_mut(plane).fill(value);
        }
        // SAFETY: plain field writes on a valid frame.
        unsafe {
            (*frame.as_mut_ptr()).colorspace = tag;
            (*frame.as_mut_ptr()).color_range = ff::ffi::AVColorRange::AVCOL_RANGE_MPEG;
        }
        frame
    }

    /// The exact RGB of a limited range `yuv` for the matrix with these weights
    /// of red and blue.
    fn exact(yuv: [u8; 3], [red, blue]: [f64; 2]) -> [f64; 3] {
        let [y, cb, cr] = yuv.map(f64::from);
        let (y, cb, cr) = (
            (y - 16.0) / 219.0,
            (cb - 128.0) / 224.0,
            (cr - 128.0) / 224.0,
        );
        let r = y + 2.0 * (1.0 - red) * cr;
        let b = y + 2.0 * (1.0 - blue) * cb;
        let g = (y - red * r - blue * b) / (1.0 - red - blue);
        [r, g, b].map(|value| value.clamp(0.0, 1.0) * 255.0)
    }

    /// Untagged HD video is BT.709 and SD is BT.601, as on the GPU, and a tag
    /// wins over the size (#78).
    #[test]
    fn video_converts_with_its_matrix() {
        use AVColorSpace::*;
        const BT601: [f64; 2] = [0.299, 0.114];
        const BT709: [f64; 2] = [0.2126, 0.0722];
        const BT2020: [f64; 2] = [0.2627, 0.0593];
        const HD: [u32; 2] = [1920, 1080];
        const SD: [u32; 2] = [720, 576];
        let cases = [
            (HD, AVCOL_SPC_UNSPECIFIED, BT709),
            (SD, AVCOL_SPC_UNSPECIFIED, BT601),
            (HD, AVCOL_SPC_SMPTE170M, BT601),
            (HD, AVCOL_SPC_BT470BG, BT601),
            (SD, AVCOL_SPC_BT709, BT709),
            (HD, AVCOL_SPC_SMPTE240M, [0.212, 0.087]),
            (HD, AVCOL_SPC_BT2020_NCL, BT2020),
            (HD, AVCOL_SPC_BT2020_CL, BT2020),
        ];
        let mut scaler = Scaler::new().unwrap();
        let mut rgba = ff::frame::Video::empty();
        for (size, tag, weights) in cases {
            // As it is, and scaled down: swscale has a path for each.
            for [width, height] in [size, [640, 360]] {
                for yuv in [
                    [126, 110, 140],
                    [60, 120, 150],
                    [180, 140, 100],
                    [16, 128, 128],
                ] {
                    assert!(scaler.run(&flat(yuv, size, tag), &mut rgba, width, height));
                    let expected = exact(yuv, weights);
                    for pixel in rgba.data(0)[..width as usize * 4].as_chunks::<4>().0 {
                        for (value, expected) in pixel.iter().zip(expected) {
                            assert!(
                                (f64::from(*value) - expected).abs() <= 1.0,
                                "{tag:?} {size:?} to {width}x{height}: {yuv:?} is {pixel:?}, \
                                 not {expected:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// FFmpeg's configure drops a decoder whose dependency is missing with no
    /// more than a warning, as it does png without zlib.
    #[test]
    fn lossless_and_intermediate_decoders_are_built_in() {
        for name in [
            "ffv1", "ffvhuff", "huffyuv", "utvideo", "magicyuv", "dnxhd", "cfhd", "rawvideo",
            "v210", "jpeg2000", "png",
        ] {
            assert!(ff::decoder::find_by_name(name).is_some(), "{name}");
        }
    }
}

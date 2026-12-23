//! What the frame says about its colours, for tone mapping.

use super::*;

/// YUV to RGB conversion for the shader: rgb = matrix * (yuv - offset),
/// then HDR brought to SDR (see `TONE_MAP`).
pub(super) struct Colors {
    pub(super) matrix: [f32; 9],
    pub(super) offset: [f32; 3],
    pub(super) transfer: Transfer,
    /// The brightest light in the video, in nits, for tone mapping.
    pub(super) peak: f32,
}

/// How the frame's values encode light, as the shader's `u_transfer`.
#[derive(Clone, Copy)]
pub(super) enum Transfer {
    Sdr = 0,
    Pq = 1,
    Hlg = 2,
}

/// Peak assumed when an HDR video doesn't say: what most are mastered to.
pub(super) const DEFAULT_PEAK: f32 = 1000.0;

/// FFmpeg's AVContentLightMetadata (libavutil/mastering_display_metadata.h),
/// which ffmpeg-sys doesn't bind.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct ContentLight {
    pub(super) max_cll: u32,
    pub(super) max_fall: u32,
}

/// FFmpeg's AVMasteringDisplayMetadata, from the same header.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct MasteringDisplay {
    pub(super) display_primaries: [[ff::ffi::AVRational; 2]; 3],
    pub(super) white_point: [ff::ffi::AVRational; 2],
    pub(super) min_luminance: ff::ffi::AVRational,
    pub(super) max_luminance: ff::ffi::AVRational,
    pub(super) has_primaries: i32,
    pub(super) has_luminance: i32,
}

/// The brightest light in `frame`, in nits: its content light level
/// (MaxCLL), else its mastering display's peak, else `DEFAULT_PEAK`.
pub(super) fn peak_of(frame: &ff::frame::Video) -> f32 {
    use ff::ffi::{AVFrameSideDataType, av_frame_get_side_data, av_q2d};
    // SAFETY: side data of these types holds the named structs, alive as
    // long as the frame.
    let content = unsafe {
        let data = av_frame_get_side_data(
            frame.as_ptr(),
            AVFrameSideDataType::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL,
        );
        (!data.is_null()).then(|| (*(*data).data.cast::<ContentLight>()).max_cll)
    };
    // SAFETY: as above.
    let mastering = unsafe {
        let data = av_frame_get_side_data(
            frame.as_ptr(),
            AVFrameSideDataType::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA,
        );
        (!data.is_null())
            .then(|| *(*data).data.cast::<MasteringDisplay>())
            .filter(|metadata| metadata.has_luminance != 0)
            .map(|metadata| av_q2d(metadata.max_luminance) as f32)
    };
    let peak = match (content, mastering) {
        (Some(max_cll), _) if max_cll > 0 => max_cll as f32,
        (_, Some(max_luminance)) if max_luminance > 0.0 => max_luminance,
        _ => DEFAULT_PEAK,
    };
    peak.clamp(250.0, 10000.0)
}

/// Conversion for the frame's colour space and range. Unspecified HD video
/// is BT.709, SD is BT.601, as players assume. `wide` planes hold their
/// samples in the top bits of 16 (P010), others in 8.
pub(super) fn colors(frame: &ff::frame::Video, wide: bool) -> Colors {
    use ff::ffi::{AVColorRange, AVColorSpace, AVColorTransferCharacteristic};
    // SAFETY: plain field reads on a valid frame.
    let (space, range, trc) = unsafe {
        let frame = frame.as_ptr();
        (
            (*frame).colorspace,
            (*frame).color_range,
            (*frame).color_trc,
        )
    };
    let transfer = match trc {
        AVColorTransferCharacteristic::AVCOL_TRC_SMPTE2084 => Transfer::Pq,
        AVColorTransferCharacteristic::AVCOL_TRC_ARIB_STD_B67 => Transfer::Hlg,
        _ => Transfer::Sdr,
    };
    let (red, blue) = match space {
        AVColorSpace::AVCOL_SPC_BT470BG
        | AVColorSpace::AVCOL_SPC_SMPTE170M
        | AVColorSpace::AVCOL_SPC_SMPTE240M => (0.299, 0.114),
        AVColorSpace::AVCOL_SPC_BT2020_NCL | AVColorSpace::AVCOL_SPC_BT2020_CL => (0.2627, 0.0593),
        AVColorSpace::AVCOL_SPC_BT709 => (0.2126, 0.0722),
        _ if frame.height() >= 720 => (0.2126, 0.0722),
        _ => (0.299, 0.114),
    };
    let green = 1.0 - red - blue;
    let full = range == AVColorRange::AVCOL_RANGE_JPEG;
    // What 1.0 of a sampled value is in the video's own steps: a sample is
    // `value * 2^shift / unit_max`, so a level `n` bits deep is `unit` per step.
    let (bits, unit_max) = if wide {
        (grain::depth(frame).unwrap_or(10).clamp(8, 16), 65535.0)
    } else {
        (8, 255.0)
    };
    let shift = if wide { 16 - bits } else { 0 };
    let unit = (1u32 << shift) as f32 / unit_max;
    let steps = (1u32 << (bits - 8)) as f32;
    let (luma_scale, chroma_scale, black) = if full {
        let scale = 1.0 / (((1u32 << bits) - 1) as f32 * unit);
        (scale, scale, 0.0)
    } else {
        (
            1.0 / (219.0 * steps * unit),
            1.0 / (224.0 * steps * unit),
            16.0 * steps * unit,
        )
    };
    // Columns: contribution of Y, Cb and Cr to (R, G, B).
    let luma = [luma_scale; 3];
    let cb = [
        0.0,
        -2.0 * blue * (1.0 - blue) / green * chroma_scale,
        2.0 * (1.0 - blue) * chroma_scale,
    ];
    let cr = [
        2.0 * (1.0 - red) * chroma_scale,
        -2.0 * red * (1.0 - red) / green * chroma_scale,
        0.0,
    ];
    let middle = (1u32 << (bits - 1)) as f32 * unit;
    Colors {
        matrix: [
            luma[0], luma[1], luma[2], cb[0], cb[1], cb[2], cr[0], cr[1], cr[2],
        ],
        offset: [black, middle, middle],
        peak: match transfer {
            Transfer::Sdr => DEFAULT_PEAK,
            Transfer::Pq | Transfer::Hlg => peak_of(frame),
        },
        transfer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RGB the shader makes of the sampled `yuv`.
    fn rgb(colors: &Colors, yuv: [f32; 3]) -> [f32; 3] {
        let [y, cb, cr] = [0, 1, 2].map(|i| yuv[i] - colors.offset[i]);
        let m = &colors.matrix;
        [0, 1, 2].map(|c| m[c] * y + m[3 + c] * cb + m[6 + c] * cr)
    }

    /// The same picture as 8-bit and as 10-bit video must give the same RGB.
    #[test]
    fn ten_bit_matches_eight_bit() {
        use ff::format::Pixel;
        let eight = colors(&ff::frame::Video::new(Pixel::NV12, 1920, 1080), false);
        let ten = colors(&ff::frame::Video::new(Pixel::P010LE, 1920, 1080), true);
        for [y, cb, cr] in [
            [126.0, 110.0, 140.0],
            [16.0, 128.0, 128.0],
            [235.0, 90.0, 200.0],
        ] {
            let from_eight = rgb(&eight, [y, cb, cr].map(|v| v / 255.0));
            // P010 holds the 10-bit value in the top bits of 16.
            let from_ten = rgb(&ten, [y, cb, cr].map(|v| v * 4.0 * 64.0 / 65535.0));
            for (a, b) in from_eight.iter().zip(from_ten) {
                assert!((a - b).abs() < 1e-4, "{from_eight:?} against {from_ten:?}");
            }
        }
    }
}

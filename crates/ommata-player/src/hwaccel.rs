//! What the VA-API (`vaapi`) and NVDEC (`nvdec`) decoders share: finding
//! FFmpeg's decoder for a device, choosing the device's frame format, and
//! copying a frame into system memory.

use ffmpeg_next as ff;

/// FFmpeg's decoder for `codec` that can decode on a `device_type` device.
/// For AV1 on VA-API this is FFmpeg's own decoder, not the default libdav1d.
pub fn decoder(codec: ff::codec::Id, device_type: ff::ffi::AVHWDeviceType) -> Option<ff::Codec> {
    const HW_DEVICE_CTX: i32 = 0x01;
    let mut state = std::ptr::null_mut();
    // SAFETY: walks FFmpeg's static codec list and their static configs.
    unsafe {
        loop {
            let candidate = ff::ffi::av_codec_iterate(&mut state);
            if candidate.is_null() {
                return None;
            }
            if ff::ffi::av_codec_is_decoder(candidate) == 0 || (*candidate).id != codec.into() {
                continue;
            }
            let mut index = 0;
            loop {
                let config = ff::ffi::avcodec_get_hw_config(candidate, index);
                if config.is_null() {
                    break;
                }
                if (*config).device_type == device_type && (*config).methods & HW_DEVICE_CTX != 0 {
                    return Some(ff::Codec::wrap(candidate));
                }
                index += 1;
            }
        }
    }
}

/// Pick the hardware surface format `FORMAT` (an `AVPixelFormat`) when the
/// decoder offers it for this stream, else its first (software) format.
pub unsafe extern "C" fn prefer<const FORMAT: i32>(
    _context: *mut ff::ffi::AVCodecContext,
    formats: *const ff::ffi::AVPixelFormat,
) -> ff::ffi::AVPixelFormat {
    let mut index = 0;
    // SAFETY: FFmpeg passes a list terminated by AV_PIX_FMT_NONE.
    unsafe {
        loop {
            let format = *formats.add(index);
            if format == ff::ffi::AVPixelFormat::AV_PIX_FMT_NONE {
                return *formats;
            }
            if format as i32 == FORMAT {
                return format;
            }
            index += 1;
        }
    }
}

/// Whether `frame` has the pixel format `format`.
pub fn is_format(frame: &ff::frame::Video, format: ff::ffi::AVPixelFormat) -> bool {
    // SAFETY: plain field read on a valid frame.
    unsafe { (*frame.as_ptr()).format == format as i32 }
}

/// Copy a hardware frame into system memory. Returns false on failure.
pub fn download(hardware: &ff::frame::Video, software: &mut ff::frame::Video) -> bool {
    // SAFETY: both frames are valid; FFmpeg allocates the software frame.
    unsafe {
        ff::ffi::av_frame_unref(software.as_mut_ptr());
        ff::ffi::av_hwframe_transfer_data(software.as_mut_ptr(), hardware.as_ptr(), 0) >= 0
    }
}

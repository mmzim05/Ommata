//! NVDEC decoding for the streams the NVIDIA VA-API driver gets wrong. The GPU
//! still decodes; the frames are then copied into system memory for the CPU
//! draw path, since CUDA surfaces can't be imported into the renderer.

use crate::hwaccel;
use ffmpeg_next as ff;

/// Streams NVDEC decodes in place of VA-API: the NVIDIA VA-API driver
/// advertises VC-1 but returns blank (green) surfaces for it.
pub fn wanted(codec: ff::codec::Id) -> bool {
    matches!(codec, ff::codec::Id::VC1 | ff::codec::Id::WMV3)
}

/// FFmpeg's decoder for `codec` that can decode on an NVDEC device.
pub fn decoder(codec: ff::codec::Id) -> Option<ff::Codec> {
    hwaccel::decoder(codec, ff::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA)
}

/// The CUDA device NVDEC decodes on.
pub struct NvdecDevice(*mut ff::ffi::AVBufferRef);

// SAFETY: the device reference is only created, cloned and freed; FFmpeg's
// hardware device contexts are thread-safe.
unsafe impl Send for NvdecDevice {}

impl NvdecDevice {
    /// Open the first CUDA device, or `None` without an NVIDIA driver.
    pub fn open() -> Option<Self> {
        let mut device = std::ptr::null_mut();
        // SAFETY: FFmpeg writes a new reference into `device` on success.
        let status = unsafe {
            ff::ffi::av_hwdevice_ctx_create(
                &mut device,
                ff::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            )
        };
        (status >= 0 && !device.is_null()).then_some(Self(device))
    }

    /// Make `decoder` decode on this device. The decoder takes its own
    /// reference, and falls back to its software decoding when NVDEC refuses
    /// the stream.
    pub fn attach(&self, decoder: &mut ff::codec::Context) {
        // SAFETY: plain field writes on a codec context that isn't open yet.
        unsafe {
            let context = decoder.as_mut_ptr();
            (*context).hw_device_ctx = ff::ffi::av_buffer_ref(self.0);
            (*context).get_format =
                Some(hwaccel::prefer::<{ ff::ffi::AVPixelFormat::AV_PIX_FMT_CUDA as i32 }>);
        }
    }
}

impl Drop for NvdecDevice {
    fn drop(&mut self) {
        // SAFETY: releases the reference from open().
        unsafe { ff::ffi::av_buffer_unref(&mut self.0) };
    }
}

/// Whether `frame` lives in an NVDEC (CUDA) surface.
pub fn is_hardware(frame: &ff::frame::Video) -> bool {
    hwaccel::is_format(frame, ff::ffi::AVPixelFormat::AV_PIX_FMT_CUDA)
}

//! VA-API decoding: the device FFmpeg decodes on, and decoded frames that stay
//! in GPU surfaces. Drawing them is the renderer's job (`gpu`); nothing here
//! needs a window or a graphics API.

use crate::grain::Grain;
use ffmpeg_next as ff;
use std::ffi::c_void;

/// Handle of the VA-API display a surface belongs to.
#[derive(Clone, Copy)]
pub struct VaDisplay(*mut c_void);

// SAFETY: a VADisplay is a thread-safe libva handle; libva serializes calls.
unsafe impl Send for VaDisplay {}

impl VaDisplay {
    /// Whether the driver decodes the VAProfile `profile`; a profile the
    /// GPU only encodes has no VLD (decode) entry point.
    pub(crate) fn can_decode(self, profile: i32) -> bool {
        const VA_ENTRYPOINT_VLD: i32 = 1;
        // SAFETY: libva fills at most vaMaxNumEntrypoints() entries.
        unsafe {
            let mut entrypoints = vec![0; vaMaxNumEntrypoints(self.0).max(0) as usize];
            let mut count = 0;
            let status =
                vaQueryConfigEntrypoints(self.0, profile, entrypoints.as_mut_ptr(), &mut count);
            status == VA_STATUS_SUCCESS
                && entrypoints[..count.max(0) as usize].contains(&VA_ENTRYPOINT_VLD)
        }
    }
}

const VA_STATUS_SUCCESS: i32 = 0;
const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x4000_0000;
const VA_EXPORT_SURFACE_READ_ONLY: u32 = 0x0001;
const VA_EXPORT_SURFACE_SEPARATE_LAYERS: u32 = 0x0004;
pub(crate) const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// DRM fourcc "R16 ": the 16-bit luma plane of P010 and P012 surfaces.
pub(crate) const DRM_FORMAT_R16: u32 = 0x2036_3152;

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct DrmObject {
    pub(crate) fd: i32,
    pub(crate) size: u32,
    pub(crate) modifier: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct DrmLayer {
    pub(crate) drm_format: u32,
    pub(crate) num_planes: u32,
    pub(crate) object_index: [u32; 4],
    pub(crate) offset: [u32; 4],
    pub(crate) pitch: [u32; 4],
}

/// libva's VADRMPRIMESurfaceDescriptor.
#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmDescriptor {
    pub(crate) fourcc: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) num_objects: u32,
    pub(crate) objects: [DrmObject; 4],
    pub(crate) num_layers: u32,
    pub(crate) layers: [DrmLayer; 4],
}

#[link(name = "va")]
unsafe extern "C" {
    fn vaSyncSurface(display: *mut c_void, surface: u32) -> i32;
    fn vaMaxNumEntrypoints(display: *mut c_void) -> i32;
    fn vaQueryConfigEntrypoints(
        display: *mut c_void,
        profile: i32,
        entrypoints: *mut i32,
        count: *mut i32,
    ) -> i32;
    fn vaExportSurfaceHandle(
        display: *mut c_void,
        surface: u32,
        mem_type: u32,
        flags: u32,
        descriptor: *mut c_void,
    ) -> i32;
}

/// FFmpeg's decoder for `codec` that can decode on a VA-API device. For AV1
/// this is FFmpeg's own decoder, not the default libdav1d.
pub fn decoder(codec: ff::codec::Id) -> Option<ff::Codec> {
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
                if (*config).device_type == ff::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI
                    && (*config).methods & HW_DEVICE_CTX != 0
                {
                    return Some(ff::Codec::wrap(candidate));
                }
                index += 1;
            }
        }
    }
}

/// The VA-API device a decoder renders into.
pub struct VaDevice(*mut ff::ffi::AVBufferRef);

// SAFETY: the device reference is only created, cloned and freed; FFmpeg's
// hardware device contexts are thread-safe.
unsafe impl Send for VaDevice {}

impl VaDevice {
    /// Open the default render node, or `None` without a usable GPU driver.
    pub fn open() -> Option<Self> {
        let mut device = std::ptr::null_mut();
        // SAFETY: FFmpeg writes a new reference into `device` on success.
        let status = unsafe {
            ff::ffi::av_hwdevice_ctx_create(
                &mut device,
                ff::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            )
        };
        (status >= 0 && !device.is_null()).then_some(Self(device))
    }

    /// Whether this GPU can decode the stream of `parameters`. Only AV1 is
    /// checked: FFmpeg's AV1 decoder has no CPU fallback, while the other
    /// decoders fall back on their own when the GPU lacks a profile.
    pub fn decodes(&self, parameters: &ff::codec::Parameters) -> bool {
        const VA_PROFILE_AV1_PROFILE0: i32 = 32;
        const VA_PROFILE_AV1_PROFILE1: i32 = 33;
        const AV_PROFILE_AV1_HIGH: i32 = 1;
        if parameters.id() != ff::codec::Id::AV1 {
            return true;
        }
        // SAFETY: plain field read on valid codec parameters.
        let profile = match unsafe { (*parameters.as_ptr()).profile } {
            AV_PROFILE_AV1_HIGH => VA_PROFILE_AV1_PROFILE1,
            // Main, and streams that don't say, which are almost always main.
            _ => VA_PROFILE_AV1_PROFILE0,
        };
        self.display().can_decode(profile)
    }

    /// Make `decoder` decode into this device's surfaces when it supports the
    /// codec. `surfaces` frames may be held outside the decoder at once.
    pub fn attach(&self, decoder: &mut ff::codec::Context, surfaces: i32) {
        // SAFETY: plain field writes on a codec context that isn't open yet;
        // the decoder takes its own reference to the device.
        unsafe {
            let context = decoder.as_mut_ptr();
            (*context).hw_device_ctx = ff::ffi::av_buffer_ref(self.0);
            (*context).get_format = Some(prefer_vaapi);
            (*context).extra_hw_frames = surfaces;
            // Film grain comes back as parameters for the shader instead of
            // being left to the driver, which may not apply it (grain.rs).
            (*context).export_side_data |= ff::ffi::AV_CODEC_EXPORT_DATA_FILM_GRAIN;
        }
    }

    /// The libva display of this device.
    pub fn display(&self) -> VaDisplay {
        // SAFETY: a VAAPI device context's hwctx is an AVVAAPIDeviceContext.
        unsafe {
            let device = (*self.0).data.cast::<ff::ffi::AVHWDeviceContext>();
            let hwctx = (*device).hwctx.cast::<ff::ffi::AVVAAPIDeviceContext>();
            VaDisplay((*hwctx).display)
        }
    }
}

impl Drop for VaDevice {
    fn drop(&mut self) {
        // SAFETY: releases the reference from open().
        unsafe { ff::ffi::av_buffer_unref(&mut self.0) };
    }
}

/// Pick the VA-API surface format when the decoder offers it for this
/// stream, else its first (software) format.
unsafe extern "C" fn prefer_vaapi(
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
            if format == ff::ffi::AVPixelFormat::AV_PIX_FMT_VAAPI {
                return format;
            }
            index += 1;
        }
    }
}

/// Whether `frame` lives in a VA-API surface.
pub fn is_hardware(frame: &ff::frame::Video) -> bool {
    // SAFETY: plain field read on a valid frame.
    unsafe { (*frame.as_ptr()).format == ff::ffi::AVPixelFormat::AV_PIX_FMT_VAAPI as i32 }
}

/// Copy a VA-API frame into system memory (the fallback when the GPU path
/// fails). Returns false on failure.
pub fn download(hardware: &ff::frame::Video, software: &mut ff::frame::Video) -> bool {
    // SAFETY: both frames are valid; FFmpeg allocates the software frame.
    unsafe {
        ff::ffi::av_frame_unref(software.as_mut_ptr());
        ff::ffi::av_hwframe_transfer_data(software.as_mut_ptr(), hardware.as_ptr(), 0) >= 0
    }
}

/// A decoded frame in a VA-API surface, to be drawn at `width`×`height`.
pub struct VaFrame {
    frame: ff::frame::Video,
    display: VaDisplay,
    /// AV1 film grain to add while drawing.
    grain: Option<Box<Grain>>,
    pub width: u32,
    pub height: u32,
}

impl VaFrame {
    /// Wait for the GPU to finish decoding `frame`; `None` if it failed.
    pub fn new(
        frame: ff::frame::Video,
        display: VaDisplay,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        let surface = surface_id(&frame);
        // SAFETY: the surface belongs to `display` and is kept alive by `frame`.
        let status = unsafe { vaSyncSurface(display.0, surface) };
        (status == VA_STATUS_SUCCESS).then(|| Self {
            grain: Grain::of(&frame).map(Box::new),
            frame,
            display,
            width,
            height,
        })
    }

    /// The decoded frame, for its colour description and size.
    pub(crate) fn video(&self) -> &ff::frame::Video {
        &self.frame
    }

    /// The film grain to add while drawing, if the stream has any.
    pub(crate) fn grain(&self) -> Option<&Grain> {
        self.grain.as_deref()
    }

    /// Export the surface as DMA-BUF planes. The caller owns the file
    /// descriptors in the result.
    pub(crate) fn export(&self) -> Result<DrmDescriptor, String> {
        let mut descriptor = DrmDescriptor::default();
        // SAFETY: the surface is alive while `self` is; libva fills the
        // descriptor and hands us ownership of its file descriptors.
        let status = unsafe {
            vaExportSurfaceHandle(
                self.display.0,
                surface_id(&self.frame),
                VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS,
                (&mut descriptor as *mut DrmDescriptor).cast(),
            )
        };
        if status == VA_STATUS_SUCCESS {
            Ok(descriptor)
        } else {
            Err(format!("vaExportSurfaceHandle failed ({status})"))
        }
    }

    /// Bytes of the surface, for queue budgets.
    pub fn bytes(&self) -> usize {
        self.frame.width() as usize * self.frame.height() as usize * 3 / 2
    }
}

fn surface_id(frame: &ff::frame::Video) -> u32 {
    // SAFETY: a VAAPI frame stores its VASurfaceID in data[3].
    unsafe { (*frame.as_ptr()).data[3] as usize as u32 }
}

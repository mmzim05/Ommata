//! VA-API decoding: the device FFmpeg decodes on, and decoded frames that stay
//! in GPU surfaces. Drawing them is the renderer's job (`gpu`); nothing here
//! needs a window or a graphics API.

use crate::grain::Grain;
use crate::hwaccel;
use crate::nvdec;
use ffmpeg_next as ff;
use std::ffi::{CStr, c_char, c_void};

/// Handle of the VA-API display a surface belongs to.
#[derive(Clone, Copy)]
pub struct VaDisplay(*mut c_void);

// SAFETY: a VADisplay is a thread-safe libva handle; libva serializes calls.
unsafe impl Send for VaDisplay {}

impl VaDisplay {
    /// Whether the display is served by the NVIDIA driver, which runs on
    /// NVDEC.
    fn is_nvdec_driver(self) -> bool {
        // SAFETY: libva returns a static string, or null before it is set up.
        unsafe {
            let vendor = vaQueryVendorString(self.0);
            !vendor.is_null()
                && CStr::from_ptr(vendor)
                    .to_string_lossy()
                    .contains(NVDEC_VENDOR)
        }
    }

    /// Whether the driver decodes the VAProfile `profile`; a profile the
    /// GPU only encodes has no VLD (decode) entry point.
    pub fn can_decode(self, profile: i32) -> bool {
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

    /// Wait until the NVIDIA driver has written the decoded picture into
    /// `surface`, which must have been exported already: the driver has no
    /// buffer to read before that when decoding failed.
    ///
    /// The driver copies each picture from NVDEC into the exported buffer with
    /// CUDA, and up to 0.0.19 vaSyncSurface returns once that copy is queued,
    /// not finished (elFarto/nvidia-vaapi-driver#482). The buffer can then
    /// still hold the picture the surface was last used for (#70). Reading a
    /// few pixels back runs after the copy on the same CUDA stream, and
    /// returns only when it is done.
    fn finish_nvdec_copy(self, surface: u32) {
        const SIZE: u16 = 16;
        let mut format = VaImageFormat {
            fourcc: u32::from_le_bytes(*b"NV12"),
            byte_order: VA_LSB_FIRST,
            bits_per_pixel: 12,
            ..Default::default()
        };
        let mut image = VaImage::default();
        let (side, region) = (i32::from(SIZE), u32::from(SIZE));
        // SAFETY: libva fills `image`, which is destroyed only if it was
        // created. The caller keeps `surface` alive, and it is larger than the
        // region read. A failed read leaves the frame as vaSyncSurface left it.
        unsafe {
            if vaCreateImage(self.0, &mut format, side, side, &mut image) == VA_STATUS_SUCCESS {
                vaGetImage(self.0, surface, 0, 0, region, region, image.image_id);
                vaDestroyImage(self.0, image.image_id);
            }
        }
    }
}

const VA_STATUS_SUCCESS: i32 = 0;
const VA_LSB_FIRST: u32 = 1;
/// What the NVIDIA VA-API driver (libva-nvidia-driver) calls itself.
const NVDEC_VENDOR: &str = "NVDEC";
const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x4000_0000;
const VA_EXPORT_SURFACE_READ_ONLY: u32 = 0x0001;
const VA_EXPORT_SURFACE_SEPARATE_LAYERS: u32 = 0x0004;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// DRM fourcc "R16 ": the 16-bit luma plane of P010 and P012 surfaces.
pub const DRM_FORMAT_R16: u32 = 0x2036_3152;

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct DrmObject {
    pub fd: i32,
    pub size: u32,
    pub modifier: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct DrmLayer {
    pub drm_format: u32,
    pub num_planes: u32,
    pub object_index: [u32; 4],
    pub offset: [u32; 4],
    pub pitch: [u32; 4],
}

/// libva's VADRMPRIMESurfaceDescriptor.
#[repr(C)]
#[derive(Default)]
pub struct DrmDescriptor {
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub num_objects: u32,
    pub objects: [DrmObject; 4],
    pub num_layers: u32,
    pub layers: [DrmLayer; 4],
}

/// libva's VAImageFormat.
#[repr(C)]
#[derive(Default)]
struct VaImageFormat {
    fourcc: u32,
    byte_order: u32,
    bits_per_pixel: u32,
    depth: u32,
    red_mask: u32,
    green_mask: u32,
    blue_mask: u32,
    alpha_mask: u32,
    va_reserved: [u32; 4],
}

/// libva's VAImage.
#[repr(C)]
#[derive(Default)]
struct VaImage {
    image_id: u32,
    format: VaImageFormat,
    buf: u32,
    width: u16,
    height: u16,
    data_size: u32,
    num_planes: u32,
    pitches: [u32; 3],
    offsets: [u32; 3],
    num_palette_entries: i32,
    entry_bytes: i32,
    component_order: [i8; 4],
    va_reserved: [u32; 4],
}

#[link(name = "va")]
unsafe extern "C" {
    fn vaQueryVendorString(display: *mut c_void) -> *const c_char;
    fn vaSyncSurface(display: *mut c_void, surface: u32) -> i32;
    fn vaCreateImage(
        display: *mut c_void,
        format: *mut VaImageFormat,
        width: i32,
        height: i32,
        image: *mut VaImage,
    ) -> i32;
    fn vaGetImage(
        display: *mut c_void,
        surface: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        image: u32,
    ) -> i32;
    fn vaDestroyImage(display: *mut c_void, image: u32) -> i32;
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
    hwaccel::decoder(codec, ff::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI)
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

    /// Whether this GPU decodes the stream of `parameters` correctly. AV1 is
    /// checked against the driver's profiles: FFmpeg's AV1 decoder has no CPU
    /// fallback, while the other decoders fall back on their own when the GPU
    /// lacks a profile. The NVIDIA driver is a profile-less case: it lists
    /// VC-1 but returns blank surfaces for it (`nvdec` decodes that instead).
    pub fn decodes(&self, parameters: &ff::codec::Parameters) -> bool {
        const VA_PROFILE_AV1_PROFILE0: i32 = 32;
        const VA_PROFILE_AV1_PROFILE1: i32 = 33;
        const AV_PROFILE_AV1_HIGH: i32 = 1;
        if nvdec::wanted(parameters.id()) {
            return !self.display().is_nvdec_driver();
        }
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
            (*context).get_format =
                Some(hwaccel::prefer::<{ ff::ffi::AVPixelFormat::AV_PIX_FMT_VAAPI as i32 }>);
            (*context).extra_hw_frames = surfaces;
            if self.display().is_nvdec_driver() {
                (*context).get_buffer2 = Some(settled_buffer);
            }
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

/// FFmpeg's own buffer for a new picture, once the last picture decoded into
/// that surface is finished.
///
/// The NVIDIA driver keeps one "busy" flag per surface and finishes pictures on
/// its own thread. A picture that is skipped (while seeking) or never shown
/// gives its surface back unfinished. When the surface is reused at once, the
/// old picture finishing clears the flag of the new one: vaSyncSurface then
/// returns early, and the old picture is shown in place of the new (#70).
unsafe extern "C" fn settled_buffer(
    context: *mut ff::ffi::AVCodecContext,
    frame: *mut ff::ffi::AVFrame,
    flags: i32,
) -> i32 {
    // SAFETY: FFmpeg passes a valid context and frame. A VA-API frame it has
    // allocated holds its surface in data[3] and its AVHWFramesContext, whose
    // device is an AVVAAPIDeviceContext.
    unsafe {
        let status = ff::ffi::avcodec_default_get_buffer2(context, frame, flags);
        if status >= 0
            && (*frame).format == ff::ffi::AVPixelFormat::AV_PIX_FMT_VAAPI as i32
            && !(*frame).hw_frames_ctx.is_null()
        {
            let frames = (*(*frame).hw_frames_ctx)
                .data
                .cast::<ff::ffi::AVHWFramesContext>();
            let hwctx = (*(*frames).device_ctx)
                .hwctx
                .cast::<ff::ffi::AVVAAPIDeviceContext>();
            // A failure here shows up again when the new picture is synced.
            vaSyncSurface((*hwctx).display, (*frame).data[3] as usize as u32);
        }
        status
    }
}

/// Whether `frame` lives in a VA-API surface.
pub fn is_hardware(frame: &ff::frame::Video) -> bool {
    hwaccel::is_format(frame, ff::ffi::AVPixelFormat::AV_PIX_FMT_VAAPI)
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
    pub fn video(&self) -> &ff::frame::Video {
        &self.frame
    }

    /// The film grain to add while drawing, if the stream has any.
    pub fn grain(&self) -> Option<&Grain> {
        self.grain.as_deref()
    }

    /// Export the surface as DMA-BUF planes holding the finished picture. The
    /// caller owns the file descriptors in the result.
    pub fn export(&self) -> Result<DrmDescriptor, String> {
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
        if status != VA_STATUS_SUCCESS {
            return Err(format!("vaExportSurfaceHandle failed ({status})"));
        }
        if self.display.is_nvdec_driver() {
            self.display.finish_nvdec_copy(surface_id(&self.frame));
        }
        Ok(descriptor)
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

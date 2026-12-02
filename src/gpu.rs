//! Zero-copy video frames: VA-API decodes into GPU surfaces, each surface is
//! exported as DMA-BUF planes, imported into Vulkan, and converted from YUV
//! to RGB by a shader straight into GPU textures. Pixels never pass through
//! the CPU.

use crate::grain::{self, Grain};
use eframe::egui::TextureId;
use eframe::egui::mutex::RwLock;
use eframe::egui_wgpu;
use ffmpeg_next as ff;
use std::ffi::c_void;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;

/// Handle of the VA-API display a surface belongs to.
#[derive(Clone, Copy)]
pub struct VaDisplay(*mut c_void);

// SAFETY: a VADisplay is a thread-safe libva handle; libva serializes calls.
unsafe impl Send for VaDisplay {}

impl VaDisplay {
    /// Whether the driver decodes the VAProfile `profile`; a profile the
    /// GPU only encodes has no VLD (decode) entry point.
    fn can_decode(self, profile: i32) -> bool {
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
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// DRM fourcc "R16 ": the 16-bit luma plane of P010 and P012 surfaces.
const DRM_FORMAT_R16: u32 = 0x2036_3152;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmObject {
    fd: i32,
    size: u32,
    modifier: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmLayer {
    drm_format: u32,
    num_planes: u32,
    object_index: [u32; 4],
    offset: [u32; 4],
    pitch: [u32; 4],
}

/// libva's VADRMPRIMESurfaceDescriptor.
#[repr(C)]
#[derive(Default)]
struct DrmDescriptor {
    fourcc: u32,
    width: u32,
    height: u32,
    num_objects: u32,
    objects: [DrmObject; 4],
    num_layers: u32,
    layers: [DrmLayer; 4],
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

    /// Bytes of the surface, for queue budgets.
    pub fn bytes(&self) -> usize {
        self.frame.width() as usize * self.frame.height() as usize * 3 / 2
    }
}

fn surface_id(frame: &ff::frame::Video) -> u32 {
    // SAFETY: a VAAPI frame stores its VASurfaceID in data[3].
    unsafe { (*frame.as_ptr()).data[3] as usize as u32 }
}

/// DRM formats of the planes VA-API exports, and the texture formats they
/// are imported as.
const DRM_FORMAT_R8: u32 = 0x2020_3852;
const DRM_FORMAT_GR88: u32 = 0x3838_5247;
const DRM_FORMAT_RG88: u32 = 0x3838_4752;
const DRM_FORMAT_GR1616: u32 = 0x3233_5247;
const DRM_FORMAT_RG1616: u32 = 0x3233_4752;
const DRM_FORMAT_MOD_LINEAR: u64 = 0;

fn plane_format(drm_format: u32) -> Option<wgpu::TextureFormat> {
    match drm_format {
        DRM_FORMAT_R8 => Some(wgpu::TextureFormat::R8Unorm),
        DRM_FORMAT_R16 => Some(wgpu::TextureFormat::R16Unorm),
        // NVIDIA's driver names its chroma planes RG, but stores Cb first
        // like the GR planes of others.
        DRM_FORMAT_GR88 | DRM_FORMAT_RG88 => Some(wgpu::TextureFormat::Rg8Unorm),
        DRM_FORMAT_GR1616 | DRM_FORMAT_RG1616 => Some(wgpu::TextureFormat::Rg16Unorm),
        _ => None,
    }
}

/// The format of the screen texture and the converted frames.
const FRAME_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// One triangle covering the target, with `uv` running 0..1 over it from
/// the top-left; the target's first row is the frame's first row.
const VERTEX_SHADER: &str = r#"
struct Corner {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> Corner {
    let corner = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    var out: Corner;
    out.uv = corner;
    out.position = vec4<f32>(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
    return out;
}
"#;

/// HDR (PQ or HLG, BT.2020) to SDR: decode to light in units of SDR white
/// (203 nits), convert the primaries to BT.709, bring highlights down to
/// white along a soft shoulder that leaves the darker part as it is, and
/// encode with the BT.1886 gamma SDR video uses. Scaling by the brightest
/// channel keeps each colour's hue and saturation. SDR passes through.
const TONE_MAP: &str = r#"
const SDR_WHITE: f32 = 203.0;
const KNEE: f32 = 0.6;

fn pq_to_light(signal: vec3<f32>) -> vec3<f32> {
    let power = pow(clamp(signal, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 78.84375));
    let light = pow(
        max(power - 0.8359375, vec3<f32>(0.0)) / (18.8515625 - 18.6875 * power),
        vec3<f32>(1.0 / 0.1593017578125)
    );
    return light * 10000.0 / SDR_WHITE;
}

fn hlg_channel(signal: f32) -> f32 {
    let value = clamp(signal, 0.0, 1.0);
    if value <= 0.5 {
        return value * value / 3.0;
    }
    return (exp((value - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
}

fn hlg_to_light(signal: vec3<f32>) -> vec3<f32> {
    let scene = vec3<f32>(hlg_channel(signal.r), hlg_channel(signal.g), hlg_channel(signal.b));
    // The reference display's system gamma at 1000 nits.
    let luma = dot(scene, vec3<f32>(0.2627, 0.6780, 0.0593));
    return scene * pow(max(luma, 1e-6), 0.2) * 1000.0 / SDR_WHITE;
}

fn bt2020_to_bt709(light: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(light, vec3<f32>(1.6605, -0.5876, -0.0728)),
        dot(light, vec3<f32>(-0.1246, 1.1329, -0.0083)),
        dot(light, vec3<f32>(-0.0182, -0.1006, 1.1187))
    );
}

fn shoulder(light: f32, peak: f32) -> f32 {
    if light <= KNEE || peak <= 1.0 {
        return min(light, 1.0);
    }
    let over = (light - KNEE) / (1.0 - KNEE);
    let top = (peak - KNEE) / (1.0 - KNEE);
    return KNEE + (1.0 - KNEE) * min(over * (1.0 + over / (top * top)) / (1.0 + over), 1.0);
}

fn to_sdr(signal: vec3<f32>, transfer: i32, peak: f32) -> vec3<f32> {
    if transfer == 0 {
        return signal;
    }
    var light: vec3<f32>;
    if transfer == 1 {
        light = pq_to_light(signal);
    } else {
        light = hlg_to_light(signal);
    }
    light = max(bt2020_to_bt709(light), vec3<f32>(0.0));
    let brightest = max(max(light.r, light.g), light.b);
    if brightest > 0.0 {
        light *= shoulder(brightest, peak / SDR_WHITE) / brightest;
    }
    return pow(light, vec3<f32>(1.0 / 2.4));
}
"#;

/// YUV to RGB, filtered from the two planes. `crop` is the part of the
/// (padded) planes the picture covers.
const CONVERT_SHADER: &str = r#"
struct Convert {
    matrix: mat3x3<f32>,
    offset: vec3<f32>,
    transfer: i32,
    crop: vec2<f32>,
    peak: f32,
}

@group(0) @binding(0) var<uniform> params: Convert;
@group(0) @binding(1) var luma: texture_2d<f32>;
@group(0) @binding(2) var chroma: texture_2d<f32>;
@group(0) @binding(3) var video_sampler: sampler;

@fragment
fn fs_main(in: Corner) -> @location(0) vec4<f32> {
    let uv = in.uv * params.crop;
    let yuv = vec3<f32>(textureSample(luma, video_sampler, uv).r, textureSample(chroma, video_sampler, uv).rg);
    let rgb = to_sdr(params.matrix * (yuv - params.offset), params.transfer, params.peak);
    return vec4<f32>(rgb, 1.0);
}
"#;

/// A finished frame scaled into another size.
const SCALE_SHADER: &str = r#"
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var video_sampler: sampler;

@fragment
fn fs_main(in: Corner) -> @location(0) vec4<f32> {
    return textureSample(source, video_sampler, in.uv);
}
"#;

/// Film grain (grain.rs) per pixel, shared by both grain passes. Pixel
/// values are integers at the stream's bit depth, as the specification
/// computes them.
const GRAIN_COMMON: &str = r#"
struct Grain {
    matrix: mat3x3<f32>,
    offset: vec3<f32>,
    transfer: i32,
    size: vec2<i32>,
    apply: vec2<i32>,
    mult: vec2<i32>,
    mult_luma: vec2<i32>,
    uv_offset: vec2<i32>,
    scaling_rows: i32,
    overlap: i32,
    grain_min: i32,
    grain_max: i32,
    scaling_shift: i32,
    shift: i32,
    depth: i32,
    min_value: i32,
    from_luma: i32,
    max_chroma: i32,
    apply_luma: i32,
    max_luma: i32,
    unit_max: f32,
    peak: f32,
}

@group(0) @binding(0) var<uniform> params: Grain;
@group(0) @binding(1) var luma: texture_2d<f32>;
@group(0) @binding(2) var chroma: texture_2d<f32>;
@group(0) @binding(3) var templates: texture_2d<f32>;
@group(0) @binding(4) var offsets: texture_2d<f32>;
@group(0) @binding(5) var scaling_curves: texture_2d<f32>;

// Division by 2^n rounding down, also for negative values (an arithmetic
// shift).
fn shr(value: i32, n: i32) -> i32 {
    return value >> u32(n);
}

fn round2(value: i32, n: i32) -> i32 {
    if n == 0 {
        return value;
    }
    return shr(value + (1 << u32(n - 1)), n);
}

fn luma_value(at: vec2<i32>) -> i32 {
    return shr(i32(textureLoad(luma, at, 0).r * params.unit_max + 0.5), params.shift);
}

fn template_grain(plane: i32, row: i32, block: i32, i: i32, j: i32) -> i32 {
    let offset = i32(textureLoad(offsets, vec2<i32>(block, row), 0).r);
    var sub = 1;
    var first = CB_ROW;
    if plane == 0 {
        sub = 0;
        first = 0;
    } else if plane == 2 {
        first = CR_ROW;
    }
    let x = 3 + (2 >> u32(sub)) * (3 + (offset >> 4u)) + j;
    let y = 3 + (2 >> u32(sub)) * (3 + (offset & 15)) + i;
    return i32(textureLoad(templates, vec2<i32>(x, first + y), 0).r);
}

fn blend(previous: i32, current: i32, index: i32, sub: i32) -> i32 {
    var mixed = previous * 17 + current * 27;
    if sub == 1 {
        mixed = previous * 23 + current * 22;
    } else if index == 0 {
        mixed = previous * 27 + current * 17;
    }
    return clamp(round2(mixed, 5), params.grain_min, params.grain_max);
}

fn row_grain(plane: i32, row: i32, i: i32, x: i32) -> i32 {
    let sub = select(1, 0, plane == 0);
    let size = 32 >> u32(sub);
    let block = x / size;
    let j = x - block * size;
    var grain = template_grain(plane, row, block, i, j);
    if params.overlap != 0 && block > 0 && j < (2 >> u32(sub)) {
        grain = blend(template_grain(plane, row, block - 1, i, j + size), grain, j, sub);
    }
    return grain;
}

fn grain_at(plane: i32, at: vec2<i32>) -> i32 {
    let sub = select(1, 0, plane == 0);
    let size = 32 >> u32(sub);
    let row = at.y / size;
    let i = at.y - row * size;
    var grain = row_grain(plane, row, i, at.x);
    if params.overlap != 0 && row > 0 && i < (2 >> u32(sub)) {
        grain = blend(row_grain(plane, row - 1, i + size, at.x), grain, i, sub);
    }
    return grain;
}

fn scaling(curve: i32, value: i32) -> i32 {
    let at = vec2<i32>(value & 255, curve * params.scaling_rows + (value >> 8u));
    return i32(textureLoad(scaling_curves, at, 0).r);
}
"#;

/// First grain pass, at chroma resolution: grained Cb and Cr as integers.
const CHROMA_GRAIN_SHADER: &str = r#"
@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<u32> {
    let at = vec2<i32>(position.xy);
    let luma_at = at * 2;
    var average = luma_value(luma_at);
    if luma_at.x + 1 < params.size.x {
        average = (average + luma_value(luma_at + vec2<i32>(1, 0)) + 1) >> 1u;
    }
    let stored = textureLoad(chroma, at, 0).rg;
    var values = vec2<i32>(0, 0);
    for (var plane = 0; plane < 2; plane++) {
        var value = shr(i32(stored[plane] * params.unit_max + 0.5), params.shift);
        if params.apply[plane] != 0 {
            var merged = average;
            var curve = 0;
            if params.from_luma == 0 {
                let combined = average * params.mult_luma[plane] + value * params.mult[plane];
                merged = clamp(
                    shr(combined, 6) + params.uv_offset[plane] * (1 << u32(params.depth - 8)),
                    0,
                    (1 << u32(params.depth)) - 1
                );
                curve = plane + 1;
            }
            let grain = round2(
                scaling(curve, merged) * grain_at(plane + 1, at),
                params.scaling_shift
            );
            value = clamp(value + grain, params.min_value, params.max_chroma);
        }
        values[plane] = value;
    }
    return vec4<u32>(u32(values.x), u32(values.y), 0u, 1u);
}
"#;

/// Second grain pass, at full resolution: grained luma, chroma from the
/// first pass filtered like the clean path's textures, converted to RGB.
const LUMA_GRAIN_SHADER: &str = r#"
@group(0) @binding(6) var chroma_grain: texture_2d<u32>;

fn grained_chroma(at: vec2<i32>, last: vec2<i32>) -> vec2<f32> {
    return vec2<f32>(textureLoad(chroma_grain, clamp(at, vec2<i32>(0), last), 0).rg);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(position.xy);
    var value = luma_value(at);
    if params.apply_luma != 0 {
        let grain = round2(scaling(0, value) * grain_at(0, at), params.scaling_shift);
        value = clamp(value + grain, params.min_value, params.max_luma);
    }
    let spot = (vec2<f32>(at) + 0.5) * 0.5 - 0.5;
    let base = floor(spot);
    let weight = spot - base;
    let corner = vec2<i32>(base);
    let last = vec2<i32>(textureDimensions(chroma_grain, 0)) - 1;
    let chroma_value = mix(
        mix(
            grained_chroma(corner, last),
            grained_chroma(corner + vec2<i32>(1, 0), last),
            weight.x
        ),
        mix(
            grained_chroma(corner + vec2<i32>(0, 1), last),
            grained_chroma(corner + vec2<i32>(1, 1), last),
            weight.x
        ),
        weight.y
    );
    // Back to the normalized values the clean path samples.
    let unit = f32(1 << u32(params.shift)) / params.unit_max;
    let yuv = vec3<f32>(f32(value), chroma_value) * unit;
    let rgb = to_sdr(params.matrix * (yuv - params.offset), params.transfer, params.peak);
    return vec4<f32>(rgb, 1.0);
}
"#;

/// Run `work` on `device`, returning wgpu's validation errors as an `Err`
/// instead of letting wgpu panic, so a failure here falls back to the CPU.
fn checked<T>(device: &wgpu::Device, work: impl FnOnce() -> T) -> Result<T, String> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let value = work();
    match pollster::block_on(scope.pop()) {
        Some(error) => Err(error.to_string()),
        None => Ok(value),
    }
}

/// A render pipeline and the layout of its one bind group.
struct Pass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

/// What a bind group entry of a pass holds.
#[derive(Clone, Copy)]
enum Slot {
    Uniform,
    /// A texture read with a filtering sampler.
    Filtered,
    /// A float texture read with textureLoad.
    Loaded,
    /// An unsigned integer texture read with textureLoad.
    Unsigned,
    Sampler,
}

impl Pass {
    /// Compile `shader` (after the shared vertex shader) into a pipeline
    /// drawing into `format`, its bindings numbered in the order of `slots`.
    fn new(
        device: &wgpu::Device,
        label: &str,
        shader: &str,
        slots: &[Slot],
        format: wgpu::TextureFormat,
    ) -> Self {
        let entries: Vec<_> = slots
            .iter()
            .enumerate()
            .map(|(binding, slot)| wgpu::BindGroupLayoutEntry {
                binding: binding as u32,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: match slot {
                    Slot::Uniform => wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    Slot::Filtered | Slot::Loaded | Slot::Unsigned => wgpu::BindingType::Texture {
                        sample_type: match slot {
                            Slot::Filtered => wgpu::TextureSampleType::Float { filterable: true },
                            Slot::Unsigned => wgpu::TextureSampleType::Uint,
                            _ => wgpu::TextureSampleType::Float { filterable: false },
                        },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    Slot::Sampler => {
                        wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)
                    }
                },
                count: None,
            })
            .collect();
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(label),
            entries: &entries,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(format!("{VERTEX_SHADER}{shader}").into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(format.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self { pipeline, layout }
    }

    /// Draw into `target` with `resources` bound in slot order.
    fn draw(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
        resources: &[wgpu::BindingResource<'_>],
    ) {
        let entries: Vec<_> = resources
            .iter()
            .enumerate()
            .map(|(binding, resource)| wgpu::BindGroupEntry {
                binding: binding as u32,
                resource: resource.clone(),
            })
            .collect();
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &entries,
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Uniform values laid out as WGSL's uniform rules place them: each field
/// written at its own alignment.
#[derive(Default)]
struct Uniforms(Vec<u8>);

impl Uniforms {
    fn align(&mut self, alignment: usize) {
        self.0.resize(self.0.len().next_multiple_of(alignment), 0);
    }

    fn float(mut self, value: f32) -> Self {
        self.align(4);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    fn int(mut self, value: i32) -> Self {
        self.align(4);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    fn pair(self, values: [i32; 2]) -> Self {
        let mut this = self;
        this.align(8);
        this.int(values[0]).int(values[1])
    }

    fn float_pair(self, values: [f32; 2]) -> Self {
        let mut this = self;
        this.align(8);
        this.float(values[0]).float(values[1])
    }

    fn triple(self, values: [f32; 3]) -> Self {
        let mut this = self;
        this.align(16);
        this.float(values[0]).float(values[1]).float(values[2])
    }

    /// A column-major 3×3 matrix: three columns, each padded to 16 bytes.
    fn matrix(self, values: &[f32; 9]) -> Self {
        let mut this = self;
        for column in values.chunks(3) {
            this = this.triple([column[0], column[1], column[2]]);
        }
        this
    }

    /// The finished buffer contents, padded to the struct's 16-byte size.
    fn finish(mut self) -> Vec<u8> {
        self.align(16);
        self.0
    }
}

/// The film grain passes and their textures.
struct GrainPasses {
    chroma_pass: Pass,
    luma_pass: Pass,
    /// Grained Cb and Cr of the current frame.
    chroma: Option<wgpu::Texture>,
    /// The grained frame at full size, when it is drawn scaled.
    full: Option<wgpu::Texture>,
}

impl GrainPasses {
    fn new(device: &wgpu::Device) -> Self {
        let common = format!(
            "const CB_ROW: i32 = {};\nconst CR_ROW: i32 = {};\n{GRAIN_COMMON}",
            grain::CB_ROW,
            grain::CR_ROW
        );
        let shared = [
            Slot::Uniform,
            Slot::Loaded,
            Slot::Loaded,
            Slot::Loaded,
            Slot::Loaded,
            Slot::Loaded,
        ];
        let chroma_pass = Pass::new(
            device,
            "chroma grain",
            &format!("{common}{CHROMA_GRAIN_SHADER}"),
            &shared,
            wgpu::TextureFormat::Rg16Uint,
        );
        let mut luma_slots = shared.to_vec();
        luma_slots.push(Slot::Unsigned);
        let luma_pass = Pass::new(
            device,
            "luma grain",
            &format!("{common}{TONE_MAP}{LUMA_GRAIN_SHADER}"),
            &luma_slots,
            FRAME_FORMAT,
        );
        Self {
            chroma_pass,
            luma_pass,
            chroma: None,
            full: None,
        }
    }
}

/// A texture of `width`×`height` that passes draw into and read from.
fn target_texture(
    device: &wgpu::Device,
    label: &str,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

/// `values` (`width`×`height`) as a single-channel float texture, read with
/// textureLoad.
fn value_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    width: usize,
    height: usize,
    values: &[f32],
) -> wgpu::Texture {
    debug_assert_eq!(values.len(), width * height);
    let size = wgpu::Extent3d {
        width: width as u32,
        height: height as u32,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("grain values"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let bytes: Vec<u8> = values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    queue.write_texture(
        texture.as_image_copy(),
        &bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width as u32 * 4),
            rows_per_image: None,
        },
        size,
    );
    texture
}

/// The features the zero-copy video path needs from the device.
pub const FEATURES: wgpu::Features =
    wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF.union(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);

/// The Vulkan adapter of the GPU VA-API decodes on, so its DMA-BUFs import
/// there: FFmpeg's default VA-API device is the first render node. Else the
/// first discrete GPU, else the first adapter.
pub fn pick_adapter(adapters: &[wgpu::Adapter]) -> Result<wgpu::Adapter, String> {
    let id = |name: &str| {
        let text = std::fs::read_to_string(format!("/sys/class/drm/renderD128/device/{name}"));
        u32::from_str_radix(text.ok()?.trim().trim_start_matches("0x"), 16).ok()
    };
    let decoder = id("vendor").zip(id("device"));
    adapters
        .iter()
        .find(|adapter| {
            let info = adapter.get_info();
            decoder == Some((info.vendor, info.device))
        })
        .or_else(|| {
            adapters
                .iter()
                .find(|adapter| adapter.get_info().device_type == wgpu::DeviceType::DiscreteGpu)
        })
        .or_else(|| adapters.first())
        .cloned()
        .ok_or_else(|| "no Vulkan adapter".to_string())
}

/// What to ask of the device: the zero-copy video features where the
/// adapter has them, and its own texture size limit, for large photos.
pub fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    wgpu::DeviceDescriptor {
        label: Some("ommata"),
        required_features: FEATURES & adapter.features(),
        required_limits: wgpu::Limits {
            max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
            ..wgpu::Limits::default()
        },
        ..Default::default()
    }
}

/// Converts VA-API frames into textures and owns the texture egui shows
/// video through.
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// egui's renderer, which shows the screen texture; `None` in tests.
    renderer: Option<Arc<RwLock<egui_wgpu::Renderer>>>,
    convert_pass: Pass,
    scale_pass: Pass,
    smooth: wgpu::Sampler,
    /// The texture egui shows video through, and its egui id.
    screen: Option<(wgpu::Texture, TextureId)>,
    /// Set once an import fails; players then decode for the CPU.
    pub failed: bool,
    /// Film grain passes, built for the first frame with grain.
    grain: Option<GrainPasses>,
}

impl Gpu {
    /// Set up on `device`, or explain why zero-copy video isn't available
    /// here. `renderer` is egui's, to show the screen texture with.
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        renderer: Option<Arc<RwLock<egui_wgpu::Renderer>>>,
    ) -> Result<Self, String> {
        let missing = FEATURES - device.features();
        if !missing.is_empty() {
            return Err(format!("the Vulkan device lacks {missing:?}"));
        }
        let (convert_pass, scale_pass) = checked(&device, || {
            let convert_pass = Pass::new(
                &device,
                "convert",
                &format!("{TONE_MAP}{CONVERT_SHADER}"),
                &[Slot::Uniform, Slot::Filtered, Slot::Filtered, Slot::Sampler],
                FRAME_FORMAT,
            );
            let scale_pass = Pass::new(
                &device,
                "scale",
                SCALE_SHADER,
                &[Slot::Filtered, Slot::Sampler],
                FRAME_FORMAT,
            );
            (convert_pass, scale_pass)
        })?;
        let smooth = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Ok(Self {
            device,
            queue,
            renderer,
            convert_pass,
            scale_pass,
            smooth,
            screen: None,
            failed: false,
            grain: None,
        })
    }

    /// Create the screen texture and show it through egui (once).
    pub fn register(&mut self) {
        if self.screen.is_some() {
            return;
        }
        let texture = target_texture(&self.device, "screen", FRAME_FORMAT, 2, 2);
        let id = match &self.renderer {
            Some(renderer) => renderer.write().register_native_texture(
                &self.device,
                &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                wgpu::FilterMode::Linear,
            ),
            None => TextureId::User(0),
        };
        self.screen = Some((texture, id));
    }

    /// The egui id of the screen texture.
    pub fn screen_id(&self) -> Option<TextureId> {
        self.screen.as_ref().map(|(_, id)| *id)
    }

    /// Run the callbacks of finished GPU work, which release the decoder
    /// surfaces it read.
    pub fn collect_garbage(&self) {
        if let Err(error) = self.device.poll(wgpu::PollType::Poll) {
            eprintln!("ommata: GPU poll: {error}");
        }
    }

    /// A new RGBA texture of `width`×`height`.
    pub fn new_texture(&self, width: u32, height: u32) -> wgpu::Texture {
        target_texture(&self.device, "cached frame", FRAME_FORMAT, width, height)
    }

    /// The screen texture at `width`×`height`, replaced (and shown through
    /// egui in its place) when the size changes.
    fn fit_screen(&mut self, width: u32, height: u32) -> Option<wgpu::Texture> {
        let (texture, id) = self.screen.as_ref()?;
        let id = *id;
        if texture.width() == width.max(1) && texture.height() == height.max(1) {
            return Some(texture.clone());
        }
        let texture = target_texture(&self.device, "screen", FRAME_FORMAT, width, height);
        if let Some(renderer) = &self.renderer {
            renderer.write().update_egui_texture_from_wgpu_texture(
                &self.device,
                &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                wgpu::FilterMode::Linear,
                id,
            );
        }
        self.screen = Some((texture.clone(), id));
        Some(texture)
    }

    /// Draw `frame` onto the screen texture.
    pub fn show_frame(&mut self, frame: VaFrame) -> Result<(), String> {
        let screen = self
            .fit_screen(frame.width, frame.height)
            .ok_or("no screen texture")?;
        self.convert(frame, &screen)
    }

    /// Copy a converted cache texture onto the screen.
    pub fn show_texture(&mut self, texture: &wgpu::Texture) {
        let Some(screen) = self.fit_screen(texture.width(), texture.height()) else {
            return;
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_texture(
            texture.as_image_copy(),
            screen.as_image_copy(),
            texture.size(),
        );
        self.queue.submit([encoder.finish()]);
    }

    /// Convert `frame` to RGB into `target`, scaled to its size.
    pub fn convert(&mut self, frame: VaFrame, target: &wgpu::Texture) -> Result<(), String> {
        let mut descriptor = DrmDescriptor::default();
        // SAFETY: the surface is alive while `frame` is; libva fills the
        // descriptor and hands us ownership of its file descriptors.
        let status = unsafe {
            vaExportSurfaceHandle(
                frame.display.0,
                surface_id(&frame.frame),
                VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS,
                (&mut descriptor as *mut DrmDescriptor).cast(),
            )
        };
        if status != VA_STATUS_SUCCESS {
            return Err(format!("vaExportSurfaceHandle failed ({status})"));
        }
        let count = (descriptor.num_objects as usize).min(4);
        // Closed on return; each imported plane holds its own duplicate.
        // SAFETY: libva gave us these descriptors to own.
        let fds: Vec<OwnedFd> = descriptor.objects[..count]
            .iter()
            .map(|object| unsafe { OwnedFd::from_raw_fd(object.fd) })
            .collect();
        if descriptor.num_layers < 2 {
            return Err(format!(
                "unexpected surface layout {:#x}",
                descriptor.fourcc
            ));
        }
        let luma = self.import(&descriptor, &fds, 0, descriptor.width, descriptor.height)?;
        let chroma = self.import(
            &descriptor,
            &fds,
            1,
            descriptor.width.div_ceil(2),
            descriptor.height.div_ceil(2),
        )?;
        let colors = colors(&frame.frame);
        if frame.grain.is_some() && self.grain.is_none() {
            let device = &self.device;
            self.grain = Some(checked(device, || GrainPasses::new(device))?);
        }
        let device = self.device.clone();
        checked(&device, || {
            self.encode(&frame, &descriptor, &luma, &chroma, &colors, target)
        })?;
        // The decoder may reuse the surface only once the GPU has read it.
        self.queue.on_submitted_work_done(move || drop(frame));
        Ok(())
    }

    /// Draw the imported planes of `frame` into `target` and submit it.
    fn encode(
        &mut self,
        frame: &VaFrame,
        descriptor: &DrmDescriptor,
        luma: &wgpu::Texture,
        chroma: &wgpu::Texture,
        colors: &Colors,
        target: &wgpu::Texture,
    ) {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        match &frame.grain {
            Some(grain) => {
                let wide = descriptor.layers[0].drm_format == DRM_FORMAT_R16;
                self.draw_grain(&mut encoder, luma, chroma, grain, wide, colors, target);
            }
            None => {
                let crop = [
                    frame.frame.width() as f32 / descriptor.width as f32,
                    frame.frame.height() as f32 / descriptor.height as f32,
                ];
                let uniforms = Uniforms::default()
                    .matrix(&colors.matrix)
                    .triple(colors.offset)
                    .int(colors.transfer as i32)
                    .float_pair(crop)
                    .float(colors.peak)
                    .finish();
                let buffer = self.uniform_buffer(&uniforms);
                self.convert_pass.draw(
                    &self.device,
                    &mut encoder,
                    target,
                    &[
                        buffer.as_entire_binding(),
                        wgpu::BindingResource::TextureView(&view(luma)),
                        wgpu::BindingResource::TextureView(&view(chroma)),
                        wgpu::BindingResource::Sampler(&self.smooth),
                    ],
                );
            }
        }
        self.queue.submit([encoder.finish()]);
    }

    fn uniform_buffer(&self, contents: &[u8]) -> wgpu::Buffer {
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video uniforms"),
            size: contents.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&buffer, 0, contents);
        buffer
    }

    /// Import layer `index` of `descriptor` as a texture.
    fn import(
        &self,
        descriptor: &DrmDescriptor,
        fds: &[OwnedFd],
        index: usize,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, String> {
        let layer = descriptor.layers[index];
        let object_index = layer.object_index[0] as usize;
        let object = descriptor.objects[object_index];
        let format = plane_format(layer.drm_format)
            .ok_or_else(|| format!("unsupported plane format {:#x}", layer.drm_format))?;
        let fd = fds
            .get(object_index)
            .ok_or("plane without a buffer")?
            .try_clone()
            .map_err(|error| format!("duplicate DMA-BUF: {error}"))?;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let hal_descriptor = wgpu::hal::TextureDescriptor {
            label: Some("video plane"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUses::RESOURCE,
            memory_flags: wgpu::hal::MemoryFlags::empty(),
            view_formats: Vec::new(),
        };
        let modifier = if object.modifier == DRM_FORMAT_MOD_INVALID {
            DRM_FORMAT_MOD_LINEAR
        } else {
            object.modifier
        };
        // SAFETY: the device has VULKAN_EXTERNAL_MEMORY_DMA_BUF (checked in
        // new); the fd is a DMA-BUF holding this plane at the given offset,
        // pitch and modifier, as libva described it.
        let hal_texture = unsafe {
            let hal_device = self
                .device
                .as_hal::<wgpu::hal::api::Vulkan>()
                .ok_or("not a Vulkan device")?;
            hal_device
                .texture_from_dmabuf_fd(
                    fd,
                    &hal_descriptor,
                    modifier,
                    u64::from(layer.pitch[0]),
                    u64::from(layer.offset[0]),
                )
                .map_err(|error| {
                    format!(
                        "Vulkan import of format {:#x} modifier {modifier:#x} failed: {error}",
                        layer.drm_format
                    )
                })?
        };
        // SAFETY: the texture was created on this device from the
        // descriptor above and is ready to read.
        let texture = unsafe {
            self.device
                .create_texture_from_hal::<wgpu::hal::api::Vulkan>(
                    hal_texture,
                    &wgpu::TextureDescriptor {
                        label: Some("video plane"),
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    },
                    wgpu::TextureUses::UNINITIALIZED,
                )
        };
        Ok(texture)
    }

    /// Draw `luma` and `chroma` with `grain` added into `target`: grain at
    /// full resolution in two passes, then scaled into `target` if it is
    /// another size. `wide` planes hold 16-bit samples (P010), others 8-bit.
    #[allow(clippy::too_many_arguments)]
    fn draw_grain(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        luma: &wgpu::Texture,
        chroma: &wgpu::Texture,
        grain: &Grain,
        wide: bool,
        colors: &Colors,
        target: &wgpu::Texture,
    ) {
        let device = &self.device;
        let Some(passes) = &mut self.grain else {
            return;
        };
        let (full_width, full_height) = (grain.width as u32, grain.height as u32);
        let chroma_size = [full_width.div_ceil(2), full_height.div_ceil(2)];
        let direct = [target.width(), target.height()] == [full_width, full_height];
        let (grain_min, grain_max) = grain.grain_range();
        let templates = value_texture(
            device,
            &self.queue,
            grain::TEXTURE_WIDTH,
            grain::TEXTURE_HEIGHT,
            &grain.template_texture(),
        );
        let offsets = value_texture(
            device,
            &self.queue,
            grain.blocks,
            grain.rows,
            &grain.offset_texture(),
        );
        let scaling = value_texture(
            device,
            &self.queue,
            256,
            grain.scaling_rows() * 3,
            &grain.scaling_texture(),
        );
        let chroma_grain = match &passes.chroma {
            Some(texture) if [texture.width(), texture.height()] == chroma_size => texture.clone(),
            _ => target_texture(
                device,
                "chroma grain",
                wgpu::TextureFormat::Rg16Uint,
                chroma_size[0],
                chroma_size[1],
            ),
        };
        passes.chroma = Some(chroma_grain.clone());
        let output = if direct {
            target.clone()
        } else {
            match &passes.full {
                Some(texture)
                    if [texture.width(), texture.height()] == [full_width, full_height] =>
                {
                    texture.clone()
                }
                _ => target_texture(
                    device,
                    "grained frame",
                    FRAME_FORMAT,
                    full_width,
                    full_height,
                ),
            }
        };
        if !direct {
            passes.full = Some(output.clone());
        }
        let uniforms = Uniforms::default()
            .matrix(&colors.matrix)
            .triple(colors.offset)
            .int(colors.transfer as i32)
            .pair([full_width as i32, full_height as i32])
            .pair(grain.apply_chroma.map(i32::from))
            .pair(grain.uv_mult)
            .pair(grain.uv_mult_luma)
            .pair(grain.uv_offset)
            .int(grain.scaling_rows() as i32)
            .int(i32::from(grain.overlap))
            .int(grain_min)
            .int(grain_max)
            .int(grain.scaling_shift)
            .int(if wide { 16 - grain.depth as i32 } else { 0 })
            .int(grain.depth as i32)
            .int(grain.min)
            .int(i32::from(grain.from_luma))
            .int(grain.max_chroma)
            .int(i32::from(grain.apply_luma))
            .int(grain.max_luma)
            .float(if wide { 65535.0 } else { 255.0 })
            .float(colors.peak)
            .finish();
        let buffer = self.uniform_buffer(&uniforms);
        let views = [luma, chroma, &templates, &offsets, &scaling].map(view);
        let chroma_view = view(&chroma_grain);
        let mut resources = vec![buffer.as_entire_binding()];
        resources.extend(views.iter().map(wgpu::BindingResource::TextureView));
        let Some(passes) = &self.grain else {
            return;
        };
        // Pass 1: Cb and Cr at chroma resolution.
        passes
            .chroma_pass
            .draw(&self.device, encoder, &chroma_grain, &resources);
        // Pass 2: luma, and the frame in RGB at full resolution.
        resources.push(wgpu::BindingResource::TextureView(&chroma_view));
        passes
            .luma_pass
            .draw(&self.device, encoder, &output, &resources);
        if !direct {
            let output_view = view(&output);
            self.scale_pass.draw(
                &self.device,
                encoder,
                target,
                &[
                    wgpu::BindingResource::TextureView(&output_view),
                    wgpu::BindingResource::Sampler(&self.smooth),
                ],
            );
        }
    }
}

/// A view of all of `texture`.
fn view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // Frames still being read go back to their decoders once read.
        if let Err(error) = self.device.poll(wgpu::PollType::wait_indefinitely()) {
            eprintln!("ommata: GPU wait: {error}");
        }
    }
}

/// YUV to RGB conversion for the shader: rgb = matrix * (yuv - offset),
/// then HDR brought to SDR (see `TONE_MAP`).
struct Colors {
    matrix: [f32; 9],
    offset: [f32; 3],
    transfer: Transfer,
    /// The brightest light in the video, in nits, for tone mapping.
    peak: f32,
}

/// How the frame's values encode light, as the shader's `u_transfer`.
#[derive(Clone, Copy)]
enum Transfer {
    Sdr = 0,
    Pq = 1,
    Hlg = 2,
}

/// Peak assumed when an HDR video doesn't say: what most are mastered to.
const DEFAULT_PEAK: f32 = 1000.0;

/// FFmpeg's AVContentLightMetadata (libavutil/mastering_display_metadata.h),
/// which ffmpeg-sys doesn't bind.
#[repr(C)]
#[derive(Clone, Copy)]
struct ContentLight {
    max_cll: u32,
    max_fall: u32,
}

/// FFmpeg's AVMasteringDisplayMetadata, from the same header.
#[repr(C)]
#[derive(Clone, Copy)]
struct MasteringDisplay {
    display_primaries: [[ff::ffi::AVRational; 2]; 3],
    white_point: [ff::ffi::AVRational; 2],
    min_luminance: ff::ffi::AVRational,
    max_luminance: ff::ffi::AVRational,
    has_primaries: i32,
    has_luminance: i32,
}

/// The brightest light in `frame`, in nits: its content light level
/// (MaxCLL), else its mastering display's peak, else `DEFAULT_PEAK`.
fn peak_of(frame: &ff::frame::Video) -> f32 {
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
/// is BT.709, SD is BT.601, as players assume.
fn colors(frame: &ff::frame::Video) -> Colors {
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
    let (luma_scale, chroma_scale, black) = if full {
        (1.0, 1.0, 0.0)
    } else {
        (255.0 / 219.0, 255.0 / 224.0, 16.0 / 255.0)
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
    Colors {
        matrix: [
            luma[0], luma[1], luma[2], cb[0], cb[1], cb[2], cr[0], cr[1], cr[2],
        ],
        offset: [black, 128.0 / 255.0, 128.0 / 255.0],
        peak: match transfer {
            Transfer::Sdr => DEFAULT_PEAK,
            Transfer::Pq | Transfer::Hlg => peak_of(frame),
        },
        transfer,
    }
}

#[cfg(test)]
impl Gpu {
    /// The screen texture's pixels (RGBA rows, top-down) and size.
    pub fn read_screen(&self) -> (Vec<u8>, [u32; 2]) {
        match &self.screen {
            Some((texture, _)) => (
                read_texture(&self.device, &self.queue, texture),
                [texture.width(), texture.height()],
            ),
            None => (Vec::new(), [0, 0]),
        }
    }
}

/// The pixels of an RGBA8 `texture`, rows top-down, for tests.
#[cfg(test)]
pub fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
) -> Vec<u8> {
    let [width, height] = [texture.width(), texture.height()];
    let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    queue.submit([encoder.finish()]);
    buffer.slice(..).map_async(wgpu::MapMode::Read, |result| {
        result.expect("map the readback buffer");
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("GPU wait");
    let mapped = buffer
        .slice(..)
        .get_mapped_range()
        .expect("mapped readback");
    mapped
        .chunks(row as usize)
        .flat_map(|line| &line[..width as usize * 4])
        .copied()
        .collect()
}

/// A Vulkan device without a window, for running the GPU path under
/// `cargo test`.
#[cfg(test)]
pub fn headless() -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    let adapter = pick_adapter(&adapters).expect("no Vulkan adapter");
    pollster::block_on(adapter.request_device(&device_descriptor(&adapter)))
        .expect("no Vulkan device")
}

#[cfg(test)]
mod tests {
    /// Needs a VA-API driver: cargo test --release va_device -- --ignored
    #[test]
    #[ignore]
    fn va_device_decodes_hevc() {
        ffmpeg_next::init().unwrap();
        assert!(super::decoder(ffmpeg_next::codec::Id::HEVC).is_some());
        assert!(super::VaDevice::open().is_some(), "no VA-API device");
    }

    /// Needs an AV1-capable VA-API driver: cargo test --release av1 -- --ignored
    #[test]
    #[ignore]
    fn av1_decodes_on_the_gpu() {
        ffmpeg_next::init().unwrap();
        let codec = super::decoder(ffmpeg_next::codec::Id::AV1).expect("no AV1 VA-API decoder");
        assert_eq!(codec.name(), "av1");
        let device = super::VaDevice::open().expect("no VA-API device");
        // Main profile, which every AV1-capable GPU decodes.
        assert!(device.display().can_decode(32), "GPU lacks AV1 decoding");
    }
}

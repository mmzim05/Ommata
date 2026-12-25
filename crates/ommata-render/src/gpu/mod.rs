//! Zero-copy video frames: VA-API decodes into GPU surfaces, each surface is
//! exported as DMA-BUF planes, imported into Vulkan, and converted from YUV
//! to RGB by a shader straight into GPU textures. Pixels never pass through
//! the CPU.

use egui::TextureId;
use egui::mutex::RwLock;
use egui_wgpu;
use ffmpeg_next as ff;
use ommata_player::grain::{self, Grain};
use ommata_player::vaapi::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_R16, DrmDescriptor, VaFrame};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;

/// DRM formats of the planes VA-API exports, and the texture formats they
/// are imported as.
mod colors;
mod passes;
mod shaders;
mod testing;
use self::colors::*;
use self::passes::*;
use self::shaders::*;
pub use self::testing::{headless, read_texture};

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

/// The texture egui shows one video through. Each video on screen has its own;
/// egui lets go of it when this is dropped.
pub struct ScreenTexture {
    texture: wgpu::Texture,
    id: TextureId,
    renderer: Option<Arc<RwLock<egui_wgpu::Renderer>>>,
}

impl ScreenTexture {
    /// What egui knows the texture as.
    pub fn id(&self) -> TextureId {
        self.id
    }

    /// Its size in pixels.
    pub fn size(&self) -> [u32; 2] {
        [self.texture.width(), self.texture.height()]
    }

    /// Have egui draw it smoothed, or with its own pixels (`sharp`). A new
    /// size makes it smooth again.
    pub fn set_sharp(&self, state: &egui_wgpu::RenderState, sharp: bool) {
        let mut renderer = state.renderer.write();
        filter(&mut renderer, &state.device, &self.texture, self.id, sharp);
    }
}

/// Draw egui's own texture `id` smoothed, or with its own pixels (`sharp`).
pub fn set_sharp(state: &egui_wgpu::RenderState, id: TextureId, sharp: bool) {
    let mut renderer = state.renderer.write();
    let texture = renderer
        .texture(&id)
        .and_then(|texture| texture.texture.clone());
    // One not uploaded yet isn't on screen either.
    if let Some(texture) = texture {
        filter(&mut renderer, &state.device, &texture, id, sharp);
    }
}

fn filter(
    renderer: &mut egui_wgpu::Renderer,
    device: &wgpu::Device,
    texture: &wgpu::Texture,
    id: TextureId,
    sharp: bool,
) {
    let filter = if sharp {
        wgpu::FilterMode::Nearest
    } else {
        wgpu::FilterMode::Linear
    };
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    renderer.update_egui_texture_from_wgpu_texture(device, &view, filter, id);
}

impl Drop for ScreenTexture {
    fn drop(&mut self) {
        if let Some(renderer) = &self.renderer {
            renderer.write().free_texture(&self.id);
        }
    }
}

/// Converts VA-API frames into textures.
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// egui's renderer, which shows the screen textures; `None` in tests.
    renderer: Option<Arc<RwLock<egui_wgpu::Renderer>>>,
    convert_pass: Pass,
    scale_pass: Pass,
    smooth: wgpu::Sampler,
    /// Set once an import fails; players then decode for the CPU.
    pub failed: bool,
    /// Film grain passes, built for the first frame with grain.
    grain: Option<GrainPasses>,
}

impl Gpu {
    /// Set up on `device`, or explain why zero-copy video isn't available
    /// here. `renderer` is egui's, to show the screen textures with.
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
            failed: false,
            grain: None,
        })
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

    /// `screen` at `width`×`height`: made on first use, and replaced (and shown
    /// through egui in its place) when the size changes.
    fn fit_screen(
        &self,
        screen: &mut Option<ScreenTexture>,
        width: u32,
        height: u32,
    ) -> wgpu::Texture {
        let (width, height) = (width.max(1), height.max(1));
        if let Some(screen) = screen
            && screen.texture.width() == width
            && screen.texture.height() == height
        {
            return screen.texture.clone();
        }
        let texture = target_texture(&self.device, "screen", FRAME_FORMAT, width, height);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        match (screen.as_mut(), &self.renderer) {
            (Some(screen), Some(renderer)) => {
                renderer.write().update_egui_texture_from_wgpu_texture(
                    &self.device,
                    &view,
                    wgpu::FilterMode::Linear,
                    screen.id,
                );
                screen.texture = texture.clone();
            }
            (Some(screen), None) => screen.texture = texture.clone(),
            (None, renderer) => {
                let id = renderer.as_ref().map_or(TextureId::User(0), |renderer| {
                    renderer.write().register_native_texture(
                        &self.device,
                        &view,
                        wgpu::FilterMode::Linear,
                    )
                });
                *screen = Some(ScreenTexture {
                    texture: texture.clone(),
                    id,
                    renderer: renderer.clone(),
                });
            }
        }
        texture
    }

    /// Draw `frame` onto `screen`.
    pub fn show_frame(
        &mut self,
        frame: VaFrame,
        screen: &mut Option<ScreenTexture>,
    ) -> Result<(), String> {
        let target = self.fit_screen(screen, frame.width, frame.height);
        self.convert(frame, &target)
    }

    /// Copy a converted cache texture onto `screen`.
    pub fn show_texture(&mut self, texture: &wgpu::Texture, screen: &mut Option<ScreenTexture>) {
        let target = self.fit_screen(screen, texture.width(), texture.height());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_texture(
            texture.as_image_copy(),
            target.as_image_copy(),
            texture.size(),
        );
        self.queue.submit([encoder.finish()]);
    }

    /// Convert `frame` to RGB into `target`, scaled to its size.
    pub fn convert(&mut self, frame: VaFrame, target: &wgpu::Texture) -> Result<(), String> {
        let descriptor = frame.export()?;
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
        let colors = colors(
            frame.video(),
            descriptor.layers[0].drm_format == DRM_FORMAT_R16,
        );
        if frame.grain().is_some() && self.grain.is_none() {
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
        match frame.grain() {
            Some(grain) => {
                let wide = descriptor.layers[0].drm_format == DRM_FORMAT_R16;
                self.draw_grain(&mut encoder, luma, chroma, grain, wide, colors, target);
            }
            None => {
                let crop = [
                    frame.video().width() as f32 / descriptor.width as f32,
                    frame.video().height() as f32 / descriptor.height as f32,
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

#[cfg(test)]
mod tests {
    /// Needs a VA-API driver: cargo test --release va_device -- --ignored
    #[test]
    #[ignore]
    fn va_device_decodes_hevc() {
        ffmpeg_next::init().unwrap();
        assert!(ommata_player::vaapi::decoder(ffmpeg_next::codec::Id::HEVC).is_some());
        assert!(
            ommata_player::vaapi::VaDevice::open().is_some(),
            "no VA-API device"
        );
    }

    /// Needs an AV1-capable VA-API driver: cargo test --release av1 -- --ignored
    #[test]
    #[ignore]
    fn av1_decodes_on_the_gpu() {
        ffmpeg_next::init().unwrap();
        let codec = ommata_player::vaapi::decoder(ffmpeg_next::codec::Id::AV1)
            .expect("no AV1 VA-API decoder");
        assert_eq!(codec.name(), "av1");
        let device = ommata_player::vaapi::VaDevice::open().expect("no VA-API device");
        // Main profile, which every AV1-capable GPU decodes.
        assert!(device.display().can_decode(32), "GPU lacks AV1 decoding");
    }
}

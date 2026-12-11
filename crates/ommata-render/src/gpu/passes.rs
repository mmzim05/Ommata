//! Render passes, their uniforms and the textures they draw to.

use super::*;

/// Run `work` on `device`, returning wgpu's validation errors as an `Err`
/// instead of letting wgpu panic, so a failure here falls back to the CPU.
pub(super) fn checked<T>(device: &wgpu::Device, work: impl FnOnce() -> T) -> Result<T, String> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let value = work();
    match pollster::block_on(scope.pop()) {
        Some(error) => Err(error.to_string()),
        None => Ok(value),
    }
}

/// A render pipeline and the layout of its one bind group.
pub(super) struct Pass {
    pub(super) pipeline: wgpu::RenderPipeline,
    pub(super) layout: wgpu::BindGroupLayout,
}

/// What a bind group entry of a pass holds.
#[derive(Clone, Copy)]
pub(super) enum Slot {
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
    pub(super) fn new(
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
    pub(super) fn draw(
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
pub(super) struct Uniforms(Vec<u8>);

impl Uniforms {
    pub(super) fn align(&mut self, alignment: usize) {
        self.0.resize(self.0.len().next_multiple_of(alignment), 0);
    }

    pub(super) fn float(mut self, value: f32) -> Self {
        self.align(4);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub(super) fn int(mut self, value: i32) -> Self {
        self.align(4);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub(super) fn pair(self, values: [i32; 2]) -> Self {
        let mut this = self;
        this.align(8);
        this.int(values[0]).int(values[1])
    }

    pub(super) fn float_pair(self, values: [f32; 2]) -> Self {
        let mut this = self;
        this.align(8);
        this.float(values[0]).float(values[1])
    }

    pub(super) fn triple(self, values: [f32; 3]) -> Self {
        let mut this = self;
        this.align(16);
        this.float(values[0]).float(values[1]).float(values[2])
    }

    /// A column-major 3×3 matrix: three columns, each padded to 16 bytes.
    pub(super) fn matrix(self, values: &[f32; 9]) -> Self {
        let mut this = self;
        for column in values.chunks(3) {
            this = this.triple([column[0], column[1], column[2]]);
        }
        this
    }

    /// The finished buffer contents, padded to the struct's 16-byte size.
    pub(super) fn finish(mut self) -> Vec<u8> {
        self.align(16);
        self.0
    }
}

/// The film grain passes and their textures.
pub(super) struct GrainPasses {
    pub(super) chroma_pass: Pass,
    pub(super) luma_pass: Pass,
    /// Grained Cb and Cr of the current frame.
    pub(super) chroma: Option<wgpu::Texture>,
    /// The grained frame at full size, when it is drawn scaled.
    pub(super) full: Option<wgpu::Texture>,
}

impl GrainPasses {
    pub(super) fn new(device: &wgpu::Device) -> Self {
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
pub(super) fn target_texture(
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
pub(super) fn value_texture(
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

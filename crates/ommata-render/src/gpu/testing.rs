//! Helpers for tests and tools that need a window-less GPU.

use super::*;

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

/// The pixels of an RGBA8 `texture`, rows top-down, for tests and tools.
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
/// `cargo test` and in tools.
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

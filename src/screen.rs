//! The UI side of video: turns the frames, thumbnails and pictures that the
//! decoders produce into egui textures, and draws the player's frames
//! through its `Screen` trait.

use crate::bitmap::Bitmap;
use crate::gpu::Gpu;
use crate::preview::Thumb;
use crate::vaapi::VaFrame;
use crate::video::{Player, Screen, Texture};
use crate::waker::Waker;
use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureId, TextureOptions, Vec2};
use std::collections::HashMap;
use std::sync::Arc;

/// Thumbnails kept as textures before the oldest are dropped.
const PREVIEW_TEXTURES: usize = 256;

/// A waker that repaints `ctx`.
pub fn waker(ctx: &egui::Context) -> Waker {
    let ctx = ctx.clone();
    Waker::new(move || ctx.request_repaint())
}

/// `bitmap` as an egui image.
pub fn color_image(bitmap: Bitmap) -> ColorImage {
    let pixels = bitmap
        .pixels
        .into_iter()
        .map(|[red, green, blue, alpha]| Color32::from_rgba_premultiplied(red, green, blue, alpha))
        .collect();
    ColorImage::new(bitmap.size, pixels)
}

/// What the UI keeps for the video on screen: the texture of its CPU frames
/// and of its hover thumbnails.
#[derive(Default)]
pub struct VideoView {
    cpu_texture: Option<TextureHandle>,
    /// What the screen shows: `cpu_texture` or the GPU screen texture.
    shown: Option<TextureId>,
    previews: HashMap<i64, TextureHandle>,
}

impl VideoView {
    /// The texture holding the frame on screen, once one has been drawn.
    pub fn texture(&self) -> Option<TextureId> {
        self.shown
    }

    /// A screen for one `Player::update`, drawing with `gpu` when there is one.
    pub fn screen<'a>(
        &'a mut self,
        ctx: &'a egui::Context,
        gpu: Option<&'a mut Gpu>,
    ) -> ViewScreen<'a> {
        ViewScreen {
            view: self,
            ctx,
            gpu,
        }
    }

    /// The hover thumbnail of `player` for `time`, and its size in pixels.
    pub fn preview(
        &mut self,
        ctx: &egui::Context,
        player: &mut Player,
        time: f64,
    ) -> Option<(TextureId, Vec2)> {
        let Thumb { key, image } = player.preview_at(time, &waker(ctx))?;
        if self.previews.len() >= PREVIEW_TEXTURES {
            self.previews.clear();
        }
        let texture = self.previews.entry(key).or_insert_with(|| {
            let image = color_image(Arc::unwrap_or_clone(image));
            ctx.load_texture("preview", image, TextureOptions::LINEAR)
        });
        Some((texture.id(), texture.size_vec2()))
    }
}

/// The player's screen for the length of one update.
pub struct ViewScreen<'a> {
    view: &'a mut VideoView,
    ctx: &'a egui::Context,
    gpu: Option<&'a mut Gpu>,
}

const NO_GPU: &str = "no GPU device";

impl Screen for ViewScreen<'_> {
    fn show_image(&mut self, image: &Bitmap) {
        let image = color_image(image.clone());
        let view = &mut *self.view;
        let texture = match &mut view.cpu_texture {
            Some(texture) => {
                texture.set(image, TextureOptions::LINEAR);
                texture
            }
            None => view.cpu_texture.insert(self.ctx.load_texture(
                "video",
                image,
                TextureOptions::LINEAR,
            )),
        };
        view.shown = Some(texture.id());
    }

    fn show_surface(&mut self, frame: VaFrame) -> Result<(), String> {
        let gpu = self.gpu.as_deref_mut().ok_or(NO_GPU)?;
        gpu.show_frame(frame)?;
        self.view.shown = gpu.screen_id();
        Ok(())
    }

    fn show_texture(&mut self, texture: &Texture) {
        if let (Some(gpu), Some(texture)) = (
            self.gpu.as_deref_mut(),
            texture.downcast_ref::<wgpu::Texture>(),
        ) {
            gpu.show_texture(texture);
            self.view.shown = gpu.screen_id();
        }
    }

    fn new_texture(&mut self, width: u32, height: u32) -> Result<(Texture, usize), String> {
        let gpu = self.gpu.as_deref().ok_or(NO_GPU)?;
        let bytes = width as usize * height as usize * 4;
        Ok((Arc::new(gpu.new_texture(width, height)), bytes))
    }

    fn convert(&mut self, frame: VaFrame, target: &Texture) -> Result<(), String> {
        let gpu = self.gpu.as_deref_mut().ok_or(NO_GPU)?;
        let target = target
            .downcast_ref::<wgpu::Texture>()
            .ok_or("not a GPU texture")?;
        gpu.convert(frame, target)
    }

    fn gpu_failed(&mut self) {
        if let Some(gpu) = self.gpu.as_deref_mut() {
            gpu.failed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_like_egui() {
        for alpha in 0..=255u8 {
            for value in 0..=255u8 {
                let bitmap =
                    Bitmap::from_unmultiplied([1, 1], vec![[value, 255 - value, 7, alpha]]);
                let expected = Color32::from_rgba_unmultiplied(value, 255 - value, 7, alpha);
                assert_eq!(color_image(bitmap).pixels[0], expected, "{value} {alpha}");
            }
        }
    }
}

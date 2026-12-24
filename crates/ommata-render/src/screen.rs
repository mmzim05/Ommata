//! The UI side of video: turns the frames, thumbnails and pictures that the
//! decoders produce into egui textures, and draws the player's frames
//! through its `Screen` trait.

use crate::gpu::{Gpu, KeptScreen};
use egui::{self, Color32, ColorImage, TextureHandle, TextureId, TextureOptions, Vec2};
use ommata_core::bitmap::Bitmap;
use ommata_core::waker::Waker;
use ommata_player::preview::Thumb;
use ommata_player::vaapi::VaFrame;
use ommata_player::video::{Player, Screen, Texture};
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
/// `texture` drawn to fill `rect`, turned `turns` quarter turns clockwise.
pub fn turned_image(texture: TextureId, rect: egui::Rect, turns: u8) -> egui::Shape {
    let edit = ommata_core::picture::Edit {
        turns: turns % 4,
        ..Default::default()
    };
    let mut mesh = egui::Mesh::with_texture(texture);
    let corners = [
        (rect.left_top(), egui::pos2(0.0, 0.0)),
        (rect.right_top(), egui::pos2(1.0, 0.0)),
        (rect.right_bottom(), egui::pos2(1.0, 1.0)),
        (rect.left_bottom(), egui::pos2(0.0, 1.0)),
    ];
    for (pos, point) in corners {
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv: edit.to_uv(point),
            color: egui::Color32::WHITE,
        });
    }
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    egui::Shape::mesh(mesh)
}

#[derive(Default)]
pub struct VideoView {
    cpu_texture: Option<TextureHandle>,
    /// What the screen shows: `cpu_texture` or the GPU screen texture.
    shown: Option<TextureId>,
    previews: HashMap<(u64, i64), TextureHandle>,
}

/// The last frame of a video, still shown while another video plays.
pub struct KeptFrame {
    _cpu: Option<TextureHandle>,
    _gpu: Option<KeptScreen>,
}

impl VideoView {
    /// Keep the frame on screen as it is; the next one goes to a new texture.
    pub fn keep_frame(&mut self, gpu: Option<&mut Gpu>) -> KeptFrame {
        self.shown = None;
        KeptFrame {
            _cpu: self.cpu_texture.take(),
            _gpu: gpu.and_then(Gpu::take_screen),
        }
    }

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
        let Thumb { source, key, image } = player.preview_at(time, &waker(ctx))?;
        if self.previews.len() >= PREVIEW_TEXTURES {
            self.previews.clear();
        }
        let texture = self.previews.entry((source, key)).or_insert_with(|| {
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
    use ommata_player::video::Player;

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

    /// The GPU path with a real device: the player, its screen and the egui
    /// context it draws on.
    struct Rig {
        ctx: egui::Context,
        gpu: crate::gpu::Gpu,
        view: VideoView,
        player: Player,
        /// Last, so that it is dropped after the player.
        _closed: DecodersClosed,
    }

    /// Waits for the decoders when it is dropped, as the app does on exit:
    /// the test process ends right after the test.
    struct DecodersClosed;

    impl Drop for DecodersClosed {
        fn drop(&mut self) {
            ommata_player::video::finish_closing(std::time::Duration::from_secs(5));
        }
    }

    impl Rig {
        fn open() -> Self {
            let path = std::path::PathBuf::from(std::env::var("OMMATA_TEST_VIDEO").unwrap());
            ffmpeg_next::init().unwrap();
            let ctx = egui::Context::default();
            let (device, queue) = crate::gpu::headless();
            let mut gpu = crate::gpu::Gpu::new(device, queue, None).expect("GPU video path");
            gpu.register();
            let player = Player::open(path, &waker(&ctx), true);
            // A large window on this HiDPI screen, in physical pixels.
            player.set_target(2800, 1600);
            let mut rig = Self {
                ctx,
                gpu,
                view: VideoView::default(),
                player,
                _closed: DecodersClosed,
            };
            // On a busy machine opening takes seconds, and a seek before that
            // does not count.
            let started = std::time::Instant::now();
            while rig.player.info.is_none() {
                assert!(started.elapsed().as_secs() < 20, "the file didn't open");
                rig.pump(0.01);
            }
            rig
        }

        fn pump(&mut self, secs: f64) {
            let started = std::time::Instant::now();
            while started.elapsed().as_secs_f64() < secs {
                let mut screen = self.view.screen(&self.ctx, Some(&mut self.gpu));
                self.player.update(&mut screen);
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
        }

        /// Seek the paused player to `time` and read what the screen shows.
        fn picture_at(&mut self, time: f64) -> Vec<u8> {
            self.player.seek(time, true);
            let started = std::time::Instant::now();
            loop {
                let mut screen = self.view.screen(&self.ctx, Some(&mut self.gpu));
                if self.player.update(&mut screen).is_none() {
                    break;
                }
                assert!(started.elapsed().as_secs() < 5, "no frame at {time}");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            self.gpu.read_screen().0
        }
    }

    /// The frame shown after an exact seek is the one FFmpeg decodes for that
    /// time, with matching colours (use an HD clip that is BT.709 or untagged):
    /// OMMATA_TEST_VIDEO=clip.mp4 cargo test --release gpu_seek_frame -- --ignored --nocapture
    #[test]
    #[ignore]
    fn gpu_seek_frame_matches_ffmpeg() {
        let mut rig = Rig::open();
        rig.pump(0.5);
        rig.player.set_paused(true);
        rig.player.seek(2.0, true);
        rig.pump(1.5);
        assert_eq!(
            rig.view.texture(),
            Some(egui::TextureId::User(0)),
            "frame wasn't drawn on the GPU"
        );
        let (pixels, [width, height]) = rig.gpu.read_screen();
        let path = std::env::var("OMMATA_TEST_VIDEO").unwrap();
        let reference = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-ss",
                &format!("{:.6}", rig.player.frame_pts - 0.001),
            ])
            .args(["-i", &path, "-frames:v", "1", "-vf"])
            // An untagged HD clip is BT.709 to the player, as to every other
            // one; swscale would assume BT.601 and the frames would differ
            // by a colour matrix (#44).
            .arg(format!(
                "scale={width}:{height}:flags=bilinear:in_color_matrix=bt709"
            ))
            .args(["-pix_fmt", "rgba", "-f", "rawvideo", "-"])
            .output()
            .unwrap()
            .stdout;
        assert_eq!(reference.len(), pixels.len(), "reference frame size");
        let difference: u64 = pixels
            .iter()
            .zip(&reference)
            .enumerate()
            .filter(|(index, _)| index % 4 != 3)
            .map(|(_, (gpu, cpu))| u64::from(gpu.abs_diff(*cpu)))
            .sum();
        let mean = difference as f64 / (pixels.len() / 4 * 3) as f64;
        eprintln!(
            "{width}x{height} at {:.3}: mean difference {mean:.2}",
            rig.player.frame_pts
        );
        assert!(
            mean < 4.0,
            "GPU colours differ from FFmpeg by {mean:.2} on average"
        );
    }

    /// Seeking to a time shows the same picture every time (#70). A seek skips
    /// frames without drawing them, so it reuses their surfaces quickly:
    /// OMMATA_TEST_VIDEO=clip.mp4 cargo test --release gpu_seeks -- --ignored
    #[test]
    #[ignore]
    fn gpu_seeks_repeat_exactly() {
        const ROUNDS: usize = 60;
        const TIMES: [f64; 2] = [0.4, 2.0];
        let mut rig = Rig::open();
        rig.pump(0.5);
        rig.player.set_paused(true);
        let mut wrong = 0;
        for time in TIMES {
            let expected = rig.picture_at(time);
            assert_eq!(rig.view.texture(), Some(egui::TextureId::User(0)));
            for _ in 0..ROUNDS {
                rig.picture_at(TIMES[0] + TIMES[1] - time);
                wrong += usize::from(rig.picture_at(time) != expected);
            }
        }
        assert_eq!(wrong, 0, "of {} seeks", TIMES.len() * ROUNDS);
    }

    /// An HDR frame drawn on the GPU, tone-mapped to SDR, saved as a PNG to
    /// look at: OMMATA_TEST_VIDEO=hdr.mkv OMMATA_TEST_AT=600
    /// OMMATA_TEST_DUMP=dir cargo test --release hdr_frame -- --ignored
    #[test]
    #[ignore]
    fn hdr_frame() {
        let at: f64 = std::env::var("OMMATA_TEST_AT").unwrap().parse().unwrap();
        let dir = std::path::PathBuf::from(std::env::var_os("OMMATA_TEST_DUMP").unwrap());
        let mut rig = Rig::open();
        rig.pump(0.5);
        rig.player.set_paused(true);
        rig.player.seek(at, true);
        rig.pump(3.0);
        let (pixels, [width, height]) = rig.gpu.read_screen();
        // The video shader draws the frame's top row first, so the rows the GPU
        // reads back are already top-down.
        let image = image::RgbaImage::from_raw(width, height, pixels).unwrap();
        image.save(dir.join("hdr.png")).unwrap();
    }
}

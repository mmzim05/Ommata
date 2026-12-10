//! Screenshots of Ommata's pages, drawn by the real app on a headless Vulkan
//! device, for checking layouts without a window:
//!
//!     OMMATA_SHOTS=dir cargo test --release page_screenshots -- --ignored
//!
//! A tool, not part of the app: it is compiled only for tests, as a child of
//! `src/app.rs` so it can open pages directly.

use super::*;
use eframe::egui_wgpu;

/// egui's own wgpu renderer on a headless Vulkan device.
struct Painter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: egui_wgpu::Renderer,
}

impl Painter {
    fn new() -> Self {
        let (device, queue) = ommata_render::gpu::headless();
        let renderer = egui_wgpu::Renderer::new(
            &device,
            wgpu::TextureFormat::Rgba8Unorm,
            egui_wgpu::RendererOptions::default(),
        );
        Self {
            device,
            queue,
            renderer,
        }
    }

    /// Paint `primitives` over `clear` (gamma RGBA) into an image of `size`,
    /// with `textures` updated first; its pixels, rows top-down.
    fn paint(
        &mut self,
        size: [u32; 2],
        pixels_per_point: f32,
        primitives: &[egui::ClippedPrimitive],
        textures: &egui::TexturesDelta,
        clear: [f32; 4],
    ) -> Vec<u8> {
        for (id, deltas) in &textures.set {
            for delta in deltas {
                self.renderer
                    .update_texture(&self.device, &self.queue, *id, delta);
            }
        }
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("screenshot"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: size,
            pixels_per_point,
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let commands = self.renderer.update_buffers(
            &self.device,
            &self.queue,
            &mut encoder,
            primitives,
            &screen,
        );
        {
            let [r, g, b, a] = clear.map(f64::from);
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("screenshot"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            self.renderer.render(&mut pass, primitives, &screen);
        }
        self.queue
            .submit(commands.into_iter().chain([encoder.finish()]));
        for id in &textures.free {
            self.renderer.free_texture(id);
        }
        ommata_render::gpu::read_texture(&self.device, &self.queue, &target)
    }
}

fn shoot(app: &mut App, ctx: &egui::Context, painter: &mut Painter, size: [u32; 2], path: &Path) {
    shoot_with(app, ctx, painter, size, path, Vec::new());
}

/// `shoot`, with `events` (a click, say) given on the first frame.
fn shoot_with(
    app: &mut App,
    ctx: &egui::Context,
    painter: &mut Painter,
    size: [u32; 2],
    path: &Path,
    mut events: Vec<egui::Event>,
) {
    let mut frame = eframe::Frame::_new_kittest();
    // A few frames: layouts measure themselves on the first.
    for _ in 0..6 {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                vec2(size[0] as f32, size[1] as f32),
            )),
            events: std::mem::take(&mut events),
            ..Default::default()
        };
        let full = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut frame));
        let primitives = ctx.tessellate(full.shapes, full.pixels_per_point);
        // The window's own background, as eframe clears it.
        let clear = eframe::App::clear_color(app, &ctx.global_style().visuals);
        let pixels = painter.paint(
            size,
            full.pixels_per_point,
            &primitives,
            &full.textures_delta,
            clear,
        );
        let image = image::RgbaImage::from_raw(size[0], size[1], pixels).unwrap();
        image.save(path).unwrap();
    }
}

#[test]
#[ignore]
fn page_screenshots() {
    let dir = PathBuf::from(std::env::var("OMMATA_SHOTS").unwrap());
    let mut painter = Painter::new();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    // With a file open (OMMATA_SHOT_FILE), the top and tag bars show too.
    if let Some(file) = std::env::var_os("OMMATA_SHOT_FILE") {
        app.open_path(&ctx, Path::new(&file));
        app.tag_bar = true;
    }
    // OMMATA_SHOT_FONT: a fontconfig family for the subtitle preview, once
    // the installed fonts are listed.
    if let Ok(font) = std::env::var("OMMATA_SHOT_FONT") {
        app.settings.subtitle_font = font;
        while ommata_ui::fonts::installed(&ctx).is_none() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    for size in [[1261, 1390], [1280, 720]] {
        for tab in [SettingsTab::General, SettingsTab::Tags, SettingsTab::Video] {
            app.page = Some(Page::Settings(tab));
            let name = format!("settings-{tab:?}-{}x{}.png", size[0], size[1]);
            shoot(&mut app, &ctx, &mut painter, size, &dir.join(name));
        }
        for group in ["Browse", "Tags"] {
            ctx.data_mut(|data| data.insert_temp(Id::unique("keybind group"), group));
            app.page = Some(Page::Settings(SettingsTab::Keybinds));
            let name = format!("settings-Keybinds-{group}-{}x{}.png", size[0], size[1]);
            shoot(&mut app, &ctx, &mut painter, size, &dir.join(name));
        }
    }
    for (query, name) in [("", "all"), ("lab", "lab"), ("ctrl f", "ctrl-f")] {
        app.help_search = query.into();
        app.page = Some(Page::Help(HelpTab::Keys));
        let path = dir.join(format!("help-{name}.png"));
        shoot(&mut app, &ctx, &mut painter, [1280, 720], &path);
    }
    // The player's bottom bar, once the file and its waveform have loaded.
    if std::env::var_os("OMMATA_SHOT_FILE").is_some() {
        app.page = None;
        app.tag_bar = false;
        app.settings.waveform = true;
        for _ in 0..12 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            shoot(
                &mut app,
                &ctx,
                &mut painter,
                [1280, 720],
                &dir.join("player.png"),
            );
        }
        // A video turned a quarter clockwise, as the rotate button does.
        if app.current_kind() == Some(Kind::Video) {
            app.rotate(true);
            let path = dir.join("player-turned.png");
            shoot(&mut app, &ctx, &mut painter, [1280, 720], &path);
        }
    }
}

/// A film with its subtitles on, at OMMATA_SHOT_AT seconds, with the bars
/// faded out and then shown: OMMATA_SHOTS=dir OMMATA_SHOT_FILE=film.mkv
/// OMMATA_SHOT_AT=612 cargo test --release subtitle_screenshots -- --ignored
/// (OMMATA_SHOT_TRACK picks the track, 0 by default.)
#[test]
#[ignore]
fn subtitle_screenshots() {
    let dir = PathBuf::from(std::env::var("OMMATA_SHOTS").unwrap());
    let file = PathBuf::from(std::env::var("OMMATA_SHOT_FILE").unwrap());
    let at: f64 = std::env::var("OMMATA_SHOT_AT").unwrap().parse().unwrap();
    let track: usize = std::env::var("OMMATA_SHOT_TRACK")
        .ok()
        .and_then(|track| track.parse().ok())
        .unwrap_or(0);
    let mut painter = Painter::new();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    // OMMATA_SHOT_FONT: a fontconfig family for text subtitles.
    if let Ok(font) = std::env::var("OMMATA_SHOT_FONT") {
        app.settings.subtitle_font = font;
    }
    app.open_path(&ctx, &file);
    let size = [1600, 900];
    let name = std::env::var("OMMATA_SHOT_NAME").unwrap_or_else(|_| "subtitles".into());
    let shot = dir.join(format!("{name}.png"));
    let mut ready = false;
    for _ in 0..200 {
        shoot(&mut app, &ctx, &mut painter, size, &shot);
        let Some((_, player)) = &mut app.player else {
            continue;
        };
        if !ready && player.info.is_some() {
            player.choose_subtitles(Some(track));
            player.set_paused(true);
            player.seek(at, true);
            ready = true;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    // The bars faded out: the borders go black.
    app.chrome_until = 0.0;
    for _ in 0..40 {
        shoot(&mut app, &ctx, &mut painter, size, &shot);
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    // The trim handles, with the bars shown.
    let duration = app.player.as_ref().unwrap().1.duration();
    app.trims.insert(
        file.clone(),
        Trim {
            start: duration * 0.2,
            end: duration * 0.7,
        },
    );
    app.trim_mode = true;
    for _ in 0..20 {
        app.chrome_until = ctx.input(|input| input.time) + 60.0;
        shoot(
            &mut app,
            &ctx,
            &mut painter,
            size,
            &dir.join(format!("{name}-trim.png")),
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    // The subtitles menu, opened from its button in the bottom bar.
    app.trim_mode = false;
    let button: Rect = ctx
        .data(|data| data.get_temp(Id::unique(SUBTITLES_BUTTON)))
        .expect("no subtitles button");
    let click = |pressed| egui::Event::PointerButton {
        pos: button.center(),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let events = vec![
        egui::Event::PointerMoved(button.center()),
        click(true),
        click(false),
    ];
    app.chrome_until = ctx.input(|input| input.time) + 60.0;
    let menu = dir.join(format!("{name}-menu.png"));
    shoot_with(&mut app, &ctx, &mut painter, size, &menu, events);
    shoot(&mut app, &ctx, &mut painter, size, &menu);
    let (_, player) = app.player.as_ref().unwrap();
    eprintln!(
        "at {:.2}s, area {:?}, track {:?}, cues {}",
        player.shown_time(),
        player.picture_area(),
        player.subtitles().chosen(),
        player.subtitles().due(player.shown_time()).len()
    );
}

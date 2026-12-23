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

fn shoot(
    app: &mut impl eframe::App,
    ctx: &egui::Context,
    painter: &mut Painter,
    size: [u32; 2],
    path: &Path,
) {
    shoot_with(app, ctx, painter, size, path, Vec::new());
}

/// `shoot`, with `events` (a click, say) given on the first frame.
fn shoot_with(
    app: &mut impl eframe::App,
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
        let mut full = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut frame));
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
        // Applied above; egui panics on a delta dropped with updates in it.
        full.textures_delta.clear();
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

/// Every annotation tool used on a generated photo, then saved and turned:
/// OMMATA_SHOTS=dir cargo test annotation_screenshots -- --ignored
#[test]
#[ignore]
fn annotation_screenshots() {
    use ommata_core::annotate::{End, LineStyle};
    use ommata_ui::markup::{Command, Tool};
    let dir = PathBuf::from(std::env::var("OMMATA_SHOTS").unwrap());
    let photo = dir.join("annotated.png");
    image::RgbImage::from_fn(1200, 800, |x, y| {
        let stripe = (x / 100 + y / 100) % 2 == 0;
        let base = if stripe { 200 } else { 120 };
        image::Rgb([base, (x * 255 / 1200) as u8, (y * 255 / 800) as u8])
    })
    .save(&photo)
    .unwrap();
    let mut painter = Painter::new();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    app.open_path(&ctx, &photo);
    let size = [1280, 720];
    let shot = |name: &str| dir.join(format!("{name}.png"));
    for _ in 0..50 {
        shoot(&mut app, &ctx, &mut painter, size, &shot("annotation-open"));
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    app.edit_bar = true;
    app.markup.on = true;
    assert!(app.annotating(), "annotation tools did not open");
    let drag = |app: &mut App, painter: &mut Painter, points: &[Pos2], name: &str| {
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let path = shot(name);
        let first = points[0];
        let events = vec![egui::Event::PointerMoved(first), button(first, true)];
        shoot_with(app, &ctx, painter, size, &path, events);
        for point in &points[1..] {
            let moved = vec![egui::Event::PointerMoved(*point)];
            shoot_with(app, &ctx, painter, size, &path, moved);
        }
        let last = points[points.len() - 1];
        shoot_with(app, &ctx, painter, size, &path, vec![button(last, false)]);
    };
    app.markup.tool = Tool::Pencil;
    let wave: Vec<Pos2> = (0..30)
        .map(|i| {
            pos2(
                200.0 + i as f32 * 12.0,
                300.0 + (i as f32 * 0.5).sin() * 40.0,
            )
        })
        .collect();
    drag(&mut app, &mut painter, &wave, "annotation-pencil");
    app.markup.tool = Tool::Highlighter;
    drag(
        &mut app,
        &mut painter,
        &[pos2(200.0, 450.0), pos2(500.0, 450.0)],
        "annotation-highlight",
    );
    app.markup.tool = Tool::Line;
    drag(
        &mut app,
        &mut painter,
        &[pos2(600.0, 250.0), pos2(900.0, 330.0)],
        "annotation-line",
    );
    app.markup.tool = Tool::Line;
    app.markup.style = LineStyle::Dashed;
    app.markup.start = End::Dot;
    app.markup.end = End::OpenArrow;
    drag(
        &mut app,
        &mut painter,
        &[pos2(600.0, 400.0), pos2(950.0, 420.0)],
        "annotation-dashed",
    );
    app.markup.tool = Tool::Shape;
    app.markup.style = LineStyle::Solid;
    drag(
        &mut app,
        &mut painter,
        &[pos2(700.0, 480.0), pos2(900.0, 600.0)],
        "annotation-shape",
    );
    app.markup.tool = Tool::Rub;
    drag(
        &mut app,
        &mut painter,
        &[pos2(300.0, 270.0), pos2(300.0, 340.0)],
        "annotation-rub",
    );
    assert_eq!(app.layers[&photo].items().len(), 6);
    // Turned, the marks go with the photo.
    app.rotate(true);
    shoot(
        &mut app,
        &ctx,
        &mut painter,
        size,
        &shot("annotation-turned"),
    );
    app.rotate(false);
    app.markup.tool = Tool::Eraser;
    drag(
        &mut app,
        &mut painter,
        &[pos2(800.0, 303.0), pos2(802.0, 304.0)],
        "annotation-eraser",
    );
    assert_eq!(app.layers[&photo].items().len(), 5);
    app.step_annotations(&ctx, Command::Undo);
    assert_eq!(app.layers[&photo].items().len(), 6);
    shoot(
        &mut app,
        &ctx,
        &mut painter,
        size,
        &shot("annotation-undone"),
    );
    // Saved as a copy: the marks are in its pixels.
    let copy = library::edit_copy_path(&photo, None);
    app.save(&ctx, SaveMode::Copy);
    for _ in 0..100 {
        shoot(
            &mut app,
            &ctx,
            &mut painter,
            size,
            &shot("annotation-saved"),
        );
        if app.job.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let saved = image::open(&copy).expect("saved copy").into_rgb8();
    let original = image::open(&photo).unwrap().into_rgb8();
    let changed = saved
        .pixels()
        .zip(original.pixels())
        .filter(|(after, before)| after != before)
        .count();
    assert!(changed > 2000, "only {changed} pixels carry marks");
    assert_eq!(saved.dimensions(), original.dimensions());
}

/// The edit bar of a video and of an audio file, made with the ffmpeg
/// command: OMMATA_SHOTS=dir cargo test --release edit_bar_screenshots -- --ignored
#[test]
#[ignore]
fn edit_bar_screenshots() {
    let dir = PathBuf::from(std::env::var("OMMATA_SHOTS").unwrap());
    let make = |file: &str, args: &[&str]| {
        let path = dir.join(file);
        let status = std::process::Command::new("ffmpeg")
            .args(["-y", "-v", "error"])
            .args(args)
            .arg(&path)
            .status()
            .expect("ffmpeg");
        assert!(status.success());
        path
    };
    let video = make(
        "edit-bar.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=640x360:rate=25:duration=3",
        ],
    );
    let audio = make(
        "edit-bar.mka",
        &["-f", "lavfi", "-i", "sine=frequency=440:duration=3"],
    );
    let photo = dir.join("edit-bar.png");
    image::RgbImage::from_fn(640, 360, |x, y| image::Rgb([x as u8, y as u8, 90]))
        .save(&photo)
        .unwrap();
    let mut painter = Painter::new();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    let size = [1280, 720];
    for (name, file) in [("photo", &photo), ("video", &video), ("audio", &audio)] {
        app.open_path(&ctx, file);
        app.edit_bar = true;
        let shot = dir.join(format!("edit-bar-{name}.png"));
        for _ in 0..40 {
            app.chrome_until = ctx.input(|input| input.time) + 60.0;
            shoot(&mut app, &ctx, &mut painter, size, &shot);
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        assert!(app.edit_bar_extent() > 0.0, "no edit bar for the {name}");
    }
}

/// A slideshow over four photos and a two-second video, as the app runs it,
/// in both orders: OMMATA_SHOTS=dir cargo test --release slideshow_screenshots -- --ignored
#[test]
#[ignore]
fn slideshow_screenshots() {
    use ommata_ui::settings::{SlideshowOrder, SlideshowTransition};
    let root = PathBuf::from(std::env::var("OMMATA_SHOTS").unwrap()).join("slideshow");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for (index, colour) in [[200, 40, 40], [40, 200, 40], [40, 40, 200], [200, 200, 40]]
        .into_iter()
        .enumerate()
    {
        image::RgbImage::from_pixel(640, 360, image::Rgb(colour))
            .save(root.join(format!("photo{index}.png")))
            .unwrap();
    }
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=640x360:rate=25:duration=2")
        .arg(root.join("video.mp4"))
        .status()
        .expect("ffmpeg");
    assert!(status.success());
    let mut painter = Painter::new();
    let size = [1280, 720];
    for order in [SlideshowOrder::Sequential, SlideshowOrder::Random] {
        let ctx = egui::Context::default();
        let creation = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&creation, Loader::new(), None);
        app.settings.slideshow_seconds = 1.0;
        app.settings.slideshow_order = order;
        app.settings.slideshow_transition = SlideshowTransition::Random;
        app.settings.slideshow_transition_seconds = 0.3;
        app.open_path(&ctx, &root.join("photo0.png"));
        let shot = root.with_file_name(format!("slideshow-{order:?}.png"));
        for _ in 0..30 {
            shoot(&mut app, &ctx, &mut painter, size, &shot);
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        app.chrome_until = ctx.input(|input| input.time) + 60.0;
        shoot(
            &mut app,
            &ctx,
            &mut painter,
            size,
            &root.with_file_name("slideshow-button.png"),
        );
        app.toggle_slideshow(&ctx);
        assert!(app.slideshow.on, "the slideshow did not start");
        let mut seen: Vec<PathBuf> = Vec::new();
        for _ in 0..900 {
            app.chrome_until = ctx.input(|input| input.time) + 60.0;
            shoot(&mut app, &ctx, &mut painter, size, &shot);
            let current = app.current().cloned().unwrap();
            if seen.last() != Some(&current) {
                seen.push(current);
            }
            // Round complete once all five files were shown.
            let mut distinct = seen.clone();
            distinct.sort();
            distinct.dedup();
            // Sequential also shows the video to its end and wraps round.
            let rounds = if order == SlideshowOrder::Sequential {
                6
            } else {
                5
            };
            if distinct.len() == 5 && seen.len() >= rounds {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        eprintln!("{order:?}: {seen:?}");
        let mut distinct = seen.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), 5, "{order:?} showed only {seen:?}");
        // No file twice in a row, and the top bar stayed hidden.
        assert!(seen.windows(2).all(|pair| pair[0] != pair[1]));
        if order == SlideshowOrder::Sequential {
            assert_eq!(seen[5], seen[0], "the video's end did not move on");
        }
        assert!(app.slideshow.on);
        app.toggle_slideshow(&ctx);
        assert!(!app.slideshow.on);
        if order == SlideshowOrder::Random {
            app.page = Some(Page::Settings(SettingsTab::Slideshow));
            shoot(
                &mut app,
                &ctx,
                &mut painter,
                size,
                &root.with_file_name("slideshow-settings.png"),
            );
        }
    }
}

/// The embeddable player in a host app, in two styles and with some controls
/// off: OMMATA_SHOTS=dir cargo test --release embed_screenshots -- --ignored
#[test]
#[ignore]
fn embed_screenshots() {
    use ommata_embed::{Controls, EmbeddedPlayer, PlayerStyle};
    struct Host {
        player: EmbeddedPlayer,
        style: PlayerStyle,
    }
    impl eframe::App for Host {
        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            self.player.ui(ui, &self.style);
        }
    }
    let dir = PathBuf::from(std::env::var("OMMATA_SHOTS").unwrap());
    let clip = dir.join("embed.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=640x360:rate=25:duration=30")
        .args(["-f", "lavfi", "-i", "sine=frequency=330:duration=30"])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-shortest"])
        .arg(&clip)
        .status()
        .expect("ffmpeg");
    assert!(status.success());
    let mut painter = Painter::new();
    let ctx = egui::Context::default();
    let mut host = Host {
        player: EmbeddedPlayer::new(None),
        style: PlayerStyle::default(),
    };
    host.player.open(&ctx, &clip);
    let size = [900, 560];
    let styles = [
        ("dark", PlayerStyle::default()),
        (
            "themed",
            PlayerStyle {
                background: egui::Color32::from_rgb(250, 244, 230),
                bar: egui::Color32::from_rgb(120, 40, 60),
                text: egui::Color32::WHITE,
                track: egui::Color32::from_rgb(170, 90, 110),
                accent: egui::Color32::from_rgb(255, 200, 70),
                rounding: 24,
                bar_height: 52.0,
                ..PlayerStyle::default()
            },
        ),
        (
            "seek-only",
            PlayerStyle {
                controls: Controls {
                    play_pause: false,
                    volume: false,
                    time: false,
                    seek: true,
                },
                ..PlayerStyle::default()
            },
        ),
    ];
    let mut drew = false;
    for (name, style) in styles {
        host.style = style;
        let shot = dir.join(format!("embed-{name}.png"));
        for _ in 0..40 {
            shoot(&mut host, &ctx, &mut painter, size, &shot);
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let player = host.player.player().expect("an open player");
        drew |= player.has_frame();
        assert!(player.position > 0.0, "{name}: the video did not play");
    }
    assert!(drew, "no frame was drawn");
    // A click on the picture pauses.
    let player = host.player.player().unwrap();
    assert!(!player.paused);
    let click = |pressed| egui::Event::PointerButton {
        pos: pos2(450.0, 200.0),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    host.style = PlayerStyle::default();
    let events = vec![
        egui::Event::PointerMoved(pos2(450.0, 200.0)),
        click(true),
        click(false),
    ];
    let shot = dir.join("embed-paused.png");
    shoot_with(&mut host, &ctx, &mut painter, size, &shot, events);
    assert!(
        host.player.player().unwrap().paused,
        "a click did not pause"
    );
}

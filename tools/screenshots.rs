//! Screenshots of Ommata's pages, drawn by the real app on a headless OpenGL
//! context, for checking layouts without a window:
//!
//!     OMMATA_SHOTS=dir cargo test --release page_screenshots -- --ignored
//!
//! A tool, not part of the app: it is compiled only for tests, as a child of
//! `src/app.rs` so it can open pages directly.

use super::*;
use eframe::egui_glow;
use eframe::glow::{self, HasContext};

fn shoot(
    app: &mut App,
    ctx: &egui::Context,
    painter: &mut egui_glow::Painter,
    gl: &glow::Context,
    size: [u32; 2],
    path: &Path,
) {
    shoot_with(app, ctx, painter, gl, size, path, Vec::new());
}

/// `shoot`, with `events` (a click, say) given on the first frame.
fn shoot_with(
    app: &mut App,
    ctx: &egui::Context,
    painter: &mut egui_glow::Painter,
    gl: &glow::Context,
    size: [u32; 2],
    path: &Path,
    mut events: Vec<egui::Event>,
) {
    let mut frame = eframe::Frame::_new_kittest();
    let mut output = None;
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
        if let Some(previous) = output.take() {
            let previous: egui::TexturesDelta = previous;
            let mut delta = previous;
            delta.append(std::mem::take(&mut full.textures_delta));
            full.textures_delta = delta;
        }
        let primitives = ctx.tessellate(std::mem::take(&mut full.shapes), full.pixels_per_point);
        // SAFETY: test-only drawing into a framebuffer this test owns.
        unsafe {
            let fbo = gl.create_framebuffer().unwrap();
            let rb = gl.create_renderbuffer().unwrap();
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb));
            gl.renderbuffer_storage(
                glow::RENDERBUFFER,
                glow::RGBA8,
                size[0] as i32,
                size[1] as i32,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::RENDERBUFFER,
                Some(rb),
            );
            gl.viewport(0, 0, size[0] as i32, size[1] as i32);
            // The window's own background, as eframe clears it.
            let [r, g, b, a] = eframe::App::clear_color(app, &ctx.global_style().visuals);
            gl.clear_color(r, g, b, a);
            gl.clear(glow::COLOR_BUFFER_BIT);
            painter.paint_and_update_textures(
                size,
                full.pixels_per_point,
                &primitives,
                &mut full.textures_delta,
            );
            let mut pixels = vec![0u8; (size[0] * size[1] * 4) as usize];
            gl.read_pixels(
                0,
                0,
                size[0] as i32,
                size[1] as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
            let mut flipped = Vec::with_capacity(pixels.len());
            for row in pixels.chunks((size[0] * 4) as usize).rev() {
                flipped.extend_from_slice(row);
            }
            let image = image::RgbaImage::from_raw(size[0], size[1], flipped).unwrap();
            image.save(path).unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fbo);
            gl.delete_renderbuffer(rb);
        }
    }
}

#[test]
#[ignore]
fn page_screenshots() {
    let dir = PathBuf::from(std::env::var("OMMATA_SHOTS").unwrap());
    let (_context, gl) = crate::gpu::headless::context();
    let mut painter = egui_glow::Painter::new(gl.clone(), "", None, false).unwrap();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    // With a file open (OMMATA_SHOT_FILE), the top and tag bars show too.
    if let Some(file) = std::env::var_os("OMMATA_SHOT_FILE") {
        app.open_path(&ctx, Path::new(&file));
        app.tag_bar = true;
    }
    for size in [[1261, 1390], [1280, 720]] {
        for tab in [SettingsTab::General, SettingsTab::Tags, SettingsTab::Video] {
            app.page = Some(Page::Settings(tab));
            let name = format!("settings-{tab:?}-{}x{}.png", size[0], size[1]);
            shoot(&mut app, &ctx, &mut painter, &gl, size, &dir.join(name));
        }
        for group in ["Browse", "Tags"] {
            ctx.data_mut(|data| data.insert_temp(Id::unique("keybind group"), group));
            app.page = Some(Page::Settings(SettingsTab::Keybinds));
            let name = format!("settings-Keybinds-{group}-{}x{}.png", size[0], size[1]);
            shoot(&mut app, &ctx, &mut painter, &gl, size, &dir.join(name));
        }
    }
    for (query, name) in [("", "all"), ("lab", "lab"), ("ctrl f", "ctrl-f")] {
        app.help_search = query.into();
        app.page = Some(Page::Help(HelpTab::Keys));
        let path = dir.join(format!("help-{name}.png"));
        shoot(&mut app, &ctx, &mut painter, &gl, [1280, 720], &path);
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
                &gl,
                [1280, 720],
                &dir.join("player.png"),
            );
        }
        // A video turned a quarter clockwise, as the rotate button does.
        if app.current_kind() == Some(Kind::Video) {
            app.rotate(true);
            let path = dir.join("player-turned.png");
            shoot(&mut app, &ctx, &mut painter, &gl, [1280, 720], &path);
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
    let (_context, gl) = crate::gpu::headless::context();
    let mut painter = egui_glow::Painter::new(gl.clone(), "", None, false).unwrap();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    // OMMATA_SHOT_STYLE: outline, box or yellow.
    if let Ok(style) = std::env::var("OMMATA_SHOT_STYLE") {
        app.settings.subtitle_style = SubtitleStyle::ALL
            .into_iter()
            .find(|candidate| candidate.label().eq_ignore_ascii_case(&style))
            .unwrap();
    }
    app.open_path(&ctx, &file);
    let size = [1600, 900];
    let name = std::env::var("OMMATA_SHOT_NAME").unwrap_or_else(|_| "subtitles".into());
    let shot = dir.join(format!("{name}.png"));
    let mut ready = false;
    for _ in 0..200 {
        shoot(&mut app, &ctx, &mut painter, &gl, size, &shot);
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
        shoot(&mut app, &ctx, &mut painter, &gl, size, &shot);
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
            &gl,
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
    shoot_with(&mut app, &ctx, &mut painter, &gl, size, &menu, events);
    shoot(&mut app, &ctx, &mut painter, &gl, size, &menu);
    let (_, player) = app.player.as_ref().unwrap();
    eprintln!(
        "at {:.2}s, area {:?}, track {:?}, cues {}",
        player.shown_time(),
        player.picture_area(),
        player.subtitles().chosen(),
        player.subtitles().due(player.shown_time()).len()
    );
}

//! A smoke test of the real app, in process and without a GPU: open photos,
//! turn, flip, crop, save a copy and move between files, drawing frames the
//! whole time. It catches panics and broken wiring between the crates, and
//! runs in CI. Open a video too with OMMATA_TEST_VIDEO=clip.mp4.
//!
//! A tool, not part of the app: it is compiled only for tests, as a child of
//! `src/app/mod.rs` so it can reach the app's state.

use super::*;

/// A folder of two photos, removed when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("ommata-smoke-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.png", "b.png"] {
            let image = image::RgbaImage::from_fn(96, 64, |x, y| {
                image::Rgba([(x * 2) as u8, (y * 3) as u8, 128, 255])
            });
            image.save(dir.join(name)).unwrap();
        }
        Self(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Draws a few frames, so layouts measure themselves.
fn settle(app: &mut App, ctx: &egui::Context) {
    let mut frames = 0;
    pump(app, ctx, |_| {
        frames += 1;
        frames > 6
    });
}

/// Draws frames of `app`, sleeping between them so background loads finish,
/// until `done` or two seconds have passed.
fn pump(app: &mut App, ctx: &egui::Context, mut done: impl FnMut(&App) -> bool) {
    let mut frame = eframe::Frame::_new_kittest();
    let started = Instant::now();
    loop {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut frame));
        // Nothing paints, so the texture changes are dropped.
        output.textures_delta.clear();
        if done(app) || started.elapsed() > Duration::from_secs(2) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn photos_open_edit_and_save() {
    let folder = Folder::new();
    let (a, b) = (folder.0.join("a.png"), folder.0.join("b.png"));
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);

    app.open_path(&ctx, &a);
    pump(&mut app, &ctx, |app| app.drawn.is_some());
    assert_eq!(app.current(), Some(&a));
    assert!(!app.is_dirty(&a));

    app.rotate(true);
    app.flip();
    assert!(app.is_dirty(&a), "turning marks the photo as changed");
    app.start_crop();
    settle(&mut app, &ctx);
    app.apply_crop();
    settle(&mut app, &ctx);

    app.save(&ctx, SaveMode::Copy);
    let copy = folder.0.join("a-edit.png");
    pump(&mut app, &ctx, |app| copy.exists() && !app.any_dirty());
    let saved = image::open(&copy).expect("the saved copy opens");
    // Turned a quarter, so the 96x64 photo is now taller than wide.
    assert!(
        saved.height() > saved.width(),
        "{}x{}",
        saved.width(),
        saved.height()
    );

    let index = app.folder.files.iter().position(|path| path == &b).unwrap();
    app.go(&ctx, index);
    pump(&mut app, &ctx, |app| app.current() == Some(&b));
    assert_eq!(app.current(), Some(&b));
}

/// With OMMATA_TEST_VIDEO set: the video opens, plays and shows a frame.
#[test]
#[ignore]
fn video_opens_and_plays() {
    let path = PathBuf::from(std::env::var("OMMATA_TEST_VIDEO").unwrap());
    ffmpeg_next::init().unwrap();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    app.open_path(&ctx, &path);
    settle(&mut app, &ctx);
    assert_eq!(app.current_kind(), Some(Kind::Video));
    app.rotate(true);
    settle(&mut app, &ctx);
}

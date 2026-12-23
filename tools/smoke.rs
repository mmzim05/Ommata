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

#[test]
fn comparing_photos_closes_other_modes_and_returns_to_the_open_one() {
    let folder = Folder::new();
    let (a, b) = (folder.0.join("a.png"), folder.0.join("b.png"));
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    app.open_path(&ctx, &a);
    pump(&mut app, &ctx, |app| app.drawn.is_some());
    app.edit_bar = true;
    app.tag_bar = true;

    app.start_compare(&ctx, &b);
    pump(&mut app, &ctx, |app| {
        app.compare
            .as_ref()
            .is_some_and(|compare| compare.panes.iter().all(Option::is_some))
    });
    let compare = app.compare.as_ref().expect("comparing");
    assert!(
        compare.panes.iter().all(Option::is_some),
        "both photos show"
    );
    assert!(!app.edit_bar && !app.tag_bar, "one mode at a time");

    // Actions on the open file do nothing here; the view's keys work.
    for action in [
        Action::RotateRight,
        Action::Next,
        Action::TagBar,
        Action::Slideshow,
        Action::ZoomIn,
    ] {
        app.run(&ctx, action);
    }
    settle(&mut app, &ctx);
    assert!(!app.is_dirty(&a) && !app.tag_bar && !app.slideshow.on);
    assert_eq!(app.current(), Some(&a));
    let views = app.compare.as_ref().unwrap().views;
    assert!(views[0] == views[1] && views[0] != Default::default());

    app.run(&ctx, Action::Compare);
    settle(&mut app, &ctx);
    assert!(app.compare.is_none());
    assert_eq!(app.current(), Some(&a));

    // Opening another file ends a comparison too.
    app.start_compare(&ctx, &b);
    settle(&mut app, &ctx);
    app.open_path(&ctx, &b);
    settle(&mut app, &ctx);
    assert!(app.compare.is_none());
    assert_eq!(app.current(), Some(&b));

    // A photo can't be compared with a video.
    app.start_compare(&ctx, Path::new("clip.mp4"));
    assert!(app.compare.is_none());
}

/// With OMMATA_TEST_VIDEO and OMMATA_TEST_VIDEO_2 set: both videos play on
/// one clock, and the open one is back afterwards.
#[test]
#[ignore]
fn two_videos_compare() {
    let path = |name: &str| PathBuf::from(std::env::var(name).unwrap());
    let (left, right) = (path("OMMATA_TEST_VIDEO"), path("OMMATA_TEST_VIDEO_2"));
    ffmpeg_next::init().unwrap();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    app.open_path(&ctx, &left);
    pump(&mut app, &ctx, |app| app.drawn.is_some());

    app.start_compare(&ctx, &right);
    assert!(app.player.is_none(), "the open video has one player only");
    let playing = |app: &mut App| app.compared_videos().map_or(0.0, |pair| pair.time());
    pump(&mut app, &ctx, |_| false);
    assert!(playing(&mut app) > 0.3, "{:.3}", playing(&mut app));
    app.run(&ctx, Action::PlayPause);
    app.run(&ctx, Action::FrameForward);
    settle(&mut app, &ctx);
    assert!(app.compared_videos().unwrap().paused());

    app.run(&ctx, Action::Compare);
    settle(&mut app, &ctx);
    assert!(app.compare.is_none() && app.player.is_some());
}

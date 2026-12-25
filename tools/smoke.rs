//! A smoke test of the real app, in process and without a GPU: open photos,
//! turn, flip, crop, save a copy and move between files, drawing frames the
//! whole time. It catches panics and broken wiring between the crates, and
//! runs in CI. Open a video too with OMMATA_TEST_VIDEO=clip.mp4.
//!
//! A tool, not part of the app: it is compiled only for tests, as a child of
//! `src/app/mod.rs` so it can reach the app's state.

use super::*;
use ommata_player::pair::Side;

/// A folder of three photos, removed when dropped.
struct Folder(PathBuf);

impl Folder {
    /// `name` keeps the folders of tests running together apart.
    fn new(name: &str) -> Self {
        let folder = format!("ommata-smoke-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.png", "b.png", "c.png"] {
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

/// Draws one frame of `app` with `events` as its input; returns what it drew.
fn frame(
    app: &mut App,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
) -> Vec<egui::epaint::ClippedShape> {
    frame_at(app, ctx, events, 1280.0)
}

/// `frame` in a window `width` points wide.
fn frame_at(
    app: &mut App,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
    width: f32,
) -> Vec<egui::epaint::ClippedShape> {
    let mut frame = eframe::Frame::_new_kittest();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 720.0))),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut frame));
    // Nothing paints, so the texture changes are dropped.
    output.textures_delta.clear();
    output.shapes
}

/// Draws frames of `app`, sleeping between them so background loads finish,
/// until `done` or two seconds have passed.
fn pump(app: &mut App, ctx: &egui::Context, mut done: impl FnMut(&App) -> bool) {
    let started = Instant::now();
    loop {
        frame(app, ctx, Vec::new());
        if done(app) || started.elapsed() > Duration::from_secs(2) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn photos_open_edit_and_save() {
    let folder = Folder::new("edit");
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
    app.start_crop(&ctx);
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

/// Opening the edit bar, the tag bar or a slideshow closes the other two, from
/// each of them (#52).
#[test]
fn one_mode_is_open_at_a_time() {
    type Open = fn(&mut App, &egui::Context);
    let modes: [(&str, Open); 6] = [
        ("edit bar", |app, ctx| app.toggle_edit_bar(ctx)),
        ("annotate", |app, ctx| {
            app.toggle_edit_bar(ctx);
            app.toggle_markup();
        }),
        ("crop", |app, ctx| app.start_crop(ctx)),
        ("tag bar", |app, ctx| app.toggle_tag_bar(ctx)),
        ("slideshow", |app, ctx| app.toggle_slideshow(ctx)),
        ("compare", |app, ctx| {
            let other = app.folder.files[1].clone();
            app.start_compare(ctx, &other);
        }),
    ];
    // Which of edit, tags, slideshow and compare is open.
    let open = |app: &App| {
        [
            app.edit_bar || app.crop.is_some() || app.markup.on,
            app.tag_bar,
            app.slideshow.on,
            app.compare.is_some(),
        ]
    };
    let folder = Folder::new("modes");
    let a = folder.0.join("a.png");
    for (from, (first, open_first)) in modes.iter().enumerate() {
        for (to, (second, open_second)) in modes.iter().enumerate() {
            // The edit bar's own tools go together.
            if from == to || (from < 3 && to < 3) {
                continue;
            }
            let ctx = egui::Context::default();
            let creation = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut app = App::new(&creation, Loader::new(), None);
            app.open_path(&ctx, &a);
            pump(&mut app, &ctx, |app| app.drawn.is_some());
            let kept = Rect::from_min_max(pos2(0.1, 0.1), pos2(0.9, 0.9));
            app.edits.entry(a.clone()).or_default().crop = Some(kept);
            open_first(&mut app, &ctx);
            settle(&mut app, &ctx);
            open_second(&mut app, &ctx);
            settle(&mut app, &ctx);
            let expected = [to < 3, to == 3, to == 4, to == 5];
            assert_eq!(open(&app), expected, "{first}, then {second}");
            if to >= 3 {
                let crop = app.edits.get(&a).and_then(|edit| edit.crop);
                assert!(crop.is_some(), "{first}, then {second} lost the crop");
            }
        }
    }
}

/// Every slide fits the screen, small and large, whatever the zoom before, and
/// nothing moves it; leaving brings the zoom back (#81).
#[test]
fn slides_fit_the_screen_and_stay_put() {
    let folder = Folder::new("fit");
    // One larger than the 1280x720 window; the others are 96x64.
    let large = image::RgbaImage::from_pixel(2000, 1000, image::Rgba([9, 99, 200, 255]));
    large.save(folder.0.join("b.png")).unwrap();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    app.settings.slideshow_transition = SlideshowTransition::Cut;
    app.settings.slideshow_seconds = 1000.0;
    let shown = |app: &App| app.drawn.as_ref().unwrap().shape.visual_bounding_rect();
    let at = pos2(640.0, 360.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let scroll = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, 200.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    };
    // Scrolls to zoom in, then drags.
    let push = |app: &mut App| {
        frame(app, &ctx, vec![egui::Event::PointerMoved(at)]);
        frame(app, &ctx, vec![scroll.clone()]);
        settle(app, &ctx);
        frame(app, &ctx, vec![button(at, true)]);
        for step in 1..=5 {
            let to = at + vec2(12.0, 8.0) * step as f32;
            frame(app, &ctx, vec![egui::Event::PointerMoved(to)]);
        }
        frame(app, &ctx, vec![button(at + vec2(60.0, 40.0), false)]);
        settle(app, &ctx);
    };
    for (name, size) in [
        ("a.png", vec2(1080.0, 720.0)),
        ("b.png", vec2(1280.0, 640.0)),
    ] {
        let path = folder.0.join(name);
        app.open_path(&ctx, &path);
        pump(&mut app, &ctx, |app| {
            app.drawn.as_ref().is_some_and(|drawn| drawn.path == path)
        });
        // Zoomed past the window both ways, and moved.
        app.zoom = Some(20.0);
        push(&mut app);
        let before = shown(&app);
        assert_ne!(
            before.center(),
            at,
            "{name}: dragging pans outside a slideshow"
        );

        app.toggle_slideshow(&ctx);
        settle(&mut app, &ctx);
        let fitted = Rect::from_center_size(at, size);
        let fits = |app: &App| {
            let rect = shown(app);
            (rect.min - fitted.min).length() < 0.5 && (rect.max - fitted.max).length() < 0.5
        };
        assert!(fits(&app), "{name}: {:?}", shown(&app));
        push(&mut app);
        for action in [
            Action::ZoomIn,
            Action::ZoomOut,
            Action::ActualSize,
            Action::Fit,
        ] {
            app.run(&ctx, action);
            settle(&mut app, &ctx);
            assert!(fits(&app), "{name}, {action:?}: {:?}", shown(&app));
        }
        // A window still fullscreen after leaving doesn't clamp the zoom away.
        app.toggle_slideshow(&ctx);
        frame_at(&mut app, &ctx, Vec::new(), 9000.0);
        settle(&mut app, &ctx);
        assert_eq!(shown(&app), before, "{name}: the view from before is back");
    }
}

/// The first frame after the edit bar changes is laid out like the ones that
/// follow: nothing jumps into place (#80).
#[test]
fn the_edit_bar_changes_without_a_jump() {
    use ommata_ui::markup::Tool;
    type Step = fn(&mut App, &egui::Context);
    let steps: [(&str, Step); 12] = [
        ("annotate", |app, _| app.toggle_markup()),
        ("leave", |app, _| app.toggle_markup()),
        ("annotate again", |app, _| app.toggle_markup()),
        ("line", |app, _| app.markup.tool = Tool::Line),
        ("object remover", |app, _| app.markup.tool = Tool::Eraser),
        ("eraser", |app, _| app.markup.tool = Tool::Rub),
        ("labels", |app, _| app.settings.tool_labels = true),
        ("leave with labels", |app, _| app.toggle_markup()),
        ("crop", |app, ctx| app.start_crop(ctx)),
        ("annotate from crop", |app, _| app.toggle_markup()),
        ("close", |app, ctx| app.toggle_edit_bar(ctx)),
        ("reopen", |app, ctx| app.toggle_edit_bar(ctx)),
    ];
    let folder = Folder::new("jump");
    let mut jumps = Vec::new();
    for width in [1920.0, 760.0, 480.0, 300.0] {
        let ctx = egui::Context::default();
        // Fades change what is drawn without moving it.
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let creation = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&creation, Loader::new(), None);
        app.open_path(&ctx, &folder.0.join("a.png"));
        pump(&mut app, &ctx, |app| app.drawn.is_some());
        let layout = |app: &mut App| -> Vec<Rect> {
            let shapes = frame_at(app, &ctx, Vec::new(), width);
            let bounds = shapes
                .iter()
                .map(|shape| shape.shape.visual_bounding_rect());
            bounds.filter(|rect| rect.is_positive()).collect()
        };
        let settled = |app: &mut App| {
            for _ in 0..6 {
                layout(app);
            }
            layout(app)
        };
        // A bar new on screen fades in, so it has no first frame to compare.
        app.toggle_edit_bar(&ctx);
        settled(&mut app);
        for (name, step) in steps {
            step(&mut app, &ctx);
            let first = layout(&mut app);
            let last = settled(&mut app);
            let moved = first
                .iter()
                .zip(&last)
                .map(|(a, b)| (a.min - b.min).length().max((a.max - b.max).length()))
                .fold(0.0, f32::max);
            if first.len() != last.len() || moved > 0.1 {
                jumps.push(format!(
                    "{width} wide, {name}: {moved} points, {} and {} shapes",
                    first.len(),
                    last.len()
                ));
            }
        }
    }
    assert!(jumps.is_empty(), "{jumps:#?}");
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
    let folder = Folder::new("compare");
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
        Action::Last,
        Action::TagBar,
        Action::ZoomIn,
    ] {
        app.run(&ctx, action);
    }
    settle(&mut app, &ctx);
    assert!(!app.is_dirty(&a) && !app.tag_bar);
    assert_eq!(app.current(), Some(&a));
    let views = app.compare.as_ref().unwrap().views;
    assert!(views[0] == views[1] && views[0] != Default::default());

    app.run(&ctx, Action::Compare);
    settle(&mut app, &ctx);
    assert!(app.compare.is_none());
    assert_eq!(app.current(), Some(&a));

    // A slideshow ends a comparison, and starts at the file on its left.
    app.start_compare(&ctx, &b);
    settle(&mut app, &ctx);
    app.step_sides(&ctx, 1, &[Side::Left]);
    app.run(&ctx, Action::Slideshow);
    assert!(app.compare.is_none() && app.slideshow.on);
    assert_eq!(app.current(), Some(&b));
    app.run(&ctx, Action::Fullscreen);
    assert!(!app.slideshow.on);
    app.open_path(&ctx, &a);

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
    pump(&mut app, &ctx, |app| {
        let player = app.player.as_ref().map(|(_, player)| player);
        player.is_some_and(|player| player.position > 0.5)
    });

    app.start_compare(&ctx, &right);
    assert!(app.player.is_none(), "the open video has one player only");
    let playing = |app: &mut App| app.compared_videos().map_or(0.0, |pair| pair.time());
    pump(&mut app, &ctx, |_| false);
    assert!(playing(&mut app) > 0.3, "{:.3}", playing(&mut app));
    drag_offset(&mut app, &ctx);
    app.run(&ctx, Action::PlayPause);
    app.run(&ctx, Action::FrameForward);
    settle(&mut app, &ctx);
    assert!(app.compared_videos().unwrap().paused());

    app.compared_videos().unwrap().seek(1.0);

    // Leaving goes back to where the open video was.
    let before = app.compare.as_ref().and_then(|compare| compare.resume);
    let (position, _) = before.expect("the video was open");
    assert!(position > 0.5);
    app.run(&ctx, Action::Compare);
    settle(&mut app, &ctx);
    assert!(app.compare.is_none());
    let (_, player) = app.player.as_ref().expect("the open video is back");
    assert!(player.position >= position, "{}", player.position);

    // A side moved to another file starts the pair over.
    app.start_compare(&ctx, &right);
    pump(&mut app, &ctx, |_| false);
    app.compared_videos().unwrap().set_offset(1.0);
    app.step_compare(&ctx, 1, true);
    assert_eq!(app.compared_videos().unwrap().offset(), 0.0);
    pump(&mut app, &ctx, |_| false);
    assert!(playing(&mut app) > 0.3, "{:.3}", playing(&mut app));
}

#[test]
fn stepping_in_a_comparison_moves_one_side_or_both() {
    let folder = Folder::new("step");
    let [a, b, c] = ["a.png", "b.png", "c.png"].map(|name| folder.0.join(name));
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    app.open_path(&ctx, &a);
    app.start_compare(&ctx, &b);
    settle(&mut app, &ctx);
    let paths = |app: &App| app.compare.as_ref().map(|compare| compare.paths.clone());

    // With no pointer in the window, the left side moves.
    app.run(&ctx, Action::Next);
    assert_eq!(paths(&app), Some([b.clone(), b.clone()]));
    app.step_compare(&ctx, 1, true);
    assert_eq!(paths(&app), Some([c.clone(), c.clone()]));
    app.step_compare(&ctx, -1, true);
    assert_eq!(paths(&app), Some([b.clone(), b.clone()]));
    pump(&mut app, &ctx, |app| {
        app.compare
            .as_ref()
            .is_some_and(|compare| compare.panes.iter().all(Option::is_some))
    });
    let compare = app.compare.as_ref().unwrap();
    assert!(compare.panes.iter().all(Option::is_some), "both show");

    // Leaving opens what the left side shows by then.
    app.run(&ctx, Action::Compare);
    settle(&mut app, &ctx);
    assert_eq!(app.current(), Some(&b));

    // Another file opened meanwhile stays open, whatever the left side shows.
    app.start_compare(&ctx, &a);
    app.step_compare(&ctx, 1, true);
    app.open_path(&ctx, &a);
    settle(&mut app, &ctx);
    assert!(app.compare.is_none());
    assert_eq!(app.current(), Some(&a));
}

#[test]
fn opening_another_file_offers_to_compare_it() {
    let folder = Folder::new("offer");
    let (a, b) = (folder.0.join("a.png"), folder.0.join("b.png"));
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    app.open_and_offer(&ctx, &a);
    assert!(app.compare_offer.is_none(), "nothing was open before");
    app.open_and_offer(&ctx, &a);
    assert!(app.compare_offer.is_none(), "it is the same file");

    // The compare key takes the offer.
    app.open_and_offer(&ctx, &b);
    settle(&mut app, &ctx);
    app.run(&ctx, Action::Compare);
    let compare = app.compare.as_ref().expect("comparing");
    assert_eq!(compare.paths, [b.clone(), a.clone()], "new left, old right");
    assert!(app.compare_offer.is_none());

    // Moving on takes the offer away, and so does time.
    app.open_and_offer(&ctx, &a);
    app.open_and_offer(&ctx, &b);
    assert!(app.compare_offered(&ctx));
    settle(&mut app, &ctx);
    app.step(&ctx, 1);
    settle(&mut app, &ctx);
    assert!(!app.compare_offered(&ctx));
    let offered = app.current().cloned().expect("a file is open");
    app.open_and_offer(&ctx, if offered == a { &b } else { &a });
    let time = |ctx: &egui::Context| ctx.input(|input| input.time);
    let started = time(&ctx);
    pump(&mut app, &ctx, |app| app.compare_offer.is_none());
    assert!(app.compare_offer.is_none(), "the button stopped flashing");
    assert!(time(&ctx) - started > 2.5);
}

#[test]
fn each_side_of_a_comparison_has_its_own_tags() {
    let folder = Folder::new("tags");
    let [a, b, c] = ["a.png", "b.png", "c.png"].map(|name| folder.0.join(name));
    // From elsewhere, with a tag the folder scan doesn't know of.
    let elsewhere = Folder::new("elsewhere");
    let other = elsewhere.0.join("a.png");
    let tagged = |tag: &str| Meta {
        tags: [tag.to_string()].into(),
        ..Meta::default()
    };
    sidecar::write(&other, &tagged("old")).unwrap();
    let ctx = egui::Context::default();
    let creation = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = App::new(&creation, Loader::new(), None);
    app.open_path(&ctx, &a);
    app.start_compare(&ctx, &other);
    settle(&mut app, &ctx);
    let type_for = |app: &mut App, side: Option<Side>| {
        app.compare.as_mut().expect("comparing").typing = side;
    };

    type_for(&mut app, Some(Side::Right));
    app.run(&ctx, Action::Rate(4));
    type_for(&mut app, Some(Side::Left));
    app.edit_meta(&ctx, |meta| {
        meta.tags.insert("left".into());
    });
    assert_eq!(sidecar::read(&a), tagged("left"));
    let right = sidecar::read(&other);
    assert_eq!((right.rating, right.tags), (4, tagged("old").tags));

    // The menus open one by one and stay with their side.
    app.run(&ctx, Action::TagBar);
    let open = |app: &App| {
        let compare = app.compare.as_ref().expect("comparing");
        compare.tags.each_ref().map(|menu| menu.open)
    };
    assert_eq!(open(&app), [true, false]);
    app.step_sides(&ctx, 1, &[Side::Left]);
    assert_eq!(open(&app), [true, false]);
    assert_eq!(app.tagged(&ctx), Some(b.clone()));
    app.run(&ctx, Action::Rate(2));
    assert_eq!(sidecar::read(&b).rating, 2);
    assert_eq!(sidecar::read(&a).rating, 0);
    assert_eq!(sidecar::read(&c), Meta::default());

    // Esc closes the menus before it leaves.
    app.mode_key(&ctx, Key::Escape, egui::Modifiers::NONE);
    assert_eq!(open(&app), [false, false]);
    app.mode_key(&ctx, Key::Escape, egui::Modifiers::NONE);
    settle(&mut app, &ctx);
    assert!(app.compare.is_none());
}

/// Drag the offset between two compared videos with the pointer: the right
/// one follows, and both play on when it is let go.
fn drag_offset(app: &mut App, ctx: &egui::Context) {
    let field: Rect = ctx
        .data(|data| data.get_temp(Id::unique(compare_view::OFFSET_FIELD)))
        .expect("the offset's field shows");
    let button = |pos: Pos2, pressed: bool| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let start = field.center();
    let end = start + vec2(100.0, 0.0);
    frame(app, ctx, vec![egui::Event::PointerMoved(start)]);
    frame(app, ctx, vec![button(start, true)]);
    for step in 1..=10 {
        let pos = start + vec2(10.0 * step as f32, 0.0);
        frame(app, ctx, vec![egui::Event::PointerMoved(pos)]);
    }
    let pair = app.compared_videos().unwrap();
    assert!(pair.offset() > 1.0, "dragged to {:.3}", pair.offset());
    assert!(pair.paused(), "a drag shows still frames");
    frame(app, ctx, vec![button(end, false)]);
    frame(app, ctx, Vec::new());
    let pair = app.compared_videos().unwrap();
    assert!(pair.offset() > 1.0 && !pair.paused(), "plays on");
}

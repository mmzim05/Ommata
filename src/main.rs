mod app;
mod desktop;
mod instance;
mod media;
mod update;

use eframe::egui;
use ommata_render::gpu;
use std::sync::Arc;

fn main() -> eframe::Result {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--thumbnail") {
        std::process::exit(thumbnail(&args[1..]));
    }
    // The updater runs a downloaded AppImage with this to check it works.
    if args.first().is_some_and(|arg| arg == "--version") {
        println!("ommata {}", update::VERSION);
        return Ok(());
    }
    let compare = args.first().is_some_and(|arg| arg == "--compare");
    if compare && args.len() != 3 {
        eprintln!("usage: ommata --compare LEFT RIGHT");
        std::process::exit(2);
    }
    let files: Vec<std::path::PathBuf> = args[usize::from(compare)..]
        .iter()
        .take(if compare { 2 } else { 1 })
        .map(std::path::PathBuf::from)
        .collect();
    let instance = match instance::claim(&files) {
        instance::Claim::First(instance) => instance,
        instance::Claim::HandedOver => return Ok(()),
    };
    let mut files = files.into_iter();
    let (start_path, compare_path) = (files.next(), files.next());
    if let Err(error) = ffmpeg_next::init() {
        eprintln!("ommata: ffmpeg init failed: {error}");
    }
    ffmpeg_next::util::log::set_level(ffmpeg_next::util::log::Level::Error);

    // Start decoding the first image before the window and Vulkan device exist.
    let loader = app::Loader::new();
    let start = start_path.map(|path| app::resolve_start(&path, &loader));
    let start = match compare_path {
        Some(path) => start.map(|start| start.compared_with(path)),
        None => start,
    };

    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("ommata")
            .with_title("Ommata")
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([360.0, 240.0])
            .with_drag_and_drop(true),
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    // Vulkan on the GPU that decodes video, with what zero-copy video needs.
    options.wgpu_options.wgpu_setup = eframe::egui_wgpu::WgpuSetupCreateNew {
        instance_descriptor: wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        },
        native_adapter_selector: Some(Arc::new(|adapters, _| gpu::pick_adapter(adapters))),
        device_descriptor: Arc::new(gpu::device_descriptor),
        ..eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle()
    }
    .into();
    let result = eframe::run_native(
        "ommata",
        options,
        Box::new(move |creation| {
            let mut app = app::App::new(creation, loader, start);
            app.listen(&creation.egui_ctx, instance);
            Ok(Box::new(app))
        }),
    );
    // The window is gone, so this wait is not seen. A decoder stuck on a dead
    // network share must not keep the process alive.
    ommata_player::video::finish_closing(std::time::Duration::from_secs(2));
    result
}

/// `ommata --thumbnail INPUT OUTPUT SIZE`, called by file managers through
/// the freedesktop thumbnailer spec (see assets/ommata.thumbnailer).
fn thumbnail(args: &[std::ffi::OsString]) -> i32 {
    let [input, output, size] = args else {
        eprintln!("usage: ommata --thumbnail INPUT OUTPUT SIZE");
        return 2;
    };
    let size = size
        .to_str()
        .and_then(|text| text.parse().ok())
        .unwrap_or(256);
    match ommata_core::picture::thumbnail(input.as_ref(), output.as_ref(), size) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("ommata: thumbnail: {error}");
            1
        }
    }
}

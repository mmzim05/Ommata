mod app;
mod bitmap;
mod crop;
mod crop_ui;
mod desktop;
mod fonts;
mod gpu;
mod grain;
mod heif;
mod keys;
mod library;
mod media;
mod picture;
mod preview;
mod readahead;
mod screen;
mod settings;
mod sidecar;
mod subtitle;
mod tags;
mod theme;
mod trim;
mod update;
mod vaapi;
mod video;
mod waker;
mod waveform;
mod widgets;

use eframe::egui;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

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
    let start_path = args.first().map(std::path::PathBuf::from);
    if let Err(error) = ffmpeg_next::init() {
        eprintln!("ommata: ffmpeg init failed: {error}");
    }
    ffmpeg_next::util::log::set_level(ffmpeg_next::util::log::Level::Error);

    // Start decoding the first image before the window and Vulkan device exist.
    let loader = app::Loader::new();
    let start = start_path.map(|path| app::resolve_start(&path, &loader));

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
    eframe::run_native(
        "ommata",
        options,
        Box::new(move |creation| Ok(Box::new(app::App::new(creation, loader, start)))),
    )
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
    match picture::thumbnail(input.as_ref(), output.as_ref(), size) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("ommata: thumbnail: {error}");
            1
        }
    }
}

/// Lock `mutex`, recovering the data if another thread panicked while holding
/// it: every shared value here stays consistent between statements, so a
/// panic elsewhere never leaves it half-written.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

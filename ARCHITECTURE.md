# Architecture

Ommata is a Cargo workspace. Each crate works without the ones above it in the
list below, so other apps can reuse the picture code, the player or the widgets.
Cargo enforces the direction: a lower crate can't name a higher one.

```
ommata (binary)
  ├── ommata-render ── ommata-player ── ommata-core
  └── ommata-ui ─────────────────────── ommata-core

ommata-embed ── ommata-render ── ommata-player ── ommata-core   (for other apps)
```

## ommata-core

Everything that needs neither a window nor a graphics device.

- `picture`: decodes photos (including RAW through `rawler`), applies edits, saves.
- `heif`: HEIC and AVIF through FFmpeg.
- `sidecar`: reads and writes XMP sidecars (rating, label, tags).
- `library`: file kinds, folder listing, atomic writes, copy names.
- `trim`: lossless and frame-exact video trimming.
- `crop`: the crop rectangle's rules (aspect, dragging), with no drawing.
- `annotate`: the marks drawn on a photo (strokes, lines, shapes, erasers, undo) and their
  rasterizer (`tiny-skia`), used for the screen overlay and to burn them in on save.
- `readahead`: a read-ahead file reader for slow disks and network shares.
- `ffmpeg`: small FFmpeg helpers the decoders share.
- `bitmap`, `waker`: neutral types so other crates need no UI toolkit.

May depend on: FFmpeg, `image`, `rawler`, `emath`. Must not depend on egui or wgpu.

## ommata-player

A headless player. It decodes video, audio, subtitles, the waveform and hover
thumbnails, and hands finished frames to a `Screen` (a trait defined in
`video`). It never draws.

- `video`: the `Player`, the decoder thread, the frame cache, audio output.
- `vaapi`: VA-API hardware decoding and the DMA-BUF export.
- `grain`: AV1 film grain parameters.
- `subtitle`, `waveform`, `preview`: the other streams.
- `pair`: two players on one clock, with an offset between them, for compare mode.
- `sync`: finds that offset from the sound or the pictures of the two files, after a look at
  samples of both that rules out what can't match.

May depend on: `ommata-core`, FFmpeg, `cpal`, `cross_correlate`, `emath`. Must not depend on egui or wgpu.

## ommata-render

Draws what the player produces. It implements `Screen` for egui.

- `gpu`: Vulkan (wgpu). Imports VA-API frames without copying, converts and tone
  maps them, applies film grain.
- `screen`: the egui glue (`VideoView`) that turns frames and pictures into textures.

May depend on: `ommata-player`, wgpu, egui.

## ommata-embed

The player as an egui widget other apps embed (#17): `EmbeddedPlayer` opens a file and
draws the picture and a control bar into a `Ui`. `PlayerStyle` sets the colours, font,
rounding, bar height and which `Controls` show, or follows the host's `egui::Visuals`.
With a wgpu render state made with `device_descriptor` it decodes on the GPU, else on
the CPU. The Ommata app does not use it yet; it is the player's UI for hosts.

May depend on: `ommata-render`, `ommata-player`, `ommata-core`, egui.

## ommata-ui

The app's look and shared widgets: theme, fonts, key bindings, settings, the tag
bar, icons, buttons, the colour picker and its eyedropper, the crop controls and the annotation tools.

May depend on: `ommata-core`, egui. Must not depend on the player or the renderer.

## ommata (the binary)

`src/app/` wires the crates together: `mod.rs` holds the state and the update loop,
and one module each for the file listing, saving, editing, input, the canvas, compare mode, the
bars, the dialogs, the timeline and the settings pages. `desktop`, `media`,
`instance` and `update` handle the desktop environment, media keys, handing files to a
running Ommata and self-update.

## Threads

The UI thread owns the app state. Background threads (photo loads, the decoder, audio,
waveform, previews) report back through channels or shared state and call a `Waker`
so the UI draws a new frame. See #37 for the plan to use channels everywhere.

## Checks

`scripts/check.sh` runs formatting, clippy with warnings denied and the tests. CI runs
it on every push to `main` and every pull request. Tests that need a GPU or a VA-API
driver are `#[ignore]`d and run locally. `cargo test smoke` drives the whole app in
process, without a window.

## Decisions

The main decisions are in [docs/decisions](docs/decisions): the workspace split, the `Screen` trait, static FFmpeg, Vulkan only and the check script.

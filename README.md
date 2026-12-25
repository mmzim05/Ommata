<div align="center">

<img src="assets/ommata.svg" width="112" height="112" alt="Ommata logo" />

# Ommata

*Ommata* (ὄμματα, said *OM-ma-ta*) is Greek for "eyes". It was called omalens up to version 0.3.1.

**One fast viewer for your photos, camera RAW files and videos on Linux.**

Open it, look, trim or crop, move on. No library to import into, no separate apps for
pictures and video.

![Linux](https://img.shields.io/badge/platform-Linux-informational?logo=linux&logoColor=white)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-orange?logo=rust)

[Install](#install) · [Features](#features) · [Usage](#usage) ·
[Supported files](#supported-files) · [Report a problem](#reporting-problems) ·
[Build from source](#build-from-source) · [Changelog](CHANGELOG.md)

<img src="docs/screenshots/video.webp" alt="Stepping through photos and videos in a folder with Ommata" width="900" />

</div>

## Why Ommata

Most Linux setups use one app for photos, another for video, and a third (or a terminal
full of `ffmpeg` flags) to cut a clip. Ommata does all three in one window that stays out of
your way.

## Features

### Photos and camera RAW

Open JPEG, PNG, WebP, HEIC and RAW files from most cameras. Zoom to actual pixels, fit to the
window, or go fullscreen. EXIF rotation is applied for you.

<img src="docs/screenshots/photo.webp" alt="Zooming into a photo and stepping to a RAW file" width="800" />

### Smooth video

Play and scrub even 4K video. Hover the seek bar to preview any moment, step frame by
frame with `Alt+,` and `Alt+.`, and zoom in with the scroll wheel or `Alt+=` like on a photo.
Click the time in the player bar, or press `T`, to type one (`1:30`, `1:02:03` or seconds) and jump to it.

Subtitles: the subtitles button in the player bar (or `Alt+S`) picks a film's own tracks
(Blu-ray and DVD pictures, SubRip, ASS, WebVTT) or any `.srt`, `.ass` or `.vtt` file named
after the video. On a widescreen film, a line that fits in the black bars moves there, off
the picture. Settings › Video sets their size, and for text subtitles the font, colour,
outline and background, with a live preview.

HDR films (HDR10, HLG, Dolby Vision's HDR10 base) are tone-mapped, so they keep their colour
on an ordinary screen.

<img src="docs/screenshots/hover.webp" alt="Scrubbing a video with seek-bar thumbnails" width="800" />

### Trim clips to the exact frame

Press `Alt+T` (or the scissors under the Edit button, a square with a pencil, in the top bar), drag the handles or press `Alt+I` and `Alt+O`, then save. The video is copied, not
re-encoded, so it saves in a fraction of a second with no loss in quality. MP4 and MOV
clips start on exactly the frame you chose, in any codec. In MKV, WebM and other formats,
H.264, HEVC and AV1 clips do too: only the frames up to the next keyframe are re-encoded.

<img src="docs/screenshots/trim.webp" alt="Trimming a video and saving a copy" width="800" />

### Crop, rotate and flip

Click the Edit button (a square with a pencil) in the top bar to open the photo's edit tools, or press `Alt+C` to crop
freely or to a fixed shape such as 16:9, `Alt+R` to rotate and `Alt+H` to flip. Save over the
original (it goes to the trash, not away) or keep a copy.

Videos rotate too. MP4, MOV, MKV and WebM save the turn in the file without re-encoding, so
saving is instant and loses nothing. Phone videos recorded on their side show the right way
up.

<img src="docs/screenshots/crop.webp" alt="Cropping a photo to 16:9 and saving a copy" width="800" />

### Annotate

The pencil button in a photo's edit tools opens the annotation tools: a pencil, a highlighter,
lines (plain, or with an arrow, open arrow or dot at either end), shapes (rectangle,
ellipse, triangle, diamond; outlined, or filled too), an object remover that takes away a
whole mark with a click and an eraser that rubs out part of it. Pick a colour
(from the wheel, by its hex value, or with the eyedropper from a pixel in the window), width and
opacity; lines and outlines can be solid, dashed or dotted. Hold `Shift` to snap a line to 15°
steps or keep a shape square, and use the middle button to pan while drawing.
**Done**, or `Esc`, closes the tools.
`Ctrl+Z` undoes a step and `Ctrl+Shift+Z` redoes it while the tools are open. Marks are
burned into the picture when you save, after any crop, turn or flip, and never touch the
original until then. They are not kept if you close Ommata first, and camera RAW files
can't be annotated.

### Slideshow

Press `F5` (or the play button in the top bar) to run a slideshow over the folder's photos
and videos, from the open file. Each photo stays up for a set time, and a video plays to
its end before the next file. The order is sequential (by date modified, round and round) or
random (every file once before any comes again).

It fills the screen and hides the bars. Every picture is scaled to fit the screen, small ones
too, and can't be zoomed or moved until the slideshow ends. To leave, press `Esc` or `F5`, or move the pointer to
the top of the window and click the button that appears; the window goes back to how it was. In
Settings, under **Slideshow**, set the order, how long a photo stays, the transition (cut, fade,
slide or random) and its time, and the background colour.

### Compare

Press `F6` (or the compare button in the top bar) and pick a second photo or video to see it
beside the open one. Under X11, dropping two files on the window does the same. Scroll and
drag to zoom and move both together; the link button lets each go its own way.

Two videos play at the same time from one player bar, each from its own start. **Right video
starts** shifts the right one against the left: drag the number, click it to type seconds, or
step by a frame with `−` and `+`. **Auto sync** finds the shift itself from the sound of both
videos, or from how their pictures change when the sound doesn't match. It looks at a few short samples first, so it says within seconds when two videos
have nothing in common; the shift then stays as it was. **Stop syncing** ends a search. The speaker button
beside a file's name picks which video you hear. `Esc` or `F6` goes back to the open file, and `F5`
leaves for a slideshow that starts at the left one.

`←` `→` move the side under the pointer to the next file of its folder, and `Ctrl+←`
`Ctrl+→` move both sides at once; a setting swaps the two. Two videos then start over from
their own beginnings.

Move the pointer to the left or right edge of a side for the same previous and next buttons as
in the viewer; the arrows at the top move both sides. The tag button beside each name opens a
tag menu for that file only. Tag keys go to the side under the pointer.

When you open another photo or video while Ommata runs, the compare button flashes for three
seconds. Click it or press `F6` meanwhile to compare the two: the new one on the left, the
earlier one on the right.

### Tags, ratings and colour labels

Sort a shoot as you step through it: one key adds a tag, rates a clip or rejects it, and
**Filter** then shows only the files you want. The tag button (`Ctrl+K`) opens a small bar
under the top bar with the rating, colour labels, a reject button and a field to type new
tags. While you type, it suggests the tags you have used before, in any folder: `↑` `↓`
pick one, `Tab` fills it in and `Enter` adds it. **Edit tags** in it is where you remove
tags, search them all and see every tag you have used. Tags live in XMP sidecar files next to
your media (`clip.MOV.xmp`), never inside it, and use the same fields as digiKam, darktable,
Lightroom and exiftool, so they keep working in those apps too. An existing sidecar keeps
everything else in it, like a darktable edit history.

### And also

- **Browse a folder:** step through every photo and video with the arrow keys.
- **Thumbnails in your file manager,** including RAW files, when installed system-wide.
- **Controls that get out of the way:** they fade when you stop moving the mouse.
- **Media keys:** play, pause, next and previous work from your keyboard, `playerctl` and
  your desktop's player controls.
- **One click to make it your viewer:** **Set Ommata as default** in Settings makes it
  the default app for every type it opens.

## Install

### AppImage

Download `ommata-<version>-x86_64.AppImage` from the
[latest release](https://github.com/mmzim05/Ommata/releases/latest), make it executable,
and open it:

```sh
chmod +x ommata-*-x86_64.AppImage
./ommata-*-x86_64.AppImage
```

To add it to your app menu, open it with [Gear Lever](https://flathub.org/apps/it.mijorus.gearlever).

**Updates:** Ommata checks for a new release each time it opens. When there is one, a
card in the corner says so, and an **Update** button in it and in the top bar downloads
the new version;
**Restart to update** opens it on the same file. Gear Lever can update it too.

**Check a download:** each release also has `SHA256SUMS` and `SHA256SUMS.minisig`, a
[minisign](https://jedisct1.github.io/minisign/) signature of the checksums made with the
release key in [`release-key.pub`](release-key.pub):

```sh
minisign -Vm SHA256SUMS -P RWRgTq/wOANtcKj3IwCXtAIbHnMIpuVv4u+E7LZRrIo/7n6pOvVPtYjN
sha256sum --check --ignore-missing SHA256SUMS
```

The updater does the same before it replaces the running AppImage, and refuses a download
whose checksum is missing, wrong or not signed by this key.

### From source

See [Build from source](#build-from-source). Installing this way also gives you RAW
thumbnails in your file manager.

### Graphics

Ommata draws with Vulkan, so it needs your graphics driver's Vulkan package: `vulkan-radeon`
(AMD), `vulkan-intel` (Intel) or `nvidia-utils` (NVIDIA).

### For smooth video

Install your graphics driver's video package, otherwise video decodes on the CPU:

| GPU   | Package              |
| ----- | -------------------- |
| Intel | `intel-media-driver` |
| AMD   | `libva-mesa-driver`  |

## Usage

Open a photo or video from your file manager with Ommata, or from a terminal:

```sh
ommata photo.jpg              # open a file, with its folder ready to browse
ommata ~/Pictures/trip        # open a folder
ommata --compare a.mp4 b.mp4  # two photos or videos side by side
```

While Ommata runs, a file opened this way shows in the window that is already open.

Press `F1` (or `Alt+?`) for Help: a search of the keyboard shortcuts, your version and updates, and
reporting a problem. Settings are behind the gear in the top bar, or on the start screen.

### Keyboard shortcuts

These are the defaults. To change a key, open Settings and click it under **Keybinds**.
Keys that type a character take `Alt` (or `Ctrl`), so typing while a file is open starts a
tag in the tag bar. Only `T` is taken, and only in a video: press `Ctrl+K` first to type a tag
that starts with it.

| Browse        |                    | View                    |                             |
| ------------- | ------------------ | ----------------------- | --------------------------- |
| `←` `→`       | Previous / next    | Scroll, `Alt+=` `Alt+-` | Zoom                        |
| `Home` `End`  | First / last       | `Alt+0` / `Alt+Z`       | Fit to window / actual size |
| `Del`         | Move to trash      | `Ctrl+F`, `F11`         | Fullscreen                  |
| `Ctrl+O`      | Open a file        | `F1`, `Alt+?`           | Help                        |
| `F2`          | Rename             | `F5`                    | Slideshow, start / stop     |
|               |                    | `F6`                    | Compare, start / stop       |

| Video            |                           | Photo                 |                            |
| ---------------- | ------------------------- | --------------------- | -------------------------- |
| `Space`          | Play / pause              | `Alt+C`               | Crop                       |
| `Alt+J` `Alt+L`  | Back / forward 5 seconds  | `1` – `5`             | Crop shape, while cropping |
| `Alt+,` `Alt+.`  | Back / forward one frame  | `Enter`               | Apply crop                 |
| `Alt+M`          | Mute                      | `Alt+R` `Alt+Shift+R` | Rotate right / left        |
| `↑` `↓`          | Volume                    | `Alt+H`               | Flip                       |
| `Alt+T`          | Trim                      | `Esc`                 | Cancel crop                |
| `Alt+I` `Alt+O`  | Set trim start / end      |                       |                            |
| `Esc`            | Leave trim                |                       |                            |
| `Alt+S`          | Next subtitles / off      |                       |                            |
| `T`              | Type a time to jump to    |                       |                            |

| Save           |                                                     |
| -------------- | --------------------------------------------------- |
| `Ctrl+S`       | Save over the original (the original goes to trash) |
| `Ctrl+Shift+S` | Save a copy next to it                              |
| `Ctrl+Z`       | Undo all edits                                      |
| `Ctrl+Q`       | Quit                                                |

| Tags           |                                            |
| -------------- | ------------------------------------------ |
| `Alt+1` – `9`  | Quick tag on or off (set them in Settings) |
| `Ctrl+1` – `5` | Rating; the same rating again clears it    |
| `Ctrl+X`       | Clear the rating                           |
| `Backspace`    | Reject                                     |
| `Ctrl+6` – `9` | Red, yellow, green or blue label           |
| `Ctrl+0`       | Purple label                               |
| `Ctrl+K`       | Show or hide the tag bar                   |
| `Ctrl+C`       | Copy the file's tags                       |
| `Ctrl+V`       | Add the copied tags                        |
| `Ctrl+Shift+V` | Replace the file's tags with the copied    |
| `Ctrl+Shift+F` | Filter                                     |
| Type a letter  | Open the tag bar and start typing a tag    |

Edits to a camera RAW save as a DNG: all the original sensor data, with the crop and
rotation stored in the file for RAW editors (Lightroom, darktable, RawTherapee) to apply.
Saving over a RAW writes `name.dng` and moves the original to the trash.

To rename a file, click its name in the top bar or press `F2`, type, and press Enter.

`Del` asks before moving a file to the trash. To clear out a folder quickly, tick
**Don't ask again until Ommata closes**.

## Reporting problems

Press `F1`, open **Report an issue**, and click **Report an issue**. It opens a
[bug report](https://github.com/mmzim05/Ommata/issues/new/choose) with your Ommata
version, system and GPU already filled in; describe what happened and, if you can, which
file it happened with. Ideas are welcome as feature requests.

## Supported files

| Kind       | Formats                                                                                                                           |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------- |
| Photos     | JPEG, PNG, WebP, HEIC/HEIF, GIF, TIFF, BMP                                                                                        |
| Camera RAW | Canon, Nikon, Sony, Fujifilm, Olympus, Panasonic, Pentax, Samsung, Leica and other DNG, Phase One, Kodak, Epson, Minolta          |
| Video      | MP4, MOV, MKV, WebM, AVI, MPEG-TS, MPG, FLV, OGV, WMV, 3GP                                                                        |
| Audio      | MP3, AAC, M4A, FLAC, WAV, Ogg Vorbis, Opus, WMA, AIFF, ALAC, APE, WavPack, TTA, TAK, Musepack, AC-3, DTS, TrueHD, AMR, DSD, more |

Hasselblad (`.3fr`) and Leaf (`.mos`) RAW files do not open yet.

Audio files play with an empty screen for now. APE, Musepack, TAK, Shorten, DSD and QOA
files play but can't be trimmed.

## Build from source

On Arch:

```sh
sudo pacman -S --needed git rust meson ninja nasm libva zlib x264 x265 svt-av1
git clone https://github.com/mmzim05/Ommata
cd Ommata
./scripts/build-ffmpeg.sh   # a minimal FFmpeg, linked into the binary
cargo build --release
sudo ./scripts/install.sh   # installs to /usr/local, with file-manager thumbnails
```

`cargo release patch --execute` tags a new version (see [CHANGELOG.md](CHANGELOG.md)),
`./scripts/build-appimage.sh` builds its AppImage and `.zsync` for the GitHub release, and
`./scripts/sign-release.sh` writes and signs its `SHA256SUMS` (the secret key stays on the
maintainer's machine, by default in `~/.local/share/ommata-release/`).

## Embed the player in your app

`ommata-embed` is the player as an [egui](https://egui.rs) widget. Add it as a path or git
dependency (it is GPL-3.0-or-later, like Ommata), then:

```rust
let mut player = ommata_embed::EmbeddedPlayer::new(creation.wgpu_render_state.as_ref());
player.open(&ctx, "clip.mp4");
// every frame, in your UI:
let events = player.ui(ui, &ommata_embed::PlayerStyle::from_visuals(ui.visuals()));
```

`PlayerStyle` sets the colours, the time's font, the rounding and the bar's height, and
`Controls` picks which of play and pause, seek bar, time and volume show. `PlayerEvents`
reports a play toggle, a seek and the end. For video that stays on the GPU, make the
host's wgpu device with `ommata_embed::device_descriptor` and `pick_adapter`; otherwise it
decodes on the CPU. A C interface and other toolkits (Qt, GTK) are not provided.

## How the code is split

Ommata is a Cargo workspace. Each part works without the ones above it, so the player,
the picture code or the widgets can be reused in another app.

| Crate | What it holds | Needs |
|---|---|---|
| `ommata-core` | Pictures, HEIC, sidecars, library, trim, crop rules, FFmpeg helpers | FFmpeg |
| `ommata-player` | Video, audio, subtitles, waveform and hover thumbnails; hands frames to a `Screen` | `ommata-core` |
| `ommata-render` | Vulkan (wgpu) drawing of VA-API video, and the egui textures | `ommata-player` |
| `ommata-ui` | Theme, fonts, key bindings, settings, tag bar, icons, crop and annotation tools | egui |
| `ommata-embed` | The player as an egui widget with a themeable control bar, for other apps | `ommata-render` |
| `ommata` | The window: `App` wires the crates together | all of them |

See [ARCHITECTURE.md](ARCHITECTURE.md) for what each crate owns and the decisions behind the layout.

`cargo test` runs the tests of every crate. A crate can be tested alone, for example
`cargo test -p ommata-core`.

## Licence

[GPL-3.0-or-later](LICENSE)

Demo media from [Pexels](https://www.pexels.com/): photos by Philipp Fahlbusch and Telmo
Antunes, and a motorbike race video.

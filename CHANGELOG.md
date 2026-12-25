# Changelog

All notable changes to Ommata. Versions follow [Semantic Versioning](https://semver.org):
PATCH for fixes, MINOR for new features or changed behaviour, MAJOR for changes that
break existing use once 1.0 is reached.

Add each change under **Unreleased** as it lands; `cargo release` turns that heading into
the new version.

## [Unreleased]

### Added

- Compare two photos or two videos side by side: press `F6`, use the button in the top bar,
  drop two files on the window (X11 only), or run `ommata --compare LEFT RIGHT`. Both
  pictures zoom and move together, or each on its own. Two videos play on one clock, both from their own
  start; shift the right one by frames or seconds, or let **Auto sync** line them up by
  their sound, or by their picture when the sound doesn't match (#60). When it can't, it says
  why: no sound, nothing in common, or a match too weak to trust (#66).
- In a comparison, the arrow keys move the side under the pointer to its next file, and
  `Ctrl` with them moves both sides; a setting swaps the two (#60).
- Opening a file from the file manager or a terminal while Ommata runs shows it in the
  window that is already open, instead of a second one (#60).
- Opening another photo or video while Ommata runs makes the compare button flash for three
  seconds: click it, or press `F6`, to compare the new file with the one that was open (#69).
- Each side of a comparison has previous and next buttons and its own tag menu, and two arrows
  at the top move both sides (#69, #71).
- Slideshow transitions: cut, fade, slide or random, with one time for all but cut. The colour
  around the picture can be set too, black by default (#54).
- Click the time in the video controls, or press `T`, to type a time (`1:30`, `1:02:03` or
  seconds) and jump to it. In a comparison both videos jump (#68).
- The colour picker has an eyedropper: click its pipette, then a pixel anywhere in the window. A
  loupe shows the pixels around the pointer and the hex value. In a picture or video it takes the
  file's own pixels, not the ones blended by scaling. `Esc` or a right click cancels (#83).
- Settings, General: show text next to the icons of the annotation tools (#58).
- Black bars baked in beside the picture (a 4:3 show in a 16:9 frame) are cropped away, as
  bars above and below it already were (#62).

### Changed

- The annotation bar follows the theme, uses the icons other drawing apps have, and wraps to fit
  narrow windows. Right-clicking a tool opens its list, lists show icons, and colours come from
  one button with presets and a colour wheel (#58).
- Only one of the edit bar, the tag bar, a slideshow and a comparison is open at a time: opening
  one closes the others. A crop in progress is kept (#52).
- A slideshow goes fullscreen on its own, hides every bar and closes the open tools. Leave it with
  `Esc`, or with the button that appears when the pointer is at the top; the window goes back to
  how it was. The settings to hide the bars are gone, and the slideshow button now sits next to
  the fullscreen one (#54).
- In a slideshow every photo and video is scaled to fit the screen, small ones too, and can't be
  zoomed or moved. The zoom from before comes back if you leave on the file you started at (#81).
- The button for the edit tools shows a pencil writing on a square; the pencil alone looked like an
  annotation tool (#72, #74).
- Undo and redo are at the left edge of the annotation bar, and a Done button at its right edge
  leaves the tools; the Annotate button is hidden while drawing. It now shows a pencil (#73, #79).
- The eraser that removes a whole mark is called Object remover and shows scissors; the one that
  rubs out part of a mark, called Rubber before, is now Eraser (#79).
- The colour wheel has a smooth edge and a border, and is centred in its menu (#79). It stays bright
  when the colour is dark; the bar under it shows the brightness (#82).
- The slideshow background and the subtitle colours are picked with the same colour wheel as the
  annotation tools. It also has a field for the hex value, to type, copy or paste, and a Done
  button (#82).
- The annotation tools are centred in two rows, the tools and the options of the one in use. The
  line tool is called Line and starts without an arrow head (#67).
- While a waveform is being scanned the seek bar shows a moving light, and the waveform appears
  once it is complete, instead of filling in patches (#63).

### Fixed

- HD video without a colour tag that decodes on the CPU (FFV1, for example) shows the right
  colours: it was converted as SD video, so it looked different from the same film decoded on
  the GPU. Colours from the CPU are also more exact, in seek thumbnails too (#78).
- Zooming a paused video in a dark shot no longer crops it to its bright part, alone or in a
  comparison (#76).
- Videos in lossless and editing codecs open instead of saying "decoder not found": FFV1,
  HuffYUV, FFVHuff, Ut Video, MagicYUV, DNxHD/DNxHR, CineForm, raw video, v210, JPEG 2000 and
  PNG (#75). The FFmpeg build now needs zlib.
- The edit bar no longer jumps sideways for a frame when the annotation tools open or close, or
  when another tool is picked (#80).
- Copying and pasting text works between Ommata and other programs; it only worked inside Ommata
  (#82).
- Renaming the open video no longer sends it back to its start.
- The annotation tools stay in place whichever tool is picked, and the bars no longer cover the
  top crop handles of a tall photo (#49).
- Seeking past the end of a video shows its last frame instead of staying on the old one (#68).
- Seeking on NVIDIA no longer now and then shows the picture from two frames earlier (#70).
- The Annotate button works while cropping: it keeps the crop and opens the tools (#58).
- Seek bar thumbnails no longer show a frame of the video opened before (#61).
- 10-bit video no longer has a slight green cast: its colours are converted with constants for
  its own bit depth instead of the 8-bit ones (#57).
- VC-1 videos no longer play all green on NVIDIA: the NVIDIA VA-API driver returns blank
  surfaces for VC-1, so those streams decode on the GPU through NVDEC instead (#56). The
  FFmpeg build now needs the nv-codec-headers, which `scripts/build-ffmpeg.sh` fetches.

## [0.6.3] - 2026-12-12

### Fixed

- Hyprland no longer says Ommata is "not responding" while the Open dialog is up: the dialog
  runs on its own thread instead of blocking the window (#46).

## [0.6.2] - 2026-12-12

Tagged by mistake and never published; the same code as 0.6.3.

## [0.6.1] - 2026-12-12

### Added

- `ommata-embed`, the player as an egui widget for other apps: a themeable control bar
  (colours, font, rounding, which controls show) over the video, on the GPU or the CPU.
  See the README.
- Slideshow: `F5` or the play button in the top bar runs a slideshow over the folder's
  photos and videos, sequential by date modified or random without repeats. A photo stays up
  for a time you set, a video plays to its end, and `Esc` stops it. Settings has a Slideshow
  tab for the order, the time and hiding the top bar and the progress bar.
- Annotations on photos: pencil, highlighter, line and arrow, shape and two erasers (whole
  mark, or part of it), with colour, width, opacity, line style (solid, dashed, dotted),
  arrow, open arrow and dot ends, and shape fill. Marks follow zoom, turns, flips and
  crops, undo and redo with `Ctrl+Z` and `Ctrl+Shift+Z`, and are burned into the photo on
  save.

### Changed

- Releases carry `SHA256SUMS` and a minisign signature of it. The updater checks both
  before it replaces the AppImage, and refuses a damaged, changed or unsigned download.
  `README.md` shows how to check a download by hand.
- The pencil (Edit) button is in the top bar for every file. It opens a bar with the tools
  of that kind: rotate, flip, crop and annotate for a photo, rotate and trim for a video,
  trim for audio. Video and audio no longer show rotate and trim in the top bar.

## [0.6.0] - 2026-12-11

### Added

- Subtitles: `Alt+S` steps through a video's subtitle tracks (Blu-ray PGS, DVD, SubRip, ASS,
  WebVTT, mov_text) and SubRip, ASS or WebVTT files named after it, then off. The choice
  carries to the next video in the same language. On a widescreen film, with its bars
  around the picture or baked into the frame, a line that fits in the black bar moves there,
  off the picture. The subtitles button in the player bar picks a track. Settings › Video
  sets the size of all subtitles and, for text subtitles, any installed font, the colour,
  the outline's colour and width and a dark box behind them, with a live preview.
- HDR video (HDR10, HLG, and the HDR10 base of Dolby Vision) is tone-mapped to the screen,
  in full colour instead of washed out and grey.

### Changed

- Ommata draws with Vulkan instead of OpenGL, so it needs a Vulkan driver (`vulkan-radeon`,
  `vulkan-intel` or NVIDIA's own). Video still decodes on the GPU and goes straight to the
  screen without passing through the CPU.
- Double-clicking a photo or video fits it to the window again instead of going fullscreen.
- Under the hood, Ommata is now a Cargo workspace of reusable crates (`ommata-core`, `ommata-player`,
  `ommata-render`, `ommata-ui`), `app.rs` and the video and GPU code are split into modules, and
  every push is checked by CI (formatting, clippy and tests). See ARCHITECTURE.md. Nothing changes
  for users.
- A photo's rotate, flip and crop buttons moved under one Edit button (a pencil) in the top
  bar, which opens a bar of the photo's tools. The keys are unchanged.
- Trim handles are bars square on the side facing the kept part and rounded on the outside,
  with a grip line down the middle. They keep their size while dragged.
- Around a video, the background fades to black along with the bars.
- The waveform of a long video is complete several times sooner, and appears at once the
  next time the video is opened. It shows only once complete, sweeping in from the left,
  so it never changes shape while loading. A film with a lossless soundtrack is drawn from its quicker lossy track
  of the same mix. On a network share, a long video gets the rough waveform only, rather
  than reading the whole file over the connection.

### Fixed

- Trimming an AV1 video in MKV or WebM now starts on the exact frame chosen, not on the
  keyframe before it: the frames up to the next keyframe are re-encoded with SVT-AV1 and the
  rest is copied as is. Building from source now needs `svt-av1`.
- A trim whose end falls exactly on a frame keeps that frame; a rounding error could drop it.
- Videos on network shares (SMB, SFTP, NFS) can be renamed, trimmed over the original and
  deleted: Ommata closes the file first, as a share refuses while it is open.
- A file that can't go to the trash (network shares have none) can be deleted permanently,
  after asking. Saving over a file there asks first too, saying that the original (or the
  part trimmed off) can't be recovered.
- Videos on network shares play smoothly on a slow connection: they are read well ahead, and
  when the connection can't keep up, playback pauses to buffer (showing how far) instead of
  stuttering. It buffers at least 6 seconds, longer each time it runs dry again.
- Subtitles already showing after a seek in a long film appear at once; finding them read
  the film from the start.

## [0.5.5] - 2026-11-09

### Added

- HEIC and HEIF photos open, iPhone photos included, turned upright. Edits to them can't be
  saved yet.

## [0.5.4] - 2026-11-07

### Added

- Audio files play: MP3, AAC, M4A, FLAC, WAV, Ogg Vorbis, Opus, WMA, AIFF, ALAC, APE,
  WavPack, TTA, TAK, Musepack, AC-3, E-AC-3, DTS, TrueHD, AMR, DSD (`.dsf`, `.dff`), RealAudio
  and more, with the seek bar, waveform and media keys. The screen stays empty for now;
  album art is not shown.
- Trim audio files too, in their own format, keeping tags and album art. The cut lands on
  the audio packet at the in point: within a few milliseconds for most formats, about a
  second for TTA. APE, Musepack, TAK, Shorten, DSD, QOA and AAC or Opus in CAF can't be
  trimmed.
- Previous and next arrows on the left and right edges, halfway down; each shows on a dark
  backing while the pointer is over it.
- Typing while no field has the cursor opens the tag bar with the text in its field.
- Settings › Tags lists the tags on the files in the current folder, under the tag list.
- `Ctrl+C` copies a file's tags, `Ctrl+V` adds them to another file's, and `Ctrl+Shift+V`
  puts them in place of its own.
- The reject button sits between the stars and the colour labels in the tag bar.
- While typing in the tag bar, keys with `Ctrl` or `Alt` still work (quick tags, ratings,
  labels); copy, paste, select all and undo stay with the field.
- Skipping quickly through a folder loads only the file it stops on.
- Rotate videos with the rotate buttons or `Alt+R` / `Alt+Shift+R`. MP4, MOV, MKV and WebM
  save the turn in the file's rotation tag without re-encoding, along with any trim; other
  formats can't save it.

### Changed

- Trashing a file moves on in the direction of the last step through the folder: back
  after going back, forward otherwise.
- Switching files no longer flashes a blank screen: the first frame of the videos either
  side is decoded ahead, and until the new file has a picture the last one stays up.
- Tags put on files no longer join the tag list by themselves; the tag list holds only the
  tags added to it in Settings.
- No default key types a character on its own, so typing goes to the tag bar: quick tags
  are `Alt+1` – `9`, and letters and punctuation take `Alt` (`Alt+R` rotate, `Alt+C` crop,
  `Alt+J`/`Alt+L` seek, `Alt+T`/`Alt+I`/`Alt+O` trim,
  `Alt+0` fit). Help is `F1`. Fullscreen is `Ctrl+F` (or `F11`) and the filter
  `Ctrl+Shift+F`. `Backspace` rejects, `Ctrl+X` clears the rating, and `Ctrl+0` sets the
  new purple label key. Keys changed in Settings stay as they are.
- Tooltips show the key set in Settings rather than the default.
- Revert, Save copy and Save appear beside the top bar instead of in it, so the bar no
  longer moves when a file gets edits (in it only when the window is too narrow).
- Help › Keys is a search: type to find a key or an action by fuzzy match. Every key has a
  row of its own (each star rating and colour label separately), with its group beside it;
  colour labels show as coloured dots.

### Fixed

- Audio whose length the file doesn't give (raw MLP, TrueHD, Shorten) or only estimates
  (ADTS `.aac`) gets its exact length, counted in the background; the seek bar works.
- Seeking back in audio that has no index (Shorten, some RealAudio) works.
- The Keybinds page scrolls in a small window instead of running off it.
- Keys stopped working after clicking a button (such as the edge arrows), until a click
  on the picture.
- While trimming, the part of the seek bar before the in point no longer shows as played.
- The playhead shows the time of the frame on screen, so it no longer runs past a trim's out
  point and jumps back, or steps back after setting the in point.
- The Keybinds page keeps a compact size, twice the height of its category tabs; a long
  category (Tags) scrolls within it.
- Settings, Help and the other pages open just under the top and tag bars, so their top
  stays put when switching tabs.
- Clicking or dragging on the parts of the seek bar a trim cuts off does nothing, and a
  seek dragged past the in or out point stops at it.
- Videos that carry a rotation tag (phone videos recorded on their side) show the right way
  up, as do their seek-bar thumbnails.
- The play button and time line up with the middle of the waveform in the seek bar.

## [0.5.3] - 2026-11-07

### Added

- Zoom on videos: scroll or pinch at the pointer, drag to pan, and the zoom keys, as on
  photos. A paused frame is decoded again at the zoomed size, so zooming in shows detail.

### Changed

- The update button is gone from the top bar; the update card and Help › Version offer
  the update instead.

### Fixed

- Trimming an MPEG-TS video (`.ts`, `.mts`, `.m2ts`) no longer fails with "End of file"
  when the trim starts in the last seconds of the clip.

## [0.5.2] - 2026-11-07

### Added

- **Tag list** in Settings: add a tag to the list without putting it on a file, and click
  one to forget it.
- Quick tag fields suggest tags from the tag list while typing.
- Settings says whether Ommata is the default app, with a check mark when it is;
  otherwise the button reads **Set Ommata as default**.

### Changed

- Settings has a tab per category: General, Tags, Video and Keybinds.
- Keys are changed in Settings › Keybinds, one category at a time from tabs on the left.
- Save, Save a copy, Undo all edits and Quit keep their keys (`Ctrl+S`, `Ctrl+Shift+S`,
  `Ctrl+Z`, `Ctrl+Q`); a changed key for them in `settings.conf` is ignored.
- Help shows a short overview of the keys for what is open (no video keys for a photo),
  with the quick tags by name and the keys that work only in a mode (`Esc`, `Enter`,
  `1`–`5` while cropping).
- Quick tags are numbered down the left column, then down the right.
- The trash button is last in the top bar, set apart from Help.

### Fixed

- Scrolling or pinching over a menu, bar or dialog no longer zooms the picture under it.
- Settings and Keybinds no longer open in a short window that never grows.
- Quick tag fields in the left column are as wide as those on the right.

## [0.5.1] - 2026-11-05

### Added

- **Open all photos and videos with Ommata** in Settings makes Ommata the default app for
  every photo, RAW and video type it opens. A copy no app menu knows yet (an AppImage
  nobody integrated) first gets its own menu entry.
- Keyboard shortcuts can be changed: press `?` and click a key under **Keybinds** to give
  it a new one, right-click to remove it, or **+** to add another. Changed keys are kept in
  `settings.conf`; **Restore default keys** undoes them all.
- Media keys: play, pause, next, previous and seeking reach Ommata over MPRIS, so the
  keyboard's media keys, `playerctl` and a bar's player controls work while a video is
  open.
- A tag list: every tag you use, in any folder, is remembered in
  `~/.config/ommata/tags`. Typing a tag in the tag bar suggests the closest ones (fuzzy:
  `sa` finds `People/Sam`); `↑` `↓` pick, `Tab` fills in, `Enter` adds. In **Edit tags**,
  typing narrows the tags to the matching ones, and **All tags** lists the ones from other
  folders (right-click forgets one).
- When an update is out, a card in the corner says so as soon as Ommata opens, with the
  **Update** button and **Later**.

### Changed

- Quick tags are on `1` to `9` instead of `Alt+1` to `Alt+9`. Actual size moved from `1`
  to `Z`; `0` still fits the image to the window.
- Ommata checks for an update each time it opens instead of once a day, and remembers the
  newest version it found, so a known update shows at once, even offline.
- The desktop entry also claims Matroska (`video/matroska`), M4V and the other RAW types
  Ommata opens (Nikon NRW, Sony SR2 and SRF, Epson, Phase One, Kodak, Minolta).

### Fixed

- A message such as "Tagged Shot/Establishing" is sized to its text: it no longer wraps
  into the width of the shorter message before it.
- Settings and the Keybinds list scroll in a short window instead of running off the
  screen.

## [0.5.0] - 2026-11-05

### Changed

- The tag button (`Ctrl+K`) shows and hides a small bar under the top bar instead of
  opening a window: rating, colour label, a reject button and a field that adds a tag on
  Enter. Removing tags is in **Edit tags** on that bar. `Esc` or `Ctrl+K` closes it.
- A rejected file shows a red reject icon in the top bar instead of the word Rejected.
- Tags are bubbles. In the top bar, clicking one opens **Edit tags**; in Edit tags, the
  file's tags are filled and turn red under the pointer (a click removes the tag), and the
  folder's other tags are outlined (a click adds it).

### Fixed

- The top bar no longer jumps for a frame when a tag, rating or label changes its width.
- A build after `scripts/build-ffmpeg.sh` rebuilt FFmpeg no longer fails to link dav1d.

## [0.4.0] - 2026-11-05

### Changed

- Renamed from omalens to Ommata: the command, package, menu entry, icon, config folder
  (`~/.config/ommata`) and GitHub repository (`mmzim05/Ommata`; old links redirect).
  Settings saved under `~/.config/omalens` are still read, and sidecars omalens wrote
  still count as its own. AppImages from 0.3.1 and earlier don't find the renamed
  release, so download this version by hand once.
- Builds use pinned FFmpeg 9.0.2 and dav1d 1.5.4 release tarballs, checked by SHA-256;
  `FFMPEG_SOURCE` and `DAV1D_SOURCE` build offline from unpacked sources, and
  `scripts/install.sh` installs into `DESTDIR`, for distribution packages.
- Installed as a system package, the Version page says so and leaves updates to the
  system.

## [0.3.1] - 2026-11-05

### Fixed

- AV1 film grain is drawn by omalens's own shader, matching dav1d bit for bit, so
  videos with grain decode on the GPU with every driver. 0.3.0 sent them to the CPU on
  NVIDIA, whose VA-API driver turns grained frames black.

## [0.3.0] - 2026-11-05

### Added

- Tags, star ratings, reject and colour labels for photos and videos, stored in XMP
  sidecars (`name.ext.xmp`, or Lightroom's `name.xmp` when present) that digiKam,
  darktable, Lightroom and exiftool read too. Other apps' data in a sidecar is kept as
  it was. Sidecars follow their file when it is renamed, saved as DNG or trashed.
- Quick tags on `Alt+1` to `Alt+9` (set in Settings), ratings on `Ctrl+0` to `Ctrl+5`,
  reject on `X`, labels on `Ctrl+6` to `Ctrl+9`.
- A tag panel (`Ctrl+K`, or the tag button) and a filter (`Ctrl+F`) that limits browsing
  to files with chosen tags, a minimum rating, a label, or only rejected files.
- Keyboard focus is visible on stars, colour swatches and icon buttons.

### Fixed

- AV1 videos with film grain flickered to black on NVIDIA GPUs, whose VA-API driver
  can't apply the grain. They now decode on the CPU there, grain included.
- Waveform bars on the seek bar are all the same width on scaled displays.

## [0.2.0] - 2026-11-05

### Added

- In-app updates for the AppImage: omalens checks for a new release once a day and
  installs it with one click. Releases also carry `.zsync` update data for Gear Lever and
  AppImageUpdate.
- Help (`?`) with Keybinds, Version (updates) and Report an issue, which opens a GitHub
  bug report with the version and system details filled in.
- Settings in one place for photos and videos, also reachable from the start screen.
- Rename the open file by clicking its name or pressing `F2`.
- Cropped or rotated camera RAW files save as DNG, keeping the full sensor data, instead
  of a JPEG; saving over the original is allowed (it goes to the trash).
- Moving a file to the trash asks first, with an option to stop asking until omalens closes.
- `omalens --version`.

### Changed

- Trimming MP4 and MOV videos is frame-exact in every codec and no longer re-encodes
  anything: saving takes well under half a second instead of several seconds.
- Interface polish: buttons show hover and the pointing hand, the top bar wraps onto two
  rows in a narrow window, dragging a photo stops at its edges, zooming out stops just past
  the window size, the fullscreen button shows its state, and video times show as `m:ss`.
- The red used for trash and discard is readable in every Omarchy theme.

### Fixed

- Large photos (100 MP and up) open several times faster, and photos preloaded in the
  background are no longer limited to 2048 pixels.
- Save progress no longer jumps backwards while trimming.
- Trimming MOV files with 24-bit PCM audio (Blackmagic, Resolve exports) failed.
- The AppImage now carries its icon, so AppImage installers and menus show it.

## [0.1.0] - 2026-11-05

First release.

### Added

- Photos (JPEG, PNG, WebP, TIFF, BMP, GIF) and camera RAW files, with EXIF orientation.
- Video playback with zero-copy VA-API decoding (H.264, HEVC, VP9, AV1) and seek-bar
  thumbnails.
- Lossless, frame-exact video trimming.
- Crop, rotate and flip for photos, saved in place or as a copy.
- Folder browsing with the arrow keys.
- Omarchy theme support.
- Keyboard shortcuts popup (`?`).
- File-manager thumbnailer.
- AppImage release build.

[Unreleased]: https://github.com/mmzim05/Ommata/compare/v0.6.3...HEAD
[0.6.3]: https://github.com/mmzim05/Ommata/releases/tag/v0.6.3
[0.6.2]: https://github.com/mmzim05/Ommata/releases/tag/v0.6.2
[0.6.1]: https://github.com/mmzim05/Ommata/releases/tag/v0.6.1
[0.6.0]: https://github.com/mmzim05/Ommata/releases/tag/v0.6.0
[0.5.5]: https://github.com/mmzim05/Ommata/releases/tag/v0.5.5
[0.5.4]: https://github.com/mmzim05/Ommata/releases/tag/v0.5.4
[0.5.3]: https://github.com/mmzim05/Ommata/releases/tag/v0.5.3
[0.5.2]: https://github.com/mmzim05/Ommata/releases/tag/v0.5.2
[0.5.1]: https://github.com/mmzim05/Ommata/releases/tag/v0.5.1
[0.5.0]: https://github.com/mmzim05/Ommata/releases/tag/v0.5.0
[0.4.0]: https://github.com/mmzim05/Ommata/releases/tag/v0.4.0
[0.3.1]: https://github.com/mmzim05/Ommata/releases/tag/v0.3.1
[0.3.0]: https://github.com/mmzim05/Ommata/releases/tag/v0.3.0
[0.2.0]: https://github.com/mmzim05/Ommata/releases/tag/v0.2.0
[0.1.0]: https://github.com/mmzim05/Ommata/releases/tag/v0.1.0

//! The decoder thread and its helpers.

use super::*;

/// Open `path` for the decoder: a file on a network share through the
/// read-ahead buffer, which the player watches to pause for buffering.
pub(super) fn open_input(
    path: &std::path::Path,
    shared: &Shared,
) -> Result<ff::format::context::Input, ff::Error> {
    if !readahead::is_remote(path) {
        return ff::format::input(path);
    }
    let reader = ReadAhead::open(path)
        .map_err(|error| ff::Error::from(error.raw_os_error().unwrap_or(ff::ffi::EIO)))?;
    let fill = reader.fill();
    let io = ff::format::context::StreamIo::from_read_seek_with_capacity(reader, 1 << 16)?;
    let closing = shared.closing.clone();
    let input = ff::format::input_from_stream_with_interrupt(io, path.to_str(), None, move || {
        closing.load(Relaxed)
    })?;
    *lock(&shared.fill) = Some(fill);
    Ok(input)
}

/// Seek `input` to the keyframe at or before `time`. A failed seek leaves the
/// demuxer where it was, which only delays the frame the caller waits for.
/// Returns whether the seek happened.
pub(super) fn seek_to(
    input: &mut ff::format::context::Input,
    time: f64,
    start_offset: f64,
) -> bool {
    let target = ((time + start_offset) * f64::from(ff::ffi::AV_TIME_BASE)) as i64;
    input
        .seek(target, ..target)
        .inspect_err(|error| eprintln!("ommata: seek to {time:.3}: {error}"))
        .is_ok()
}

/// Active-drag frames are cached at most DRAG_MAX_WIDTH wide.
pub(super) fn drag_size(width: u32, height: u32) -> (u32, u32) {
    if width <= DRAG_MAX_WIDTH {
        return (width, height);
    }
    let scaled = f64::from(height) * f64::from(DRAG_MAX_WIDTH) / f64::from(width);
    (DRAG_MAX_WIDTH, ((scaled as u32) & !1).max(2))
}

/// What a stream decodes on. Outlives the decoder it opened.
pub(crate) enum Hardware {
    Vaapi(VaDevice, ff::Codec),
    /// Where VA-API can't decode right, NVDEC does, and the frames are copied
    /// out of it.
    Nvdec(NvdecDevice, ff::Codec),
    Cpu,
}

impl Hardware {
    /// The device for a video stream: the GPU where `use_gpu` and the driver
    /// allow it.
    pub(crate) fn for_stream(
        parameters: &ff::codec::Parameters,
        codec: ff::codec::Id,
        use_gpu: bool,
    ) -> Self {
        if !use_gpu {
            return Self::Cpu;
        }
        let vaapi = vaapi::decoder(codec)
            .and_then(|decoder| Some((VaDevice::open()?, decoder)))
            .filter(|(device, _)| device.decodes(parameters));
        if let Some((device, decoder)) = vaapi {
            return Self::Vaapi(device, decoder);
        }
        nvdec::wanted(codec)
            .then(|| nvdec::decoder(codec))
            .flatten()
            .and_then(|decoder| Some(Self::Nvdec(NvdecDevice::open()?, decoder)))
            .unwrap_or(Self::Cpu)
    }

    /// The display VA-API surfaces are exported from.
    fn va_display(&self) -> Option<VaDisplay> {
        match self {
            Self::Vaapi(device, _) => Some(device.display()),
            _ => None,
        }
    }

    /// Open the decoder set up in `codec` on this device. VA-API allocates
    /// `surfaces` beyond what the decoder itself needs.
    pub(crate) fn open(
        &self,
        mut codec: ff::codec::Context,
        surfaces: i32,
    ) -> Result<ff::decoder::Video, ff::Error> {
        match self {
            Self::Vaapi(device, decoder) => {
                // The GPU decodes; extra CPU frame threads would only add latency.
                device.attach(&mut codec, surfaces);
                codec.decoder().open_as(*decoder)?.video()
            }
            Self::Nvdec(device, decoder) => {
                device.attach(&mut codec);
                codec.decoder().open_as(*decoder)?.video()
            }
            Self::Cpu => {
                codec.set_threading(ff::codec::threading::Config {
                    kind: ff::codec::threading::Type::Frame,
                    count: 0,
                });
                codec.decoder().video()
            }
        }
    }
}

/// Decode thread: plays from the seek the UI last sent, or fills the drag
/// cache while a drag is active. With `use_gpu`, supported codecs decode on
/// the GPU and frames are handed over as VA-API surfaces.
pub(super) fn decode(
    path: &std::path::Path,
    shared: &Arc<Shared>,
    waker: &Waker,
    use_gpu: bool,
) -> Result<(), ff::Error> {
    let mut input = open_input(path, shared)?;
    let start_offset = start_time(&input);
    let duration = input.duration().max(0) as f64 / f64::from(ff::ffi::AV_TIME_BASE);
    let size = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let byte_rate = if duration > 0.0 {
        size as f64 / duration
    } else {
        0.0
    };

    let Some(video_index) = video_stream(&input).map(|stream| stream.index()) else {
        return decode_audio(path, input, start_offset, duration, shared, waker);
    };
    let video_stream = input.stream(video_index).ok_or(ff::Error::StreamNotFound)?;
    let video_time_base = f64::from(video_stream.time_base());
    let stream_fps = f64::from(video_stream.avg_frame_rate());
    let fps = if stream_fps.is_finite() && stream_fps > 0.0 {
        stream_fps
    } else {
        30.0
    };
    let frame = 1.0 / fps;
    let turns = display_turns(&video_stream);
    let video_codec = ff::codec::Context::from_parameters(video_stream.parameters())?;
    let video_codec_id = video_codec.id();
    let hardware = Hardware::for_stream(&video_stream.parameters(), video_codec_id, use_gpu);
    let va_display = hardware.va_display();
    let mut video_decoder = hardware.open(video_codec, EXTRA_SURFACES)?;

    let mut audio = AudioTrack::open(&input);
    let audio_index = audio.as_ref().map_or(usize::MAX, |track| track.index);

    let info = Arc::new(Info {
        duration,
        size: [
            video_decoder.width() as usize,
            video_decoder.height() as usize,
        ],
        fps,
        turns,
        audio_rate: audio.as_ref().and_then(AudioTrack::rate),
        byte_rate,
    });
    let video_size = [info.size[0] as f32, info.size[1] as f32];
    shared
        .subtitles
        .set_tracks(crate::subtitle::tracks(&input, path), video_size);
    shared.set_info(Ok(info));
    waker.wake();
    let mut subtitle_decoder: Option<StreamDecoder> = None;

    // The main decoder's frame threads need a dozen packets before the first
    // frame comes out (~0.3 s on 4K). Show frame one from a slice-threaded
    // decoder first, then rewind.
    // dav1d's own threading already delivers frame one quickly.
    let first = (video_codec_id != ff::codec::Id::AV1)
        .then(|| {
            first_frame(
                &mut input,
                video_index,
                video_time_base,
                start_offset,
                shared.target.load(Relaxed),
            )
        })
        .flatten();
    if let Some((pts, image)) = first {
        push_frame(
            shared,
            VideoFrame {
                serial: 0,
                pts,
                picture: Picture::Cpu(Arc::new(image)),
                still: true,
            },
        );
        waker.wake();
    }
    seek_to(&mut input, 0.0, start_offset);

    lock(&shared.cache).frame = frame;
    let mut scaler = Scaler::new().ok_or(ff::Error::Bug)?;
    let mut video_frame = ff::frame::Video::empty();
    let mut downloaded = ff::frame::Video::empty();
    let mut rgba = ff::frame::Video::empty();
    let mut serial = 0;
    let mut skip_until = f64::NEG_INFINITY;
    // Newest frame out of the decoder, and whether it has been told the file
    // ended: lets a forward scrub keep decoding instead of seeking back.
    let mut last_decoded = f64::NEG_INFINITY;
    let mut eof_sent = false;
    // Active drag: current target, and whether a frame has come out since the
    // last seek (a new seek before that would starve the screen on slow 4K).
    let mut drag: Option<f64> = None;
    let mut produced = true;
    // Target of the last drag seek: anything up to CONTINUE_WITHIN past it is
    // reached by decoding on (seeking again would land on the same keyframe).
    let mut run_target = f64::NEG_INFINITY;
    // Backward prefetch only looks below this, so each pass moves further back
    // and prefetch finishes even if some frame never appears.
    let mut floor = f64::NAN;
    // Pointer direction: prefetch only when moving left or resting, so a
    // forward drag never loses its decode position.
    let mut last_target = f64::NAN;
    let mut backward = false;
    let mut moved_at = Instant::now();
    let mut last_catchup: Option<Instant> = None;

    loop {
        // Commands and backpressure.
        {
            let mut state = lock(&shared.state);
            loop {
                if state.quit {
                    return Ok(());
                }
                if let Some(seek) = state.seek.take() {
                    serial = state.serial;
                    drop(state);
                    drag = None;
                    set_skip_nonref(&mut video_decoder, false);
                    // A short step forward (dragging right) continues from the
                    // current position; anything else seeks to the keyframe.
                    let ahead = seek.time - last_decoded;
                    let continue_forward = seek.exact && !eof_sent && (0.0..3.0).contains(&ahead);
                    if !continue_forward {
                        seek_to(&mut input, seek.time, start_offset);
                        video_decoder.flush();
                        if let Some(track) = &mut audio {
                            track.flush(seek.time);
                        }
                        last_decoded = f64::NEG_INFINITY;
                        eof_sent = false;
                    }
                    skip_until = if seek.exact {
                        seek.time
                    } else {
                        f64::NEG_INFINITY
                    };
                    state = lock(&shared.state);
                    continue;
                }
                let pointer = *lock(&shared.drag);
                if pointer.active {
                    if lock(&shared.cache).pending >= MAX_PENDING {
                        // Wait for the UI to convert surfaces it holds.
                        waker.wake();
                        state = shared
                            .wake
                            .wait_timeout(state, Duration::from_millis(10))
                            .unwrap_or_else(PoisonError::into_inner)
                            .0;
                        continue;
                    }
                    let target = pointer.target;
                    if target.to_bits() != last_target.to_bits() {
                        backward = target < last_target;
                        last_target = target;
                        moved_at = Instant::now();
                        floor = target;
                    }
                    let resting = moved_at.elapsed() > Duration::from_millis(250);
                    // A frame the current run should have produced but didn't:
                    // doesn't exist (or was a skipped catch-up frame of a run
                    // aimed elsewhere, which a fresh seek fixes).
                    let passed = |time: f64| {
                        last_decoded.is_finite()
                            && time < last_decoded
                            && (time - run_target).abs() < frame
                    };
                    // Jobs by priority: the frame under the pointer, the
                    // lookahead right of it, then (moving left or resting)
                    // backward prefetch below `floor`, so passes finish.
                    let job = {
                        let cache = lock(&shared.cache);
                        let first_gap = |from: f64, to: f64| {
                            let mut time = from;
                            while time <= to {
                                if !cache.has(time) && !passed(time) {
                                    return Some(time);
                                }
                                time += frame;
                            }
                            None
                        };
                        let end = (duration - frame).max(0.0);
                        if !cache.has(target) && !passed(target) {
                            Some(target)
                        } else if let Some(gap) =
                            first_gap(target + frame, (target + LOOKAHEAD).min(end))
                        {
                            Some(gap)
                        } else if backward || resting {
                            // No further back than the cache can hold next to
                            // the lookahead, or prefetch would evict itself.
                            let fits = (CACHE_BYTES / cache.frame_bytes()) as f64 * frame;
                            let back = PREFETCH_BACK.min(fits * 0.6 - LOOKAHEAD).max(0.0);
                            let low = (target - back).max(0.0);
                            let mut time = floor - frame;
                            while time > low && cache.has(time) {
                                time -= frame;
                            }
                            (time > low).then_some(time)
                        } else {
                            None
                        }
                    };
                    let Some(goal) = job else {
                        drag = Some(target);
                        // Nothing to do until the pointer moves (or rests long
                        // enough to start prefetching).
                        state = shared
                            .wake
                            .wait_timeout(state, Duration::from_millis(100))
                            .unwrap_or_else(PoisonError::into_inner)
                            .0;
                        continue;
                    };
                    if goal < target - frame {
                        floor = goal;
                    }
                    drag = Some(goal);
                    let ahead = goal - last_decoded;
                    let can_continue = !eof_sent
                        && last_decoded.is_finite()
                        && ahead >= -frame
                        && (ahead < CONTINUE_WITHIN || goal <= run_target + CONTINUE_WITHIN);
                    // Seek only once the last seek has produced a frame: on slow
                    // 4K, seeking on every pointer move would show nothing.
                    if !can_continue && produced {
                        drop(state);
                        seek_to(&mut input, goal, start_offset);
                        video_decoder.flush();
                        last_decoded = f64::NEG_INFINITY;
                        eof_sent = false;
                        produced = false;
                        run_target = goal;
                        state = lock(&shared.state);
                        state.eof = false;
                    }
                    break;
                }
                // Audio only holds the decoder back once a video frame is
                // queued: while paused nothing drains audio, and the frame a
                // seek is waiting for may sit behind it in the file.
                let audio_secs = shared.audio.queued_secs();
                let use_audio = audio.is_some();
                let audio_low = use_audio && audio_secs < 0.2;
                let frame_bytes = state
                    .frames
                    .front()
                    .map_or(0, |queued| queued.picture.bytes());
                let surfaces_used = state.frames.len() >= MAX_GPU_QUEUE
                    && state
                        .frames
                        .back()
                        .is_some_and(|queued| matches!(queued.picture, Picture::Gpu(_)));
                let video_full = surfaces_used
                    || (state.frames.len() >= MAX_FRAMES
                        && !(audio_low && state.frames.len() * frame_bytes < MAX_QUEUE_BYTES));
                let full = video_full
                    || (use_audio && !state.frames.is_empty() && audio_secs > MAX_AUDIO_SECS);
                if !full && !state.eof {
                    break;
                }
                // Audio drains without notifying, so wake periodically while it does.
                let timeout = if state.eof {
                    Duration::from_secs(3600)
                } else {
                    Duration::from_millis(50)
                };
                state = shared
                    .wake
                    .wait_timeout(state, timeout)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }

        // A packet the decoder rejects (corrupt data) loses only its own
        // frame or samples, so send errors are not fatal.
        let packet = input
            .packets()
            .next()
            .map(|(stream, packet)| (stream.index(), packet));
        match &packet {
            Some((index, packet)) if *index == video_index => {
                if let Some(goal) = drag {
                    let pts = packet.pts().or(packet.dts()).map_or(f64::INFINITY, |pts| {
                        pts as f64 * video_time_base - start_offset
                    });
                    set_skip_nonref(&mut video_decoder, pts < goal - NONREF_BEFORE);
                }
                let _ = video_decoder.send_packet(packet);
            }
            Some((index, _)) if *index == audio_index && drag.is_some() => continue,
            Some((index, packet)) if *index == audio_index => {
                if let Some(track) = &mut audio {
                    let _ = track.decoder.send_packet(packet);
                }
            }
            Some((index, packet)) => {
                // The chosen subtitle track, decoded as it is read past.
                let wanted = shared.subtitles.stream();
                if wanted != subtitle_decoder.as_ref().map(|decoder| decoder.index) {
                    subtitle_decoder = wanted.and_then(|wanted| {
                        StreamDecoder::open(&input, wanted, start_offset, video_size)
                            .inspect_err(|error| eprintln!("ommata: subtitles: {error}"))
                            .ok()
                    });
                }
                if let Some(decoder) = subtitle_decoder
                    .as_mut()
                    .filter(|decoder| decoder.index == *index)
                {
                    decoder.decode(packet, &shared.subtitles);
                }
                continue;
            }
            None => {
                eof_sent = true;
                let _ = video_decoder.send_eof();
                if let Some(track) = &mut audio {
                    let _ = track.decoder.send_eof();
                }
            }
        }

        while video_decoder.receive_frame(&mut video_frame).is_ok() {
            let Some(timestamp) = video_frame.timestamp().or(video_frame.pts()) else {
                continue;
            };
            let pts = timestamp as f64 * video_time_base - start_offset;
            last_decoded = last_decoded.max(pts);
            if nvdec::is_hardware(&video_frame) {
                if !hwaccel::download(&video_frame, &mut downloaded) {
                    continue;
                }
                std::mem::swap(&mut video_frame, &mut downloaded);
            }
            let target = shared.target.load(Relaxed);
            let (width, height) = scaled_size(video_frame.width(), video_frame.height(), target);
            // Surfaces go to the UI as they are, unless the GPU path failed:
            // then they are copied into system memory and scaled on the CPU.
            let surface_display = va_display
                .filter(|_| vaapi::is_hardware(&video_frame) && !shared.cpu_only.load(Relaxed));
            if surface_display.is_none() && vaapi::is_hardware(&video_frame) {
                // The decoder exports film grain instead of applying it;
                // add it to the copy in system memory.
                let grain = Grain::of(&video_frame);
                if !hwaccel::download(&video_frame, &mut downloaded) {
                    continue;
                }
                std::mem::swap(&mut video_frame, &mut downloaded);
                if let Some(grain) = grain {
                    grain.apply_to(&mut video_frame);
                }
            }
            let mut take_surface = |width: u32, height: u32| {
                let decoded = std::mem::replace(&mut video_frame, ff::frame::Video::empty());
                surface_display.and_then(|display| VaFrame::new(decoded, display, width, height))
            };
            if let Some(goal) = drag {
                // Active drag: frames go to the cache. Far behind the goal,
                // only a few, so catching up isn't slowed by conversion.
                produced = true;
                if pts < goal - CATCHUP_WINDOW {
                    if last_catchup.is_some_and(|at| at.elapsed() < CATCHUP_EVERY) {
                        continue;
                    }
                    last_catchup = Some(Instant::now());
                }
                let (cache_width, cache_height) = drag_size(width, height);
                let entry = if surface_display.is_some() {
                    take_surface(cache_width, cache_height).map(Cached::Pending)
                } else if scaler.run(&video_frame, &mut rgba, cache_width, cache_height) {
                    Some(Cached::Cpu(Arc::new(to_bitmap(&rgba))))
                } else {
                    None
                };
                if let Some(entry) = entry {
                    lock(&shared.cache).insert(pts, entry, goal);
                    waker.wake();
                }
                continue;
            }
            if pts < skip_until - 0.5 * frame {
                continue;
            }
            let picture = if surface_display.is_some() {
                take_surface(width, height).map(Picture::Gpu)
            } else if scaler.run(&video_frame, &mut rgba, width, height) {
                Some(Picture::Cpu(Arc::new(to_bitmap(&rgba))))
            } else {
                None
            };
            if let Some(picture) = picture {
                push_frame(
                    shared,
                    VideoFrame {
                        serial,
                        pts,
                        still: false,
                        picture,
                    },
                );
            }
        }

        if let Some(track) = &mut audio {
            track.drain(shared, serial, skip_until, start_offset);
        }

        if packet.is_none() {
            shared.mark_eof();
            waker.wake();
        }
    }
}

/// Frame one of the video at `path`, scaled to fit `width`×`height` physical
/// pixels: shown while the player for it starts. `None` for audio alone or a
/// file that doesn't decode.
pub fn poster(path: &std::path::Path, width: u32, height: u32) -> Option<Bitmap> {
    let mut input = ff::format::input(path).ok()?;
    let start_offset = start_time(&input);
    let stream = video_stream(&input)?;
    let (index, time_base) = (stream.index(), f64::from(stream.time_base()));
    let turns = display_turns(&stream);
    let target = (u64::from(width) << 32) | u64::from(height);
    first_frame(&mut input, index, time_base, start_offset, target)
        .map(|(_, image)| turn_image(image, turns))
}

pub(super) fn first_frame(
    input: &mut ff::format::context::Input,
    video_index: usize,
    video_time_base: f64,
    start_offset: f64,
    target: u64,
) -> Option<(f64, Bitmap)> {
    let parameters = input.stream(video_index)?.parameters();
    let mut codec = ff::codec::Context::from_parameters(parameters).ok()?;
    codec.set_threading(ff::codec::threading::Config {
        kind: ff::codec::threading::Type::Slice,
        count: 0,
    });
    let mut decoder = codec.decoder().video().ok()?;
    let mut frame = ff::frame::Video::empty();
    // A packet the decoder rejects just delays frame one to the next.
    for (stream, packet) in input.packets() {
        if stream.index() != video_index {
            continue;
        }
        let _ = decoder.send_packet(&packet);
        if decoder.receive_frame(&mut frame).is_ok() {
            break;
        }
    }
    if frame.width() == 0 {
        let _ = decoder.send_eof();
        decoder.receive_frame(&mut frame).ok()?;
    }
    let pts = frame.timestamp().or(frame.pts())? as f64 * video_time_base - start_offset;
    let (width, height) = scaled_size(frame.width(), frame.height(), target);
    let mut rgba = ff::frame::Video::empty();
    Scaler::new()?
        .run(&frame, &mut rgba, width, height)
        .then(|| (pts, to_bitmap(&rgba)))
}

/// Skip decoding non-reference frames (or stop skipping). Frame threads pick
/// the setting up per packet.
pub(super) fn set_skip_nonref(decoder: &mut ff::decoder::Video, skip: bool) {
    let discard = if skip {
        ff::ffi::AVDiscard::AVDISCARD_NONREF
    } else {
        ff::ffi::AVDiscard::AVDISCARD_DEFAULT
    };
    // SAFETY: plain field write on an open decoder, read at packet submission.
    unsafe { (*decoder.as_mut_ptr()).skip_frame = discard };
}

/// Fit `width`×`height` inside the packed on-screen target, never upscaling.
/// Sizes snap to 64 px steps so resizing the window doesn't rebuild the scaler
/// every frame.
pub(super) fn scaled_size(width: u32, height: u32, target: u64) -> (u32, u32) {
    let (target_width, target_height) = ((target >> 32) as u32, target as u32);
    if target_width == 0 || target_height == 0 {
        return (width, height);
    }
    let target_width = f64::from(target_width.div_ceil(64) * 64);
    let target_height = f64::from(target_height.div_ceil(64) * 64);
    let scale = (target_width / f64::from(width))
        .min(target_height / f64::from(height))
        .min(1.0);
    let even = |size: f64| ((size.round() as u32) & !1).max(2);
    (
        even(f64::from(width) * scale),
        even(f64::from(height) * scale),
    )
}

pub(super) fn push_frame(shared: &Shared, frame: VideoFrame) {
    let mut state = lock(&shared.state);
    if frame.serial == state.serial && state.seek.is_none() {
        state.frames.push_back(frame);
    }
}

//! Audio decoding and output.

use super::*;

pub(super) struct Chunk {
    pub(super) serial: u64,
    pub(super) pts: f64,
    pub(super) data: Vec<f32>,
    /// Samples already played.
    pub(super) offset: usize,
}

/// State shared with the audio callback. Samples are interleaved stereo.
#[derive(Default)]
pub(super) struct Audio {
    pub(super) chunks: Mutex<VecDeque<Chunk>>,
    pub(super) queued: AtomicU64,
    pub(super) serial: AtomicU64,
    pub(super) pos: AtomicU64,
    pub(super) paused: AtomicBool,
    pub(super) volume: AtomicU32,
    pub(super) rate: AtomicU32,
}

impl Audio {
    pub(super) fn pos(&self) -> f64 {
        f64::from_bits(self.pos.load(Relaxed))
    }

    pub(super) fn queued_secs(&self) -> f64 {
        let rate = self.rate.load(Relaxed).max(1) as f64;
        self.queued.load(Relaxed) as f64 / 2.0 / rate
    }

    pub(super) fn clear(&self) {
        lock(&self.chunks).clear();
        self.queued.store(0, Relaxed);
    }

    pub(super) fn fill(&self, out: &mut [f32]) {
        if self.paused.load(Relaxed) {
            out.fill(0.0);
            return;
        }
        let volume = f32::from_bits(self.volume.load(Relaxed));
        let serial = self.serial.load(Relaxed);
        let rate = self.rate.load(Relaxed).max(1) as f64;
        let mut chunks = lock(&self.chunks);
        let mut written = 0;
        while written < out.len() {
            let Some(chunk) = chunks.front_mut() else {
                break;
            };
            let left = chunk.data.len() - chunk.offset;
            if chunk.serial != serial {
                self.queued.fetch_sub(left as u64, Relaxed);
                chunks.pop_front();
                continue;
            }
            let count = left.min(out.len() - written);
            let src = &chunk.data[chunk.offset..chunk.offset + count];
            for (sample, value) in out[written..written + count].iter_mut().zip(src) {
                *sample = value * volume;
            }
            chunk.offset += count;
            written += count;
            self.queued.fetch_sub(count as u64, Relaxed);
            let position = chunk.pts + (chunk.offset / 2) as f64 / rate;
            self.pos.store(position.to_bits(), Relaxed);
            if chunk.offset == chunk.data.len() {
                chunks.pop_front();
            }
        }
        out[written..].fill(0.0);
    }
}

/// Open the default output device at `rate`. Without one the video plays
/// silently, clocked by the wall clock.
pub(super) fn start_audio(shared: &Arc<Shared>, rate: u32) -> Option<cpal::Stream> {
    let Some(device) = cpal::default_host().default_output_device() else {
        eprintln!("ommata: audio: no output device");
        return None;
    };
    let config = cpal::StreamConfig {
        channels: 2,
        sample_rate: rate,
        buffer_size: cpal::BufferSize::Default,
    };
    let shared = shared.clone();
    let stream = device
        .build_output_stream(
            config,
            move |out: &mut [f32], _| shared.audio.fill(out),
            |error| eprintln!("ommata: audio: {error}"),
            None,
        )
        .inspect_err(|error| eprintln!("ommata: audio: {error}"))
        .ok()?;
    stream
        .play()
        .inspect_err(|error| eprintln!("ommata: audio: {error}"))
        .ok()?;
    Some(stream)
}

/// Decode thread for a file without video: only the audio plays, from the
/// seek the UI last sent. Seeks are always exact, since nothing shows where
/// an inexact one landed.
pub(super) fn decode_audio(
    path: &std::path::Path,
    mut input: ff::format::context::Input,
    start_offset: f64,
    duration: f64,
    shared: &Arc<Shared>,
    waker: &Waker,
) -> Result<(), ff::Error> {
    let mut audio = AudioTrack::open(&input).ok_or(ff::Error::StreamNotFound)?;
    let info = Arc::new(Info {
        duration,
        size: [0, 0],
        fps: AUDIO_STEPS,
        turns: 0,
        audio_rate: audio.rate(),
        byte_rate: 0.0,
    });
    lock(&shared.state).info = Some(Ok(info));
    waker.wake();
    // SAFETY: plain field read on a live, opened context.
    let guessed = unsafe { (*input.as_ptr()).duration_estimation_method }
        == ff::ffi::AVDurationEstimationMethod::AVFMT_DURATION_FROM_BITRATE;
    if duration <= 0.0 || guessed {
        count_length(path, shared, waker);
    }

    let mut serial = 0;
    let mut skip_until = f64::NEG_INFINITY;
    loop {
        {
            let mut state = lock(&shared.state);
            loop {
                if state.quit {
                    return Ok(());
                }
                if let Some(seek) = state.seek.take() {
                    serial = state.serial;
                    drop(state);
                    if seek_to(&mut input, seek.time, start_offset) {
                        audio.flush(seek.time);
                    } else if seek.time < audio.next_pts {
                        // No index to seek with (Shorten, raw MLP): read
                        // from the start up to the point behind; one ahead
                        // is reached by reading on.
                        input = ff::format::input(path)?;
                        audio.flush(0.0);
                    }
                    skip_until = seek.time;
                    state = lock(&shared.state);
                    continue;
                }
                if !state.eof && shared.audio.queued_secs() < MAX_AUDIO_SECS {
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
        // A packet the decoder rejects (corrupt data) loses only its own samples.
        let packet = input
            .packets()
            .next()
            .map(|(stream, packet)| (stream.index(), packet));
        match &packet {
            Some((index, packet)) if *index == audio.index => {
                let _ = audio.decoder.send_packet(packet);
            }
            Some(_) => continue,
            None => {
                let _ = audio.decoder.send_eof();
            }
        }
        audio.drain(shared, serial, skip_until, start_offset);
        if packet.is_none() {
            lock(&shared.state).eof = true;
            waker.wake();
        }
    }
}

/// Frame steps per second for a file without video.
pub(super) const AUDIO_STEPS: f64 = 30.0;

/// The audio stream being played, decoded to interleaved stereo f32.
pub(super) struct AudioTrack {
    pub(super) decoder: ff::decoder::Audio,
    pub(super) index: usize,
    pub(super) time_base: f64,
    pub(super) converter: AudioConverter,
    pub(super) frame: ff::frame::Audio,
    /// Where the next frame starts, for frames without a timestamp (8SVX).
    pub(super) next_pts: f64,
}

impl AudioTrack {
    /// The file's main audio stream, if it has one that decodes.
    pub(super) fn open(input: &ff::format::context::Input) -> Option<Self> {
        let stream = input.streams().best(ff::media::Type::Audio)?;
        let decoder = ff::codec::Context::from_parameters(stream.parameters())
            .and_then(|codec| codec.decoder().audio())
            .inspect_err(|error| eprintln!("ommata: audio decoder: {error}"))
            .ok()?;
        Some(Self {
            decoder,
            index: stream.index(),
            time_base: f64::from(stream.time_base()),
            converter: AudioConverter::new(ff::ChannelLayout::STEREO, 2),
            frame: ff::frame::Audio::empty(),
            next_pts: 0.0,
        })
    }

    /// Drop decoder state after a seek to `time`.
    pub(super) fn flush(&mut self, time: f64) {
        self.decoder.flush();
        self.next_pts = time;
    }

    pub(super) fn rate(&self) -> Option<u32> {
        Some(self.decoder.rate()).filter(|&rate| rate > 0)
    }

    /// Queue the samples the decoder has ready for `serial`, dropping those
    /// before `skip_until`.
    pub(super) fn drain(
        &mut self,
        shared: &Shared,
        serial: u64,
        skip_until: f64,
        start_offset: f64,
    ) {
        while self.decoder.receive_frame(&mut self.frame).is_ok() {
            let pts = self
                .frame
                .timestamp()
                .or(self.frame.pts())
                .map_or(self.next_pts, |timestamp| {
                    timestamp as f64 * self.time_base - start_offset
                });
            let rate = f64::from(self.frame.rate().max(1));
            self.next_pts = pts + self.frame.samples() as f64 / rate;
            if pts < skip_until - 0.05 {
                continue;
            }
            let Some(data) = self.converter.run(&mut self.frame) else {
                continue;
            };
            push_audio(
                shared,
                Chunk {
                    serial,
                    pts,
                    data,
                    offset: 0,
                },
            );
        }
    }
}

pub(super) fn push_audio(shared: &Shared, chunk: Chunk) {
    if chunk.serial != shared.audio.serial.load(Relaxed) {
        return;
    }
    let samples = chunk.data.len() - chunk.offset;
    shared.audio.queued.fetch_add(samples as u64, Relaxed);
    lock(&shared.audio.chunks).push_back(chunk);
}

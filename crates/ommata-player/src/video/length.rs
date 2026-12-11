//! Counting the length of files that don't say.

use super::*;

/// Count the length of the audio at `path` on a thread of its own, from its
/// packets, or by decoding those that don't say how long they last. The
/// count so far shows as it goes, so the seek bar fills in.
pub(super) fn count_length(path: &std::path::Path, shared: &Arc<Shared>, waker: &Waker) {
    let (path, shared, waker) = (path.to_path_buf(), shared.clone(), waker.clone());
    let spawned = std::thread::Builder::new()
        .name("length".into())
        .spawn(move || {
            if let Err(error) = scan_length(&path, &shared, &waker) {
                eprintln!("ommata: length of {}: {error}", path.display());
            }
        });
    if let Err(error) = spawned {
        eprintln!("ommata: length thread: {error}");
    }
}

pub(super) fn scan_length(
    path: &std::path::Path,
    shared: &Shared,
    waker: &Waker,
) -> Result<(), ff::Error> {
    let mut input = ff::format::input(path)?;
    let start_offset = start_time(&input);
    let mut audio = AudioTrack::open(&input).ok_or(ff::Error::StreamNotFound)?;
    let seconds = audio.time_base;
    let mut length: f64 = 0.0;
    let mut shown = Instant::now();
    let publish = |length: f64| {
        shared.length.store(length.to_bits(), Relaxed);
        waker.wake();
    };
    for (stream, packet) in input.packets() {
        if stream.index() != audio.index {
            continue;
        }
        let start = packet
            .pts()
            .or(packet.dts())
            .map_or(length, |pts| pts as f64 * seconds - start_offset);
        let lasts = if packet.duration() > 0 {
            packet.duration() as f64 * seconds
        } else {
            // Nothing says how long it lasts: decode it and count samples.
            let _ = audio.decoder.send_packet(&packet);
            let mut samples = 0.0;
            while audio.decoder.receive_frame(&mut audio.frame).is_ok() {
                samples += audio.frame.samples() as f64 / f64::from(audio.frame.rate().max(1));
            }
            samples
        };
        length = length.max(start + lasts);
        if shown.elapsed() > Duration::from_millis(250) {
            if lock(&shared.state).quit {
                return Ok(());
            }
            publish(length);
            shown = Instant::now();
        }
    }
    // Samples the decoder still holds.
    let _ = audio.decoder.send_eof();
    while audio.decoder.receive_frame(&mut audio.frame).is_ok() {
        length += audio.frame.samples() as f64 / f64::from(audio.frame.rate().max(1));
    }
    publish(length);
    Ok(())
}

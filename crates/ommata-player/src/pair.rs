//! Two videos played as one, for comparing them. The pair owns the only
//! clock: both players are told the time and show the frames due at it, so
//! they can't drift apart.
//!
//! Times of the pair count on the left video's timeline, where the left
//! video starts at 0 and the right one at `offset`.

use crate::video::Player;
use std::time::{Duration, Instant};

/// How far the audio being heard may be from the clock before the clock
/// follows it: the same tolerance as a single player's.
const AUDIO_TOLERANCE: f64 = 0.04;
/// How often to look again while a video is getting its frame ready.
const WAIT_POLL: Duration = Duration::from_millis(4);

/// One of the two videos.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub const BOTH: [Self; 2] = [Self::Left, Self::Right];

    /// The side's place in an array of two.
    pub fn index(self) -> usize {
        self as usize
    }
}

/// Where the two videos lie on the pair's timeline.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Layout {
    /// Lengths of the left and right video in seconds.
    durations: [f64; 2],
    offset: f64,
}

impl Layout {
    /// When `side`'s video starts.
    fn start_of(&self, side: Side) -> f64 {
        match side {
            Side::Left => 0.0,
            Side::Right => self.offset,
        }
    }

    /// The first and last moment of the timeline: from the earlier start to
    /// the later end.
    fn span(&self) -> (f64, f64) {
        let end_of = |side: Side| self.start_of(side) + self.durations[side.index()];
        (
            self.offset.min(0.0),
            end_of(Side::Left).max(end_of(Side::Right)),
        )
    }

    /// The time inside `side`'s own video at `time` of the pair; before 0 or
    /// past the video's end when it isn't on then.
    fn local(&self, side: Side, time: f64) -> f64 {
        time - self.start_of(side)
    }

    /// Whether `side`'s video is on at `time` of the pair.
    fn covers(&self, side: Side, time: f64) -> bool {
        let (local, duration) = (self.local(side, time), self.durations[side.index()]);
        // Some raw streams have no known length.
        local >= 0.0 && (local < duration || duration <= 0.0)
    }
}

/// Two open videos on one clock.
pub struct Pair {
    players: [Player; 2],
    offset: f64,
    /// The side whose audio plays; the other one is silent.
    heard: Side,
    pub volume: f32,
    pub muted: bool,
    paused: bool,
    /// The players show frames for a drag, which playback can't go on from.
    dragging: bool,
    /// The clock: `base` at instant `since` (`None` while it stands still).
    base: f64,
    since: Option<Instant>,
}

impl Pair {
    /// Play `players`, both from their own start.
    pub fn new(players: [Player; 2]) -> Self {
        Self {
            players,
            offset: 0.0,
            heard: Side::Left,
            volume: 1.0,
            muted: false,
            paused: false,
            dragging: false,
            base: 0.0,
            since: None,
        }
    }

    /// Show another video on `side`. Both start over from their own start: an
    /// offset says nothing about a different video.
    pub fn replace(&mut self, side: Side, player: Player) {
        self.players[side.index()] = player;
        self.offset = 0.0;
        self.seek(0.0);
    }

    pub fn player(&self, side: Side) -> &Player {
        &self.players[side.index()]
    }

    /// Whether both files are open and hold video.
    pub fn is_open(&self) -> bool {
        self.players.iter().all(Player::has_video)
    }

    /// How much later the right video starts than the left, in seconds.
    pub fn offset(&self) -> f64 {
        self.offset
    }

    /// Move the right video to start `offset` seconds after the left one. The
    /// moment on the left video stays.
    pub fn set_offset(&mut self, offset: f64) {
        let time = self.time();
        self.offset = offset;
        self.seek(time);
    }

    /// `set_offset` while a control is dragged (pauses): the right video
    /// follows as `scrub` does. End with `set_offset`.
    pub fn drag_offset(&mut self, offset: f64) {
        let time = self.time();
        self.offset = offset;
        self.scrub(time);
    }

    /// The side whose audio plays.
    pub fn heard(&self) -> Side {
        self.heard
    }

    /// Play the audio of `side` instead of the other's.
    pub fn hear(&mut self, side: Side) {
        self.heard = side;
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        let time = self.time();
        self.paused = paused;
        self.hold(time);
        if !paused && self.dragging {
            self.seek(time);
        }
    }

    /// Play or pause; at the end, play again from the start.
    pub fn toggle_play(&mut self) {
        if self.paused && self.at_end() {
            self.seek(self.span().0);
        }
        self.set_paused(!self.paused);
    }

    /// The moment on screen, on the pair's timeline.
    pub fn time(&self) -> f64 {
        self.base
            + self
                .since
                .map_or(0.0, |since| since.elapsed().as_secs_f64())
    }

    /// The first and last moment of the timeline.
    pub fn span(&self) -> (f64, f64) {
        self.layout().span()
    }

    fn layout(&self) -> Layout {
        Layout {
            durations: Side::BOTH.map(|side| self.player(side).duration()),
            offset: self.offset,
        }
    }

    /// Whether playback has reached the end of the timeline.
    pub fn at_end(&self) -> bool {
        self.is_open() && self.time() >= self.span().1 && self.players.iter().all(Player::at_end)
    }

    /// Stop the clock at `time`, until both videos are ready to go on.
    fn hold(&mut self, time: f64) {
        self.base = time;
        self.since = None;
    }

    /// Go to `time`: both videos show their exact frame for it.
    pub fn seek(&mut self, time: f64) {
        self.go_to(time, |player, local| player.seek(local, true));
    }

    /// Decode the frames on screen again, paused, after a `set_target` changed.
    pub fn refresh(&mut self) {
        self.go_to(self.time(), Player::refresh);
    }

    fn go_to(&mut self, time: f64, go: impl Fn(&mut Player, f64)) {
        let time = self.clamped(time);
        self.hold(time);
        self.dragging = false;
        let layout = self.layout();
        for side in Side::BOTH {
            // Past its end a video holds its last frame.
            let last = layout.durations[side.index()] - self.frame_secs(side);
            let local = layout.local(side, time).min(last);
            go(&mut self.players[side.index()], local);
        }
    }

    /// Drag to `time` (pauses): each video shows its frame for it as soon as
    /// it is decoded.
    pub fn scrub(&mut self, time: f64) {
        let time = self.clamped(time);
        self.paused = true;
        self.dragging = true;
        self.hold(time);
        let layout = self.layout();
        for side in Side::BOTH {
            self.players[side.index()].scrub(layout.local(side, time));
        }
    }

    /// Step `frames` frames of the left video (of the right one where the
    /// left isn't on); negative steps back.
    pub fn step(&mut self, frames: i32) {
        let (layout, time) = (self.layout(), self.time());
        let side = if layout.covers(Side::Left, time) {
            Side::Left
        } else {
            Side::Right
        };
        self.scrub(time + f64::from(frames) * self.frame_secs(side));
    }

    /// How long one frame of `side`'s video lasts, in seconds.
    pub fn frame_secs(&self, side: Side) -> f64 {
        let fps = self
            .player(side)
            .info
            .as_ref()
            .map_or(30.0, |info| info.fps);
        1.0 / fps
    }

    fn clamped(&self, time: f64) -> f64 {
        let (start, end) = self.span();
        time.clamp(start, end)
    }

    /// Advance both videos. `draw` updates one player on its own screen and
    /// returns how long until its next frame is due, as `Player::update`
    /// does. Returns the same for the pair.
    pub fn update(
        &mut self,
        mut draw: impl FnMut(Side, &mut Player) -> Option<Duration>,
    ) -> Option<Duration> {
        self.run_clock();
        let (layout, time) = (self.layout(), self.time());
        let (paused, running) = (self.paused, self.since.is_some());
        let mut next: Option<Duration> = None;
        for side in Side::BOTH {
            let player = &mut self.players[side.index()];
            player.volume = self.volume;
            player.muted = self.muted || side != self.heard;
            // Audio waits with the clock, and outside its video's range.
            let sounding = running && layout.covers(side, time);
            player.drive(layout.local(side, time), paused, sounding);
            if let Some(wait) = draw(side, player) {
                next = Some(next.map_or(wait, |next| next.min(wait)));
            }
        }
        if self.at_end() && !self.paused {
            self.paused = true;
            self.hold(time);
        }
        if !self.paused && self.since.is_none() {
            next = Some(next.map_or(WAIT_POLL, |next| next.min(WAIT_POLL)));
        }
        next
    }

    /// Let the clock run while playing and both videos have what they need,
    /// and keep it on the audio being heard.
    fn run_clock(&mut self) {
        let time = self.time();
        let resuming = self.since.is_none();
        let ready = self.is_open() && self.players.iter().all(|player| player.is_ready(resuming));
        if self.paused || !ready {
            self.hold(time);
            return;
        }
        if resuming {
            self.since = Some(Instant::now());
            return;
        }
        let layout = self.layout();
        if layout.covers(self.heard, time)
            && let Some(audio) = self.player(self.heard).audio_time()
        {
            let heard = audio + layout.start_of(self.heard);
            if (heard - time).abs() > AUDIO_TOLERANCE {
                self.base = heard;
                self.since = Some(Instant::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(left: f64, right: f64, offset: f64) -> Layout {
        Layout {
            durations: [left, right],
            offset,
        }
    }

    #[test]
    fn with_no_offset_both_start_at_their_own_zero() {
        let layout = layout(10.0, 8.0, 0.0);
        assert_eq!(layout.span(), (0.0, 10.0));
        assert_eq!(layout.local(Side::Left, 3.0), 3.0);
        assert_eq!(layout.local(Side::Right, 3.0), 3.0);
    }

    #[test]
    fn a_later_right_video_waits_for_its_start_and_ends_later() {
        let layout = layout(10.0, 8.0, 4.0);
        assert_eq!(layout.span(), (0.0, 12.0));
        assert_eq!(layout.local(Side::Right, 6.0), 2.0);
        assert!(!layout.covers(Side::Right, 3.9));
        assert!(layout.covers(Side::Right, 4.0));
        assert!(!layout.covers(Side::Left, 11.0));
    }

    #[test]
    fn an_earlier_right_video_starts_the_timeline() {
        let layout = layout(10.0, 8.0, -3.0);
        assert_eq!(layout.span(), (-3.0, 10.0));
        assert_eq!(layout.local(Side::Right, -3.0), 0.0);
        assert!(!layout.covers(Side::Left, -1.0));
        assert!(!layout.covers(Side::Right, 5.0));
    }
}

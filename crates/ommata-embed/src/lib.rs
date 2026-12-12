//! Ommata's video player as an egui widget other apps can embed, so a new app
//! that needs video does not write its own player. The host sets the colours,
//! the font, the rounding and which controls show (`PlayerStyle`), or takes
//! them from its own egui style (`PlayerStyle::from_visuals`).
//!
//! ```ignore
//! let mut player = EmbeddedPlayer::new(creation.wgpu_render_state.as_ref());
//! player.open(ctx, "clip.mp4");
//! // each frame, in the host's UI:
//! let events = player.ui(ui, &PlayerStyle::from_visuals(ui.visuals()));
//! ```
//!
//! With a wgpu render state whose device was made with
//! `ommata_render::gpu::device_descriptor` (and adapter chosen with
//! `pick_adapter`), video decodes on the GPU and reaches the screen without a
//! copy through the CPU. Without one it decodes on the CPU and still plays.
//!
//! The crate is GPL-3.0-or-later, like the rest of Ommata: an app that links it
//! is subject to that licence.

pub use ommata_player::video::Player;
pub use ommata_render::gpu::{device_descriptor, pick_adapter};

use egui::{
    Color32, CornerRadius, CursorIcon, FontId, Id, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2,
    pos2, vec2,
};
use ommata_render::gpu::Gpu;
use ommata_render::screen::{VideoView, turned_image, waker};
use std::path::PathBuf;

/// Which controls the bar shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Controls {
    pub play_pause: bool,
    pub seek: bool,
    pub time: bool,
    pub volume: bool,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            play_pause: true,
            seek: true,
            time: true,
            volume: true,
        }
    }
}

/// How the player looks: set it to match the host app.
#[derive(Clone, Debug)]
pub struct PlayerStyle {
    /// Behind the picture, around it.
    pub background: Color32,
    /// The control bar.
    pub bar: Color32,
    /// Icons and the time.
    pub text: Color32,
    /// The unplayed part of the seek bar and the volume bar.
    pub track: Color32,
    /// The played part of the seek bar, the volume and the handle.
    pub accent: Color32,
    /// The font of the time.
    pub font: FontId,
    /// Corner radius of the bar and its bars.
    pub rounding: u8,
    /// Height of the control bar.
    pub bar_height: f32,
    pub controls: Controls,
}

impl Default for PlayerStyle {
    fn default() -> Self {
        Self {
            background: Color32::from_rgb(24, 25, 30),
            bar: Color32::from_rgb(38, 44, 60),
            text: Color32::from_rgb(232, 232, 232),
            track: Color32::from_rgb(78, 86, 108),
            accent: Color32::from_rgb(226, 214, 190),
            font: FontId::monospace(12.0),
            rounding: 10,
            bar_height: 40.0,
            controls: Controls::default(),
        }
    }
}

impl PlayerStyle {
    /// Colours and font of the host's own egui style.
    pub fn from_visuals(visuals: &egui::Visuals) -> Self {
        Self {
            background: visuals.extreme_bg_color,
            bar: visuals.panel_fill,
            text: visuals.text_color(),
            track: visuals.widgets.inactive.bg_fill,
            accent: visuals.selection.bg_fill,
            ..Self::default()
        }
    }
}

/// What the user did in the player this frame.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct PlayerEvents {
    /// Play or pause was toggled.
    pub toggled_play: bool,
    /// The user sought to this time, in seconds.
    pub sought: Option<f64>,
    /// The playback has reached its end.
    pub ended: bool,
}

/// A video player drawn into an egui `Ui`.
pub struct EmbeddedPlayer {
    player: Option<(PathBuf, Player)>,
    view: VideoView,
    gpu: Option<Gpu>,
}

impl EmbeddedPlayer {
    /// A player for a host with this wgpu render state (`None`: decode on the
    /// CPU, as with an egui host that does not use wgpu).
    pub fn new(render_state: Option<&egui_wgpu::RenderState>) -> Self {
        let gpu = render_state.and_then(|state| {
            Gpu::new(
                state.device.clone(),
                state.queue.clone(),
                Some(state.renderer.clone()),
            )
            .ok()
        });
        Self {
            player: None,
            view: VideoView::default(),
            gpu,
        }
    }

    /// Whether video decodes on the GPU.
    pub fn uses_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    /// Play `path`, in place of what played.
    pub fn open(&mut self, ctx: &egui::Context, path: impl Into<PathBuf>) {
        let path = path.into();
        self.close();
        let player = Player::open(path.clone(), &waker(ctx), self.gpu.is_some());
        self.player = Some((path, player));
    }

    /// Stop and release the open video.
    pub fn close(&mut self) {
        if let Some((_, player)) = self.player.take() {
            // The decoder threads finish on their own.
            let _ = player.close();
        }
    }

    /// The decoder, for what the widget does not cover (subtitles, frame
    /// steps, trim points).
    pub fn player(&mut self) -> Option<&mut Player> {
        self.player.as_mut().map(|(_, player)| player)
    }

    /// Draw the player in the space `ui` has left, and play. Call once per
    /// frame.
    pub fn ui(&mut self, ui: &mut Ui, style: &PlayerStyle) -> PlayerEvents {
        let mut events = PlayerEvents::default();
        let outer = ui.available_rect_before_wrap();
        ui.painter().rect_filled(outer, 0.0, style.background);
        let ctx = ui.ctx().clone();
        if let Some(gpu) = &mut self.gpu {
            gpu.register();
            gpu.collect_garbage();
        }
        let bar_height = if style.controls == no_controls() {
            0.0
        } else {
            style.bar_height
        };
        let video = Rect::from_min_max(outer.min, pos2(outer.max.x, outer.max.y - bar_height));
        let bar = Rect::from_min_max(pos2(outer.min.x, video.max.y), outer.max);
        // The whole area is ours, whether or not the host draws more.
        ui.allocate_rect(outer, Sense::hover());

        let Some((_, player)) = &mut self.player else {
            return events;
        };
        let was_playing = !player.paused;
        let wait = player.update(&mut self.view.screen(&ctx, self.gpu.as_mut()));
        if !player.paused && player.at_end() {
            player.set_paused(true);
        }
        if was_playing && player.paused && player.at_end() {
            events.ended = true;
        }
        if let Some(wait) = wait {
            ctx.request_repaint_after(wait);
        }

        // The picture, fitted and turned the way the file asks.
        let click = ui.interact(video, Id::unique("ommata-embed-video"), Sense::click());
        if let (Some(texture), Some(info)) = (
            self.view.texture().filter(|_| player.has_frame()),
            player.info.clone(),
        ) {
            let turns = info.turns % 4;
            let mut size = vec2(info.size[0] as f32, info.size[1] as f32);
            if turns % 2 == 1 {
                size = vec2(size.y, size.x);
            }
            let fitted = fit(size, video);
            let scale = ctx.pixels_per_point();
            let (mut width, mut height) = (
                (fitted.width() * scale) as u32,
                (fitted.height() * scale) as u32,
            );
            if turns % 2 == 1 {
                (width, height) = (height, width);
            }
            player.set_target(width, height);
            ui.painter()
                .with_clip_rect(video)
                .add(turned_image(texture, fitted, turns));
        }
        if click.clicked() && style.controls.play_pause {
            player.set_paused(!player.paused);
            events.toggled_play = true;
        }
        if bar_height > 0.0 {
            controls(ui, player, bar, style, &mut events);
        }
        events
    }
}

impl Drop for EmbeddedPlayer {
    fn drop(&mut self) {
        self.close();
    }
}

fn no_controls() -> Controls {
    Controls {
        play_pause: false,
        seek: false,
        time: false,
        volume: false,
    }
}

/// The largest rect of `size`'s shape that fits in `area`, centred.
fn fit(size: Vec2, area: Rect) -> Rect {
    if size.x <= 0.0 || size.y <= 0.0 {
        return area;
    }
    let scale = (area.width() / size.x).min(area.height() / size.y);
    Rect::from_center_size(area.center(), size * scale)
}

/// `m:ss`, or `h:mm:ss` from an hour up.
fn clock(time: f64) -> String {
    let total = time.max(0.0) as u64;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// The control bar: play and pause, the time, the seek bar and the volume.
fn controls(
    ui: &mut Ui,
    player: &mut Player,
    bar: Rect,
    style: &PlayerStyle,
    events: &mut PlayerEvents,
) {
    let round = CornerRadius::same(style.rounding);
    ui.painter().rect_filled(bar, round, style.bar);
    let pad = 12.0;
    let mut left = bar.left() + pad;
    let mut right = bar.right() - pad;
    let middle = bar.center().y;
    let wanted = style.controls;

    if wanted.play_pause {
        let button = Rect::from_center_size(pos2(left + 10.0, middle), vec2(28.0, 28.0));
        let response = ui
            .interact(button, Id::unique("ommata-embed-play"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        play_icon(ui, button.center(), player.paused, style.text);
        if response.clicked() {
            player.set_paused(!player.paused);
            events.toggled_play = true;
        }
        left += 28.0 + 8.0;
    }
    if wanted.volume {
        let width = 70.0;
        let track = Rect::from_center_size(pos2(right - width / 2.0, middle), vec2(width, 14.0));
        let response = ui
            .interact(
                track,
                Id::unique("ommata-embed-volume"),
                Sense::click_and_drag(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        if let Some(pointer) = response.interact_pointer_pos() {
            player.volume = ((pointer.x - track.left()) / track.width()).clamp(0.0, 1.0);
            player.muted = false;
        }
        let level = if player.muted { 0.0 } else { player.volume };
        slider(ui, track, level, style);
        right -= width + 12.0;
    }
    if wanted.time {
        let text = format!(
            "{} / {}",
            clock(player.shown_time()),
            clock(player.duration())
        );
        let galley = ui
            .painter()
            .layout_no_wrap(text, style.font.clone(), style.text);
        let width = galley.size().x;
        ui.painter().galley(
            Pos2::new(right - width, middle - galley.size().y / 2.0),
            galley,
            style.text,
        );
        right -= width + 12.0;
    }
    if wanted.seek && right - left > 20.0 {
        let track = Rect::from_min_max(pos2(left, middle - 7.0), pos2(right, middle + 7.0));
        let response = ui
            .interact(
                track,
                Id::unique("ommata-embed-seek"),
                Sense::click_and_drag(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        let duration = player.duration();
        if duration > 0.0
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let time =
                f64::from(((pointer.x - track.left()) / track.width()).clamp(0.0, 1.0)) * duration;
            if response.dragged() {
                player.scrub(time);
            }
            if response.drag_stopped() || response.clicked() {
                player.seek(time, true);
                events.sought = Some(time);
            }
        }
        let played = if duration > 0.0 {
            (player.shown_time() / duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        slider(ui, track, played, style);
    }
}

/// A bar of `track`'s size filled to `level` (0 to 1), with a round handle.
fn slider(ui: &Ui, track: Rect, level: f32, style: &PlayerStyle) {
    let line = Rect::from_center_size(track.center(), vec2(track.width(), 4.0));
    let round = CornerRadius::same(2);
    ui.painter().rect_filled(line, round, style.track);
    let filled = Rect::from_min_max(
        line.min,
        pos2(line.left() + line.width() * level, line.max.y),
    );
    ui.painter().rect_filled(filled, round, style.accent);
    ui.painter().circle_filled(
        pos2(line.left() + line.width() * level, line.center().y),
        5.0,
        style.accent,
    );
}

/// A play triangle, or two pause bars.
fn play_icon(ui: &Ui, center: Pos2, paused: bool, color: Color32) {
    if paused {
        ui.painter().add(Shape::convex_polygon(
            vec![
                center + vec2(-5.0, -8.0),
                center + vec2(8.0, 0.0),
                center + vec2(-5.0, 8.0),
            ],
            color,
            Stroke::NONE,
        ));
    } else {
        for x in [-6.0, 2.0] {
            ui.painter().rect_filled(
                Rect::from_min_size(center + vec2(x, -7.0), vec2(4.0, 14.0)),
                CornerRadius::same(1),
                color,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_fits_the_area_without_stretching() {
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
        let wide = fit(vec2(1600.0, 800.0), area);
        assert_eq!(wide.size(), vec2(400.0, 200.0));
        assert_eq!(wide.center(), area.center());
        let tall = fit(vec2(300.0, 900.0), area);
        assert_eq!(tall.size(), vec2(100.0, 300.0));
    }

    #[test]
    fn the_clock_shows_minutes_and_hours() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(65.4), "1:05");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(clock(-3.0), "0:00");
    }

    #[test]
    fn the_style_follows_the_hosts_visuals() {
        let visuals = egui::Visuals::light();
        let style = PlayerStyle::from_visuals(&visuals);
        assert_eq!(style.background, visuals.extreme_bg_color);
        assert_eq!(style.bar, visuals.panel_fill);
        assert_ne!(style.bar, PlayerStyle::default().bar);
    }
}

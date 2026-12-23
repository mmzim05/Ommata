//! Small helpers shared by the bars and dialogs.

use super::*;

/// A dialog over the dimmed window, in the start screen's background colour
/// rather than egui's brighter window fill.
pub(super) fn modal(
    name: &str,
    ctx: &egui::Context,
    palette: &ommata_ui::theme::Palette,
) -> egui::Modal {
    let frame = egui::Frame::popup(&ctx.global_style())
        .fill(palette.bg)
        .inner_margin(20.0);
    egui::Modal::new(Id::unique(name)).frame(frame)
}

pub(super) fn volume_bar(
    ui: &mut egui::Ui,
    width: f32,
    volume: &mut f32,
    muted: bool,
    palette: &ommata_ui::theme::Palette,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 24.0), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 8.0, 4.0));
    let mut changed = false;
    if let Some(pointer) = response
        .interact_pointer_pos()
        .filter(|_| response.dragged() || response.clicked())
    {
        *volume = ((pointer.x - track.left()) / track.width()).clamp(0.0, 1.0);
        changed = true;
    }
    let shown = if muted { 0.0 } else { *volume };
    let x = track.left() + shown * track.width();
    let painter = ui.painter();
    painter.rect_filled(
        track,
        CornerRadius::same(2),
        lerp(palette.surface, palette.fg, 0.18),
    );
    painter.rect_filled(
        Rect::from_x_y_ranges(track.left()..=x, track.y_range()),
        CornerRadius::same(2),
        palette.fg,
    );
    if response.hovered() || response.dragged() {
        painter.circle_filled(pos2(x, track.center().y), 5.0, palette.fg);
    }
    changed
}

pub(super) fn centered_text(ui: &egui::Ui, rect: Rect, text: &str, color: Color32) {
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(15.0),
        color,
    );
}

/// Say over a held frame that a network file is catching up: `done` of 1.
pub(super) fn buffering_pill(
    ui: &egui::Ui,
    center: Pos2,
    done: f32,
    palette: &ommata_ui::theme::Palette,
) {
    let text = format!("Buffering… {:.0}%", done * 100.0);
    let painter = ui.painter();
    let galley = painter.layout_no_wrap(text, FontId::proportional(15.0), palette.fg);
    let pill = Rect::from_center_size(center, galley.size() + vec2(28.0, 14.0));
    painter.rect_filled(
        pill,
        CornerRadius::same(14),
        palette.surface.gamma_multiply(0.9),
    );
    painter.galley(pill.center() - galley.size() / 2.0, galley, palette.fg);
}

/// How long a paused video's size must hold still before its frame is decoded
/// again for it.
pub(super) const RESIZE_SETTLE: Duration = Duration::from_millis(250);

/// Horizontal padding inside the bars.
pub(super) const BAR_MARGIN: f32 = 10.0;

/// Space kept above and below subtitles moved into a letterbox bar.
pub(super) const BAR_PADDING: f32 = 6.0;

/// How long a waveform from the cache takes to sweep across the seek bar.
pub(super) const WAVE_REVEAL_SECS: f32 = 1.2;

/// The width of the player's volume bar.
pub(super) const VOLUME_WIDTH: f32 = 80.0;
/// The gap between items on the player's bar.
pub(super) const BAR_GAP: f32 = 6.0;

pub(super) fn bar_frame(palette: &ommata_ui::theme::Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.surface.gamma_multiply(0.94))
        .stroke(Stroke::new(1.0, lerp(palette.surface, palette.fg, 0.10)))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::symmetric(BAR_MARGIN as i8, 6))
        .shadow(egui::Shadow {
            offset: [0, 4],
            blur: 16,
            spread: 0,
            color: Color32::from_black_alpha(60),
        })
}

/// Previous and next buttons on the left and right edges of `rect`, halfway
/// down; `of` tells several pairs apart. Each shows only while the pointer is
/// over it, on a dark backing so it reads on any picture. Returns which way a
/// click steps.
pub(super) fn nav_arrows(ui: &egui::Ui, rect: Rect, of: &str) -> Option<isize> {
    let size = NAV_ZONE.min(rect.size() / vec2(3.0, 1.0));
    let mut step = None;
    for (delta, side) in [(-1, rect.left()), (1, rect.right())] {
        let zone = Rect::from_center_size(
            pos2(side - delta as f32 * size.x / 2.0, rect.center().y),
            size,
        );
        let response = ui
            .interact(zone, Id::unique(("nav arrow", of, delta)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let shown = ui
            .ctx()
            .animate_bool_with_time(response.id, response.hovered(), 0.15);
        if shown > 0.0 {
            let backing = Rect::from_center_size(zone.center(), vec2(44.0, 88.0).min(size));
            let alpha = |full: f32| (full * shown) as u8;
            ui.painter()
                .rect_filled(backing, 22.0, Color32::from_black_alpha(alpha(150.0)));
            // A chevron pointing the way it steps.
            let (center, reach) = (backing.center(), 7.0 * delta as f32);
            let points = vec![
                center + vec2(-reach, -14.0),
                center + vec2(reach, 0.0),
                center + vec2(-reach, 14.0),
            ];
            let color = Color32::from_white_alpha(alpha(235.0));
            ui.painter()
                .add(Shape::line(points, Stroke::new(3.0, color)));
        }
        if response.clicked() {
            step = Some(delta);
        }
    }
    step
}

pub(super) fn toggle_fullscreen(ctx: &egui::Context) {
    let fullscreen = ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
}

/// Shorten `text` to `max` characters by cutting out its middle.
pub(crate) fn ellipsize(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max / 2).collect();
    let tail: String = text
        .chars()
        .rev()
        .take(max / 2 - 1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

/// The seconds in a time typed as `h:mm:ss`, `mm:ss` or plain seconds, with an
/// optional fraction. `None` for anything else.
pub(super) fn parse_time(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let last = parts.len() - 1;
    let mut total = 0.0;
    for (index, part) in parts.iter().enumerate() {
        // Rust's own number syntax also has signs, exponents and `inf`.
        let allowed = |c: char| c.is_ascii_digit() || (index == last && c == '.');
        if !part.chars().all(allowed) {
            return None;
        }
        let value: f64 = part.parse().ok()?;
        if index > 0 && value >= 60.0 {
            return None;
        }
        total = total * 60.0 + value;
    }
    Some(total)
}

/// `m:ss.t`, or `h:mm:ss` from an hour up.
pub(super) fn fmt_time(time: f64) -> String {
    let total = time.max(0.0) as u64;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_times_are_read() {
        for (text, seconds) in [
            ("90", 90.0),
            ("1:30", 90.0),
            ("90:00", 5400.0),
            ("1:02:03", 3723.0),
            (" 0:05.5 ", 5.5),
        ] {
            assert_eq!(parse_time(text), Some(seconds), "{text}");
        }
    }

    #[test]
    fn other_text_is_no_time() {
        for text in [
            "", ":", "1:", ":30", "abc", "-5", "1:75", "1:60:00", "1:2:3:4", "1.5:00", "inf", "1e3",
        ] {
            assert_eq!(parse_time(text), None, "{text}");
        }
    }
}

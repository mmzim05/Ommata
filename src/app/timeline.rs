//! The timeline, waveform and hover preview.

use super::*;

/// Seek-bar waveform: column levels and the bar heights they map to.
#[derive(Clone, Copy)]
pub(super) struct Wave<'a> {
    pub(super) levels: &'a [f32],
    pub(super) min: f32,
    pub(super) max: f32,
    pub(super) filled: bool,
    /// The waveform is still being scanned: `levels` is empty and the bar
    /// shows a sweep instead.
    pub(super) loading: bool,
}

/// Height of the seek bar: taller when it shows a waveform.
pub(super) fn timeline_height(wave: Option<&Wave>) -> f32 {
    wave.map_or(24.0, |wave| (wave.max + 8.0).max(24.0))
}

/// The seek bar. Returns what the pointer did, and the hovered time with the
/// point above the bar where its preview goes.
#[allow(clippy::too_many_arguments)]
pub(super) fn timeline(
    ui: &mut egui::Ui,
    width: f32,
    position: f64,
    duration: f64,
    trim: Option<Trim>,
    wave: Option<Wave>,
    drag: &mut Option<Handle>,
    palette: &ommata_ui::theme::Palette,
) -> (Option<BarAction>, Option<(f64, Pos2)>) {
    let height = timeline_height(wave.as_ref());
    let (rect, response) =
        ui.allocate_exact_size(vec2(width.max(40.0), height), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 12.0, 4.0));
    let x_of = |time: f64| {
        track.left() + (time / duration.max(1e-6)).clamp(0.0, 1.0) as f32 * track.width()
    };
    let time_of = |x: f32| ((x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * duration;
    let mut action = None;

    // Trim handle under `x`, if any: the nearer one within the grab zone.
    const HANDLE_HIT: f32 = 14.0;
    let handle_at = |x: f32| {
        let trim = trim?;
        let to_start = (x - x_of(trim.start)).abs();
        let to_end = (x - x_of(trim.end)).abs();
        if to_start.min(to_end) > HANDLE_HIT {
            None
        } else if to_start <= to_end {
            Some(Handle::Start)
        } else {
            Some(Handle::End)
        }
    };
    // The parts a trim cuts off are dead: no seeking into them.
    let cut_off = |x: f32| trim.is_some_and(|trim| x < x_of(trim.start) || x > x_of(trim.end));
    // Decide from where the button went down (a drag registers only after
    // the pointer has moved a few pixels), matching the hover cursor.
    let press = ui.input(|input| input.pointer.press_origin());
    if (response.drag_started() || response.clicked())
        && let Some(pointer) = press.or(response.interact_pointer_pos())
    {
        *drag = handle_at(pointer.x).or_else(|| (!cut_off(pointer.x)).then_some(Handle::Seek));
    }
    if let (Some(handle), Some(pointer)) = (*drag, response.interact_pointer_pos()) {
        let time = match (handle, trim) {
            // A seek dragged past an end stops at it.
            (Handle::Seek, Some(trim)) => time_of(pointer.x).clamp(trim.start, trim.end),
            _ => time_of(pointer.x),
        };
        let released = response.drag_stopped() || response.clicked();
        action = Some(match handle {
            Handle::Seek if released => BarAction::Seek(time, true),
            Handle::Seek => BarAction::Scrub(time),
            Handle::Start | Handle::End => BarAction::Trim {
                start: handle == Handle::Start,
                time,
                done: released,
            },
        });
        if released {
            *drag = None;
        }
    }
    let over_handle = match *drag {
        Some(handle) => handle != Handle::Seek,
        None => response
            .hover_pos()
            .and_then(|pointer| handle_at(pointer.x))
            .is_some(),
    };
    let over_cut = drag.is_none()
        && response
            .hover_pos()
            .is_some_and(|pointer| cut_off(pointer.x));
    if over_handle {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeColumn);
    } else if over_cut {
        // Nothing happens here.
    } else if response.hovered() || drag.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    // Hovered time and the point above the bar where its preview goes.
    // Hidden while any drag is underway (or about to start) and over a trim
    // handle, where the main view already shows the exact frame.
    let pressed = ui.input(|input| input.pointer.any_down());
    let hover = response
        .hover_pos()
        .filter(|pointer| {
            drag.is_none() && !pressed && handle_at(pointer.x).is_none() && !cut_off(pointer.x)
        })
        .map(|pointer| {
            (
                time_of(pointer.x),
                pos2(pointer.x.clamp(track.left(), track.right()), rect.top()),
            )
        });
    let painter = ui.painter();
    let base = lerp(palette.surface, palette.fg, 0.18);
    // What a trim cuts off the front shows as unplayed, like the cut tail.
    let kept_from = trim.map_or(f32::NEG_INFINITY, |trim| x_of(trim.start));
    // Grey out the parts the trim will cut, over whatever the bar shows.
    let shade_clipped = || {
        let Some(trim) = trim else {
            return;
        };
        let veil = palette.surface.gamma_multiply(0.8);
        let (start, end) = (x_of(trim.start), x_of(trim.end));
        for (left, right) in [(rect.left(), start), (end, rect.right())] {
            if right > left {
                let band = Rect::from_x_y_ranges(left..=right, rect.y_range());
                painter.rect_filled(band, 0.0, veil);
            }
        }
    };
    // Each handle is a bar just outside the kept part: square on the side
    // facing it, so the cut point is a straight edge, rounded on the outside,
    // with a grip line down the middle.
    let trim_handles = |width: f32, height: f32, color: Color32| {
        let Some(trim) = trim else {
            return;
        };
        for (x, start) in [(x_of(trim.start), true), (x_of(trim.end), false)] {
            let (left, right) = if start {
                (x - width, x)
            } else {
                (x, x + width)
            };
            let top = rect.center().y - height / 2.0;
            let handle = Rect::from_x_y_ranges(left..=right, top..=top + height);
            let round = (width / 2.0).min(6.0) as u8;
            let corners = if start {
                CornerRadius {
                    nw: round,
                    sw: round,
                    ne: 0,
                    se: 0,
                }
            } else {
                CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: round,
                    se: round,
                }
            };
            painter.rect_filled(handle, corners, color);
            let inset = height * 0.28;
            painter.line_segment(
                [
                    pos2(handle.center().x, handle.top() + inset),
                    pos2(handle.center().x, handle.bottom() - inset),
                ],
                Stroke::new(1.5, palette.surface),
            );
        }
    };
    let playhead_x = x_of(position);
    if let Some(wave) = wave {
        // Waveform, accent up to the playhead.
        let unplayed = lerp(palette.surface, palette.fg, 0.32);
        let color_at = |x: f32| {
            if x <= playhead_x && x >= kept_from {
                palette.accent
            } else {
                unplayed
            }
        };
        let center_y = rect.center().y;
        // Columns start on a whole pixel and are a whole number of pixels
        // apart, so every bar comes out the same width on any display scale.
        let pixels = ui.ctx().pixels_per_point();
        let step = wave_step(pixels);
        let left = (track.left() * pixels).round() / pixels;
        let column = |index: usize| {
            let x = left + (index as f32 + 0.5) * step;
            (x, wave.min + (wave.max - wave.min) * wave.levels[index])
        };
        if wave.filled {
            // One continuous shape: a quad between each pair of columns,
            // coloured per segment so the playhead split stays sharp.
            let mut mesh = Mesh::default();
            for index in 1..wave.levels.len() {
                let ((left_x, left_height), (right_x, right_height)) =
                    (column(index - 1), column(index));
                let color = color_at((left_x + right_x) * 0.5);
                let first = mesh.vertices.len() as u32;
                for (x, bar_height) in [(left_x, left_height), (right_x, right_height)] {
                    mesh.colored_vertex(pos2(x, center_y - bar_height * 0.5), color);
                    mesh.colored_vertex(pos2(x, center_y + bar_height * 0.5), color);
                }
                mesh.add_triangle(first, first + 1, first + 2);
                mesh.add_triangle(first + 1, first + 3, first + 2);
            }
            painter.add(Shape::mesh(mesh));
        } else {
            // A third of each step (at least a pixel) is the gap.
            let step_pixels = (step * pixels).round();
            let bar_width = (step_pixels - (step_pixels / 3.0).round().max(1.0)) / pixels;
            for index in 0..wave.levels.len() {
                let (x, bar_height) = column(index);
                let bar_left = left + index as f32 * step;
                let bar = Rect::from_x_y_ranges(
                    bar_left..=bar_left + bar_width,
                    center_y - bar_height * 0.5..=center_y + bar_height * 0.5,
                );
                painter.rect_filled(bar, CornerRadius::same(1), color_at(x));
            }
        }
        if wave.loading {
            loading_sweep(ui, track, base, palette.accent);
        }
        shade_clipped();
        trim_handles(7.0, height, palette.fg);
        painter.rect_filled(
            Rect::from_center_size(pos2(playhead_x, rect.center().y), vec2(2.0, height)),
            CornerRadius::same(1),
            palette.fg,
        );
        return (action, hover);
    }
    painter.rect_filled(track, CornerRadius::same(2), base);
    let played_from = kept_from.max(track.left());
    if playhead_x > played_from {
        let played = Rect::from_x_y_ranges(played_from..=playhead_x, track.y_range());
        painter.rect_filled(played, CornerRadius::same(2), palette.accent);
    }
    shade_clipped();
    trim_handles(8.0, 22.0, palette.accent);
    painter.circle_filled(
        pos2(playhead_x, track.center().y),
        if response.hovered() { 6.0 } else { 5.0 },
        palette.fg,
    );
    (action, hover)
}

/// Seconds a loading sweep takes to cross the bar.
const SWEEP_SECS: f64 = 1.4;

/// The bar while its waveform is scanned: the plain track, with a soft light
/// moving along it.
fn loading_sweep(ui: &egui::Ui, track: Rect, base: Color32, accent: Color32) {
    let painter = ui.painter().with_clip_rect(track);
    painter.rect_filled(track, CornerRadius::same(2), base);
    let span = track.width() * 0.3;
    let phase = (ui.input(|input| input.time) / SWEEP_SECS).fract() as f32;
    let head = track.left() - span + (track.width() + span) * phase;
    let mut mesh = Mesh::default();
    for (offset, strength) in [(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)] {
        let color = accent.gamma_multiply(strength);
        mesh.colored_vertex(pos2(head + span * offset, track.top()), color);
        mesh.colored_vertex(pos2(head + span * offset, track.bottom()), color);
    }
    for first in [0, 2] {
        mesh.add_triangle(first, first + 1, first + 2);
        mesh.add_triangle(first + 1, first + 3, first + 2);
    }
    painter.add(Shape::mesh(mesh));
    ui.ctx().request_repaint();
}

pub(super) const WAVE_STEP: f32 = 3.0;

/// Distance between waveform columns in points: WAVE_STEP rounded to whole
/// pixels at `pixels_per_point`.
pub(super) fn wave_step(pixels_per_point: f32) -> f32 {
    (WAVE_STEP * pixels_per_point).round().max(2.0) / pixels_per_point
}

/// The picture `area` of an unturned frame,
/// filling `rect`.
pub(super) fn cropped(texture: egui::TextureId, rect: Rect, area: PictureArea) -> Shape {
    let mut mesh = Mesh::with_texture(texture);
    mesh.add_rect_with_uv(
        rect,
        Rect::from_min_max(pos2(area.left, area.top), pos2(area.right, area.bottom)),
        Color32::WHITE,
    );
    Shape::mesh(mesh)
}

/// YouTube-style thumbnail above the hovered timeline point: the nearest
/// keyframe at or before `time`, with the hovered time under it.
pub(super) fn hover_preview(
    ctx: &egui::Context,
    view: &mut VideoView,
    player: &mut Player,
    time: f64,
    at: Pos2,
    turns: u8,
    palette: &ommata_ui::theme::Palette,
) {
    let thumbnail = view.preview(ctx, player, time);
    let mut size = thumbnail.map_or(vec2(0.0, 0.0), |(_, size)| size * 0.75);
    if turns % 2 == 1 {
        size = vec2(size.y, size.x);
    }
    egui::Area::new(Id::unique("hover-preview"))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(at - vec2(0.0, 18.0))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(palette.surface)
                .stroke(Stroke::new(1.0, lerp(palette.surface, palette.fg, 0.15)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::same(4))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        if let Some((id, _)) = thumbnail {
                            if turns == 0 {
                                let image = egui::Image::new((id, size))
                                    .corner_radius(CornerRadius::same(7));
                                ui.add(image);
                            } else {
                                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                                ui.painter().add(turned_image(id, rect, turns));
                            }
                        }
                        ui.label(egui::RichText::new(fmt_time(time)).monospace().size(11.0));
                    });
                });
        });
}

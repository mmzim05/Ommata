//! The colour picker's eyedropper: takes the colour of a pixel in the window.
//!
//! It works on a still of the window, taken after the picker's menu has closed.
//! The app draws the frames up to the still with the picture's own pixels
//! (`needs_source_pixels`), so no colour in it is a blend made by scaling.

use crate::settings::hex;
use egui::{
    self, Color32, ColorImage, Context, CursorIcon, Id, Pos2, Rect, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2, pos2, vec2,
};
use std::sync::{Arc, OnceLock};

/// Pixels across the loupe: odd, so one is in the middle.
const LOUPE_PIXELS: f32 = 13.0;
/// The size of one pixel in the loupe, in points.
const PIXEL_SIZE: f32 = 9.0;
/// Seconds to wait for the app to be ready; then what is there is used.
const READY_SECS: f64 = 2.0;

/// The pick under way, or the one its colour button has yet to collect.
#[derive(Clone)]
struct Pick {
    /// The colour button it picks for.
    owner: Id,
    /// The frame and time it began.
    frame: u64,
    time: f64,
    stage: Stage,
}

#[derive(Clone)]
enum Stage {
    /// Waiting for the menu to close and the app to be ready.
    Settling,
    /// The still is asked for.
    Asked(Arc<OnceLock<Arc<ColorImage>>>),
    /// The still is on screen, under the loupe.
    Still(Arc<ColorImage>, TextureHandle),
    /// Over, with the colour taken; `None` when it was cancelled.
    Done(Option<Color32>),
}

fn load(ctx: &Context) -> Option<Pick> {
    ctx.data(|data| data.get_temp(Id::NULL))
}

fn store(ctx: &Context, pick: Pick) {
    ctx.data_mut(|data| data.insert_temp(Id::NULL, pick));
}

/// Begin a pick for the colour button `owner`.
pub(crate) fn start(ctx: &Context, owner: Id) {
    let pick = Pick {
        owner,
        frame: ctx.cumulative_frame_nr(),
        time: ctx.input(|input| input.time),
        stage: Stage::Settling,
    };
    store(ctx, pick);
}

/// How the pick for `owner` ended, once: the colour, or `None` if cancelled.
pub(crate) fn take(ctx: &Context, owner: Id) -> Option<Option<Color32>> {
    let pick = load(ctx).filter(|pick| pick.owner == owner)?;
    let Stage::Done(color) = pick.stage else {
        return None;
    };
    ctx.data_mut(|data| data.remove::<Pick>(Id::NULL));
    Some(color)
}

/// Whether a pick is under way: the keys and the pointer are its own.
pub fn picking(ctx: &Context) -> bool {
    load(ctx).is_some_and(|pick| !matches!(pick.stage, Stage::Done(_)))
}

/// Whether the still is yet to be taken: draw pictures unsmoothed, with their
/// own pixels.
pub fn needs_source_pixels(ctx: &Context) -> bool {
    load(ctx).is_some_and(|pick| matches!(pick.stage, Stage::Settling | Stage::Asked(_)))
}

/// Run the pick under way, on top of everything: call it last in the frame.
/// `ready` once pictures are drawn as `needs_source_pixels` asks. A click takes
/// the colour in the middle of the loupe; Esc and a right click cancel.
pub fn show(ctx: &Context, ready: bool) {
    let Some(mut pick) = load(ctx) else {
        return;
    };
    if matches!(pick.stage, Stage::Done(_)) {
        return;
    }
    let window = ctx.content_rect();
    // It covers the window from the start, so the click goes nowhere else.
    egui::Area::new(Id::unique("eyedropper"))
        .order(egui::Order::Tooltip)
        .fixed_pos(window.min)
        .constrain(false)
        .fade_in(false)
        .show(ctx, |ui| {
            let response = ui.allocate_rect(window, Sense::click());
            let cancelled = response.secondary_clicked()
                || ui.input(|input| input.key_pressed(egui::Key::Escape));
            if cancelled {
                pick.stage = Stage::Done(None);
                return;
            }
            let (frame, time) = (ctx.cumulative_frame_nr(), ui.input(|input| input.time));
            match &pick.stage {
                Stage::Settling => {
                    // The menu and its tooltip are still in the first frame.
                    let settled = frame > pick.frame + 1;
                    if settled && (ready || time > pick.time + READY_SECS) {
                        let still = Arc::new(OnceLock::new());
                        let (shot, waker) = (still.clone(), ctx.clone());
                        ctx.request_screenshot(move |image| {
                            // Set only here, once.
                            let _ = shot.set(image);
                            waker.request_repaint();
                        });
                        pick.stage = Stage::Asked(still);
                    }
                    ctx.request_repaint();
                }
                Stage::Asked(still) => {
                    if let Some(image) = still.get() {
                        let options = TextureOptions::NEAREST;
                        let texture = ctx.load_texture("eyedropper", image.clone(), options);
                        pick.stage = Stage::Still(image.clone(), texture);
                        ctx.request_repaint();
                    }
                }
                Stage::Still(image, texture) => {
                    let scale = ui.pixels_per_point();
                    let size = window.size() * scale;
                    // The window was resized: the still no longer matches it.
                    if (size - Vec2::from(image.size.map(|side| side as f32)))
                        .abs()
                        .max_elem()
                        > 1.0
                    {
                        pick.stage = Stage::Done(None);
                        return;
                    }
                    let whole = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
                    ui.painter()
                        .image(texture.id(), window, whole, Color32::WHITE);
                    let Some(pointer) = response.hover_pos() else {
                        return;
                    };
                    let pixel = pixel_at(pointer - window.min, scale, image.size);
                    let color = image.pixels[pixel[1] * image.size[0] + pixel[0]].to_opaque();
                    loupe(ui, pointer, texture, pixel, color);
                    ui.ctx().set_cursor_icon(CursorIcon::None);
                    if response.clicked() {
                        pick.stage = Stage::Done(Some(color));
                    }
                }
                Stage::Done(_) => {}
            }
        });
    if matches!(pick.stage, Stage::Done(_)) {
        ctx.request_repaint();
    }
    store(ctx, pick);
}

/// The pixel of a still of `size` at `offset` points from its corner.
fn pixel_at(offset: Vec2, scale: f32, size: [usize; 2]) -> [usize; 2] {
    let at = |offset: f32, side: usize| ((offset * scale) as usize).min(side.saturating_sub(1));
    [at(offset.x, size[0]), at(offset.y, size[1])]
}

/// Draw the pixels round `pixel` of the still enlarged in a circle on
/// `pointer`, the one that a click takes framed, with its `color` in hex.
fn loupe(ui: &egui::Ui, pointer: Pos2, still: &TextureHandle, pixel: [usize; 2], color: Color32) {
    const STEPS: u32 = 96;
    let radius = LOUPE_PIXELS * PIXEL_SIZE / 2.0;
    let painter = ui.painter();
    let ground = ui.visuals().window_fill;
    painter.circle_filled(pointer, radius, ground);
    let size = still.size_vec2();
    let middle = vec2(pixel[0] as f32 + 0.5, pixel[1] as f32 + 0.5);
    let mut disc = egui::Mesh::with_texture(still.id());
    let mut vertex = |offset: Vec2| {
        disc.vertices.push(egui::epaint::Vertex {
            pos: pointer + offset,
            uv: ((middle + offset / PIXEL_SIZE) / size).to_pos2(),
            color: Color32::WHITE,
        });
    };
    vertex(Vec2::ZERO);
    for step in 0..=STEPS {
        let angle = step as f32 / STEPS as f32 * std::f32::consts::TAU;
        vertex(radius * Vec2::angled(angle));
    }
    for step in 1..=STEPS {
        disc.add_triangle(0, step, step + 1);
    }
    painter.add(disc);
    painter.circle_stroke(pointer, radius, Stroke::new(3.0, Color32::WHITE));
    painter.circle_stroke(pointer, radius + 2.0, Stroke::new(1.0, Color32::BLACK));
    let frame = Rect::from_center_size(pointer, Vec2::splat(PIXEL_SIZE));
    let outside = egui::StrokeKind::Outside;
    painter.rect_stroke(frame, 0.0, Stroke::new(1.0, Color32::BLACK), outside);
    let around = frame.expand(1.0);
    painter.rect_stroke(around, 0.0, Stroke::new(1.5, Color32::WHITE), outside);

    let text = painter.layout_no_wrap(
        hex([color.r(), color.g(), color.b()]),
        egui::TextStyle::Monospace.resolve(ui.style()),
        ui.visuals().text_color(),
    );
    let label = vec2(text.size().x + 38.0, text.size().y + 10.0);
    // Under the loupe, or over it at the window's bottom; never off a side.
    let window = ui.ctx().content_rect().shrink(4.0);
    let below = pointer.y + radius + 8.0;
    let top = if below + label.y > window.bottom() {
        pointer.y - radius - 8.0 - label.y
    } else {
        below
    };
    let last = (window.right() - label.x).max(window.left());
    let left = (pointer.x - label.x / 2.0).clamp(window.left(), last);
    let label = Rect::from_min_size(pos2(left, top), label);
    painter.rect_filled(label, 6.0, ground);
    painter.rect_stroke(label, 6.0, ui.visuals().window_stroke, outside);
    let swatch = label.left_center() + vec2(15.0, 0.0);
    painter.circle(
        swatch,
        6.0,
        color,
        Stroke::new(1.0, ui.visuals().text_color()),
    );
    let at = pos2(label.left() + 28.0, label.center().y - text.size().y / 2.0);
    painter.galley(at, text, ui.visuals().text_color());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_pixel_under_the_pointer() {
        assert_eq!(pixel_at(vec2(0.0, 0.0), 1.0, [100, 50]), [0, 0]);
        assert_eq!(pixel_at(vec2(12.9, 7.0), 1.0, [100, 50]), [12, 7]);
        assert_eq!(pixel_at(vec2(12.9, 7.0), 1.5, [150, 75]), [19, 10]);
        // The window's far edge is still its last pixel.
        assert_eq!(pixel_at(vec2(100.0, 50.0), 1.0, [100, 50]), [99, 49]);
    }

    /// The colour of the pixel under the pointer is the one its button gets,
    /// and nothing under the still sees the click.
    #[test]
    fn a_click_takes_the_colour_and_nothing_else() {
        let ctx = Context::default();
        let owner = Id::unique("button");
        let window = Rect::from_min_size(Pos2::ZERO, vec2(80.0, 60.0));
        let mut leaked = false;
        // Runs a frame and answers a request for a still.
        let mut run = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(window),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                leaked |= ui
                    .interact(window, Id::unique("under"), Sense::click())
                    .clicked();
                show(ui.ctx(), true);
            });
            // Nothing paints here.
            output.textures_delta.clear();
            for viewport in std::mem::take(&mut output.viewport_output).into_values() {
                for command in viewport.commands {
                    if let egui::ViewportCommand::Screenshot(callback) = command {
                        let pixels = (0..80 * 60)
                            .map(|index| {
                                Color32::from_rgb((index % 80) as u8, (index / 80) as u8, 7)
                            })
                            .collect();
                        callback.complete(Arc::new(ColorImage::new([80, 60], pixels)));
                    }
                }
            }
        };
        let click = |button, pressed| egui::Event::PointerButton {
            pos: pos2(33.4, 21.7),
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for (button, picked) in [
            (
                egui::PointerButton::Primary,
                Some(Color32::from_rgb(33, 21, 7)),
            ),
            (egui::PointerButton::Secondary, None),
        ] {
            start(&ctx, owner);
            assert!(needs_source_pixels(&ctx));
            for _ in 0..8 {
                run(vec![egui::Event::PointerMoved(pos2(33.4, 21.7))]);
            }
            assert!(picking(&ctx) && !needs_source_pixels(&ctx));
            assert_eq!(take(&ctx, owner), None);
            run(vec![click(button, true)]);
            run(vec![click(button, false)]);
            run(Vec::new());
            assert!(!picking(&ctx));
            assert_eq!(take(&ctx, Id::unique("other")), None);
            assert_eq!(take(&ctx, owner), Some(picked));
            assert_eq!(take(&ctx, owner), None, "only once");
        }
        assert!(!leaked);
    }
}

//! The colour picker shared by the annotation tools and Settings.

use crate::eyedropper;
use crate::settings::{hex, parse_hex};
use crate::theme::{Palette, lerp};
use crate::widgets::{ICON_SIZE, Icon, filled_button, hand, icon};
use egui::{self, Color32, Response, Ui, Vec2, pos2, vec2};

pub(crate) const COLORS: [Color32; 7] = [
    Color32::from_rgb(230, 57, 70),
    Color32::from_rgb(255, 159, 28),
    Color32::from_rgb(255, 214, 10),
    Color32::from_rgb(46, 196, 94),
    Color32::from_rgb(30, 144, 255),
    Color32::BLACK,
    Color32::WHITE,
];

/// A round swatch of `color`, its ring brighter while `selected` or hovered.
fn swatch(ui: &mut Ui, color: Color32, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), egui::Sense::click());
    let ring = if selected {
        ui.visuals().selection.stroke
    } else if response.hovered() {
        ui.visuals().widgets.hovered.fg_stroke
    } else {
        // Black on a dark theme shows by its ring alone.
        let ground = ui.visuals().window_fill;
        egui::Stroke::new(1.0, lerp(ground, ui.visuals().text_color(), 0.4))
    };
    let painter = ui.painter();
    painter.circle_filled(rect.center(), 9.0, color);
    painter.circle_stroke(rect.center(), 10.5, ring);
    hand(response)
}

/// One swatch of the current colour, the app's only colour picker: its menu has
/// the presets, a wheel for any other colour, its hex value to type, copy or
/// paste, an eyedropper, and Done.
pub fn color_button(ui: &mut Ui, color: &mut Color32, tip: &str, palette: &Palette) {
    let response = swatch(ui, *color, false).on_hover_text(tip);
    // The eyedropper closed the menu; its colour is shown there.
    if let Some(picked) = eyedropper::take(ui.ctx(), response.id) {
        *color = picked.unwrap_or(*color);
        egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&response));
    }
    egui::Popup::menu(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let presets = ui.horizontal(|ui| {
                for preset in COLORS {
                    if swatch(ui, preset, *color == preset).clicked() {
                        *color = preset;
                        ui.close();
                    }
                }
            });
            // The hue is kept beside the colour: a grey has none to go back to.
            let id = ui.make_persistent_id("picked hue");
            let mut hsva = ui
                .data(|data| data.get_temp::<egui::ecolor::Hsva>(id))
                .filter(|hsva| Color32::from(*hsva) == *color)
                .unwrap_or_else(|| egui::ecolor::Hsva::from(*color));
            // In the middle under the presets.
            let side = (presets.response.rect.width() - 2.0 * WHEEL_RADIUS) / 2.0;
            let wheel = ui.horizontal(|ui| {
                ui.add_space(side);
                ui.vertical(|ui| color_wheel(ui, &mut hsva)).inner
            });
            if wheel.inner {
                *color = Color32::from(hsva);
                ui.data_mut(|data| data.insert_temp(id, hsva));
            }
            ui.add_space(4.0);
            let row = vec2(presets.response.rect.width(), ICON_SIZE);
            let layout = egui::Layout::right_to_left(egui::Align::Center);
            ui.allocate_ui_with_layout(row, layout, |ui| {
                let spacing = ui.spacing_mut();
                spacing.interact_size.y = row.y;
                spacing.button_padding.x = 10.0;
                if filled_button(ui, "Done", palette.accent, palette).clicked() {
                    ui.close();
                }
                let tip = "Pick a colour from the window";
                if icon(ui, Icon::Eyedropper, tip).clicked() {
                    eyedropper::start(ui.ctx(), response.id);
                    ui.close();
                }
                hex_field(ui, color);
            });
        });
}

/// What the hex field holds and the colour it stands for.
#[derive(Clone)]
struct HexText {
    text: String,
    color: Color32,
}

/// A text field with `color` as `#rrggbb`, filling the rest of the row. What is
/// typed or pasted sets the colour once it is one; anything else is dropped
/// when the field is left.
fn hex_field(ui: &mut Ui, color: &mut Color32) {
    let written = |color: Color32| HexText {
        text: hex([color.r(), color.g(), color.b()]),
        color,
    };
    let id = ui.make_persistent_id("hex colour");
    // Written anew when the colour was picked elsewhere in the menu.
    let mut field = ui
        .data(|data| data.get_temp::<HexText>(id))
        .filter(|field| field.color == *color)
        .unwrap_or_else(|| written(*color));
    let ground = lerp(ui.visuals().window_fill, ui.visuals().text_color(), 0.12);
    let response = ui
        .add(
            egui::TextEdit::singleline(&mut field.text)
                .id(id.with("field"))
                .font(egui::TextStyle::Monospace)
                // The usual field colour is the menu's own in some themes.
                .background_color(ground)
                .align(egui::Align2::LEFT_CENTER)
                .min_size(ui.available_size())
                .desired_width(ui.available_width()),
        )
        .on_hover_text("Hex colour: type, copy or paste");
    if response.changed()
        && let Some([red, green, blue]) = parse_hex(&field.text)
    {
        *color = Color32::from_rgb(red, green, blue);
        field.color = *color;
    }
    if response.lost_focus() {
        field = written(*color);
    }
    ui.data_mut(|data| data.insert_temp(id, field));
}

/// How far the colour wheel reaches from its middle.
const WHEEL_RADIUS: f32 = 70.0;

/// A colour wheel: the hue round it, the saturation out from its middle, and
/// a bar under it for the brightness. Returns whether `hsva` changed.
fn color_wheel(ui: &mut Ui, hsva: &mut egui::ecolor::Hsva) -> bool {
    use egui::ecolor::Hsva;
    use std::f32::consts::TAU;
    let mut changed = false;
    let (rect, response) = ui.allocate_exact_size(
        Vec2::splat(2.0 * WHEEL_RADIUS),
        egui::Sense::click_and_drag(),
    );
    let center = rect.center();
    if let Some(pointer) = response.interact_pointer_pos() {
        let offset = pointer - center;
        hsva.h = (-offset.y).atan2(offset.x).rem_euclid(TAU) / TAU;
        hsva.s = (offset.length() / WHEEL_RADIUS).min(1.0);
        // From black every hue would be black again.
        if hsva.v == 0.0 {
            hsva.v = 1.0;
        }
        changed = true;
    }
    // White in the middle, the pure hue round the rim, at full brightness: a
    // dark colour would leave a wheel with nothing to see.
    // A mesh has hard edges, so the rim fades out over one more pixel.
    let feather = 1.0 / ui.pixels_per_point();
    let mut disc = egui::Mesh::default();
    disc.colored_vertex(center, Color32::from(Hsva::new(0.0, 0.0, 1.0, 1.0)));
    const STEPS: u32 = 180;
    for step in 0..=STEPS {
        let hue = step as f32 / STEPS as f32;
        let outward = vec2((hue * TAU).cos(), -(hue * TAU).sin());
        let rim = Color32::from(Hsva::new(hue, 1.0, 1.0, 1.0));
        disc.colored_vertex(center + WHEEL_RADIUS * outward, rim);
        disc.colored_vertex(
            center + (WHEEL_RADIUS + feather) * outward,
            Color32::TRANSPARENT,
        );
    }
    for step in 0..STEPS {
        let (rim, next) = (2 * step + 1, 2 * step + 3);
        disc.add_triangle(0, rim, next);
        disc.add_triangle(rim, rim + 1, next);
        disc.add_triangle(rim + 1, next + 1, next);
    }
    let painter = ui.painter();
    painter.add(disc);
    let border = egui::Stroke::new(
        2.0,
        lerp(ui.visuals().window_fill, ui.visuals().text_color(), 0.6),
    );
    painter.circle_stroke(center, WHEEL_RADIUS, border);
    let marker = center + hsva.s * WHEEL_RADIUS * vec2((hsva.h * TAU).cos(), -(hsva.h * TAU).sin());
    painter.circle_filled(marker, 5.0, Color32::from(*hsva));
    painter.circle_stroke(marker, 6.0, egui::Stroke::new(1.5, Color32::WHITE));
    painter.circle_stroke(marker, 7.0, egui::Stroke::new(1.0, Color32::BLACK));

    let (bar, bar_response) = ui.allocate_exact_size(
        vec2(2.0 * WHEEL_RADIUS, 14.0),
        egui::Sense::click_and_drag(),
    );
    if let Some(pointer) = bar_response.interact_pointer_pos() {
        hsva.v = ((pointer.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
        changed = true;
    }
    let mut gradient = egui::Mesh::default();
    let bright = Color32::from(Hsva::new(hsva.h, hsva.s, 1.0, 1.0));
    gradient.colored_vertex(bar.left_top(), Color32::BLACK);
    gradient.colored_vertex(bar.right_top(), bright);
    gradient.colored_vertex(bar.right_bottom(), bright);
    gradient.colored_vertex(bar.left_bottom(), Color32::BLACK);
    gradient.add_triangle(0, 1, 2);
    gradient.add_triangle(0, 2, 3);
    let painter = ui.painter();
    painter.add(gradient);
    painter.rect_stroke(bar, 2.0, border, egui::StrokeKind::Middle);
    let knob = pos2(bar.left() + hsva.v * bar.width(), bar.center().y);
    painter.circle_stroke(knob, 6.0, egui::Stroke::new(1.5, Color32::WHITE));
    painter.circle_stroke(knob, 7.0, egui::Stroke::new(1.0, Color32::BLACK));
    changed
}

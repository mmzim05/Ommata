//! How the crop and rotate tools look and take input: the overlay drawn over
//! the picture, the rotate, flip and crop buttons, and the aspect row. The
//! rules they follow are in `crop`; the app only decides when they show.

use crate::crop::{ASPECTS, CropTool, Grab, grab_at};
use crate::theme::Palette;
use crate::widgets::{Icon, filled_button, hand, icon, icon_toggle};
use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Pos2, Rect, Stroke, pos2, vec2};

/// How close to an edge (in points) a press grabs it.
const HIT: f32 = 12.0;

/// What a click in the edit bar asks for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum EditAction {
    RotateLeft,
    RotateRight,
    Flip,
    ToggleCrop,
}

/// The hover text of each edit button, with its key.
pub struct EditTips<'a> {
    pub rotate_left: &'a str,
    pub rotate_right: &'a str,
    pub flip: &'a str,
    pub crop: &'a str,
}

/// Rotate left and right: the part of the edit bar videos have too.
pub fn rotate_buttons(ui: &mut egui::Ui, tips: &EditTips) -> Option<EditAction> {
    let mut action = None;
    if icon(ui, Icon::RotateLeft, tips.rotate_left).clicked() {
        action = Some(EditAction::RotateLeft);
    }
    if icon(ui, Icon::RotateRight, tips.rotate_right).clicked() {
        action = Some(EditAction::RotateRight);
    }
    action
}

/// The edit bar's buttons for a photo; `cropping` lights the crop button.
pub fn edit_buttons(ui: &mut egui::Ui, tips: &EditTips, cropping: bool) -> Option<EditAction> {
    let mut action = rotate_buttons(ui, tips);
    if icon(ui, Icon::Flip, tips.flip).clicked() {
        action = Some(EditAction::Flip);
    }
    if icon_toggle(ui, Icon::Crop, cropping, tips.crop).clicked() {
        action = Some(EditAction::ToggleCrop);
    }
    action
}

/// What a click in the crop controls asks for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CropChoice {
    Aspect(Option<f32>),
    Cancel,
    Done,
}

/// The aspect ratios, Cancel and Done, shown while cropping.
pub fn crop_controls(
    ui: &mut egui::Ui,
    aspect: Option<f32>,
    palette: &Palette,
) -> Option<CropChoice> {
    let mut choice = None;
    for (label, option) in ASPECTS {
        if hand(ui.selectable_label(aspect == option, label)).clicked() {
            choice = Some(CropChoice::Aspect(option));
        }
    }
    ui.separator();
    if ui.button("Cancel").clicked() {
        choice = Some(CropChoice::Cancel);
    }
    if filled_button(ui, "Done", palette.accent, palette).clicked() {
        choice = Some(CropChoice::Done);
    }
    choice
}

/// Take the pointer's drag on the picture shown at `image` into `tool`, and
/// draw the crop over it. `rotated` is the turned picture's size in pixels.
pub fn overlay(
    ui: &mut egui::Ui,
    tool: &mut CropTool,
    image: Rect,
    response: &egui::Response,
    rotated: [usize; 2],
    palette: &Palette,
) {
    let pixel_aspect = rotated[0] as f32 / rotated[1] as f32;
    let to_screen =
        |point: Pos2| image.min + vec2(point.x * image.width(), point.y * image.height());
    let to_norm = |point: Pos2| {
        pos2(
            (point.x - image.min.x) / image.width(),
            (point.y - image.min.y) / image.height(),
        )
    };
    let screen_rect =
        |tool: &CropTool| Rect::from_min_max(to_screen(tool.rect.min), to_screen(tool.rect.max));
    let screen = screen_rect(tool);

    // egui reports a drag only after the pointer has moved a few pixels;
    // decide what it grabs from where the button went down, which is where
    // the hover cursor was showing.
    let press = ui.input(|input| input.pointer.press_origin());
    if response.drag_started()
        && let Some(pointer) = press.or(response.interact_pointer_pos())
    {
        tool.begin(grab_at(screen, pointer, HIT), to_norm(pointer));
    }
    if tool.grab().is_some()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        tool.drag_to(to_norm(pointer), pixel_aspect);
    }
    if response.drag_stopped() {
        tool.end();
    }

    paint(ui, tool, image, screen_rect(tool), rotated, palette);

    // While dragging, keep the cursor of what the drag does.
    let hover = tool.grab().or_else(|| {
        response
            .hover_pos()
            .map(|pointer| grab_at(screen_rect(tool), pointer, HIT))
    });
    if let Some(grab) = hover {
        ui.ctx().set_cursor_icon(cursor(grab));
    }
}

/// Dim outside, frame, thirds, handles and the size in pixels.
fn paint(
    ui: &egui::Ui,
    tool: &CropTool,
    image: Rect,
    screen: Rect,
    rotated: [usize; 2],
    palette: &Palette,
) {
    let dim = Color32::from_black_alpha(150);
    let clipped = ui.painter().with_clip_rect(image);
    let outside = [
        Rect::from_min_max(image.min, pos2(image.max.x, screen.min.y)),
        Rect::from_min_max(pos2(image.min.x, screen.max.y), image.max),
        Rect::from_min_max(
            pos2(image.min.x, screen.min.y),
            pos2(screen.min.x, screen.max.y),
        ),
        Rect::from_min_max(
            pos2(screen.max.x, screen.min.y),
            pos2(image.max.x, screen.max.y),
        ),
    ];
    for band in outside {
        clipped.rect_filled(band, 0.0, dim);
    }
    let thin = Stroke::new(1.0, Color32::from_white_alpha(70));
    for third in [1.0 / 3.0, 2.0 / 3.0] {
        let x = screen.min.x + screen.width() * third;
        let y = screen.min.y + screen.height() * third;
        clipped.line_segment([pos2(x, screen.min.y), pos2(x, screen.max.y)], thin);
        clipped.line_segment([pos2(screen.min.x, y), pos2(screen.max.x, y)], thin);
    }
    let painter = ui.painter();
    painter.rect_stroke(
        screen,
        0.0,
        Stroke::new(1.5, palette.accent),
        egui::StrokeKind::Middle,
    );
    for corner in [
        screen.left_top(),
        screen.right_top(),
        screen.left_bottom(),
        screen.right_bottom(),
    ] {
        painter.circle_filled(corner, 5.0, palette.accent);
    }
    let label = format!(
        "{} × {}",
        (tool.rect.width() * rotated[0] as f32).round(),
        (tool.rect.height() * rotated[1] as f32).round()
    );
    painter.text(
        screen.center_bottom() + vec2(0.0, 14.0),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(12.0),
        palette.fg,
    );
}

fn cursor(grab: Grab) -> CursorIcon {
    match grab {
        Grab::Move => CursorIcon::Grab,
        Grab::New => CursorIcon::Crosshair,
        Grab::Edge {
            left,
            right,
            top,
            bottom,
        } => match (left || right, top || bottom) {
            (true, true) if (left && top) || (right && bottom) => CursorIcon::ResizeNwSe,
            (true, true) => CursorIcon::ResizeNeSw,
            (true, false) => CursorIcon::ResizeHorizontal,
            _ => CursorIcon::ResizeVertical,
        },
    }
}

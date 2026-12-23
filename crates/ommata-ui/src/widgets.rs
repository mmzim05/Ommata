//! Small hand-drawn widgets shared by the app and the tag bar: vector icons,
//! icon buttons, the pointing-hand cursor and the keyboard focus ring.

use crate::theme::{Palette, lerp};
use egui::{
    self, Color32, CornerRadius, CursorIcon, Pos2, Rect, Sense, Shape, Stroke, Vec2, pos2, vec2,
};

/// Show the pointing hand over a clickable widget egui leaves at the arrow.
pub fn hand(response: egui::Response) -> egui::Response {
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Outline a hand-drawn widget while it has keyboard focus (Tab), as egui
/// does for its own.
pub fn focus_ring(ui: &egui::Ui, response: &egui::Response) {
    if response.has_focus() {
        let stroke = Stroke::new(1.5, ui.visuals().selection.stroke.color);
        ui.painter().rect_stroke(
            response.rect.expand(2.0),
            CornerRadius::same(8),
            stroke,
            egui::StrokeKind::Outside,
        );
    }
}

/// The side of an icon button.
pub const ICON_SIZE: f32 = 28.0;

#[derive(Clone, Copy)]
pub enum Icon {
    Play,
    Pause,
    RotateLeft,
    RotateRight,
    Flip,
    Crop,
    Trash,
    Fullscreen,
    ExitFullscreen,
    Volume,
    Muted,
    Settings,
    Trim,
    Tag,
    /// A circle with a slash: the file is rejected.
    Reject,
    Help,
    /// A tick: something is already done.
    Check,
    /// A screen with two lines of text: subtitles.
    Subtitles,
    /// A screen with a play triangle: the slideshow.
    Slideshow,
    /// A frame split in two, one half filled: two files side by side.
    Compare,
    /// Two chain links: the two pictures zoom and pan together.
    Link,
    Close,
    /// Chevrons: the file before and the one after.
    Previous,
    Next,
    /// A pen nib: the annotation tools.
    Markup,
    /// A pencil: the freehand tool.
    Pencil,
    Highlighter,
    /// A diagonal line.
    LineTool,
    /// A square and a circle.
    ShapeTool,
    /// An eraser block: rubs out part of a mark.
    Eraser,
    /// A cross over a mark: removes a whole mark.
    ObjectEraser,
    /// A hooked arrow back, and forward.
    Undo,
    Redo,
}

/// Icons are drawn as vector paths: no icon font to ship, crisp at any scale.
pub fn icon(ui: &mut egui::Ui, icon: Icon, tip: &str) -> egui::Response {
    icon_toggle(ui, icon, false, tip)
}

/// Icon button that stays highlighted while `selected` (a mode is on).
pub fn icon_toggle(ui: &mut egui::Ui, icon: Icon, selected: bool, tip: &str) -> egui::Response {
    icon_button(ui, icon, selected, None, tip)
}

/// Icon button drawn in `color` instead of the text colour, when given.
pub fn icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    selected: bool,
    color: Option<Color32>,
    tip: &str,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(ICON_SIZE), Sense::click());
    let visuals = ui.style().interact(&response);
    if selected {
        let fill = ui.visuals().selection.bg_fill;
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), visuals.weak_bg_fill);
    }
    let color = color.unwrap_or(visuals.fg_stroke.color);
    paint_icon(ui.painter(), icon, rect.center(), color);
    focus_ring(ui, &response);
    hand(response).on_hover_text(tip)
}

/// Like `icon_toggle`, with a word in place of the icon.
pub fn text_toggle(ui: &mut egui::Ui, text: &str, selected: bool, tip: &str) -> egui::Response {
    let galley = label_galley(ui, text);
    let size = vec2(galley.size().x + 2.0 * LABEL_GAP, ICON_SIZE);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, text)
    });
    let visuals = ui.style().interact(&response);
    if selected {
        let fill = ui.visuals().selection.bg_fill;
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), visuals.weak_bg_fill);
    }
    let at = rect.center() - galley.size() / 2.0;
    ui.painter().galley(at, galley, visuals.fg_stroke.color);
    focus_ring(ui, &response);
    hand(response).on_hover_text(tip)
}

/// Width of the arrow that opens a button's list.
const ARROW_WIDTH: f32 = 12.0;
/// The gap between a button's icon and its text, and beside a text alone.
const LABEL_GAP: f32 = 8.0;

/// How a button with a list behaves.
pub struct ListButton<'a> {
    /// Text beside the icon, when the user wants labels.
    pub label: Option<&'a str>,
    /// The least width the label takes.
    pub label_room: f32,
    pub selected: bool,
    pub tip: &'a str,
    /// A click anywhere on the button opens the list (a choice of a value).
    /// Otherwise only its arrow does, and a click elsewhere is the button's
    /// own (a tool to pick).
    pub whole: bool,
}

/// Icon button with its `label` beside it, when given.
pub fn label_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: Option<&str>,
    selected: bool,
    tip: &str,
) -> egui::Response {
    let paint = |painter: &egui::Painter, center, color| paint_icon(painter, icon, center, color);
    hand(draw_button(
        ui,
        paint,
        label.map(|text| (text, 0.0)),
        selected,
        false,
    ))
    .on_hover_text(tip)
}

/// A button with a list under it: the arrow, or a right click anywhere on the
/// button, opens `list`. Returns whether the button itself was clicked.
pub fn list_button(
    ui: &mut egui::Ui,
    paint: impl FnOnce(&egui::Painter, Pos2, Color32),
    button: ListButton,
    list: impl FnOnce(&mut egui::Ui),
) -> bool {
    let label = button.label.map(|text| (text, button.label_room));
    let response = draw_button(ui, paint, label, button.selected, true);
    let response = hand(response).on_hover_text(button.tip);
    let on_arrow = response
        .interact_pointer_pos()
        .is_some_and(|pos| pos.x >= response.rect.right() - ARROW_WIDTH);
    let opens = response.clicked() && (button.whole || on_arrow);
    let command = if response.secondary_clicked() {
        Some(egui::SetOpenCommand::Bool(true))
    } else {
        opens.then_some(egui::SetOpenCommand::Toggle)
    };
    egui::Popup::menu(&response).open_memory(command).show(list);
    response.clicked() && !opens
}

/// One entry of a button's list: an icon and its text, lit while `selected`.
pub fn icon_item(
    ui: &mut egui::Ui,
    paint: impl FnOnce(&egui::Painter, Pos2, Color32),
    text: &str,
    selected: bool,
) -> egui::Response {
    let galley = label_galley(ui, text);
    // Every entry as wide as the widest, which the list learns as it draws.
    let need = ICON_SIZE + galley.size().x + 2.0 * LABEL_GAP;
    let id = ui.scope_id().with("entry width");
    let known: f32 = ui.data(|data| data.get_temp(id)).unwrap_or(0.0);
    if need > known {
        ui.data_mut(|data| data.insert_temp(id, need));
        ui.ctx().request_repaint();
    }
    let width = need.max(known);
    let (rect, response) = ui.allocate_exact_size(vec2(width, ICON_SIZE), Sense::click());
    let visuals = ui.style().interact(&response);
    if selected {
        let fill = ui.visuals().selection.bg_fill;
        ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), visuals.weak_bg_fill);
    }
    let color = visuals.fg_stroke.color;
    paint(
        ui.painter(),
        pos2(rect.left() + ICON_SIZE / 2.0, rect.center().y),
        color,
    );
    let at = pos2(
        rect.left() + ICON_SIZE,
        rect.center().y - galley.size().y / 2.0,
    );
    ui.painter().galley(at, galley, color);
    hand(response)
}

/// The width of `text` as a button's label.
pub fn label_width(ui: &egui::Ui, text: &str) -> f32 {
    label_galley(ui, text).size().x
}

fn label_galley(ui: &egui::Ui, text: &str) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::TextStyle::Button.resolve(ui.style()),
        Color32::PLACEHOLDER,
    )
}

/// The button of an icon, its optional text (with the least width that takes)
/// and optional arrow.
fn draw_button(
    ui: &mut egui::Ui,
    paint: impl FnOnce(&egui::Painter, Pos2, Color32),
    label: Option<(&str, f32)>,
    selected: bool,
    arrow: bool,
) -> egui::Response {
    let galley = label.map(|(text, room)| (label_galley(ui, text), room));
    let text_width = galley
        .as_ref()
        .map_or(0.0, |(galley, room)| galley.size().x.max(*room) + LABEL_GAP);
    let arrow_width = if arrow { ARROW_WIDTH } else { 0.0 };
    let size = vec2(ICON_SIZE + text_width + arrow_width, ICON_SIZE);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let visuals = ui.style().interact(&response);
    if selected {
        let fill = ui.visuals().selection.bg_fill;
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), visuals.weak_bg_fill);
    }
    let color = visuals.fg_stroke.color;
    paint(
        ui.painter(),
        pos2(rect.left() + ICON_SIZE / 2.0, rect.center().y),
        color,
    );
    if let Some((galley, _)) = galley {
        let at = pos2(
            rect.left() + ICON_SIZE - 4.0,
            rect.center().y - galley.size().y / 2.0,
        );
        ui.painter().galley(at, galley, color);
    }
    if arrow {
        let weak = if response.hovered() {
            color
        } else {
            ui.visuals().weak_text_color()
        };
        let center = pos2(
            rect.right() - ARROW_WIDTH / 2.0 - 1.0,
            rect.center().y + 5.0,
        );
        ui.painter().add(Shape::convex_polygon(
            vec![
                center + vec2(-3.0, -1.5),
                center + vec2(3.0, -1.5),
                center + vec2(0.0, 2.0),
            ],
            weak,
            Stroke::NONE,
        ));
    }
    focus_ring(ui, &response);
    response
}

/// Draw `icon` centred on `center`, about 16 px across.
pub fn paint_icon(painter: &egui::Painter, icon: Icon, center: Pos2, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    let at = |x: f32, y: f32| center + vec2(x, y);
    let arc = |clockwise: bool| {
        // 270° arc with an arrowhead at its open end.
        let radius = 6.0_f32;
        let (first, last) = (-0.25 * std::f32::consts::PI, 1.25 * std::f32::consts::PI);
        let points: Vec<Pos2> = (0..=24)
            .map(|i| {
                let angle = first + (last - first) * i as f32 / 24.0;
                let x = if clockwise { -angle.cos() } else { angle.cos() };
                at(x * radius, -angle.sin() * radius)
            })
            .collect();
        let end = points[0];
        painter.add(Shape::line(points, stroke));
        let side = if clockwise { 1.0 } else { -1.0 };
        painter.add(Shape::convex_polygon(
            vec![
                end + vec2(-3.5 * side, -3.5),
                end + vec2(1.5 * side, -0.5),
                end + vec2(-3.0 * side, 1.5),
            ],
            color,
            Stroke::NONE,
        ));
    };
    match icon {
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![at(-4.0, -6.5), at(6.5, 0.0), at(-4.0, 6.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Pause => {
            for x in [-3.5, 3.5] {
                painter.rect_filled(
                    Rect::from_center_size(at(x, 0.0), vec2(3.0, 12.0)),
                    CornerRadius::same(1),
                    color,
                );
            }
        }
        Icon::RotateLeft => arc(true),
        Icon::RotateRight => arc(false),
        Icon::Flip => {
            painter.add(Shape::convex_polygon(
                vec![at(-1.8, -6.0), at(-1.8, 6.0), at(-7.5, 6.0)],
                color,
                Stroke::NONE,
            ));
            painter.add(Shape::closed_line(
                vec![at(1.8, -6.0), at(1.8, 6.0), at(7.5, 6.0)],
                stroke,
            ));
            painter.add(Shape::dashed_line(
                &[at(0.0, -8.0), at(0.0, 8.0)],
                Stroke::new(1.0, color),
                2.0,
                2.0,
            ));
        }
        Icon::Crop => {
            painter.add(Shape::line(
                vec![at(-4.0, -8.0), at(-4.0, 4.0), at(8.0, 4.0)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![at(-8.0, -4.0), at(4.0, -4.0), at(4.0, 8.0)],
                stroke,
            ));
        }
        Icon::Pencil => {
            // A pencil on the diagonal, with the line where its tip begins.
            let outline = vec![
                at(-7.0, 7.0),
                at(-3.3, 6.4),
                at(3.8, -0.6),
                at(0.6, -3.8),
                at(-6.4, 3.3),
            ];
            painter.add(Shape::closed_line(outline, stroke));
            painter.line_segment([at(-3.3, 6.4), at(-6.4, 3.3)], stroke);
        }
        Icon::Markup => {
            // A pen nib, the mark of drawing tools.
            painter.add(Shape::closed_line(
                vec![
                    at(0.0, 8.0),
                    at(-5.0, 1.0),
                    at(-3.0, -5.0),
                    at(3.0, -5.0),
                    at(5.0, 1.0),
                ],
                stroke,
            ));
            painter.line_segment([at(0.0, 8.0), at(0.0, -0.5)], stroke);
            painter.circle_filled(at(0.0, -1.5), 1.5, color);
            painter.line_segment([at(-4.0, -7.5), at(4.0, -7.5)], stroke);
        }
        Icon::Highlighter => {
            // A slanted marker over the line it drew.
            painter.add(Shape::closed_line(
                vec![at(-1.0, -7.5), at(5.5, -1.0), at(1.0, 3.5), at(-5.5, -3.0)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![at(-5.5, -3.0), at(-5.5, 1.0), at(-1.0, 3.5)],
                stroke,
            ));
            painter.rect_filled(
                Rect::from_min_size(at(-7.5, 5.5), vec2(15.0, 3.0)),
                CornerRadius::same(1),
                color.gamma_multiply(0.55),
            );
        }
        Icon::LineTool => {
            painter.line_segment([at(-6.5, 6.5), at(6.5, -6.5)], stroke);
        }
        Icon::ShapeTool => {
            painter.rect_stroke(
                Rect::from_min_size(at(-8.0, -8.0), vec2(10.0, 10.0)),
                CornerRadius::same(1),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.circle_stroke(at(3.0, 3.0), 5.0, stroke);
        }
        Icon::Eraser => {
            // The eraser block every drawing app has, tilted, with its band.
            painter.add(Shape::closed_line(
                vec![at(-7.5, 2.0), at(-0.5, -6.5), at(7.0, -0.5), at(0.0, 8.0)],
                stroke,
            ));
            painter.line_segment([at(-3.5, 5.5), at(3.0, -2.5)], stroke);
            painter.line_segment([at(-3.0, 8.0), at(7.5, 8.0)], Stroke::new(1.2, color));
        }
        Icon::ObjectEraser => {
            // A scribble with a cross beside it: the whole mark goes.
            painter.add(Shape::line(
                (0..=10)
                    .map(|i| {
                        at(
                            -8.0 + 11.0 * i as f32 / 10.0,
                            4.0 + 3.0 * (i as f32 * 1.3).sin(),
                        )
                    })
                    .collect(),
                stroke,
            ));
            painter.line_segment([at(2.0, -7.5), at(8.0, -1.5)], stroke);
            painter.line_segment([at(8.0, -7.5), at(2.0, -1.5)], stroke);
        }
        Icon::Undo | Icon::Redo => {
            // A hooked arrow: out along the top, round the end, back below.
            let side = if matches!(icon, Icon::Undo) {
                1.0
            } else {
                -1.0
            };
            let mut path = vec![at(-5.0 * side, -4.0), at(2.0 * side, -4.0)];
            path.extend((0..=8).map(|i| {
                let angle = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 8.0;
                at((2.0 + 4.0 * angle.cos()) * side, 4.0 * angle.sin())
            }));
            path.push(at(-3.0 * side, 4.0));
            painter.add(Shape::line(path, stroke));
            painter.add(Shape::line(
                vec![
                    at(-2.0 * side, -7.5),
                    at(-5.5 * side, -4.0),
                    at(-2.0 * side, -0.5),
                ],
                stroke,
            ));
        }
        Icon::Slideshow => {
            painter.rect_stroke(
                Rect::from_min_size(at(-8.0, -6.5), vec2(16.0, 13.0)),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.add(Shape::convex_polygon(
                vec![at(-2.0, -3.0), at(3.5, 0.0), at(-2.0, 3.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Compare => {
            painter.rect_filled(
                Rect::from_min_max(at(0.0, -6.5), at(8.0, 6.5)),
                CornerRadius::same(2),
                color.gamma_multiply(0.45),
            );
            painter.rect_stroke(
                Rect::from_min_max(at(-8.0, -6.5), at(8.0, 6.5)),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment([at(0.0, -6.5), at(0.0, 6.5)], stroke);
        }
        Icon::Link => {
            for x in [-3.4, 3.4] {
                painter.rect_stroke(
                    Rect::from_center_size(at(x, 0.0), vec2(9.0, 6.5)),
                    CornerRadius::same(3),
                    stroke,
                    egui::StrokeKind::Middle,
                );
            }
        }
        Icon::Previous | Icon::Next => {
            let reach = if matches!(icon, Icon::Next) {
                3.0
            } else {
                -3.0
            };
            let points = vec![at(-reach, -5.5), at(reach, 0.0), at(-reach, 5.5)];
            painter.add(Shape::line(points, stroke));
        }
        Icon::Close => {
            for side in [-1.0, 1.0] {
                painter.line_segment([at(-5.0 * side, -5.0), at(5.0 * side, 5.0)], stroke);
            }
        }
        Icon::Trash => {
            painter.line_segment([at(-6.5, -4.5), at(6.5, -4.5)], stroke);
            painter.add(Shape::line(
                vec![at(-2.5, -4.5), at(-2.5, -7.0), at(2.5, -7.0), at(2.5, -4.5)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![at(-5.0, -4.5), at(-4.0, 7.0), at(4.0, 7.0), at(5.0, -4.5)],
                stroke,
            ));
            for x in [-1.5, 1.5] {
                painter.line_segment([at(x, -1.5), at(x, 4.0)], Stroke::new(1.2, color));
            }
        }
        Icon::ExitFullscreen => {
            // The corners turned inward.
            for (x_sign, y_sign) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let corner = at(3.0 * x_sign, 3.0 * y_sign);
                painter.add(Shape::line(
                    vec![
                        corner + vec2(0.0, 4.0 * y_sign),
                        corner,
                        corner + vec2(4.0 * x_sign, 0.0),
                    ],
                    stroke,
                ));
            }
        }
        Icon::Fullscreen => {
            for (x_sign, y_sign) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let corner = at(7.0 * x_sign, 7.0 * y_sign);
                painter.add(Shape::line(
                    vec![
                        corner - vec2(0.0, 4.0 * y_sign),
                        corner,
                        corner - vec2(4.0 * x_sign, 0.0),
                    ],
                    stroke,
                ));
            }
        }
        Icon::Trim => {
            // Scissors: two finger loops, blades crossing above them.
            for side in [-1.0, 1.0] {
                painter.circle_stroke(at(4.0 * side, 5.0), 2.6, stroke);
                painter.line_segment([at(2.4 * side, 3.0), at(-4.5 * side, -7.5)], stroke);
            }
        }
        Icon::Tag => {
            // A luggage tag: pointed on the right, with its hole.
            let outline = vec![
                at(-7.0, -5.0),
                at(2.0, -5.0),
                at(7.5, 0.0),
                at(2.0, 5.0),
                at(-7.0, 5.0),
            ];
            painter.add(Shape::closed_line(outline, stroke));
            painter.circle_stroke(at(2.0, 0.0), 1.4, stroke);
        }
        Icon::Reject => {
            painter.circle_stroke(center, 7.0, stroke);
            painter.line_segment([at(-4.9, 4.9), at(4.9, -4.9)], stroke);
        }
        Icon::Check => {
            let stroke = Stroke::new(2.2, color);
            painter.add(Shape::line(
                vec![at(-5.5, 0.5), at(-1.5, 4.5), at(6.0, -4.5)],
                stroke,
            ));
        }
        Icon::Help => {
            painter.circle_stroke(center, 7.5, stroke);
            // A drawn "?" in the same stroke as the ring: a hook over the
            // top, a short stem, and a dot.
            let hook: Vec<Pos2> = (0..=10)
                .map(|step| {
                    let angle = -std::f32::consts::PI * (1.0 - 1.25 * step as f32 / 10.0);
                    at(2.6 * angle.cos(), -2.0 + 2.6 * angle.sin())
                })
                .chain([at(0.0, 1.4), at(0.0, 2.0)])
                .collect();
            painter.add(Shape::line(hook, stroke));
            painter.circle_filled(at(0.0, 4.4), 1.1, color);
        }
        Icon::Settings => {
            painter.circle_stroke(center, 3.0, stroke);
            for i in 0..8 {
                let angle = i as f32 * std::f32::consts::FRAC_PI_4;
                let direction = vec2(angle.cos(), angle.sin());
                let tooth = [center + direction * 5.5, center + direction * 8.0];
                painter.line_segment(tooth, Stroke::new(2.4, color));
            }
            painter.circle_stroke(center, 6.0, stroke);
        }
        Icon::Subtitles => {
            painter.rect_stroke(
                Rect::from_center_size(center, vec2(17.0, 13.0)),
                2.5,
                stroke,
                egui::StrokeKind::Middle,
            );
            for (y, gap) in [(0.5, 1.5), (3.5, -1.5)] {
                painter.line_segment([at(-5.0, y), at(gap - 1.0, y)], stroke);
                painter.line_segment([at(gap + 1.0, y), at(5.0, y)], stroke);
            }
        }
        Icon::Volume | Icon::Muted => {
            painter.add(Shape::convex_polygon(
                vec![
                    at(-7.5, -2.5),
                    at(-4.5, -2.5),
                    at(0.0, -6.5),
                    at(0.0, 6.5),
                    at(-4.5, 2.5),
                    at(-7.5, 2.5),
                ],
                color,
                Stroke::NONE,
            ));
            if matches!(icon, Icon::Muted) {
                painter.line_segment([at(3.0, -3.0), at(8.0, 3.0)], stroke);
                painter.line_segment([at(3.0, 3.0), at(8.0, -3.0)], stroke);
            } else {
                for radius in [4.0_f32, 7.5] {
                    let points: Vec<Pos2> = (0..=12)
                        .map(|i| {
                            let angle = -0.9 + 1.8 * i as f32 / 12.0;
                            at(angle.cos() * radius, angle.sin() * radius)
                        })
                        .collect();
                    painter.add(Shape::line(points, stroke));
                }
            }
        }
    }
}

/// A button filled with `fill` (accent or danger). egui keeps a custom fill
/// the same on hover, so this one lightens on hover and darkens when pressed.
pub fn filled_button(
    ui: &mut egui::Ui,
    text: impl Into<String>,
    fill: Color32,
    palette: &Palette,
) -> egui::Response {
    let text = egui::RichText::new(text.into()).color(palette.bg);
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let padding = ui.spacing().button_padding;
    let size = vec2(
        galley.size().x + 2.0 * padding.x,
        (galley.size().y + 2.0 * padding.y).max(ui.spacing().interact_size.y),
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fill = if response.is_pointer_button_down_on() {
        lerp(fill, Color32::BLACK, 0.15)
    } else if response.hovered() {
        lerp(fill, Color32::WHITE, 0.15)
    } else {
        fill
    };
    let radius = ui.visuals().widgets.inactive.corner_radius;
    ui.painter().rect_filled(rect, radius, fill);
    let text_pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(text_pos, galley, palette.bg);
    focus_ring(ui, &response);
    hand(response)
}

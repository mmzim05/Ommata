//! The annotation tools on screen: the tool bar, drawing with the pointer, and
//! the layer drawn over the photo. The marks themselves live in `annotate`.

use crate::widgets::{Icon, hand, icon_toggle};
use egui::{
    self, Color32, CursorIcon, Pos2, Rect, Response, TextureHandle, TextureOptions, Ui, pos2, vec2,
};
use ommata_core::annotate::{self, End, Item, Layer, LineStyle, Pen, ShapeKind};
use ommata_core::bitmap::Bitmap;
use ommata_core::picture::Edit;
use std::path::{Path, PathBuf};

/// A pointer move shorter than this (screen points) adds no point to a stroke.
const MIN_STEP: f32 = 1.5;
/// A line or shape dragged shorter than this is not kept.
const MIN_DRAG: f32 = 3.0;
/// How near the pointer must be to a mark to rub it out whole (screen points).
const PICK_REACH: f32 = 6.0;
/// The highlighter's opacity: strong enough to see, light enough to read through.
const HIGHLIGHT_OPACITY: f32 = 0.4;
/// Widths are shown in thousandths of the photo's shorter side.
const WIDTH_UNIT: f32 = 0.001;
/// Below this much room (screen points) the bar's rows wrap.
const NARROW: f32 = 600.0;
const COLORS: [Color32; 7] = [
    Color32::from_rgb(230, 57, 70),
    Color32::from_rgb(255, 159, 28),
    Color32::from_rgb(255, 214, 10),
    Color32::from_rgb(46, 196, 94),
    Color32::from_rgb(30, 144, 255),
    Color32::BLACK,
    Color32::WHITE,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Pencil,
    Highlighter,
    Line,
    Shape,
    /// Takes a whole mark away with one click.
    Eraser,
    /// Rubs out the part of the marks under the brush.
    Rub,
}

/// Tools that share one button in the bar, with the others in its menu.
const DRAW: [Tool; 3] = [Tool::Pencil, Tool::Line, Tool::Shape];
const ERASE: [Tool; 2] = [Tool::Eraser, Tool::Rub];

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Tool::Pencil => "Pencil",
            Tool::Highlighter => "Highlighter",
            Tool::Line => "Line and arrow",
            Tool::Shape => "Shape",
            Tool::Eraser => "Object eraser",
            Tool::Rub => "Rubber",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Tool::Pencil => Icon::Pencil,
            Tool::Highlighter => Icon::Highlighter,
            Tool::Line => Icon::LineTool,
            Tool::Shape => Icon::ShapeTool,
            Tool::Eraser => Icon::Eraser,
            Tool::Rub => Icon::Rub,
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Tool::Pencil => "Pencil",
            Tool::Highlighter => "Highlighter",
            Tool::Line => "Line and arrow (Shift snaps the angle)",
            Tool::Shape => "Shape (Shift keeps it square)",
            Tool::Eraser => "Eraser: remove a whole mark",
            Tool::Rub => "Rubber: rub out part of a mark",
        }
    }
}

/// What the bar asks the app to do with the layer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Undo,
    Redo,
}

/// How a photo is mapped onto the screen: what the layer is drawn through.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct View {
    /// Where the (cropped) photo is on screen.
    pub rect: Rect,
    /// The part of the turned and flipped photo that is shown, normalized.
    pub crop: Rect,
    /// Turns and flip; its own crop is `crop`.
    pub edit: Edit,
    /// Pixel size of the photo as decoded.
    pub size: [usize; 2],
}

impl View {
    /// Where a point of the photo (normalized, as decoded) is on screen.
    pub fn screen_at(&self, point: Pos2) -> Pos2 {
        let shown = self.edit.to_edited(point);
        let along = (shown - self.crop.min) / self.crop.size();
        self.rect.min + vec2(along.x * self.rect.width(), along.y * self.rect.height())
    }

    /// The point of the photo (normalized, as decoded) under a screen position.
    pub fn photo_at(&self, screen: Pos2) -> Pos2 {
        let along = (screen - self.rect.min) / self.rect.size();
        let shown = self.crop.min + vec2(along.x * self.crop.width(), along.y * self.crop.height());
        self.edit.to_uv(shown)
    }

    /// Screen points per photo pixel.
    fn scale(&self) -> f32 {
        let turned = self.edit.rotated_size(self.size);
        self.rect.width() / (self.crop.width() * turned[0] as f32)
    }

    fn short_side(&self) -> f32 {
        self.size[0].min(self.size[1]) as f32
    }
}

/// A mark being drawn, and where the pointer began and is now (on screen).
struct Draft {
    item: Item,
    anchor: Pos2,
    last: Pos2,
}

/// What the layer looked like when it was last drawn, to draw it again only
/// when it changed.
#[derive(PartialEq)]
struct Drawn {
    path: PathBuf,
    revision: u64,
    draft: u64,
    view: View,
    shown: Rect,
    scale: f32,
}

pub struct Markup {
    /// The annotation tools are on.
    pub on: bool,
    pub tool: Tool,
    /// What the Draw and Erase buttons last chose: the button shows it and a
    /// click picks it, so the buttons never move.
    draw_tool: Tool,
    erase_tool: Tool,
    color: Color32,
    opacity: f32,
    pencil_width: f32,
    line_width: f32,
    highlighter_width: f32,
    rub_width: f32,
    pub style: LineStyle,
    pub start: End,
    pub end: End,
    shape: ShapeKind,
    filled: bool,
    fill: Color32,
    draft: Option<Draft>,
    draft_revision: u64,
    /// The pointer is down and drawing or erasing.
    active: bool,
    /// The whole-mark eraser has begun a step on the layer.
    stepping: bool,
    drawn: Option<(Drawn, TextureHandle)>,
}

impl Default for Markup {
    fn default() -> Self {
        Self {
            on: false,
            tool: Tool::Pencil,
            draw_tool: Tool::Pencil,
            erase_tool: Tool::Eraser,
            color: COLORS[0],
            opacity: 1.0,
            pencil_width: 5.0 * WIDTH_UNIT,
            line_width: 5.0 * WIDTH_UNIT,
            highlighter_width: 30.0 * WIDTH_UNIT,
            rub_width: 20.0 * WIDTH_UNIT,
            style: LineStyle::Solid,
            start: End::None,
            end: End::Arrow,
            shape: ShapeKind::Rectangle,
            filled: false,
            fill: COLORS[2],
            draft: None,
            draft_revision: 0,
            active: false,
            stepping: false,
            drawn: None,
        }
    }
}

impl Markup {
    /// Drop what is half drawn.
    pub fn cancel(&mut self) {
        self.draft = None;
        self.active = false;
        self.stepping = false;
    }

    /// Whether something is half drawn.
    pub fn drawing(&self) -> bool {
        self.draft.is_some() || self.stepping
    }

    fn pen(&self) -> Pen {
        Pen {
            color: with_opacity(self.color, self.opacity),
            width: match self.tool {
                Tool::Line | Tool::Shape => self.line_width,
                _ => self.pencil_width,
            },
            style: if matches!(self.tool, Tool::Line | Tool::Shape) {
                self.style
            } else {
                LineStyle::Solid
            },
        }
    }

    // ---- bar -------------------------------------------------------------------

    /// The tools, colours and the options of the tool in use.
    pub fn bar(&mut self, ui: &mut Ui, can_undo: bool, can_redo: bool) -> Option<Command> {
        let mut command = None;
        row(ui, |ui| {
            let draw = self.draw_tool;
            self.tool_group(ui, draw, &DRAW);
            self.tool_group(ui, Tool::Highlighter, &[Tool::Highlighter]);
            let erase = self.erase_tool;
            self.tool_group(ui, erase, &ERASE);
            ui.separator();
            let undo = ui.add_enabled(can_undo, egui::Button::new("Undo"));
            if hand(undo).on_hover_text("Undo (Ctrl+Z)").clicked() {
                command = Some(Command::Undo);
            }
            let redo = ui.add_enabled(can_redo, egui::Button::new("Redo"));
            if hand(redo).on_hover_text("Redo (Ctrl+Shift+Z)").clicked() {
                command = Some(Command::Redo);
            }
        });
        row(ui, |ui| self.colors(ui));
        self.options(ui);
        command
    }

    /// One button for a group of tools: it shows the group's current tool and
    /// picks it; a small arrow beside it lists the others.
    fn tool_group(&mut self, ui: &mut Ui, shown: Tool, group: &[Tool]) {
        let selected = group.contains(&self.tool);
        if icon_toggle(ui, shown.icon(), selected, shown.tip()).clicked() {
            self.select(shown);
        }
        if group.len() < 2 {
            return;
        }
        let (rect, response) =
            ui.allocate_exact_size(vec2(14.0, crate::widgets::ICON_SIZE), egui::Sense::click());
        let response = hand(response).on_hover_text("More tools");
        let color = if response.hovered() {
            ui.visuals().strong_text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        let c = rect.center() + vec2(0.0, 6.0);
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                c + vec2(-3.5, -2.0),
                c + vec2(3.5, -2.0),
                c + vec2(0.0, 2.5),
            ],
            color,
            egui::Stroke::NONE,
        ));
        let mut chosen = None;
        egui::Popup::menu(&response).show(|ui| {
            for &tool in group {
                if ui
                    .selectable_label(self.tool == tool, tool.name())
                    .on_hover_text(tool.tip())
                    .clicked()
                {
                    chosen = Some(tool);
                }
            }
        });
        if let Some(tool) = chosen {
            self.select(tool);
        }
    }

    fn select(&mut self, tool: Tool) {
        match tool {
            Tool::Pencil | Tool::Line | Tool::Shape => self.draw_tool = tool,
            Tool::Eraser | Tool::Rub => self.erase_tool = tool,
            Tool::Highlighter => {}
        }
        self.tool = tool;
        self.cancel();
    }

    /// The circle under the pointer: as wide as the mark it will make, or as
    /// far as the object eraser reaches.
    pub fn brush_cursor(&self, ui: &Ui, response: &Response, view: &View) {
        let Some(pos) = ui.input(|i| i.pointer.latest_pos()) else {
            return;
        };
        if !response.hovered() && !self.active {
            return;
        }
        let across = view.scale() * view.short_side();
        let radius = match self.tool {
            Tool::Pencil => self.pencil_width * across / 2.0,
            Tool::Highlighter => self.highlighter_width * across / 2.0,
            Tool::Line | Tool::Shape => self.line_width * across / 2.0,
            Tool::Rub => self.rub_width * across / 2.0,
            Tool::Eraser => PICK_REACH,
        }
        .max(1.5);
        ui.ctx().set_cursor_icon(CursorIcon::None);
        let painter = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("brush cursor"),
        ));
        // Dark outside, light inside: seen on any photo.
        painter.circle_stroke(pos, radius + 0.5, egui::Stroke::new(1.0, Color32::BLACK));
        painter.circle_stroke(pos, radius - 0.5, egui::Stroke::new(1.0, Color32::WHITE));
        if radius < 4.0 {
            painter.circle_filled(pos, 1.0, Color32::WHITE);
        }
    }

    fn colors(&mut self, ui: &mut Ui) {
        for color in COLORS {
            let (rect, response) = ui.allocate_exact_size(vec2(18.0, 18.0), egui::Sense::click());
            let painter = ui.painter();
            painter.circle_filled(rect.center(), 7.0, color);
            let ring = if self.color == color {
                ui.visuals().selection.stroke
            } else {
                egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
            };
            painter.circle_stroke(rect.center(), 8.5, ring);
            if hand(response).clicked() {
                self.color = color;
            }
        }
        let mut custom = self.color;
        if ui.color_edit_button_srgba(&mut custom).changed() {
            self.color = Color32::from_rgb(custom.r(), custom.g(), custom.b());
        }
    }

    fn options(&mut self, ui: &mut Ui) {
        match self.tool {
            Tool::Pencil => row(ui, |ui| {
                width_slider(ui, "Width", &mut self.pencil_width);
                opacity_slider(ui, &mut self.opacity);
            }),
            Tool::Highlighter => row(ui, |ui| {
                width_slider(ui, "Width", &mut self.highlighter_width);
            }),
            Tool::Line => {
                row(ui, |ui| {
                    width_slider(ui, "Width", &mut self.line_width);
                    opacity_slider(ui, &mut self.opacity);
                });
                row(ui, |ui| {
                    style_picker(ui, &mut self.style);
                    end_picker(ui, "Start", &mut self.start);
                    end_picker(ui, "End", &mut self.end);
                });
            }
            Tool::Shape => {
                row(ui, |ui| {
                    width_slider(ui, "Outline", &mut self.line_width);
                    opacity_slider(ui, &mut self.opacity);
                });
                row(ui, |ui| {
                    style_picker(ui, &mut self.style);
                    shape_picker(ui, &mut self.shape);
                    ui.checkbox(&mut self.filled, "Fill");
                    if self.filled {
                        ui.color_edit_button_srgba(&mut self.fill);
                    }
                });
            }
            Tool::Eraser => row(ui, |ui| {
                ui.label("Click a mark to remove it. The photo is never touched.");
            }),
            Tool::Rub => row(ui, |ui| width_slider(ui, "Size", &mut self.rub_width)),
        }
    }

    // ---- pointer ---------------------------------------------------------------

    /// Draw, or erase, with the pointer on the photo.
    pub fn handle(&mut self, ui: &Ui, response: &Response, view: &View, layer: &mut Layer) {
        if response.hovered() && !self.active {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        }
        let down = response.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
        let shift = ui.input(|i| i.modifiers.shift);
        match response.interact_pointer_pos().filter(|_| down) {
            Some(pos) if self.active => self.update(pos, shift, view, layer),
            Some(pos) => {
                self.active = true;
                self.start(pos, view, layer);
            }
            None if self.active => self.finish(layer),
            None => {}
        }
        if self.active {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        }
    }

    fn start(&mut self, pos: Pos2, view: &View, layer: &mut Layer) {
        let point = view.photo_at(pos);
        let pen = self.pen();
        let item = match self.tool {
            Tool::Pencil => Item::Pencil {
                points: vec![point],
                pen,
            },
            Tool::Highlighter => Item::Highlight {
                points: vec![point],
                pen: Pen {
                    color: with_opacity(self.color, HIGHLIGHT_OPACITY),
                    width: self.highlighter_width,
                    style: LineStyle::Solid,
                },
            },
            Tool::Line => Item::Line {
                from: point,
                to: point,
                pen,
                start: self.start,
                end: self.end,
            },
            Tool::Shape => Item::Shape {
                outline: Vec::new(),
                pen,
                fill: self.filled.then(|| self.fill.to_srgba_unmultiplied()),
            },
            Tool::Rub => Item::Erase {
                points: vec![point],
                width: self.rub_width,
            },
            Tool::Eraser => {
                self.pick(pos, view, layer);
                return;
            }
        };
        self.draft = Some(Draft {
            item,
            anchor: pos,
            last: pos,
        });
        self.draft_revision += 1;
    }

    fn update(&mut self, pos: Pos2, shift: bool, view: &View, layer: &mut Layer) {
        if self.tool == Tool::Eraser {
            self.pick(pos, view, layer);
            return;
        }
        let Some(draft) = &mut self.draft else { return };
        match &mut draft.item {
            Item::Pencil { points, .. } | Item::Highlight { points, .. } => {
                if pos.distance(draft.last) < MIN_STEP {
                    return;
                }
                points.push(view.photo_at(pos));
            }
            Item::Erase { points, .. } => {
                if pos.distance(draft.last) < MIN_STEP {
                    return;
                }
                points.push(view.photo_at(pos));
            }
            Item::Line { to, .. } => {
                let end = if shift {
                    annotate::snap_angle(draft.anchor, pos)
                } else {
                    pos
                };
                *to = view.photo_at(end);
                draft.last = end;
                self.draft_revision += 1;
                return;
            }
            Item::Shape { outline, .. } => {
                let end = if shift {
                    annotate::square_up(draft.anchor, pos)
                } else {
                    pos
                };
                let bounds = Rect::from_two_pos(draft.anchor, end);
                *outline = self
                    .shape
                    .outline(bounds)
                    .into_iter()
                    .map(|point| view.photo_at(point))
                    .collect();
                draft.last = end;
                self.draft_revision += 1;
                return;
            }
        }
        draft.last = pos;
        self.draft_revision += 1;
    }

    /// Remove the mark under `pos`, as one step however far the pointer goes.
    fn pick(&mut self, pos: Pos2, view: &View, layer: &mut Layer) {
        if !self.stepping {
            layer.checkpoint();
            self.stepping = true;
        }
        let reach = PICK_REACH / view.scale();
        layer.remove_at(view.photo_at(pos), view.size, reach);
    }

    fn finish(&mut self, layer: &mut Layer) {
        self.active = false;
        if std::mem::take(&mut self.stepping) {
            layer.settle();
        }
        let Some(draft) = self.draft.take() else {
            return;
        };
        self.draft_revision += 1;
        let dragged = draft.anchor.distance(draft.last) >= MIN_DRAG;
        let keep = match &draft.item {
            Item::Line { .. } | Item::Shape { .. } => dragged,
            _ => true,
        };
        if keep {
            layer.push(draft.item);
        }
    }

    // ---- drawing ---------------------------------------------------------------

    /// Draw the layer, and the mark in progress, over the photo. `clip` is the
    /// part of the screen the photo may show in.
    pub fn paint(&mut self, ui: &Ui, path: &Path, layer: Option<&Layer>, view: &View, clip: Rect) {
        let draft = self.draft.as_ref().map(|draft| &draft.item);
        let marks = layer.map_or(0, |layer| layer.items().len()) + usize::from(draft.is_some());
        let visible = view.rect.intersect(clip);
        if marks == 0 || !visible.is_positive() {
            self.drawn = None;
            return;
        }
        let ctx = ui.ctx();
        let ppp = ctx.pixels_per_point();
        let pixels = [
            ((visible.width() * ppp).ceil() as usize).max(1),
            ((visible.height() * ppp).ceil() as usize).max(1),
        ];
        let shown =
            Rect::from_min_size(visible.min, vec2(pixels[0] as f32, pixels[1] as f32) / ppp);
        let state = Drawn {
            path: path.to_path_buf(),
            revision: layer.map_or(0, Layer::revision),
            draft: self.draft_revision,
            view: *view,
            shown,
            scale: ppp,
        };
        if self.drawn.as_ref().is_none_or(|(drawn, _)| *drawn != state) {
            let items: Vec<Item> = layer
                .map_or(&[][..], Layer::items)
                .iter()
                .chain(draft)
                .cloned()
                .collect();
            let map = |point: Pos2| {
                let offset = view.screen_at(point) - shown.min;
                pos2(offset.x * ppp, offset.y * ppp)
            };
            let unit = view.scale() * ppp * view.short_side();
            let Some(image) = annotate::render(&items, pixels, map, unit).map(color_image) else {
                return;
            };
            match self.drawn.take() {
                Some((_, mut texture)) => {
                    texture.set(image, TextureOptions::LINEAR);
                    self.drawn = Some((state, texture));
                }
                None => {
                    let texture = ctx.load_texture("annotations", image, TextureOptions::LINEAR);
                    self.drawn = Some((state, texture));
                }
            }
        }
        if let Some((_, texture)) = &self.drawn {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter()
                .with_clip_rect(clip)
                .image(texture.id(), shown, uv, Color32::WHITE);
        }
    }
}

fn with_opacity(color: Color32, opacity: f32) -> annotate::Rgba {
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    let [red, green, blue, _] = color.to_srgba_unmultiplied();
    [red, green, blue, alpha]
}

fn color_image(bitmap: Bitmap) -> egui::ColorImage {
    let pixels = bitmap
        .pixels
        .iter()
        .map(|&[red, green, blue, alpha]| Color32::from_rgba_premultiplied(red, green, blue, alpha))
        .collect();
    egui::ColorImage::new(bitmap.size, pixels)
}

/// A row of the bar, centred: the width it took last frame says how far to
/// start from the left. In a window too narrow for the bar its items wrap.
pub fn row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    if ui.available_width() < NARROW {
        ui.horizontal_wrapped(add);
        return;
    }
    let id = ui.next_auto_id();
    let known: Option<f32> = ui.data(|data| data.get_temp(id));
    let pad = known.map_or(0.0, |width| ((ui.available_width() - width) / 2.0).max(0.0));
    let mut width = 0.0;
    ui.horizontal(|ui| {
        if pad > 0.0 {
            ui.add_space(pad);
        }
        let start = ui.cursor().left();
        add(ui);
        width = ui.min_rect().right() - start;
    });
    if known.is_none_or(|known| (known - width).abs() > 0.5) {
        ui.data_mut(|data| data.insert_temp(id, width));
        ui.ctx().request_repaint();
    }
}

fn width_slider(ui: &mut Ui, label: &str, width: &mut f32) {
    let mut units = *width / WIDTH_UNIT;
    let slider = egui::Slider::new(&mut units, 1.0..=100.0).text(label);
    if ui.add(slider).changed() {
        *width = units * WIDTH_UNIT;
    }
}

fn opacity_slider(ui: &mut Ui, opacity: &mut f32) {
    let mut percent = *opacity * 100.0;
    let slider = egui::Slider::new(&mut percent, 5.0..=100.0)
        .suffix("%")
        .text("Opacity");
    if ui.add(slider).changed() {
        *opacity = percent / 100.0;
    }
}

fn style_picker(ui: &mut Ui, style: &mut LineStyle) {
    let name = |style: LineStyle| match style {
        LineStyle::Solid => "Solid",
        LineStyle::Dashed => "Dashed",
        LineStyle::Dotted => "Dotted",
    };
    egui::ComboBox::from_id_salt("annotation line style")
        .selected_text(name(*style))
        .show_ui(ui, |ui| {
            for option in [LineStyle::Solid, LineStyle::Dashed, LineStyle::Dotted] {
                ui.selectable_value(style, option, name(option));
            }
        });
}

fn end_picker(ui: &mut Ui, label: &str, end: &mut End) {
    let name = |end: End| match end {
        End::None => "Plain",
        End::Arrow => "Arrow",
        End::OpenArrow => "Open arrow",
        End::Dot => "Dot",
    };
    ui.label(label);
    egui::ComboBox::from_id_salt(("annotation line end", label))
        .selected_text(name(*end))
        .show_ui(ui, |ui| {
            for option in [End::None, End::Arrow, End::OpenArrow, End::Dot] {
                ui.selectable_value(end, option, name(option));
            }
        });
}

fn shape_picker(ui: &mut Ui, shape: &mut ShapeKind) {
    egui::ComboBox::from_id_salt("annotation shape")
        .selected_text(shape.label())
        .show_ui(ui, |ui| {
            for option in ShapeKind::ALL {
                ui.selectable_value(shape, option, option.label());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(turns: u8, flip: bool) -> View {
        View {
            rect: Rect::from_min_max(pos2(10.0, 20.0), pos2(110.0, 70.0)),
            crop: Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            edit: Edit {
                turns,
                flip,
                crop: None,
            },
            size: [100, 50],
        }
    }

    #[test]
    fn the_screen_and_the_photo_map_back_and_forth() {
        for turns in 0..4 {
            for flip in [false, true] {
                let mut view = view(turns, flip);
                view.crop = Rect::from_min_max(pos2(0.1, 0.2), pos2(0.9, 0.8));
                let point = pos2(0.3, 0.6);
                let back = view.photo_at(view.screen_at(point));
                assert!((back - point).length() < 1e-5, "turns {turns} flip {flip}");
            }
        }
    }

    #[test]
    fn a_photo_corner_lands_on_the_matching_screen_corner() {
        // A quarter turn clockwise: the photo's top left is the top right.
        let view = view(1, false);
        let corner = view.screen_at(pos2(0.0, 0.0));
        assert!(
            (corner - view.rect.right_top()).length() < 1e-4,
            "{corner:?}"
        );
        let flipped = self::view(0, true).screen_at(pos2(0.0, 0.0));
        assert!((flipped - self::view(0, true).rect.right_top()).length() < 1e-4);
    }

    #[test]
    fn scale_is_screen_points_per_photo_pixel() {
        assert!((view(0, false).scale() - 1.0).abs() < 1e-6);
        let mut turned = view(1, false);
        // 50 wide on 100 pixels once turned.
        turned.rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(25.0, 50.0));
        assert!((turned.scale() - 0.5).abs() < 1e-6);
    }
}

//! The annotation tools on screen: the tool bar, drawing with the pointer, and
//! the layer drawn over the photo. The marks themselves live in `annotate`.

use crate::theme::lerp;
use crate::widgets::{
    Icon, ListButton, hand, icon_item, label_button, label_width, list_button, paint_icon,
};
use egui::{
    self, Color32, CursorIcon, Pos2, Rect, Response, TextureHandle, TextureOptions, Ui, Vec2, pos2,
    vec2,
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
const SLIDER_WIDTH: f32 = 96.0;
/// Fits "100.0%".
const VALUE_WIDTH: f32 = 64.0;
/// The room a slider with its value and name needs on a line.
const SLIDER_ROOM: f32 = SLIDER_WIDTH + 150.0;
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
            Tool::Line => "Line",
            Tool::Shape => "Shape",
            Tool::Eraser => "Object remover",
            Tool::Rub => "Eraser",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Tool::Pencil => Icon::Pencil,
            Tool::Highlighter => Icon::Highlighter,
            Tool::Line => Icon::LineTool,
            Tool::Shape => Icon::ShapeTool,
            Tool::Eraser => Icon::Trim,
            Tool::Rub => Icon::Eraser,
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Tool::Pencil => "Pencil",
            Tool::Highlighter => "Highlighter",
            Tool::Line => "Line (Shift snaps the angle)",
            Tool::Shape => "Shape (Shift keeps it square)",
            Tool::Eraser => "Object remover: remove a whole mark",
            Tool::Rub => "Eraser: rub out part of a mark",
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
    /// The object remover has begun a step on the layer.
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
            end: End::None,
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

    /// The tools and the colour, with text beside the icons when `labels`.
    /// They are equally wide whatever the tool; what belongs to the tool in
    /// use is in `options`.
    pub fn tools(&mut self, ui: &mut Ui, labels: bool) {
        let draw = self.draw_tool;
        self.tool_group(ui, draw, &DRAW, labels);
        self.tool_group(ui, Tool::Highlighter, &[Tool::Highlighter], labels);
        let erase = self.erase_tool;
        self.tool_group(ui, erase, &ERASE, labels);
        ui.separator();
        color_button(ui, &mut self.color, "Colour");
    }

    /// One button for a group of tools: it shows the group's current tool and
    /// picks it. Its arrow, or a right click, lists the others.
    fn tool_group(&mut self, ui: &mut Ui, shown: Tool, group: &[Tool], labels: bool) {
        let selected = group.contains(&self.tool);
        let label = labels.then(|| shown.name());
        let mut chosen = None;
        if let [only] = group {
            if label_button(ui, only.icon(), label, selected, only.tip()).clicked() {
                chosen = Some(*only);
            }
        } else {
            // As wide as the longest name, so a pick moves no other tool.
            let names = group.iter().map(|tool| tool.name());
            let button = ListButton {
                label,
                label_room: names.map(|name| label_width(ui, name)).fold(0.0, f32::max),
                selected,
                tip: shown.tip(),
                whole: false,
            };
            let paint = |painter: &egui::Painter, center, color| {
                paint_icon(painter, shown.icon(), center, color);
            };
            let clicked = list_button(ui, paint, button, |ui| {
                for &tool in group {
                    let paint = |painter: &egui::Painter, center, color| {
                        paint_icon(painter, tool.icon(), center, color);
                    };
                    let item = icon_item(ui, paint, tool.name(), self.tool == tool);
                    if item.on_hover_text(tool.tip()).clicked() {
                        chosen = Some(tool);
                    }
                }
            });
            if clicked {
                chosen = Some(shown);
            }
        }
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
    /// far as the object remover reaches.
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

    /// The options of the tool in use.
    pub fn options(&mut self, ui: &mut Ui, labels: bool) {
        match self.tool {
            Tool::Pencil => {
                width_slider(ui, "Width", &mut self.pencil_width);
                opacity_slider(ui, &mut self.opacity);
            }
            Tool::Highlighter => width_slider(ui, "Width", &mut self.highlighter_width),
            Tool::Line => {
                width_slider(ui, "Width", &mut self.line_width);
                opacity_slider(ui, &mut self.opacity);
                style_picker(ui, &mut self.style, labels);
                end_picker(ui, "Start", &mut self.start, labels);
                end_picker(ui, "End", &mut self.end, labels);
            }
            Tool::Shape => {
                width_slider(ui, "Outline", &mut self.line_width);
                opacity_slider(ui, &mut self.opacity);
                style_picker(ui, &mut self.style, labels);
                shape_picker(ui, &mut self.shape, labels);
                ui.checkbox(&mut self.filled, "Fill");
                if self.filled {
                    color_button(ui, &mut self.fill, "Fill colour");
                }
            }
            Tool::Eraser => {
                ui.label("Click a mark to remove it. The photo is never touched.");
            }
            Tool::Rub => width_slider(ui, "Size", &mut self.rub_width),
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

/// Undo and Redo, with text beside the icons when `labels`.
pub fn history(ui: &mut Ui, can_undo: bool, can_redo: bool, labels: bool) -> Option<Command> {
    let mut command = None;
    let undo = ui.add_enabled_ui(can_undo, |ui| {
        let text = labels.then_some("Undo");
        label_button(ui, Icon::Undo, text, false, "Undo (Ctrl+Z)")
    });
    if undo.inner.clicked() {
        command = Some(Command::Undo);
    }
    let redo = ui.add_enabled_ui(can_redo, |ui| {
        let text = labels.then_some("Redo");
        label_button(ui, Icon::Redo, text, false, "Redo (Ctrl+Shift+Z)")
    });
    if redo.inner.clicked() {
        command = Some(Command::Redo);
    }
    ui.separator();
    command
}

/// The bar's widgets in the theme: a rail that shows, and room for the longest
/// slider value, so the centred options don't shift while one is dragged.
pub fn themed(ui: &mut Ui) {
    let ground = ui.visuals().window_fill;
    let ink = ui.visuals().text_color();
    let spacing = ui.spacing_mut();
    spacing.slider_width = SLIDER_WIDTH;
    spacing.interact_size.x = VALUE_WIDTH;
    let widgets = &mut ui.visuals_mut().widgets;
    widgets.inactive.bg_fill = lerp(ground, ink, 0.2);
    widgets.hovered.bg_fill = lerp(ground, ink, 0.3);
}

/// A round swatch of `color`, ringed while `selected` or hovered.
fn swatch(ui: &mut Ui, color: Color32, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), egui::Sense::click());
    let ring = if selected {
        ui.visuals().selection.stroke
    } else if response.hovered() {
        ui.visuals().widgets.hovered.fg_stroke
    } else {
        egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
    };
    let painter = ui.painter();
    painter.circle_filled(rect.center(), 9.0, color);
    painter.circle_stroke(rect.center(), 10.5, ring);
    hand(response)
}

/// One swatch of the current colour; its menu has the presets and a picker
/// for any other.
fn color_button(ui: &mut Ui, color: &mut Color32, tip: &str) {
    let response = swatch(ui, *color, false).on_hover_text(tip);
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
        });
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
        changed = true;
    }
    // White in the middle, the pure hue round the rim, both as bright as set.
    // A mesh has hard edges, so the rim fades out over one more pixel.
    let feather = 1.0 / ui.pixels_per_point();
    let mut disc = egui::Mesh::default();
    disc.colored_vertex(center, Color32::from(Hsva::new(0.0, 0.0, hsva.v, 1.0)));
    const STEPS: u32 = 180;
    for step in 0..=STEPS {
        let hue = step as f32 / STEPS as f32;
        let outward = vec2((hue * TAU).cos(), -(hue * TAU).sin());
        let rim = Color32::from(Hsva::new(hue, 1.0, hsva.v, 1.0));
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

/// Start a new line when a slider would not fit on this one: it takes its
/// value and name along without wrapping them.
fn room_for_slider(ui: &mut Ui) {
    // `available_width` is the whole row's in a wrapping layout.
    if ui.available_size_before_wrap().x < SLIDER_ROOM {
        ui.end_row();
    }
}

fn width_slider(ui: &mut Ui, label: &str, width: &mut f32) {
    room_for_slider(ui);
    let mut units = *width / WIDTH_UNIT;
    let slider = egui::Slider::new(&mut units, 1.0..=100.0)
        .trailing_fill(true)
        .text(label);
    if ui.add(slider).changed() {
        *width = units * WIDTH_UNIT;
    }
}

fn opacity_slider(ui: &mut Ui, opacity: &mut f32) {
    room_for_slider(ui);
    let mut percent = *opacity * 100.0;
    let slider = egui::Slider::new(&mut percent, 5.0..=100.0)
        .trailing_fill(true)
        .suffix("%")
        .text("Opacity");
    if ui.add(slider).changed() {
        *opacity = percent / 100.0;
    }
}

/// What a choice in a list looks like.
#[derive(Clone, Copy)]
enum Glyph {
    Style(LineStyle),
    /// An end of a line; `true` draws it at the start (the left).
    End(End, bool),
    Shape(ShapeKind),
}

impl Glyph {
    /// Draw the glyph about 16 px across, centred on `center`.
    fn paint(self, painter: &egui::Painter, center: Pos2, color: Color32) {
        let stroke = egui::Stroke::new(1.6, color);
        let at = |x: f32, y: f32| center + vec2(x, y);
        match self {
            Glyph::Style(LineStyle::Solid) => {
                painter.line_segment([at(-8.0, 0.0), at(8.0, 0.0)], stroke);
            }
            Glyph::Style(LineStyle::Dashed) => {
                for x in [-8.0, -1.5, 5.0] {
                    painter.line_segment([at(x, 0.0), at(x + 4.0, 0.0)], stroke);
                }
            }
            Glyph::Style(LineStyle::Dotted) => {
                for x in [-7.0, -3.5, 0.0, 3.5, 7.0] {
                    painter.circle_filled(at(x, 0.0), 1.0, color);
                }
            }
            Glyph::End(end, start) => {
                let side = if start { -1.0 } else { 1.0 };
                let tip = at(8.0 * side, 0.0);
                let body = match end {
                    End::None => 8.0,
                    End::Arrow | End::OpenArrow => 3.0,
                    End::Dot => 5.0,
                };
                painter.line_segment([at(-8.0 * side, 0.0), at(body * side, 0.0)], stroke);
                match end {
                    End::None => {}
                    End::Arrow => {
                        painter.add(egui::Shape::convex_polygon(
                            vec![tip, at(2.0 * side, -4.0), at(2.0 * side, 4.0)],
                            color,
                            egui::Stroke::NONE,
                        ));
                    }
                    End::OpenArrow => {
                        painter.add(egui::Shape::line(
                            vec![at(3.0 * side, -4.5), tip, at(3.0 * side, 4.5)],
                            stroke,
                        ));
                    }
                    End::Dot => {
                        painter.circle_filled(at(6.0 * side, 0.0), 2.5, color);
                    }
                }
            }
            Glyph::Shape(shape) => {
                let bounds = Rect::from_center_size(center, vec2(15.0, 12.0));
                painter.add(egui::Shape::closed_line(shape.outline(bounds), stroke));
            }
        }
    }
}

/// A button showing the current `value` of a choice, its list of `options`
/// under it, each with its glyph.
fn picker<T: Copy + PartialEq>(
    ui: &mut Ui,
    title: &str,
    value: &mut T,
    options: &[T],
    look: impl Fn(T) -> (Glyph, &'static str),
    labels: bool,
) {
    let (glyph, name) = look(*value);
    let button = ListButton {
        label: labels.then_some(name),
        label_room: 0.0,
        selected: false,
        tip: &format!("{title}: {name}"),
        whole: true,
    };
    let paint = |painter: &egui::Painter, center, color| glyph.paint(painter, center, color);
    list_button(ui, paint, button, |ui| {
        for &option in options {
            let (glyph, name) = look(option);
            let paint =
                |painter: &egui::Painter, center, color| glyph.paint(painter, center, color);
            if icon_item(ui, paint, name, *value == option).clicked() {
                *value = option;
            }
        }
    });
}

fn style_picker(ui: &mut Ui, style: &mut LineStyle, labels: bool) {
    let look = |style: LineStyle| {
        let name = match style {
            LineStyle::Solid => "Solid",
            LineStyle::Dashed => "Dashed",
            LineStyle::Dotted => "Dotted",
        };
        (Glyph::Style(style), name)
    };
    let options = [LineStyle::Solid, LineStyle::Dashed, LineStyle::Dotted];
    picker(ui, "Line style", style, &options, look, labels);
}

fn end_picker(ui: &mut Ui, title: &str, end: &mut End, labels: bool) {
    let start = title == "Start";
    let look = |end: End| {
        let name = match end {
            End::None => "Plain",
            End::Arrow => "Arrow",
            End::OpenArrow => "Open arrow",
            End::Dot => "Dot",
        };
        (Glyph::End(end, start), name)
    };
    let options = [End::None, End::Arrow, End::OpenArrow, End::Dot];
    picker(
        ui,
        &format!("{title} of the line"),
        end,
        &options,
        look,
        labels,
    );
}

fn shape_picker(ui: &mut Ui, shape: &mut ShapeKind, labels: bool) {
    let look = |shape: ShapeKind| (Glyph::Shape(shape), shape.label());
    picker(ui, "Shape", shape, &ShapeKind::ALL, look, labels);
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

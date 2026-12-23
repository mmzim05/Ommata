//! Annotations on a photo: strokes, lines and shapes kept as a list, drawn
//! over the photo on screen and burned into its pixels on save.
//!
//! Points are normalized to the photo as it was decoded (0 to 1 across, 0 to 1
//! down), before any turn, flip or crop, so those edits never touch an
//! annotation: they only change how it is mapped to the screen or the saved
//! pixels. Widths are fractions of the photo's shorter side, so a stroke keeps
//! its look at any zoom and resolution.

use crate::bitmap::Bitmap;
use emath::{Pos2, Rect, pos2, vec2};
use image::DynamicImage;
use tiny_skia::{
    BlendMode, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, PixmapMut, Stroke,
    StrokeDash, Transform,
};

/// A colour as red, green, blue and alpha, with the colour not multiplied by
/// the alpha.
pub type Rgba = [u8; 4];

/// Steps back that undo keeps.
const MAX_UNDO: usize = 100;
/// Corners of an ellipse's outline: round at any size a photo is shown.
const ELLIPSE_STEPS: usize = 96;
/// The narrowest line drawn, in pixels, so a thin width still shows.
const MIN_WIDTH_PX: f32 = 1.0;
/// Snap angles to this many degrees.
const SNAP_DEGREES: f32 = 15.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineStyle {
    Solid,
    Dashed,
    Dotted,
}

/// What a line has at one of its ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    None,
    Arrow,
    OpenArrow,
    Dot,
}

/// How a line or an outline is drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pen {
    /// Colour with its opacity in the alpha channel.
    pub color: Rgba,
    /// Fraction of the photo's shorter side.
    pub width: f32,
    pub style: LineStyle,
}

/// One mark on the annotation layer.
#[derive(Clone, PartialEq, Debug)]
pub enum Item {
    Pencil {
        points: Vec<Pos2>,
        pen: Pen,
    },
    /// A wide, translucent stroke. One path, so crossing itself never makes
    /// it stronger.
    Highlight {
        points: Vec<Pos2>,
        pen: Pen,
    },
    Line {
        from: Pos2,
        to: Pos2,
        pen: Pen,
        start: End,
        end: End,
    },
    /// A closed outline, optionally filled.
    Shape {
        outline: Vec<Pos2>,
        pen: Pen,
        fill: Option<Rgba>,
    },
    /// Rubs out what was drawn before it in the layer. Later marks are not
    /// touched, and neither is the photo.
    Erase {
        points: Vec<Pos2>,
        width: f32,
    },
}

/// The shapes the shape tool draws.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShapeKind {
    Rectangle,
    Ellipse,
    Triangle,
    Diamond,
}

/// All there is to a shape: a new one is a variant and its entries here. The
/// tool's list, its icons and the drawing follow from them.
impl ShapeKind {
    pub const ALL: [ShapeKind; 4] = [
        ShapeKind::Rectangle,
        ShapeKind::Ellipse,
        ShapeKind::Triangle,
        ShapeKind::Diamond,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ShapeKind::Rectangle => "Rectangle",
            ShapeKind::Ellipse => "Ellipse",
            ShapeKind::Triangle => "Triangle",
            ShapeKind::Diamond => "Diamond",
        }
    }

    /// The closed outline of the shape that fills `bounds`, point by point.
    pub fn outline(self, bounds: Rect) -> Vec<Pos2> {
        let (min, max, center) = (bounds.min, bounds.max, bounds.center());
        match self {
            ShapeKind::Rectangle => vec![min, pos2(max.x, min.y), max, pos2(min.x, max.y)],
            ShapeKind::Ellipse => (0..ELLIPSE_STEPS)
                .map(|step| {
                    let angle = std::f32::consts::TAU * step as f32 / ELLIPSE_STEPS as f32;
                    pos2(
                        center.x + angle.cos() * bounds.width() / 2.0,
                        center.y + angle.sin() * bounds.height() / 2.0,
                    )
                })
                .collect(),
            ShapeKind::Triangle => vec![pos2(center.x, min.y), max, pos2(min.x, max.y)],
            ShapeKind::Diamond => vec![
                pos2(center.x, min.y),
                pos2(max.x, center.y),
                pos2(center.x, max.y),
                pos2(min.x, center.y),
            ],
        }
    }
}

/// `to` moved to the nearest multiple of 15° around `from`.
pub fn snap_angle(from: Pos2, to: Pos2) -> Pos2 {
    let offset = to - from;
    let step = SNAP_DEGREES.to_radians();
    let angle = (offset.y.atan2(offset.x) / step).round() * step;
    from + vec2(angle.cos(), angle.sin()) * offset.length()
}

/// `to` moved so the box from `from` is a square.
pub fn square_up(from: Pos2, to: Pos2) -> Pos2 {
    let offset = to - from;
    let side = offset.x.abs().max(offset.y.abs());
    pos2(
        from.x + side.copysign(offset.x),
        from.y + side.copysign(offset.y),
    )
}

/// The annotations of one photo, with the steps to undo and redo.
#[derive(Clone, Default)]
pub struct Layer {
    items: Vec<Item>,
    past: Vec<Vec<Item>>,
    future: Vec<Vec<Item>>,
    /// Changes whenever the items do, to know when a drawing is stale.
    revision: u64,
}

impl Layer {
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether anything is drawn: erasing alone leaves a photo unchanged.
    pub fn has_marks(&self) -> bool {
        self.items
            .iter()
            .any(|item| !matches!(item, Item::Erase { .. }))
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    /// Remember the layer as it is, to come back to with `undo`. Call before
    /// a change that is one step for the user, then `settle`.
    pub fn checkpoint(&mut self) {
        if self.past.len() == MAX_UNDO {
            self.past.remove(0);
        }
        self.past.push(self.items.clone());
        self.future.clear();
    }

    /// Drop the last checkpoint if nothing changed since it.
    pub fn settle(&mut self) {
        if self.past.last() == Some(&self.items) {
            self.past.pop();
        } else {
            self.revision += 1;
        }
    }

    /// Add `item` as one undo step.
    pub fn push(&mut self, item: Item) {
        self.checkpoint();
        self.items.push(item);
        self.settle();
    }

    pub fn undo(&mut self) -> bool {
        let Some(items) = self.past.pop() else {
            return false;
        };
        self.future.push(std::mem::replace(&mut self.items, items));
        self.revision += 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(items) = self.future.pop() else {
            return false;
        };
        self.past.push(std::mem::replace(&mut self.items, items));
        self.revision += 1;
        true
    }

    /// Remove the topmost mark within `reach` photo pixels of `point`. Part of
    /// a step: call between `checkpoint` and `settle`.
    pub fn remove_at(&mut self, point: Pos2, size: [usize; 2], reach: f32) -> bool {
        let Some(index) = self
            .items
            .iter()
            .rposition(|item| item.hit(point, size, reach))
        else {
            return false;
        };
        self.items.remove(index);
        // The mark is gone now, not when the step settles.
        self.revision += 1;
        // Rubs before the first mark have nothing left to rub out.
        let first = self
            .items
            .iter()
            .position(|item| !matches!(item, Item::Erase { .. }))
            .unwrap_or(self.items.len());
        self.items.drain(..first);
        true
    }
}

impl Item {
    /// Whether `point` touches this mark. `reach` widens it, in photo pixels.
    fn hit(&self, point: Pos2, size: [usize; 2], reach: f32) -> bool {
        let to_pixels = |p: &Pos2| pos2(p.x * size[0] as f32, p.y * size[1] as f32);
        let short = size[0].min(size[1]) as f32;
        let point = to_pixels(&point);
        let near = |points: &[Pos2], width: f32, closed: bool| {
            let pixels: Vec<Pos2> = points.iter().map(to_pixels).collect();
            let reach = reach + width * short / 2.0;
            let last = pixels.len() - usize::from(!closed);
            (0..last.max(1)).any(|index| {
                let from = pixels[index];
                let to = pixels[(index + 1) % pixels.len()];
                distance_to_segment(point, from, to) <= reach
            })
        };
        match self {
            Item::Pencil { points, pen } | Item::Highlight { points, pen } => {
                near(points, pen.width, false)
            }
            Item::Line { from, to, pen, .. } => near(&[*from, *to], pen.width, false),
            Item::Shape { outline, pen, fill } => {
                near(outline, pen.width, true)
                    || fill.is_some_and(|color| color[3] > 0)
                        && inside(point, &outline.iter().map(to_pixels).collect::<Vec<_>>())
            }
            Item::Erase { .. } => false,
        }
    }
}

fn distance_to_segment(point: Pos2, from: Pos2, to: Pos2) -> f32 {
    let line = to - from;
    let length_squared = line.length_sq();
    if length_squared == 0.0 {
        return point.distance(from);
    }
    let along = ((point - from).dot(line) / length_squared).clamp(0.0, 1.0);
    point.distance(from + line * along)
}

/// Whether `point` is inside the polygon (even-odd rule).
fn inside(point: Pos2, polygon: &[Pos2]) -> bool {
    let mut inside = false;
    for (index, from) in polygon.iter().enumerate() {
        let to = polygon[(index + 1) % polygon.len()];
        if (from.y > point.y) != (to.y > point.y)
            && point.x < (to.x - from.x) * (point.y - from.y) / (to.y - from.y) + from.x
        {
            inside = !inside;
        }
    }
    inside
}

// ---- drawing -----------------------------------------------------------------

fn paint_of([red, green, blue, alpha]: Rgba, blend_mode: BlendMode) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(red, green, blue, alpha);
    paint.anti_alias = true;
    paint.blend_mode = blend_mode;
    paint
}

const BLACK: Rgba = [0, 0, 0, 255];

/// A path through `points`, rounded off between them. One point is a dot.
fn smooth_path(points: &[Pos2]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let first = points.first()?;
    builder.move_to(first.x, first.y);
    match points {
        [_] => builder.line_to(first.x + 0.01, first.y),
        [_, last] => builder.line_to(last.x, last.y),
        _ => {
            for pair in points[1..].windows(2) {
                let middle = pair[0] + (pair[1] - pair[0]) / 2.0;
                builder.quad_to(pair[0].x, pair[0].y, middle.x, middle.y);
            }
            let last = points[points.len() - 1];
            builder.line_to(last.x, last.y);
        }
    }
    builder.finish()
}

fn polyline_path(points: &[Pos2], closed: bool) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let first = points.first()?;
    builder.move_to(first.x, first.y);
    for point in &points[1..] {
        builder.line_to(point.x, point.y);
    }
    if closed {
        builder.close();
    }
    builder.finish()
}

/// The stroke for `pen`, `width` pixels wide.
fn stroke_of(pen: &Pen, width: f32, cap: LineCap) -> Stroke {
    let mut stroke = Stroke {
        width,
        line_cap: cap,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    match pen.style {
        LineStyle::Solid => {}
        LineStyle::Dashed => {
            stroke.line_cap = LineCap::Butt;
            stroke.dash = StrokeDash::new(vec![width * 3.0, width * 2.0], 0.0);
        }
        // Zero-length dashes with round caps are dots.
        LineStyle::Dotted => {
            stroke.line_cap = LineCap::Round;
            stroke.dash = StrokeDash::new(vec![0.01, width * 2.0], 0.0);
        }
    }
    stroke
}

/// The ends of a line, as paths to fill and paths to stroke, and where the
/// line itself should stop so it doesn't poke through a filled head.
struct Ends {
    filled: Vec<Path>,
    stroked: Vec<Path>,
    stops: [Pos2; 2],
}

fn ends(from: Pos2, to: Pos2, width: f32, unit: f32, start: End, end: End) -> Ends {
    let mut result = Ends {
        filled: Vec::new(),
        stroked: Vec::new(),
        stops: [from, to],
    };
    let length = from.distance(to);
    if length < 0.5 {
        return result;
    }
    let direction = (to - from) / length;
    // Scales with the photo, so a head looks the same on screen and saved.
    let head = (width * 3.0 + unit * 0.008).min(length);
    for (index, (tip, outward, kind)) in [(from, -direction, start), (to, direction, end)]
        .into_iter()
        .enumerate()
    {
        let across = vec2(-outward.y, outward.x);
        let back = tip - outward * head;
        match kind {
            End::None => {}
            End::Arrow => {
                result.filled.extend(polyline_path(
                    &[
                        tip,
                        back + across * head * 0.45,
                        back - across * head * 0.45,
                    ],
                    true,
                ));
                result.stops[index] = tip - outward * head * 0.8;
            }
            End::OpenArrow => {
                result.stroked.extend(polyline_path(
                    &[back + across * head * 0.5, tip, back - across * head * 0.5],
                    false,
                ));
            }
            End::Dot => {
                let radius = width * 0.9 + unit * 0.003;
                result
                    .filled
                    .extend(PathBuilder::from_circle(tip.x, tip.y, radius));
            }
        }
    }
    result
}

/// Draw `items` on `pixmap`. `map` takes a normalized point to a pixel of the
/// pixmap; `unit` is how many of its pixels the photo's shorter side covers.
pub fn paint(pixmap: &mut PixmapMut, items: &[Item], map: impl Fn(Pos2) -> Pos2, unit: f32) {
    let mapped = |points: &[Pos2]| points.iter().map(|point| map(*point)).collect::<Vec<_>>();
    let width_of = |fraction: f32| (fraction * unit).max(MIN_WIDTH_PX);
    let none = Transform::identity();
    for item in items {
        match item {
            Item::Pencil { points, pen } | Item::Highlight { points, pen } => {
                let cap = if matches!(item, Item::Highlight { .. }) {
                    LineCap::Square
                } else {
                    LineCap::Round
                };
                if let Some(path) = smooth_path(&mapped(points)) {
                    let stroke = stroke_of(pen, width_of(pen.width), cap);
                    pixmap.stroke_path(
                        &path,
                        &paint_of(pen.color, BlendMode::SourceOver),
                        &stroke,
                        none,
                        None,
                    );
                }
            }
            Item::Line {
                from,
                to,
                pen,
                start,
                end,
            } => {
                let width = width_of(pen.width);
                let paint = paint_of(pen.color, BlendMode::SourceOver);
                let ends = ends(map(*from), map(*to), width, unit, *start, *end);
                if let Some(path) = polyline_path(&ends.stops, false) {
                    pixmap.stroke_path(
                        &path,
                        &paint,
                        &stroke_of(pen, width, LineCap::Butt),
                        none,
                        None,
                    );
                }
                for path in &ends.filled {
                    pixmap.fill_path(path, &paint, FillRule::Winding, none, None);
                }
                let solid = Pen {
                    style: LineStyle::Solid,
                    ..*pen
                };
                for path in &ends.stroked {
                    pixmap.stroke_path(
                        path,
                        &paint,
                        &stroke_of(&solid, width, LineCap::Round),
                        none,
                        None,
                    );
                }
            }
            Item::Shape { outline, pen, fill } => {
                let Some(path) = polyline_path(&mapped(outline), true) else {
                    continue;
                };
                if let Some(color) = fill {
                    pixmap.fill_path(
                        &path,
                        &paint_of(*color, BlendMode::SourceOver),
                        FillRule::Winding,
                        none,
                        None,
                    );
                }
                let stroke = stroke_of(pen, width_of(pen.width), LineCap::Butt);
                pixmap.stroke_path(
                    &path,
                    &paint_of(pen.color, BlendMode::SourceOver),
                    &stroke,
                    none,
                    None,
                );
            }
            Item::Erase { points, width } => {
                if let Some(path) = smooth_path(&mapped(points)) {
                    let pen = Pen {
                        color: BLACK,
                        width: *width,
                        style: LineStyle::Solid,
                    };
                    let stroke = stroke_of(&pen, width_of(*width), LineCap::Round);
                    pixmap.stroke_path(
                        &path,
                        &paint_of(BLACK, BlendMode::DestinationOut),
                        &stroke,
                        none,
                        None,
                    );
                }
            }
        }
    }
}

/// The annotations as a picture of `size` pixels for the screen. `map` and
/// `unit` are as for `paint`.
pub fn render(
    items: &[Item],
    size: [usize; 2],
    map: impl Fn(Pos2) -> Pos2,
    unit: f32,
) -> Option<Bitmap> {
    let mut pixmap = Pixmap::new(size[0] as u32, size[1] as u32)?;
    paint(&mut pixmap.as_mut(), items, map, unit);
    let pixels = pixmap.data().as_chunks::<4>().0.to_vec();
    Some(Bitmap::new(size, pixels))
}

/// Burn `items` into `picture`'s pixels. Call before turning or cropping it.
pub fn bake(picture: DynamicImage, items: &[Item]) -> Result<DynamicImage, String> {
    if !items.iter().any(|item| !matches!(item, Item::Erase { .. })) {
        return Ok(picture);
    }
    let (width, height) = (picture.width(), picture.height());
    let mut layer = Pixmap::new(width, height).ok_or("photo too large to annotate")?;
    let (wide, high) = (width as f32, height as f32);
    paint(
        &mut layer.as_mut(),
        items,
        |point| pos2(point.x * wide, point.y * high),
        wide.min(high),
    );
    let had_alpha = picture.color().has_alpha();
    let mut photo = picture.into_rgba8();
    for (below, above) in photo.pixels_mut().zip(layer.pixels()) {
        // The layer is premultiplied; the photo is not.
        let cover = 1.0 - f32::from(above.alpha()) / 255.0;
        let channels = [above.red(), above.green(), above.blue()];
        for (channel, over) in below.0.iter_mut().zip(channels) {
            *channel = (f32::from(over) + f32::from(*channel) * cover)
                .round()
                .min(255.0) as u8;
        }
        below.0[3] = (f32::from(above.alpha()) + f32::from(below.0[3]) * cover)
            .round()
            .min(255.0) as u8;
    }
    let photo = DynamicImage::ImageRgba8(photo);
    Ok(if had_alpha {
        photo
    } else {
        DynamicImage::ImageRgb8(photo.into_rgb8())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, Rgb, RgbImage};

    const RED: Rgba = [255, 0, 0, 255];

    fn pen(width: f32) -> Pen {
        Pen {
            color: RED,
            width,
            style: LineStyle::Solid,
        }
    }

    fn grey(size: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_pixel(size, size, Rgb([100, 100, 100])))
    }

    fn pixel(picture: &DynamicImage, x: u32, y: u32) -> [u8; 3] {
        let [red, green, blue, _] = picture.get_pixel(x, y).0;
        [red, green, blue]
    }

    fn line(from: Pos2, to: Pos2, width: f32) -> Item {
        Item::Line {
            from,
            to,
            pen: pen(width),
            start: End::None,
            end: End::None,
        }
    }

    #[test]
    fn bake_draws_over_the_photo_and_leaves_the_rest() {
        let items = [line(pos2(0.0, 0.5), pos2(1.0, 0.5), 0.2)];
        let baked = bake(grey(50), &items).unwrap();
        assert_eq!(pixel(&baked, 25, 25), [255, 0, 0]);
        assert_eq!(pixel(&baked, 25, 2), [100, 100, 100]);
        assert!(!baked.color().has_alpha());
    }

    #[test]
    fn bake_without_marks_returns_the_photo_as_it_was() {
        let rub = Item::Erase {
            points: vec![pos2(0.5, 0.5)],
            width: 0.5,
        };
        let baked = bake(grey(10), &[rub]).unwrap();
        assert_eq!(pixel(&baked, 5, 5), [100, 100, 100]);
    }

    #[test]
    fn translucent_ink_mixes_with_the_photo() {
        let mut faint = pen(0.5);
        faint.color = [255, 0, 0, 128];
        let items = [Item::Pencil {
            points: vec![pos2(0.0, 0.5), pos2(1.0, 0.5)],
            pen: faint,
        }];
        let [red, green, _] = pixel(&bake(grey(20), &items).unwrap(), 10, 10);
        assert!(red > 150 && green < 70, "{red} {green}");
    }

    #[test]
    fn a_rub_removes_earlier_marks_only() {
        let rub = Item::Erase {
            points: vec![pos2(0.0, 0.5), pos2(1.0, 0.5)],
            width: 0.3,
        };
        let items = [
            line(pos2(0.0, 0.5), pos2(1.0, 0.5), 0.1),
            rub,
            line(pos2(0.0, 0.9), pos2(1.0, 0.9), 0.1),
        ];
        let baked = bake(grey(50), &items).unwrap();
        assert_eq!(pixel(&baked, 25, 25), [100, 100, 100]);
        assert_eq!(pixel(&baked, 25, 45), [255, 0, 0]);
    }

    #[test]
    fn a_turned_mapping_moves_the_mark_with_the_photo() {
        let items = [line(pos2(0.0, 0.0), pos2(0.0, 1.0), 0.2)];
        let turned = |point: Pos2| pos2(1.0 - point.y, point.x) * 40.0;
        let image = render(&items, [40, 40], turned, 40.0).unwrap();
        // The left edge, a quarter turn clockwise, is the top edge.
        assert_eq!(image.pixels[40 + 20][0], 255);
        assert_eq!(image.pixels[40 + 20][3], 255);
        assert_eq!(image.pixels[38 * 40 + 20][3], 0);
        assert_eq!(image.pixels[20 * 40 + 1][3], 0);
    }

    #[test]
    fn dashes_leave_gaps() {
        let mut dashed = pen(0.05);
        dashed.style = LineStyle::Dashed;
        let items = [Item::Line {
            from: pos2(0.0, 0.5),
            to: pos2(1.0, 0.5),
            pen: dashed,
            start: End::None,
            end: End::None,
        }];
        let image = render(&items, [200, 20], |p| pos2(p.x * 200.0, p.y * 20.0), 20.0).unwrap();
        let covered = image.pixels[10 * 200..11 * 200]
            .iter()
            .filter(|pixel| pixel[3] > 0)
            .count();
        assert!(covered > 40 && covered < 160, "{covered}");
    }

    #[test]
    fn arrow_ends_draw_a_head_wider_than_the_line() {
        let items = [Item::Line {
            from: pos2(0.1, 0.5),
            to: pos2(0.9, 0.5),
            pen: pen(0.02),
            start: End::None,
            end: End::Arrow,
        }];
        let image = render(&items, [100, 100], |p| p * 100.0, 100.0).unwrap();
        let column = |x: usize| {
            (0..100)
                .filter(|y| image.pixels[y * 100 + x][3] > 0)
                .count()
        };
        assert!(column(84) > column(50) * 2, "{} {}", column(84), column(50));
    }

    #[test]
    fn a_filled_shape_covers_its_inside() {
        let items = [Item::Shape {
            outline: ShapeKind::Rectangle
                .outline(Rect::from_min_max(pos2(0.2, 0.2), pos2(0.8, 0.8))),
            pen: pen(0.02),
            fill: Some([0, 0, 255, 255]),
        }];
        let image = render(&items, [100, 100], |p| p * 100.0, 100.0).unwrap();
        assert_eq!(image.pixels[50 * 100 + 50][2], 255);
        assert_eq!(image.pixels[5 * 100 + 5][3], 0);
    }

    #[test]
    fn every_shape_outline_stays_inside_its_bounds() {
        let bounds = Rect::from_min_max(pos2(0.1, 0.2), pos2(0.7, 0.9));
        for kind in ShapeKind::ALL {
            let outline = kind.outline(bounds);
            assert!(outline.len() >= 3);
            assert!(
                outline
                    .iter()
                    .all(|point| bounds.expand(1e-4).contains(*point))
            );
        }
    }

    #[test]
    fn snapping_keeps_the_length_and_lands_on_a_step() {
        let snapped = snap_angle(pos2(0.0, 0.0), pos2(10.0, 1.0));
        assert!((snapped.to_vec2().length() - 101_f32.sqrt()).abs() < 1e-3);
        assert!(snapped.y.abs() < 1e-3);
        let diagonal = snap_angle(pos2(0.0, 0.0), pos2(5.0, 6.0));
        assert!((diagonal.x - diagonal.y).abs() < 1e-3);
    }

    #[test]
    fn squaring_up_keeps_the_drag_direction() {
        assert_eq!(square_up(pos2(1.0, 1.0), pos2(5.0, -1.0)), pos2(5.0, -3.0));
    }

    #[test]
    fn undo_and_redo_walk_the_steps() {
        let mut layer = Layer::default();
        layer.push(line(pos2(0.0, 0.0), pos2(1.0, 1.0), 0.1));
        layer.push(line(pos2(0.0, 1.0), pos2(1.0, 0.0), 0.1));
        assert_eq!(layer.items().len(), 2);
        assert!(layer.undo());
        assert_eq!(layer.items().len(), 1);
        assert!(layer.redo());
        assert_eq!(layer.items().len(), 2);
        assert!(!layer.redo());
        assert!(layer.undo() && layer.undo());
        assert!(!layer.undo());
        assert!(!layer.has_marks());
    }

    #[test]
    fn a_new_step_forgets_the_redo_steps() {
        let mut layer = Layer::default();
        layer.push(line(pos2(0.0, 0.0), pos2(1.0, 1.0), 0.1));
        layer.undo();
        layer.push(line(pos2(0.0, 1.0), pos2(1.0, 0.0), 0.1));
        assert!(!layer.can_redo());
    }

    #[test]
    fn a_step_that_changes_nothing_is_not_kept() {
        let mut layer = Layer::default();
        layer.push(line(pos2(0.0, 0.0), pos2(1.0, 1.0), 0.1));
        let revision = layer.revision();
        layer.checkpoint();
        layer.settle();
        assert_eq!(layer.revision(), revision);
        assert!(layer.undo());
        assert!(!layer.can_undo());
    }

    #[test]
    fn undo_depth_is_limited() {
        let mut layer = Layer::default();
        for _ in 0..MAX_UNDO + 20 {
            layer.push(line(pos2(0.0, 0.0), pos2(1.0, 1.0), 0.1));
        }
        let mut steps = 0;
        while layer.undo() {
            steps += 1;
        }
        assert_eq!(steps, MAX_UNDO);
    }

    #[test]
    fn remove_at_takes_the_topmost_mark_under_the_point() {
        let mut layer = Layer::default();
        layer.push(line(pos2(0.0, 0.5), pos2(1.0, 0.5), 0.02));
        layer.push(line(pos2(0.5, 0.0), pos2(0.5, 1.0), 0.02));
        let size = [100, 100];
        layer.checkpoint();
        assert!(layer.remove_at(pos2(0.5, 0.5), size, 2.0));
        layer.settle();
        // The vertical line was drawn last, so it went first.
        assert!(layer.items()[0].hit(pos2(0.2, 0.5), size, 2.0));
        assert!(!layer.remove_at(pos2(0.2, 0.9), size, 2.0));
        assert!(layer.undo());
        assert_eq!(layer.items().len(), 2);
    }

    #[test]
    fn a_filled_shape_is_hit_inside_and_an_empty_one_only_on_its_outline() {
        let bounds = Rect::from_min_max(pos2(0.2, 0.2), pos2(0.8, 0.8));
        let shape = |fill| Item::Shape {
            outline: ShapeKind::Rectangle.outline(bounds),
            pen: pen(0.02),
            fill,
        };
        let size = [100, 100];
        assert!(shape(Some(RED)).hit(pos2(0.5, 0.5), size, 1.0));
        assert!(!shape(None).hit(pos2(0.5, 0.5), size, 1.0));
        assert!(shape(None).hit(pos2(0.2, 0.5), size, 1.0));
    }

    #[test]
    fn removing_the_last_mark_drops_the_rubs_that_were_over_it() {
        let mut layer = Layer::default();
        layer.push(line(pos2(0.0, 0.5), pos2(1.0, 0.5), 0.05));
        layer.push(Item::Erase {
            points: vec![pos2(0.5, 0.5)],
            width: 0.1,
        });
        layer.checkpoint();
        assert!(layer.remove_at(pos2(0.1, 0.5), [100, 100], 2.0));
        layer.settle();
        assert!(layer.items().is_empty());
    }
}

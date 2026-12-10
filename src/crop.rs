//! The crop tool: the rectangle being cut, what dragging does to it and the
//! aspect-ratio rules. Rectangles are normalized (0 to 1) over the turned
//! picture. Drawing and pointer handling are in `crop_ui`.

use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};

/// The aspect ratios the crop bar offers, and the keys 1 to 5 pick.
pub const ASPECTS: [(&str, Option<f32>); 5] = [
    ("Free", None),
    ("1:1", Some(1.0)),
    ("4:3", Some(4.0 / 3.0)),
    ("3:2", Some(1.5)),
    ("16:9", Some(16.0 / 9.0)),
];

/// The smallest width or height a drag leaves the rectangle, normalized.
const MIN_SIDE: f32 = 0.01;

/// A rectangle covering the whole picture.
const UNIT: Rect = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));

/// What a press on the picture grabs.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Grab {
    /// The inside of the rectangle: it moves.
    Move,
    /// One edge, or two for a corner: they follow the pointer.
    Edge {
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
    },
    /// Outside the rectangle: a new one is drawn from the press.
    New,
}

/// What a press at `pointer` grabs when the crop rectangle covers `screen`
/// (same space as `pointer`): an edge within `hit` of its line and along its
/// extent, else the inside, else a new rectangle. Two edges at once means a
/// corner.
pub fn grab_at(screen: Rect, pointer: Pos2, hit: f32) -> Grab {
    let near = |position: f32, edge: f32| (position - edge).abs() < hit;
    let inside_y = pointer.y > screen.top() - hit && pointer.y < screen.bottom() + hit;
    let inside_x = pointer.x > screen.left() - hit && pointer.x < screen.right() + hit;
    let (left, right) = (
        near(pointer.x, screen.left()) && inside_y,
        near(pointer.x, screen.right()) && inside_y,
    );
    let (top, bottom) = (
        near(pointer.y, screen.top()) && inside_x,
        near(pointer.y, screen.bottom()) && inside_x,
    );
    if left || right || top || bottom {
        Grab::Edge {
            left,
            right,
            top,
            bottom,
        }
    } else if screen.contains(pointer) {
        Grab::Move
    } else {
        Grab::New
    }
}

/// A drag in progress.
#[derive(Clone, Copy)]
struct Drag {
    grab: Grab,
    /// The rectangle when the drag began.
    original: Rect,
    /// Where the pointer was when it began.
    origin: Pos2,
}

/// The rectangle being cut and the drag changing it.
pub struct CropTool {
    pub rect: Rect,
    /// Width over height in pixels the rectangle keeps, if any.
    pub aspect: Option<f32>,
    drag: Option<Drag>,
}

impl CropTool {
    pub fn new(rect: Rect) -> Self {
        Self {
            rect,
            aspect: None,
            drag: None,
        }
    }

    /// The same tool on `rect`, for when the picture turned under it.
    pub fn on(self, rect: Rect) -> Self {
        Self { rect, ..self }
    }

    /// What the drag in progress does.
    pub fn grab(&self) -> Option<Grab> {
        self.drag.map(|drag| drag.grab)
    }

    /// Start a drag of `grab` at the normalized `pointer`.
    pub fn begin(&mut self, grab: Grab, pointer: Pos2) {
        self.drag = Some(Drag {
            grab,
            original: self.rect,
            origin: pointer,
        });
    }

    pub fn end(&mut self) {
        self.drag = None;
    }

    /// Follow the drag to the normalized `pointer`. `pixel_aspect` is the
    /// turned picture's width over height, to keep `aspect` in pixels.
    pub fn drag_to(&mut self, pointer: Pos2, pixel_aspect: f32) {
        let Some(Drag {
            grab,
            original,
            origin,
        }) = self.drag
        else {
            return;
        };
        let point = pos2(pointer.x.clamp(0.0, 1.0), pointer.y.clamp(0.0, 1.0));
        let mut moved = match grab {
            Grab::Move => {
                let delta = point - origin;
                let delta = vec2(
                    delta.x.clamp(-original.min.x, 1.0 - original.max.x),
                    delta.y.clamp(-original.min.y, 1.0 - original.max.y),
                );
                original.translate(delta)
            }
            Grab::New => Rect::from_two_pos(origin, point),
            Grab::Edge {
                left,
                right,
                top,
                bottom,
            } => {
                let mut resized = original;
                if left {
                    resized.min.x = point.x.min(resized.max.x - MIN_SIDE);
                }
                if right {
                    resized.max.x = point.x.max(resized.min.x + MIN_SIDE);
                }
                if top {
                    resized.min.y = point.y.min(resized.max.y - MIN_SIDE);
                }
                if bottom {
                    resized.max.y = point.y.max(resized.min.y + MIN_SIDE);
                }
                resized
            }
        };
        if let (Some(aspect), false) = (self.aspect, grab == Grab::Move) {
            moved = constrain_aspect(moved, aspect / pixel_aspect, grab, origin);
        }
        self.rect = moved.intersect(UNIT);
    }

    /// Keep `aspect` from now on, shrinking the rectangle to it around its
    /// centre. `size` is the turned picture's size in pixels.
    pub fn set_aspect(&mut self, aspect: Option<f32>, size: [usize; 2]) {
        self.aspect = aspect;
        if let Some(aspect) = aspect {
            let normalized = aspect / (size[0] as f32 / size[1] as f32);
            self.rect =
                Rect::from_center_size(self.rect.center(), aspect_size(self.rect, normalized));
        }
    }

    /// The picture took a quarter turn: width and height swapped.
    pub fn turn(&mut self) {
        self.aspect = self.aspect.map(|aspect| 1.0 / aspect);
        self.drag = None;
    }

    /// The rectangle to crop to, or `None` when it covers the whole picture.
    pub fn cropped(&self) -> Option<Rect> {
        let full = self.rect.width() > 0.999 && self.rect.height() > 0.999;
        (!full).then_some(self.rect)
    }
}

/// The largest size with width/height `aspect` that fits in `rect`.
fn aspect_size(rect: Rect, aspect: f32) -> Vec2 {
    let (width, height) = (rect.width(), rect.height());
    if width / height > aspect {
        vec2(height * aspect, height)
    } else {
        vec2(width, width / aspect)
    }
}

/// Shrink `rect` to width/height `aspect` (normalized units), keeping the
/// corner the drag is anchored to fixed.
fn constrain_aspect(rect: Rect, aspect: f32, grab: Grab, origin: Pos2) -> Rect {
    let size = aspect_size(rect, aspect);
    let (anchor_right, anchor_bottom) = match grab {
        Grab::Edge { left, top, .. } => (left, top),
        Grab::New => (origin.x > rect.center().x, origin.y > rect.center().y),
        Grab::Move => (false, false),
    };
    let x = if anchor_right {
        rect.max.x - size.x
    } else {
        rect.min.x
    };
    let y = if anchor_bottom {
        rect.max.y - size.y
    } else {
        rect.min.y
    };
    Rect::from_min_size(pos2(x, y), size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect::from_min_max(pos2(left, top), pos2(right, bottom))
    }

    fn assert_rect(actual: Rect, expected: Rect) {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-5;
        assert!(
            close(actual.min.x, expected.min.x)
                && close(actual.min.y, expected.min.y)
                && close(actual.max.x, expected.max.x)
                && close(actual.max.y, expected.max.y),
            "{actual:?} != {expected:?}"
        );
    }

    #[test]
    fn a_press_grabs_an_edge_a_corner_the_inside_or_nothing() {
        let screen = rect(100.0, 100.0, 300.0, 200.0);
        let edge = |left, right, top, bottom| Grab::Edge {
            left,
            right,
            top,
            bottom,
        };
        assert_eq!(
            grab_at(screen, pos2(104.0, 150.0), 12.0),
            edge(true, false, false, false)
        );
        assert_eq!(
            grab_at(screen, pos2(296.0, 195.0), 12.0),
            edge(false, true, false, true)
        );
        assert_eq!(grab_at(screen, pos2(200.0, 150.0), 12.0), Grab::Move);
        assert_eq!(grab_at(screen, pos2(400.0, 400.0), 12.0), Grab::New);
    }

    #[test]
    fn moving_stops_at_the_picture_edge() {
        let mut tool = CropTool::new(rect(0.2, 0.2, 0.6, 0.6));
        tool.begin(Grab::Move, pos2(0.4, 0.4));
        tool.drag_to(pos2(2.0, 2.0), 1.0);
        assert_rect(tool.rect, rect(0.6, 0.6, 1.0, 1.0));
    }

    #[test]
    fn an_edge_cannot_cross_the_opposite_one() {
        let mut tool = CropTool::new(rect(0.2, 0.2, 0.6, 0.6));
        let left = Grab::Edge {
            left: true,
            right: false,
            top: false,
            bottom: false,
        };
        tool.begin(left, pos2(0.2, 0.4));
        tool.drag_to(pos2(0.9, 0.4), 1.0);
        assert_rect(tool.rect, rect(0.59, 0.2, 0.6, 0.6));
    }

    #[test]
    fn a_new_rectangle_runs_from_the_press_to_the_pointer() {
        let mut tool = CropTool::new(UNIT);
        tool.begin(Grab::New, pos2(0.5, 0.4));
        tool.drag_to(pos2(0.1, 0.9), 1.0);
        assert_rect(tool.rect, rect(0.1, 0.4, 0.5, 0.9));
    }

    #[test]
    fn a_fixed_aspect_holds_in_pixels_not_in_normalized_units() {
        // A 200x100 picture: a 1:1 crop is half as wide as it is tall.
        let mut tool = CropTool::new(UNIT);
        tool.aspect = Some(1.0);
        tool.begin(Grab::New, pos2(0.0, 0.0));
        tool.drag_to(pos2(1.0, 1.0), 2.0);
        assert_rect(tool.rect, rect(0.0, 0.0, 0.5, 1.0));
    }

    #[test]
    fn picking_an_aspect_shrinks_the_rectangle_around_its_centre() {
        let mut tool = CropTool::new(UNIT);
        tool.set_aspect(Some(1.0), [200, 100]);
        assert_rect(tool.rect, rect(0.25, 0.0, 0.75, 1.0));
    }

    #[test]
    fn a_turn_inverts_the_aspect_and_cancels_the_drag() {
        let mut tool = CropTool::new(UNIT);
        tool.aspect = Some(2.0);
        tool.begin(Grab::Move, pos2(0.5, 0.5));
        tool.turn();
        assert_eq!(tool.aspect, Some(0.5));
        assert_eq!(tool.grab(), None);
    }

    #[test]
    fn covering_the_whole_picture_crops_nothing() {
        assert_eq!(CropTool::new(UNIT).cropped(), None);
        let part = rect(0.1, 0.1, 0.9, 0.9);
        assert_eq!(CropTool::new(part).cropped(), Some(part));
    }
}

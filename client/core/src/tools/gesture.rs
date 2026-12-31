use super::{Annotator, Fill, HANDLE_RADIUS, Tool, rectangle};
use crate::canvas::TextMeasure;
use crate::document::{Annotation, Document, Shape, Stretch, distance, union};
use crate::event::{DRAG_THRESHOLD, Modifiers};
use crate::geometry::{PixelRect, Point, Rect};
use crate::surface::{Cursor, Effect};

/// Logical pixels.
const HIT_SLOP: f64 = 4.0;
const HANDLE_REACH: f64 = 7.0;
/// Side of the middle of a shape without handles.
const LEAST_MIDDLE: f64 = 12.0;
/// A new crop with a shorter side is an accident.
const LEAST_CROP: f64 = 8.0;

/// From press to release of the primary button. Points are in pixels of the capture.
pub struct Gesture {
    start: Point,
    pub at: Point,
    clicks: u32,
    dragged: bool,
    /// The press only ended typing: unless it drags, it does nothing more.
    spent: bool,
    writes_on: bool,
    action: Action,
}

enum Action {
    Draw(Vec<Point>),
    Move(Vec<Annotation>),
    Resize(Handle, Annotation),
    Marquee {
        before: Vec<usize>,
        adds: bool,
    },
    DrawCrop(Option<PixelRect>),
    /// The crop at the press, and the one that waited then.
    ResizeCrop(Side, PixelRect, Option<PixelRect>),
}

/// -1, 0, 1: left or top, middle, right or bottom.
type Side = (i8, i8);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Handle {
    From,
    To,
    Box(Side),
    Crop(Side),
}

pub fn box_handles(area: Rect, handle: fn(Side) -> Handle) -> Vec<(Handle, Point)> {
    let mut handles = Vec::with_capacity(8);
    for side in [
        (-1, -1),
        (1, -1),
        (1, 1),
        (-1, 1),
        (0, -1),
        (1, 0),
        (0, 1),
        (-1, 0),
    ] {
        handles.push((handle(side), side_point(area, side)));
    }
    handles
}

fn side_point(area: Rect, (x, y): Side) -> Point {
    Point::new(
        area.x + area.width * f64::from(x + 1) / 2.0,
        area.y + area.height * f64::from(y + 1) / 2.0,
    )
}

impl Annotator {
    pub(super) fn press<C>(
        &mut self,
        at: Point,
        clicks: u32,
        modifiers: Modifiers,
        text: &dyn TextMeasure,
    ) -> Vec<Effect<C>> {
        let spent = self.typing.is_some() || self.resizing;
        let effects = self.settle();
        if spent {
            self.selection.clear();
        }
        let writes_on = self.writes_on();
        let handle = self.handle_at(at);
        let action = if let Some(Handle::Crop(side)) = handle {
            Action::ResizeCrop(side, self.crop(), self.new_crop)
        } else if self.cropping {
            Action::DrawCrop(self.new_crop)
        } else if self.is_command(modifiers) {
            self.empty_action(at, true)
        } else if let Some(handle) = handle {
            let annotation = self.document().annotations[self.selection[0]].clone();
            Action::Resize(handle, annotation)
        } else {
            let hit = self.hit(at, text);
            // A click with a label tool edits a label, so it could never be selected first.
            let grabs = |index: usize| match self.settings.tool {
                Tool::Select => true,
                Tool::Label | Tool::LabelWithArrow => matches!(
                    self.document().annotations[index].shape,
                    Shape::Label { .. }
                ),
                _ => false,
            };
            if let Some(index) = hit
                && grabs(index)
                && !self.selection.contains(&index)
            {
                self.selection = vec![index];
            }
            if !writes_on && self.takes_selection(at, hit) {
                let annotations = &self.document().annotations;
                let moved = self.selection.iter().map(|&i| annotations[i].clone());
                Action::Move(moved.collect())
            } else {
                self.empty_action(at, false)
            }
        };
        self.fresh = false;
        self.gesture = Some(Gesture {
            writes_on,
            start: at,
            at,
            clicks,
            dragged: false,
            spent,
            action,
        });
        effects
    }

    fn empty_action(&self, at: Point, adds: bool) -> Action {
        if self.settings.tool == Tool::Select {
            Action::Marquee {
                before: self.selection.clone(),
                adds,
            }
        } else {
            Action::Draw(vec![at])
        }
    }

    pub(super) fn drag<C>(
        &mut self,
        at: Point,
        modifiers: Modifiers,
        text: &dyn TextMeasure,
    ) -> Vec<Effect<C>> {
        let threshold = self.logical(DRAG_THRESHOLD);
        let stretch = self.stretch();
        let Some(mut gesture) = self.gesture.take() else {
            return Vec::new();
        };
        gesture.at = at;
        if let Action::Draw(points) = &mut gesture.action
            && points.last() != Some(&at)
        {
            points.push(at);
        }
        let mut effects = Vec::new();
        if !gesture.dragged
            && distance(stretch.apply(gesture.start), stretch.apply(at)) >= threshold
        {
            gesture.dragged = true;
            if matches!(gesture.action, Action::Move(_)) {
                self.cursor = Some(Cursor::Moving);
                effects.push(Effect::Cursor(Cursor::Moving));
            }
        }
        if gesture.dragged {
            effects.extend(self.follow(&mut gesture, modifiers, text));
        }
        self.gesture = Some(gesture);
        effects
    }

    fn follow<C>(
        &mut self,
        gesture: &mut Gesture,
        modifiers: Modifiers,
        text: &dyn TextMeasure,
    ) -> Vec<Effect<C>> {
        let (start, at) = (gesture.start, gesture.at);
        let delta = Point::new(at.x - start.x, at.y - start.y);
        let marks = self.stretch();
        let square = modifiers.shift.then_some(marks.square());
        match &mut gesture.action {
            Action::Draw(points) => {
                self.selection.clear();
                let annotation = self.drawn(start, at, points, modifiers);
                self.show(vec![annotation], text)
            }
            Action::Move(originals) => {
                let mut moved = originals.clone();
                for annotation in &mut moved {
                    annotation.shape.translate(delta.x, delta.y);
                }
                self.show(moved, text)
            }
            Action::Resize(handle, original) => {
                let mut resized = original.clone();
                let centred = modifiers.alt;
                let turn = |fixed: Point, moved: Point| {
                    let to = Point::new(moved.x + delta.x, moved.y + delta.y);
                    if modifiers.shift {
                        constrain(fixed, to, marks)
                    } else {
                        to
                    }
                };
                match (&mut resized.shape, *handle) {
                    (
                        Shape::Arrow { from, to } | Shape::Line { from, to },
                        Handle::From | Handle::To,
                    ) => {
                        let (fixed, moved) = if *handle == Handle::From {
                            (to, from)
                        } else {
                            (from, to)
                        };
                        if centred {
                            let middle = middle(*fixed, *moved);
                            *moved = turn(middle, *moved);
                            *fixed = opposite(middle, *moved);
                        } else {
                            *moved = turn(*fixed, *moved);
                        }
                    }
                    (
                        Shape::Label {
                            pointer: Some(tip), ..
                        },
                        _,
                    ) => {
                        *tip = Point::new(tip.x + delta.x, tip.y + delta.y);
                    }
                    (shape, Handle::Box(side)) => {
                        if let Some(frame) = shape.frame() {
                            let corner = side.0 != 0 && side.1 != 0;
                            let ratio = square.filter(|_| corner);
                            let limit = matches!(shape, Shape::Redact { .. });
                            let limit = limit.then(|| self.capture.into());
                            shape.set_frame(if centred {
                                stretch_around(frame, side, delta, ratio, limit)
                            } else {
                                stretch(frame, side, delta, ratio, None)
                            });
                        }
                    }
                    _ => {}
                }
                self.show(vec![resized], text)
            }
            Action::Marquee { before, adds } => {
                let area = Rect::from_corners(start, at);
                self.selection.clear();
                if *adds {
                    self.selection.extend_from_slice(before);
                }
                for (index, annotation) in self.edits.document().annotations.iter().enumerate() {
                    let bounds = common(annotation.bounds(marks, text), self.clip_of(annotation));
                    let Some(bounds) = bounds else {
                        continue;
                    };
                    let apart = bounds.x > area.right()
                        || bounds.right() < area.x
                        || bounds.y > area.bottom()
                        || bounds.bottom() < area.y;
                    if !apart && !self.selection.contains(&index) {
                        self.selection.push(index);
                    }
                }
                self.redraw()
            }
            Action::DrawCrop(_) => {
                let limit = Rect::from(self.extent());
                let anchor = Point::new(
                    start.x.clamp(limit.x, limit.right()),
                    start.y.clamp(limit.y, limit.bottom()),
                );
                self.show_crop(if modifiers.alt {
                    around(anchor, at, square, Some(limit))
                } else {
                    span(anchor, at, square, Some(limit))
                })
            }
            Action::ResizeCrop(side, crop, _) => {
                let limit = Some(self.extent().into());
                let stretch = if modifiers.alt {
                    stretch_around
                } else {
                    stretch
                };
                self.show_crop(stretch((*crop).into(), *side, delta, square, limit))
            }
        }
    }

    pub(super) fn release<C>(
        &mut self,
        at: Point,
        modifiers: Modifiers,
        text: &dyn TextMeasure,
    ) -> Vec<Effect<C>> {
        let mut effects = self.drag(at, modifiers, text);
        let Some(gesture) = self.gesture.take() else {
            return effects;
        };
        if !gesture.dragged {
            let on_crop = matches!(gesture.action, Action::ResizeCrop(..));
            if !gesture.spent && !on_crop {
                effects.extend(self.click(at, &gesture, modifiers, text));
            }
            return effects;
        }
        match gesture.action {
            Action::DrawCrop(waited) => {
                let Rect { width, height, .. } = self.crop().into();
                if width.min(height) < self.logical(LEAST_CROP) {
                    self.new_crop = waited;
                } else {
                    effects.extend(self.apply_crop());
                }
            }
            Action::ResizeCrop(..) => effects.extend(self.set_crop(self.crop())),
            _ => {}
        }
        if let (Action::Draw(_), Some(draft)) = (&gesture.action, &self.draft) {
            let index = draft.annotations.len() - 1;
            let there_and_back = self.apart(gesture.start, at) < self.logical(DRAG_THRESHOLD);
            match &draft.annotations[index].shape {
                Shape::Label { .. } => {
                    effects.extend(self.start_text(index, text));
                    return effects;
                }
                Shape::Pen { .. } | Shape::Highlighter { .. } | Shape::Step { .. } => {}
                Shape::Spotlight { rect } if rect.width < 1.0 || rect.height < 1.0 => {
                    self.draft = None;
                }
                Shape::Redact { area, .. } if area.width == 0 || area.height == 0 => {
                    self.draft = None
                }
                _ if there_and_back => self.draft = None,
                _ => {}
            }
        }
        if let Some(draft) = self.draft.take() {
            if matches!(gesture.action, Action::Draw(_)) {
                self.select_drawn(&draft);
            }
            self.edits.commit(draft);
        }
        if self.cursor == Some(Cursor::Moving) {
            let cursor = self.cursor_at(at, text);
            self.cursor = Some(cursor);
            effects.push(Effect::Cursor(cursor));
        }
        effects.extend(self.redraw());
        effects
    }

    /// Whether a drag from `at` moves the selection: from a selected mark, or from inside a selected
    /// outline when no mark is there. The inside of an outline that is not selected is empty.
    fn takes_selection(&self, at: Point, hit: Option<usize>) -> bool {
        if let Some(index) = hit {
            return self.selection.contains(&index);
        }
        let annotations = &self.document().annotations;
        self.selection
            .iter()
            .any(|&index| match annotations[index].shape {
                Shape::Rectangle { rect, .. } | Shape::Spotlight { rect } => rect.contains(at),
                Shape::Ellipse { rect, .. } => {
                    let (rx, ry) = (rect.width / 2.0, rect.height / 2.0);
                    ((at.x - rect.x - rx) / rx).powi(2) + ((at.y - rect.y - ry) / ry).powi(2) < 1.0
                }
                _ => false,
            })
    }

    fn click<C>(
        &mut self,
        at: Point,
        &Gesture {
            clicks, writes_on, ..
        }: &Gesture,
        modifiers: Modifiers,
        text: &dyn TextMeasure,
    ) -> Vec<Effect<C>> {
        if self.cropping {
            return if clicks == 2 {
                self.apply_crop()
            } else {
                Vec::new()
            };
        }
        let tool = self.settings.tool;
        let hit = self.hit(at, text);
        if self.is_command(modifiers) {
            if let Some(index) = hit {
                let before = self.selection.len();
                self.selection.retain(|&selected| selected != index);
                if self.selection.len() == before {
                    self.selection.push(index);
                }
            }
            return self.redraw();
        }
        let labels = matches!(tool, Tool::Label | Tool::LabelWithArrow);
        if (labels || clicks == 2)
            && let Some(index) = hit
            && matches!(
                self.document().annotations[index].shape,
                Shape::Label { .. }
            )
        {
            return self.start_text(index, text);
        }
        let hit = self.click_takes(hit);
        let deselects = !self.selection.is_empty();
        self.selection = hit.into_iter().collect();
        let places = match tool {
            Tool::Label | Tool::LabelWithArrow | Tool::Steps => true,
            Tool::Pen | Tool::Highlighter => !deselects || writes_on,
            _ => false,
        };
        if hit.is_none() && places {
            let mut annotation = self.drawn(at, at, &[at], modifiers);
            if let Shape::Label { pointer, .. } = &mut annotation.shape {
                *pointer = None;
            }
            let mut document = self.edits.document().clone();
            document.annotations.push(annotation);
            if labels {
                let index = document.annotations.len() - 1;
                self.draft = Some(document);
                return self.start_text(index, text);
            }
            self.select_drawn(&document);
            self.edits.commit(document);
        }
        self.redraw()
    }

    fn select_drawn(&mut self, document: &Document) {
        self.selection = vec![document.annotations.len() - 1];
        self.fresh = true;
    }

    /// `hit`, unless the tool places something there. These are often placed on top of other shapes:
    /// only their own kind stops them.
    fn click_takes(&self, hit: Option<usize>) -> Option<usize> {
        hit.filter(|&index| {
            let shape = &self.document().annotations[index].shape;
            match self.settings.tool {
                Tool::Label | Tool::LabelWithArrow => matches!(shape, Shape::Label { .. }),
                Tool::Steps => matches!(shape, Shape::Step { .. }),
                _ => true,
            }
        })
    }

    fn drawn(&self, start: Point, at: Point, points: &[Point], modifiers: Modifiers) -> Annotation {
        let tool = self.settings.tool;
        let chosen = self.settings.style(tool);
        let style = chosen.style(self.density);
        let stretch = self.stretch();
        let end = if modifiers.shift {
            constrain(start, at, stretch)
        } else {
            at
        };
        let square = modifiers.shift.then_some(stretch.square());
        let area = if modifiers.alt {
            // The picture is redacted evenly around the middle, as far as it goes.
            let limit = Rect::from(self.capture);
            let limit = (tool == Tool::Redact && limit.contains(start)).then_some(limit);
            around(start, at, square, limit)
        } else {
            span(start, at, square, None)
        };
        let straight = matches!(tool, Tool::Arrow | Tool::Line);
        let start = if modifiers.alt && straight {
            opposite(start, end)
        } else {
            start
        };
        // The middle of the first line, not its top, belongs under the pointer.
        let label = |at: Point, pointer| Shape::Label {
            at: Point::new(
                at.x,
                at.y - stretch.undo(Point::new(0.0, style.font().size * 0.6)).y,
            ),
            text: String::new(),
            pointer,
        };
        let shape = match tool {
            Tool::Arrow => Shape::Arrow {
                from: start,
                to: end,
            },
            Tool::Line => Shape::Line {
                from: start,
                to: end,
            },
            Tool::Rectangle => rectangle(area, chosen.fill),
            Tool::Ellipse => Shape::Ellipse {
                rect: area,
                filled: chosen.fill == Fill::Filled,
            },
            Tool::Pen => Shape::Pen {
                points: points.to_vec(),
            },
            Tool::Highlighter => Shape::Highlighter {
                points: points.to_vec(),
            },
            Tool::Label => label(at, None),
            Tool::LabelWithArrow => label(start, Some(end)),
            Tool::Redact => Shape::Redact {
                area: PixelRect::covering(area).within(self.capture),
                look: chosen.redact,
            },
            Tool::Steps => Shape::Step { center: at },
            Tool::Select | Tool::Crop => unreachable!("they draw nothing"),
        };
        Annotation {
            shape,
            style,
            cut: false,
        }
    }

    fn show<C>(&mut self, changed: Vec<Annotation>, text: &dyn TextMeasure) -> Vec<Effect<C>> {
        let added = self.selection.is_empty();
        let shown = self.shown().into();
        let stretch = self.stretch();
        let committed = self.edits.document();
        let top = committed.annotations.len();
        let draft = self.draft.get_or_insert_with(|| {
            let mut draft = committed.clone();
            if added {
                draft.annotations.extend(changed.iter().cloned());
            }
            draft
        });
        let indices = if added { &[top][..] } else { &self.selection };
        let mut dirty: Option<Rect> = None;
        for (&index, annotation) in indices.iter().zip(changed) {
            let slot = &mut draft.annotations[index];
            // A spotlight shades the whole capture; the cover of a redaction can depend on others.
            let local = !matches!(slot.shape, Shape::Spotlight { .. } | Shape::Redact { .. })
                && !matches!(annotation.shape, Shape::Spotlight { .. });
            let area = if local {
                union(slot.bounds(stretch, text), annotation.bounds(stretch, text))
            } else {
                shown
            };
            dirty = Some(dirty.map_or(area, |dirty| union(dirty, area)));
            *slot = annotation;
        }
        let margin = -(HANDLE_RADIUS + 2.0) * self.scale;
        dirty
            .map(|area| Effect::Redraw(self.to_surface(area).inset(margin)))
            .into_iter()
            .collect()
    }

    fn show_crop<C>(&mut self, area: Rect) -> Vec<Effect<C>> {
        let extent = self.extent();
        let axis = |start: f64, end: f64, first: i32, length: u32| {
            let last = first + length as i32;
            let start = (start.round() as i32).clamp(first, last - 1);
            let end = (end.round() as i32).clamp(start + 1, last);
            (start, (end - start) as u32)
        };
        let (x, width) = axis(area.x, area.right(), extent.x, extent.width);
        let (y, height) = axis(area.y, area.bottom(), extent.y, extent.height);
        self.new_crop = Some(PixelRect {
            x,
            y,
            width,
            height,
        });
        self.redraw()
    }

    pub(super) fn marquee(&self) -> Option<Rect> {
        self.gesture
            .as_ref()
            .filter(|gesture| gesture.dragged && matches!(gesture.action, Action::Marquee { .. }))
            .map(|gesture| Rect::from_corners(gesture.start, gesture.at))
    }

    pub(super) fn cursor_at(&self, at: Point, text: &dyn TextMeasure) -> Cursor {
        if let Some(handle) = self.handle_at(at) {
            return match handle {
                Handle::Box((0, _)) | Handle::Crop((0, _)) => Cursor::ResizeVertical,
                Handle::Box((_, 0)) | Handle::Crop((_, 0)) => Cursor::ResizeHorizontal,
                Handle::Box((x, y)) | Handle::Crop((x, y)) if x == y => Cursor::ResizeFalling,
                Handle::Box(_) | Handle::Crop(_) => Cursor::ResizeRising,
                Handle::From | Handle::To => Cursor::Move,
            };
        }
        let tool = self.tool();
        let movable = match tool {
            Tool::Crop => false,
            Tool::Select if self.hit(at, text).is_some() => true,
            _ => !self.writes_on() && self.takes_selection(at, self.hit(at, text)),
        };
        match tool {
            _ if movable => Cursor::Move,
            Tool::Select => Cursor::Arrow,
            // Strokes often begin on others.
            Tool::Crop | Tool::Pen | Tool::Highlighter => Cursor::Crosshair,
            _ if self.click_takes(self.hit(at, text)).is_some() => Cursor::Arrow,
            _ => Cursor::Crosshair,
        }
    }

    /// The nearest one in reach: on a small shape they are close together.
    fn handle_at(&self, at: Point) -> Option<Handle> {
        // The middle of a small shape is left to move it.
        let middle = match self.selection[..] {
            [index] => self.document().annotations[index].shape.frame(),
            _ => None,
        };
        let stretch = self.stretch();
        let in_middle = middle.is_some_and(|frame| {
            let (frame, at) = (stretch.apply_to(frame), stretch.apply(at));
            let half = |length: f64| {
                let free = length - 2.0 * self.logical(HANDLE_RADIUS);
                free.clamp(0.0, self.logical(LEAST_MIDDLE)) / 2.0
            };
            (at.x - frame.x - frame.width / 2.0).abs() < half(frame.width)
                && (at.y - frame.y - frame.height / 2.0).abs() < half(frame.height)
        });
        self.handles()
            .into_iter()
            .filter(|(handle, _)| !(in_middle && matches!(handle, Handle::Box(_))))
            .map(|(handle, point)| (handle, self.apart(point, at)))
            .filter(|(_, away)| *away <= self.logical(HANDLE_REACH))
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(handle, _)| handle)
    }

    fn hit(&self, at: Point, text: &dyn TextMeasure) -> Option<usize> {
        let slop = self.logical(HIT_SLOP);
        let stretch = self.stretch();
        let annotations = self.document().annotations.iter().enumerate();
        // The highest painted: redactions lie under spotlights, and both under everything else.
        annotations
            .filter(|(_, annotation)| {
                let clip = self.clip_of(annotation);
                // On the edge of the picture the slop reaches out of it.
                let near = stretch.apply_to(clip).inset(-slop);
                near.contains(stretch.apply(at))
                    && annotation.hit(at, slop, stretch, text)
                    && common(annotation.bounds(stretch, text), clip).is_some()
            })
            .max_by_key(|(index, annotation)| {
                let layer = match annotation.shape {
                    Shape::Redact { .. } => 0,
                    Shape::Spotlight { .. } => 1,
                    _ => 2,
                };
                (layer, *index)
            })
            .map(|(index, _)| index)
    }

    /// Where the screen shows a mark: what is cut away must not be moved back unseen.
    fn clip_of(&self, annotation: &Annotation) -> Rect {
        let document = self.document();
        if self.cropping || self.crop_resizable {
            self.extent().into()
        } else if annotation.cut {
            document.window(self.capture).into()
        } else {
            document.canvas(self.capture).into()
        }
    }

    pub(super) fn drop_gesture(&mut self) {
        match self.gesture.take().map(|gesture| gesture.action) {
            Some(Action::Marquee { before, .. }) => self.selection = before,
            Some(Action::DrawCrop(waited) | Action::ResizeCrop(_, _, waited)) => {
                self.new_crop = waited;
            }
            _ => {}
        }
        self.pulled = None;
        self.draft = None;
    }

    fn is_command(&self, modifiers: Modifiers) -> bool {
        self.platform.command(modifiers)
    }
}

fn common(a: Rect, b: Rect) -> Option<Rect> {
    let (left, top) = (a.x.max(b.x), a.y.max(b.y));
    let (right, bottom) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    (left < right && top < bottom).then(|| Rect::new(left, top, right - left, bottom - top))
}

fn constrain(from: Point, to: Point, stretch: Stretch) -> Point {
    let (from, to) = (stretch.apply(from), stretch.apply(to));
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let slope = std::f64::consts::FRAC_PI_8.tan();
    stretch.undo(if dy.abs() <= dx.abs() * slope {
        Point::new(to.x, from.y)
    } else if dx.abs() <= dy.abs() * slope {
        Point::new(from.x, to.y)
    } else {
        let side = (dx.abs() + dy.abs()) / 2.0;
        Point::new(from.x + side.copysign(dx), from.y + side.copysign(dy))
    })
}

/// The rectangle from the fixed corner towards `to`, with `ratio` of width to height, inside
/// `limit`.
fn span(corner: Point, to: Point, ratio: Option<f64>, limit: Option<Rect>) -> Rect {
    let (dx, dy) = (to.x - corner.x, to.y - corner.y);
    let (mut width, mut height) = (dx.abs(), dy.abs());
    if let Some(ratio) = ratio {
        width = width.max(height * ratio);
        height = width / ratio;
    }
    if let Some(limit) = limit {
        let room = |delta: f64, before: f64, after: f64| if delta < 0.0 { before } else { after };
        let room_x = room(dx, corner.x - limit.x, limit.right() - corner.x);
        let room_y = room(dy, corner.y - limit.y, limit.bottom() - corner.y);
        width = width.min(room_x);
        height = height.min(room_y);
        if let Some(ratio) = ratio {
            width = width.min(height * ratio);
            height = width / ratio;
        }
    }
    let end = Point::new(
        corner.x + width.copysign(dx),
        corner.y + height.copysign(dy),
    );
    Rect::from_corners(corner, end)
}

/// As `span`, with the middle fixed instead of a corner: at the edge of `limit` both sides stop.
fn around(middle: Point, to: Point, ratio: Option<f64>, limit: Option<Rect>) -> Rect {
    let (width, height) = ((to.x - middle.x).abs(), (to.y - middle.y).abs());
    let (width, height) = match ratio {
        Some(ratio) => (width.max(height * ratio), height.max(width / ratio)),
        None => (width, height),
    };
    halves(middle, width, height, ratio, limit)
}

fn stretch_around(
    area: Rect,
    side: Side,
    delta: Point,
    ratio: Option<f64>,
    limit: Option<Rect>,
) -> Rect {
    let middle = side_point(area, (0, 0));
    let half = |side: i8, half: f64, delta: f64| (half + f64::from(side) * delta).abs();
    let (mut width, mut height) = (
        half(side.0, area.width / 2.0, delta.x),
        half(side.1, area.height / 2.0, delta.y),
    );
    if let Some(ratio) = ratio {
        if side.0 == 0 {
            width = height * ratio;
        } else if side.1 == 0 {
            height = width / ratio;
        } else {
            width = width.max(height * ratio);
            height = width / ratio;
        }
    }
    halves(middle, width, height, ratio, limit)
}

fn halves(
    middle: Point,
    mut width: f64,
    mut height: f64,
    ratio: Option<f64>,
    limit: Option<Rect>,
) -> Rect {
    if let Some(limit) = limit {
        let room = |at: f64, start: f64, end: f64| (at - start).min(end - at).max(0.0);
        width = width.min(room(middle.x, limit.x, limit.right()));
        height = height.min(room(middle.y, limit.y, limit.bottom()));
        if let Some(ratio) = ratio {
            width = width.min(height * ratio);
            height = width / ratio;
        }
    }
    let (x, y) = (middle.x - width, middle.y - height);
    Rect::new(x, y, 2.0 * width, 2.0 * height)
}

fn middle(a: Point, b: Point) -> Point {
    Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0)
}

fn opposite(middle: Point, at: Point) -> Point {
    Point::new(2.0 * middle.x - at.x, 2.0 * middle.y - at.y)
}

/// `area` with one side or corner moved by `delta`. With `ratio` a side stretches the other axis
/// around its middle.
fn stretch(area: Rect, side: Side, delta: Point, ratio: Option<f64>, limit: Option<Rect>) -> Rect {
    let mut fixed = side_point(area, (-side.0, -side.1));
    let mut to = side_point(area, side);
    if side.0 != 0 {
        to.x += delta.x;
    }
    if side.1 != 0 {
        to.y += delta.y;
    }
    if side.0 != 0 && side.1 != 0 {
        return span(fixed, to, ratio, limit);
    }
    if ratio.is_none() {
        if side.0 == 0 {
            (fixed.x, to.x) = (area.x, area.right());
        } else {
            (fixed.y, to.y) = (area.y, area.bottom());
        }
        return span(fixed, to, None, limit);
    }
    // Grown from the middle to one side only, then centred: the room is twice the smaller half.
    let half = |middle: f64, start: f64, end: f64| 2.0 * (middle - start).min(end - middle);
    let limit = limit.map(|limit| {
        if side.0 == 0 {
            let room = half(fixed.x, limit.x, limit.right());
            Rect::new(fixed.x, limit.y, room, limit.height)
        } else {
            let room = half(fixed.y, limit.y, limit.bottom());
            Rect::new(limit.x, fixed.y, limit.width, room)
        }
    });
    let mut result = span(fixed, to, ratio, limit);
    if side.0 == 0 {
        result.x -= result.width / 2.0;
    } else {
        result.y -= result.height / 2.0;
    }
    result
}

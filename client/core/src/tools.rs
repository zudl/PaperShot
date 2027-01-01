mod gesture;
mod resize;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::canvas::{Canvas, Color, Font, Path, Sampling, Stroke, TextMeasure};
use crate::document::{
    Annotation, Document, Edits, OPAQUE, PALETTE, RedactLook, Shape, Showing, Source, Stretch,
    Style, allowed, distance, is_opaque, label_box, longest_beside, pointer_start, rescaled, union,
    whole,
};
use crate::event::{Button, Event};
use crate::geometry::{PixelRect, PixelSize, Point, Rect, Transform};
use crate::keymap::{Action, Platform};
use crate::surface::{Cursor, Effect, TextField};
use gesture::{Gesture, Handle};
use resize::{Pulled, grips};

pub(crate) const WIDTHS: [f64; 13] = [
    2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 12.0, 16.0, 20.0, 24.0, 32.0,
];

/// Percent.
pub(crate) const OPACITIES: std::ops::RangeInclusive<u8> = 10..=OPAQUE;

const ACCENT: Color = PALETTE[4];
const CROP_SHADE: Color = Color::BLACK.with_alpha(140);
/// Logical pixels.
const HANDLE_RADIUS: f64 = 4.0;
const CANVAS_MARGIN: f64 = 8.0;
const GRIP_RADIUS: f64 = 6.0;
const GRIP_REACH: f64 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wanted {
    Scale(f64),
    Width(u32),
    Height(u32),
    Sides(f64, f64),
    /// The other one stays.
    Side {
        wide: bool,
        length: f64,
        beside: u32,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tool {
    #[default]
    Arrow,
    Rectangle,
    Line,
    Ellipse,
    Pen,
    Label,
    LabelWithArrow,
    Redact,
    Select,
    Highlighter,
    Steps,
    Crop,
}

impl Tool {
    fn writes(self) -> bool {
        matches!(self, Self::Label | Self::LabelWithArrow)
    }
}

pub const TOOLS: [(Tool, &str); 12] = [
    (Tool::Arrow, "edit.arrow"),
    (Tool::Rectangle, "edit.rectangle"),
    (Tool::Line, "edit.line"),
    (Tool::Ellipse, "edit.ellipse"),
    (Tool::Pen, "edit.pen"),
    (Tool::Label, "edit.label"),
    (Tool::LabelWithArrow, "edit.labelWithArrow"),
    (Tool::Redact, "edit.redact"),
    (Tool::Crop, "edit.crop"),
    (Tool::Select, "edit.select"),
    (Tool::Highlighter, "edit.highlighter"),
    (Tool::Steps, "edit.steps"),
];

/// Of rectangles; ellipses have no spotlight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Fill {
    Outline,
    Filled,
    Spotlight,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolStyle {
    pub color: Color,
    /// Points; that of an annotation is in pixels of the capture.
    pub width: f64,
    pub dashed: bool,
    pub fill: Fill,
    pub redact: RedactLook,
    /// Percent.
    #[serde(default = "opaque", skip_serializing_if = "is_opaque")]
    pub opacity: u8,
}

fn opaque() -> u8 {
    OPAQUE
}

impl ToolStyle {
    fn of(annotation: &Annotation, density: f64) -> Self {
        let Style {
            color,
            width,
            dashed,
            opacity,
        } = annotation.style;
        let fill = match annotation.shape {
            Shape::Rectangle { filled: true, .. } | Shape::Ellipse { filled: true, .. } => {
                Fill::Filled
            }
            Shape::Spotlight { .. } => Fill::Spotlight,
            _ => Fill::Outline,
        };
        let redact = match annotation.shape {
            Shape::Redact { look, .. } => look,
            _ => RedactLook::default(),
        };
        Self {
            color,
            width: width / density,
            dashed,
            fill,
            redact,
            opacity,
        }
    }

    fn style(self, density: f64) -> Style {
        Style {
            color: self.color,
            width: self.width * density,
            dashed: self.dashed,
            opacity: self.opacity,
        }
    }

    fn apply(self, annotation: &mut Annotation, density: f64) {
        annotation.style = self.style(density);
        match &mut annotation.shape {
            Shape::Rectangle { rect, .. } | Shape::Spotlight { rect } => {
                annotation.shape = rectangle(*rect, self.fill);
            }
            Shape::Ellipse { filled, .. } => *filled = self.fill == Fill::Filled,
            Shape::Redact { look, .. } => *look = self.redact,
            _ => {}
        }
    }

    pub fn step_width(&mut self, wider: bool) {
        let next = if wider {
            WIDTHS.into_iter().find(|width| *width > self.width)
        } else {
            WIDTHS.into_iter().rev().find(|width| *width < self.width)
        };
        self.width = next.unwrap_or(self.width);
    }
}

fn rectangle(rect: Rect, fill: Fill) -> Shape {
    match fill {
        Fill::Spotlight => Shape::Spotlight { rect },
        _ => Shape::Rectangle {
            rect,
            filled: fill == Fill::Filled,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolSettings {
    pub tool: Tool,
    /// Of every tool but the highlighter.
    color: Color,
    width: f64,
    /// Of the two tools with text: `ToolStyle::width`, which gives its size.
    text_width: f64,
    /// Of every tool but the highlighter.
    #[serde(skip_serializing_if = "is_opaque")]
    opacity: u8,
    /// Only the tools whose style was changed; colour, width and opacity count for the
    /// highlighter only.
    styles: BTreeMap<Tool, ToolStyle>,
}

impl Default for ToolSettings {
    fn default() -> Self {
        Self {
            tool: Tool::default(),
            color: PALETTE[0],
            width: 4.0,
            text_width: 4.0,
            opacity: OPAQUE,
            styles: BTreeMap::new(),
        }
    }
}

impl ToolSettings {
    /// Of a file. Crop ends with the area it takes: it is never the last tool.
    pub(crate) fn validated(self) -> Option<Self> {
        let own = [(self.width, self.opacity), (self.text_width, self.opacity)];
        let styles = self
            .styles
            .values()
            .map(|style| (style.width, style.opacity));
        let drawn = own
            .into_iter()
            .chain(styles)
            .all(|(width, opacity)| width > 0.0 && OPACITIES.contains(&opacity));
        (self.tool != Tool::Crop && drawn).then_some(self)
    }

    fn style(&self, tool: Tool) -> ToolStyle {
        let style = self.styles.get(&tool).copied().unwrap_or(ToolStyle {
            color: PALETTE[0],
            width: 24.0,
            dashed: false,
            fill: Fill::Outline,
            redact: RedactLook::default(),
            opacity: OPAQUE,
        });
        if tool == Tool::Highlighter {
            return style;
        }
        ToolStyle {
            color: self.color,
            width: if tool.writes() {
                self.text_width
            } else {
                self.width
            },
            opacity: self.opacity,
            ..style
        }
    }

    fn width_of(&mut self, tool: Tool) -> &mut f64 {
        if tool.writes() {
            &mut self.text_width
        } else {
            &mut self.width
        }
    }

    fn set_style(&mut self, tool: Tool, style: ToolStyle) {
        if tool != Tool::Highlighter {
            self.color = style.color;
            *self.width_of(tool) = style.width;
            self.opacity = style.opacity;
        }
        self.styles.insert(tool, style);
    }

    /// Takes what one surface changed, from `old` to `new`: another one may have changed the rest.
    pub fn merge(&mut self, [old, new]: &[Self; 2]) {
        self.tool = pick(old.tool, new.tool, self.tool);
        for tool in new.styles.keys() {
            self.follow(*tool, old.style(*tool), new.style(*tool));
        }
    }

    fn follow(&mut self, tool: Tool, old: ToolStyle, new: ToolStyle) {
        let now = self.style(tool);
        let style = ToolStyle {
            color: pick(old.color, new.color, now.color),
            width: pick(old.width, new.width, now.width),
            dashed: pick(old.dashed, new.dashed, now.dashed),
            fill: pick(old.fill, new.fill, now.fill),
            redact: pick(old.redact, new.redact, now.redact),
            opacity: pick(old.opacity, new.opacity, now.opacity),
        };
        self.set_style(tool, style);
    }
}

fn pick<T: PartialEq>(old: T, new: T, now: T) -> T {
    if new == old { now } else { new }
}

/// The label being typed: its text goes to the draft until `finish_text`.
struct Typing {
    index: usize,
    anchor: Anchor,
    /// Where the label goes at the end. Meanwhile it stays where the user can see it.
    place: Point,
}

/// The top corner a label grows from, away from its arrow.
#[derive(Clone, Copy)]
struct Anchor {
    /// The corner of a plain label, the middle of one with an arrow: its tail is there.
    at: Point,
    centred: bool,
}

impl Anchor {
    /// Anchors are in stretched pixels.
    fn of(annotation: &Annotation, stretch: Stretch, text: &dyn TextMeasure) -> Option<Self> {
        let Shape::Label {
            at,
            text: content,
            pointer,
        } = &annotation.shape
        else {
            return None;
        };
        let area = label_box(text, stretch.apply(*at), content, &annotation.style);
        let centred = pointer.is_some();
        let at = if centred {
            area.center()
        } else {
            Point::new(area.x, area.y)
        };
        Some(Self { at, centred })
    }

    fn lay_out(
        self,
        annotation: &mut Annotation,
        limit: Rect,
        stretch: Stretch,
        text: &dyn TextMeasure,
    ) -> Option<Rect> {
        let Annotation { shape, style, .. } = annotation;
        let Shape::Label {
            at,
            text: content,
            pointer,
        } = shape
        else {
            return None;
        };
        let Rect { width, height, .. } = label_box(text, *at, content, style);
        let limit = stretch.apply_to(limit).inset(style.outline());
        let place = |x: f64, y: f64| {
            let x = x.min(limit.right() - width).max(limit.x);
            let y = y.min(limit.bottom() - height).max(limit.y);
            Rect::new(x, y, width, height)
        };
        let Point { x, y } = self.at;
        let (left, top) = if self.centred {
            (x - width / 2.0, y - height / 2.0)
        } else {
            (x, y)
        };
        let mut area = place(left, top);
        if let Some(tip) = pointer.map(|tip| stretch.apply(tip)) {
            let shaft = |area: Rect| distance(pointer_start(area, tip), tip);
            let drawn = shaft(Rect::new(x, top, 0.0, height));
            let visible = style.width * 4.0;
            // An arrow drawn shorter may stay so.
            let enough = if drawn > 0.0 {
                visible.min(drawn)
            } else {
                visible
            };
            // A text that grows over the tip moves away from it.
            let (before, behind) = (tip.x - enough - width, tip.x + enough);
            let aside = if x <= tip.x {
                [before, behind]
            } else {
                [behind, before]
            };
            let fits = |x: &f64| *x >= limit.x && x + width <= limit.right();
            let gap = style.font().size;
            let clear = [left]
                .into_iter()
                .chain(aside.into_iter().filter(fits))
                .map(|x| place(x, top))
                .chain([tip.y - gap - height, tip.y + gap].map(|y| place(left, y)))
                // Moving rounds.
                .find(|area| shaft(*area) + 0.001 >= enough);
            area = clear.unwrap_or(area);
        }
        let area = stretch.undo_to(area);
        *at = Point::new(area.x, area.y);
        Some(area)
    }
}

pub struct Annotator {
    platform: Platform,
    capture: PixelSize,
    edits: Edits,
    /// The document during a gesture or typing.
    draft: Option<Document>,
    /// A new size that the draft shows. It becomes an undo step with the next thing that is done.
    sized: Option<Wanted>,
    /// The draft before `preview` replaced it.
    previewed: Option<Option<Document>>,
    gesture: Option<Gesture>,
    typing: Option<Typing>,
    selection: Vec<usize>,
    /// It is selected because it was just drawn, not by a click.
    fresh: bool,
    settings: ToolSettings,
    /// The Crop tool; the one in `settings` comes back after it.
    cropping: bool,
    /// Drawn or dragged, not in the document yet.
    new_crop: Option<PixelRect>,
    pub resizing: bool,
    pub free: bool,
    limited: bool,
    pulled: Option<Pulled>,
    /// The crop has its handles under every tool, and they need no confirmation: the overlay.
    pub crop_resizable: bool,
    /// Pixels of the capture per point.
    pub density: f64,
    /// Where the surface shows the capture and what is around it. Set before `place`.
    pub room: Rect,
    view: Rect,
    scale: f64,
    cursor: Option<Cursor>,
}

impl Annotator {
    pub fn new(
        platform: Platform,
        capture: PixelSize,
        document: Document,
        settings: ToolSettings,
    ) -> Self {
        Self {
            platform,
            capture,
            edits: Edits::new(document),
            draft: None,
            sized: None,
            previewed: None,
            gesture: None,
            typing: None,
            selection: Vec::new(),
            fresh: false,
            settings,
            cropping: false,
            new_crop: None,
            resizing: false,
            free: false,
            limited: false,
            pulled: None,
            crop_resizable: false,
            density: 1.0,
            room: Rect::default(),
            view: capture.into(),
            scale: 1.0,
            cursor: None,
        }
    }

    /// Where the surface shows `shown`, and its `View::scale`.
    pub fn place(&mut self, frame: Rect, scale: f64) {
        let map = Transform::map(self.shown().into(), frame);
        self.view = map_rect(map, self.capture.into());
        self.scale = scale;
    }

    pub fn frame(&self) -> Rect {
        self.to_surface(self.shown().into())
    }

    /// What is on the screen, in pixels of the capture: the canvas, or everything where the crop can
    /// be changed.
    pub fn shown(&self) -> PixelRect {
        if self.cropping || self.crop_resizable {
            self.extent()
        } else {
            self.document().canvas(self.capture)
        }
    }

    pub fn extent(&self) -> PixelRect {
        let whole = self.whole();
        match self.edits.document().canvas {
            Some(canvas) => PixelRect::covering(union(whole.into(), canvas.into())),
            None => whole,
        }
    }

    /// Completes a change: the canvas follows the marks. Not for a selection on the live screen.
    pub fn fit_canvas(&mut self, text: &dyn TextMeasure) {
        let (capture, margin) = (self.capture, CANVAS_MARGIN * self.density);
        self.edits
            .fit(|document, before| document.fit_canvas(before, capture, margin, text));
        if let Some(wanted) = self.sized {
            self.draft = Some(self.with_output(wanted));
        }
    }

    pub fn tool(&self) -> Tool {
        if self.cropping {
            Tool::Crop
        } else {
            self.settings.tool
        }
    }

    pub fn waiting_crop(&self) -> Option<Rect> {
        let waits = self.cropping && !self.crop_resizable && self.gesture.is_none();
        (waits && self.has_crop()).then(|| self.to_surface(self.crop().into()))
    }

    pub fn has_pending_crop(&self) -> bool {
        self.new_crop.is_some()
    }

    /// Includes the gesture or text in progress, not a crop that waits.
    pub fn document(&self) -> &Document {
        self.draft.as_ref().unwrap_or(self.edits.document())
    }

    /// Without the gesture or text in progress.
    pub fn finished(&self) -> &Document {
        self.edits.document()
    }

    pub fn settings(&self) -> &ToolSettings {
        &self.settings
    }

    pub fn event<C>(&mut self, event: &Event, text: &dyn TextMeasure) -> Vec<Effect<C>> {
        if matches!(event, Event::Text(_)) {
            self.end_preview();
        }
        if let Some(effects) = self.pull_grip(event) {
            return effects;
        }
        match event {
            Event::PointerDown {
                at,
                button: Button::Primary,
                clicks,
                modifiers,
            } => self.press(self.to_capture(*at), *clicks, *modifiers, text),
            Event::PointerMove { at, modifiers } => {
                let at = self.to_capture(*at);
                if self.gesture.is_some() {
                    self.drag(at, *modifiers, text)
                } else {
                    let cursor = Some(self.cursor_at(at, text));
                    if cursor == self.cursor {
                        return Vec::new();
                    }
                    self.cursor = cursor;
                    cursor.map(Effect::Cursor).into_iter().collect()
                }
            }
            Event::PointerUp {
                at,
                button: Button::Primary,
                modifiers,
            } => self.release(self.to_capture(*at), *modifiers, text),
            Event::PointerLeave => {
                self.cursor = None;
                Vec::new()
            }
            Event::Modifiers(modifiers) => match &self.gesture {
                Some(gesture) => self.drag(gesture.at, *modifiers, text),
                None => Vec::new(),
            },
            Event::Text(content) => self.type_text(content, text),
            Event::Focus(false) => self.finish_text(),
            _ => Vec::new(),
        }
    }

    /// `None`: the action is not of the annotations, the host performs it.
    pub fn perform<C>(
        &mut self,
        action: &Action,
        text: &dyn TextMeasure,
    ) -> Option<Vec<Effect<C>>> {
        if let Some((tool, _)) = TOOLS.iter().find(|(_, id)| *id == action.id) {
            return Some(self.set_tool(*tool));
        }
        Some(match action.id {
            "edit.widthDown" => self.restyle(|style| style.step_width(false), text),
            "edit.widthUp" => self.restyle(|style| style.step_width(true), text),
            "edit.undo" => self.undo(),
            "edit.redo" => self.redo(),
            "edit.duplicate" => self.duplicate(),
            "edit.delete" => self.delete(),
            _ => return None,
        })
    }

    pub fn set_tool<C>(&mut self, tool: Tool) -> Vec<Effect<C>> {
        let mut effects = self.settle();
        self.selection.clear();
        if tool == Tool::Crop {
            self.cropping = true;
        } else {
            effects.extend(self.apply_crop());
            self.settings.tool = tool;
        }
        self.edits.forget_crop();
        effects
    }

    pub fn target(&self) -> Tool {
        let shown = self.typing.as_ref().map(|typing| typing.index);
        let Some(index) = shown.or(self.selection.first().copied()) else {
            return self.tool();
        };
        match self.document().annotations[index].shape {
            Shape::Arrow { .. } => Tool::Arrow,
            Shape::Line { .. } => Tool::Line,
            Shape::Rectangle { .. } | Shape::Spotlight { .. } => Tool::Rectangle,
            Shape::Ellipse { .. } => Tool::Ellipse,
            Shape::Pen { .. } => Tool::Pen,
            Shape::Highlighter { .. } => Tool::Highlighter,
            Shape::Label { pointer: None, .. } => Tool::Label,
            Shape::Label { .. } => Tool::LabelWithArrow,
            Shape::Step { .. } => Tool::Steps,
            Shape::Redact { .. } => Tool::Redact,
        }
    }

    /// Of the label being typed, else of the selection, else of the tool.
    pub fn style(&self) -> ToolStyle {
        let shown = self.typing.as_ref().map(|typing| typing.index);
        match shown.or(self.selection.first().copied()) {
            Some(index) => ToolStyle::of(&self.document().annotations[index], self.density),
            None => self.settings.style(self.settings.tool),
        }
    }

    /// Shows what `restyle` would change, while a control is dragged; nothing is kept. The next
    /// one, or anything else that is done, takes it back.
    pub fn preview<C>(
        &mut self,
        change: impl Fn(&mut ToolStyle),
        text: &dyn TextMeasure,
    ) -> Vec<Effect<C>> {
        self.end_preview();
        self.commit_size();
        if self.cropping {
            return Vec::new();
        }
        self.previewed = Some(self.draft.clone());
        let limit = self.label_limit();
        let density = self.density;
        let stretch = self.stretch();
        let restyle = |annotation: &mut Annotation| {
            let anchor = Anchor::of(annotation, stretch, text);
            let mut style = ToolStyle::of(annotation, density);
            change(&mut style);
            style.apply(annotation, density);
            if let Some(anchor) = anchor {
                anchor.lay_out(annotation, limit, stretch, text);
            }
        };
        if let (Some(typing), Some(draft)) = (&self.typing, &mut self.draft) {
            restyle(&mut draft.annotations[typing.index]);
            return self.lay_out_text(text);
        }
        if self.selection.is_empty() {
            return Vec::new();
        }
        let mut draft = self.edits.document().clone();
        for &index in &self.selection {
            restyle(&mut draft.annotations[index]);
        }
        self.draft = Some(draft);
        self.redraw()
    }

    pub fn drop_preview<C>(&mut self, text: &dyn TextMeasure) -> Vec<Effect<C>> {
        self.end_preview();
        if self.typing.is_some() {
            self.lay_out_text(text)
        } else {
            self.redraw()
        }
    }

    fn end_preview(&mut self) {
        if let Some(draft) = self.previewed.take() {
            self.draft = draft;
        }
    }

    pub fn has_selection(&self) -> bool {
        self.typing.is_some() || !self.selection.is_empty()
    }

    /// Changes what `style` shows, and the tool that draws it: the next shape looks the same.
    pub fn restyle<C>(
        &mut self,
        change: impl Fn(&mut ToolStyle),
        text: &dyn TextMeasure,
    ) -> Vec<Effect<C>> {
        self.end_preview();
        self.commit_size();
        if self.cropping {
            return Vec::new();
        }
        let old = self.style();
        let mut new = old;
        change(&mut new);
        self.settings.follow(self.target(), old, new);
        let limit = self.label_limit();
        let density = self.density;
        let restyle = |annotation: &mut Annotation| {
            let mut style = ToolStyle::of(annotation, density);
            change(&mut style);
            style.apply(annotation, density);
        };
        if self.typing.is_none() && !self.selection.is_empty() {
            let mut document = self.edits.document().clone();
            let stretch = self.stretch();
            for &index in &self.selection {
                let annotation = &mut document.annotations[index];
                let anchor = Anchor::of(annotation, stretch, text);
                restyle(annotation);
                if let Some(anchor) = anchor {
                    anchor.lay_out(annotation, limit, stretch, text);
                }
            }
            self.edits.commit(document);
            return self.redraw();
        }
        let (Some(typing), Some(draft)) = (&self.typing, &mut self.draft) else {
            return Vec::new();
        };
        restyle(&mut draft.annotations[typing.index]);
        self.lay_out_text(text)
    }

    pub fn can_undo(&self) -> bool {
        let resized = self.sized.is_some() && self.document() != self.edits.document();
        resized || self.edits.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.edits.can_redo()
    }

    /// Of a crop as the last thing done: gives the Crop tool back for another try.
    pub fn undo<C>(&mut self) -> Vec<Effect<C>> {
        let crop = self.edits.at_crop();
        let (walked, effects) = self.walk(Edits::undo);
        self.cropping |= walked && crop;
        effects
    }

    pub fn redo<C>(&mut self) -> Vec<Effect<C>> {
        let (walked, effects) = self.walk(Edits::redo);
        self.cropping &= !(walked && self.edits.at_crop());
        effects
    }

    /// During a gesture, or before a changed crop is applied, it only drops that. `true`: a step.
    fn walk<C>(&mut self, step: impl Fn(&mut Edits) -> bool) -> (bool, Vec<Effect<C>>) {
        let unfinished = self.gesture.is_some() || self.new_crop.is_some();
        let effects = self.settle();
        self.new_crop = None;
        let walked = !unfinished && step(&mut self.edits);
        if !unfinished {
            self.selection.clear();
        }
        (walked, effects)
    }

    pub fn delete<C>(&mut self) -> Vec<Effect<C>> {
        let effects = self.settle();
        let mut document = self.edits.document().clone();
        let mut index = 0;
        document.annotations.retain(|_| {
            index += 1;
            !self.selection.contains(&(index - 1))
        });
        self.edits.commit(document);
        self.selection.clear();
        effects
    }

    pub fn duplicate<C>(&mut self) -> Vec<Effect<C>> {
        let effects = self.settle();
        let mut document = self.edits.document().clone();
        let first = document.annotations.len();
        let offset = self.logical(16.0);
        // The copies keep the order of painting, not of clicking.
        self.selection.sort_unstable();
        for &index in &self.selection {
            let mut copy = document.annotations[index].clone();
            copy.shape.translate(offset, offset);
            document.annotations.push(copy);
        }
        self.selection = (first..document.annotations.len()).collect();
        self.edits.commit(document);
        effects
    }

    pub fn clear_crop<C>(&mut self) -> Vec<Effect<C>> {
        let effects = self.settle();
        self.cropping = false;
        self.new_crop = None;
        let document = self.with_crop(self.extent());
        self.edits.commit(document);
        effects
    }

    /// `crop` lies inside `extent` and is not empty.
    pub fn set_crop<C>(&mut self, crop: PixelRect) -> Vec<Effect<C>> {
        let effects = self.settle();
        let document = self.with_crop(crop);
        if self.crop_resizable {
            self.new_crop = None;
            self.edits.commit(document);
        } else {
            self.selection.clear();
            self.cropping = true;
            self.new_crop = (document != *self.edits.document()).then_some(crop);
        }
        effects
    }

    pub fn apply_crop<C>(&mut self) -> Vec<Effect<C>> {
        if !self.cropping {
            return Vec::new();
        }
        let effects = self.settle();
        self.cropping = false;
        if let Some(crop) = self.new_crop.take() {
            let document = self.with_crop(crop);
            if self.edits.commit(document) {
                self.edits.mark_crop();
            }
        }
        effects
    }

    pub fn output_size(&self) -> PixelSize {
        match self.new_crop {
            Some(crop) => self.with_crop(crop).output_size(self.capture),
            None => self.document().output_size(self.capture),
        }
    }

    pub fn full_size(&self) -> PixelSize {
        match self.new_crop {
            Some(crop) => self.with_crop(crop).canvas(self.capture).size(),
            None => self.document().canvas(self.capture).size(),
        }
    }

    /// Of the output to what it is made of: the surface shows it so.
    pub fn output_scale(&self) -> (f64, f64) {
        let (output, full) = (self.output_size(), self.full_size());
        let of = |part: u32, all: u32| f64::from(part) / f64::from(all.max(1));
        (of(output.width, full.width), of(output.height, full.height))
    }

    /// One side as typed; the other follows it, or stays when `free`.
    pub fn resize_side<C>(&mut self, wide: bool, length: u32) -> Vec<Effect<C>> {
        let PixelSize { width, height } = self.output_size();
        let (side, other) = if wide {
            (width, height)
        } else {
            (height, width)
        };
        let wanted = if self.free {
            Wanted::Side {
                wide,
                length: length.into(),
                beside: other,
            }
        } else if !self.stretch().is_none() {
            // The lock keeps the proportions it found.
            let part = f64::from(length) / f64::from(side);
            Wanted::Sides(f64::from(width) * part, f64::from(height) * part)
        } else if wide {
            Wanted::Width(length)
        } else {
            Wanted::Height(length)
        };
        self.resize(wanted)
    }

    pub fn resize<C>(&mut self, wanted: Wanted) -> Vec<Effect<C>> {
        // Instead of the size before it.
        self.drop_size();
        let mut effects = self.apply_crop();
        effects.extend(self.settle());
        self.show_size(wanted);
        effects
    }

    fn show_size(&mut self, wanted: Wanted) {
        self.draft = Some(self.with_output(wanted));
        self.sized = Some(wanted);
        self.limited = self.allowed(wanted).1;
    }

    pub fn is_sized(&self) -> bool {
        self.sized.is_some()
    }

    pub fn is_limited(&self) -> bool {
        self.sized.is_some() && self.limited
    }

    pub fn commit_size(&mut self) {
        if let Some(wanted) = self.sized.take() {
            self.draft = None;
            self.edits.commit(self.with_output(wanted));
        }
    }

    /// `true`: there was one.
    pub fn drop_size(&mut self) -> bool {
        let dropped = self.sized.take().is_some();
        if dropped {
            self.draft = None;
        }
        dropped
    }

    fn with_output(&self, wanted: Wanted) -> Document {
        let (size, _) = self.allowed(wanted);
        let mut document = self.edits.document().clone();
        document.output_size = (size != self.full_size()).then_some(size);
        document
    }

    fn allowed(&self, wanted: Wanted) -> (PixelSize, bool) {
        let full = self.full_size();
        let (width, height) = (f64::from(full.width), f64::from(full.height));
        let scaled = |scale: f64| (width * scale, height * scale);
        let (width, height) = match wanted {
            Wanted::Scale(scale) => scaled(scale),
            Wanted::Width(wide) => scaled(f64::from(wide) / width),
            Wanted::Height(high) => scaled(f64::from(high) / height),
            Wanted::Sides(width, height) => (width, height),
            Wanted::Side {
                wide,
                length,
                beside,
            } => {
                let longest = longest_beside(beside, full);
                let side = (length.round() as u32).clamp(1, longest);
                let (width, height) = if wide { (side, beside) } else { (beside, side) };
                return (PixelSize { width, height }, length > f64::from(longest));
            }
        };
        allowed(width, height, full)
    }

    pub(crate) fn stretch(&self) -> Stretch {
        self.document().stretch(self.capture)
    }

    /// Between two points of the capture, as a mark there is long.
    fn apart(&self, a: Point, b: Point) -> f64 {
        let stretch = self.stretch();
        distance(stretch.apply(a), stretch.apply(b))
    }

    /// For `Esc`: `None` when there is no gesture, text, crop or selection to end, and the surface
    /// may close.
    pub fn escape<C>(&mut self) -> Option<Vec<Effect<C>>> {
        if self.pulled.is_some() {
            self.drop_size();
        }
        if self.pulled.is_some() || self.gesture.is_some() || self.typing.is_some() {
            return Some(self.settle());
        }
        self.new_crop = None;
        let selected = !std::mem::take(&mut self.selection).is_empty();
        let cropping = std::mem::take(&mut self.cropping);
        (selected || cropping).then(|| self.redraw())
    }

    pub fn finish_text<C>(&mut self) -> Vec<Effect<C>> {
        self.end_preview();
        self.commit_size();
        let (Some(Typing { index, place, .. }), Some(mut draft)) =
            (self.typing.take(), self.draft.take())
        else {
            return Vec::new();
        };
        match &mut draft.annotations[index].shape {
            Shape::Label { text, .. } if text.trim().is_empty() => {
                draft.annotations.remove(index);
            }
            shape => {
                if let Shape::Label { at, .. } = shape {
                    *at = place;
                }
                self.selection = vec![index];
            }
        }
        self.edits.commit(draft);
        let mut effects = self.redraw();
        effects.push(Effect::EditText(None));
        effects
    }

    fn settle<C>(&mut self) -> Vec<Effect<C>> {
        let effects = self.finish_text();
        self.drop_gesture();
        if effects.is_empty() {
            self.redraw()
        } else {
            effects
        }
    }

    fn start_text<C>(&mut self, index: usize, text: &dyn TextMeasure) -> Vec<Effect<C>> {
        let stretch = self.stretch();
        let draft = self
            .draft
            .get_or_insert_with(|| self.edits.document().clone());
        let Some(anchor) = Anchor::of(&draft.annotations[index], stretch, text) else {
            return Vec::new();
        };
        self.selection.clear();
        self.typing = Some(Typing {
            index,
            anchor,
            place: stretch.undo(anchor.at),
        });
        self.lay_out_text(text)
    }

    fn type_text<C>(&mut self, content: &str, text: &dyn TextMeasure) -> Vec<Effect<C>> {
        let (Some(typing), Some(draft)) = (&self.typing, &mut self.draft) else {
            return Vec::new();
        };
        if let Shape::Label { text, .. } = &mut draft.annotations[typing.index].shape {
            *text = content.to_owned();
        }
        self.lay_out_text(text)
    }

    fn lay_out_text<C>(&mut self, text: &dyn TextMeasure) -> Vec<Effect<C>> {
        let map = Transform::map(self.capture.into(), self.view);
        let limit = self.label_limit();
        let stretch = self.stretch();
        let seen = if self.crop_resizable || self.room.width <= 0.0 {
            limit
        } else {
            map_rect(Transform::map(self.view, self.capture.into()), self.room)
        };
        let (Some(typing), Some(draft)) = (&mut self.typing, &mut self.draft) else {
            return Vec::new();
        };
        let annotation = &mut draft.annotations[typing.index];
        let Some(place) = typing.anchor.lay_out(annotation, limit, stretch, text) else {
            return Vec::new();
        };
        typing.place = Point::new(place.x, place.y);
        let Some(mut area) = typing.anchor.lay_out(annotation, seen, stretch, text) else {
            return Vec::new();
        };
        let Annotation { shape, style, .. } = annotation;
        let Shape::Label { text: content, .. } = shape else {
            return Vec::new();
        };
        let font = style.font();
        // Room for the next character: the field must not scroll before it grows.
        area.width += stretch.undo(Point::new(font.size, 0.0)).x;
        let field = TextField {
            rect: map_rect(map, area),
            text: content.clone(),
            font: Font {
                size: font.size * map.scale_x.min(map.scale_y),
                ..font
            },
            color: style
                .color
                .with_alpha((u32::from(style.opacity) * 255 / u32::from(OPAQUE)) as u8),
            multiline: true,
        };
        let mut effects = self.redraw();
        effects.push(Effect::EditText(Some(field)));
        effects
    }

    fn whole(&self) -> PixelRect {
        whole(self.capture)
    }

    /// Text cannot leave a selection on the live screen; the canvas of a capture grows with it.
    fn label_limit(&self) -> Rect {
        const FAR: f64 = 1e6;
        if self.crop_resizable {
            self.crop().into()
        } else {
            Rect::new(-FAR, -FAR, 2.0 * FAR, 2.0 * FAR)
        }
    }

    pub fn crop(&self) -> PixelRect {
        let crop = self.new_crop.or(self.document().crop);
        crop.unwrap_or(self.extent())
    }

    fn has_crop(&self) -> bool {
        self.new_crop.is_some() || self.document().crop.is_some()
    }

    /// The committed document with another crop. A resized output keeps its scale.
    fn with_crop(&self, crop: PixelRect) -> Document {
        let mut document = self.edits.document().clone();
        let old = document.canvas(self.capture).size();
        let everything = crop == self.extent();
        document.crop = (!everything).then_some(crop);
        document.canvas = (everything && crop != self.whole()).then_some(crop);
        document.output_size = document
            .output_size
            .map(|size| rescaled(size, old, crop.size()));
        document
    }

    fn redraw<C>(&self) -> Vec<Effect<C>> {
        // Handles stick out of the capture, and marks reach anywhere around it.
        let margin = (HANDLE_RADIUS + 2.0) * self.scale;
        let all = union(self.view.inset(-margin), self.room);
        vec![Effect::Redraw(all)]
    }

    fn to_capture(&self, at: Point) -> Point {
        Transform::map(self.view, self.capture.into()).apply(at)
    }

    fn to_surface(&self, area: Rect) -> Rect {
        map_rect(Transform::map(self.capture.into(), self.view), area)
    }

    /// Logical pixels of the screen in pixels of the capture.
    fn logical(&self, length: f64) -> f64 {
        length * self.scale / self.magnified()
    }

    /// Pixels of the surface for one of a mark.
    pub fn magnified(&self) -> f64 {
        let Transform {
            scale_x, scale_y, ..
        } = Transform::map(self.capture.into(), self.view);
        scale_x.min(scale_y)
    }

    pub fn paint(&self, canvas: &mut dyn Canvas, source: &mut Source) {
        let whole = Rect::from(self.capture);
        let zoomed_in = self.view.width >= 2.0 * whole.width;
        let (output, full) = (self.output_size(), self.full_size());
        // The output has no hard edges between the pixels it adds.
        let enlarged = output.width > full.width || output.height > full.height;
        let sampling = if zoomed_in && !enlarged {
            Sampling::Nearest
        } else {
            Sampling::Smooth
        };
        let typing = self.typing.as_ref().map(|typing| typing.index);
        let everything = self.cropping || self.crop_resizable;
        let last = self.document().annotations.len().saturating_sub(1);
        let changing = match typing {
            _ if everything || self.draft.is_none() || self.sized.is_some() => &[][..],
            Some(index) => &[index],
            None if self.selection.is_empty() => &[last],
            None => &self.selection,
        };
        let showing = Showing {
            area: self.shown(),
            everything,
            typing,
            changing,
        };
        canvas.save();
        canvas.transform(Transform::map(whole, self.view));
        self.document().paint(canvas, source, sampling, &showing);
        canvas.restore();

        let crop = self.crop();
        if everything && crop != self.shown() {
            let mut outside = Path::rect(self.frame());
            outside.0.extend(Path::rect(self.to_surface(crop.into())).0);
            canvas.fill(&outside, CROP_SHADE);
        }

        let line = Stroke {
            width: self.scale,
            dash: None,
        };
        let mut frames: Vec<Rect> = self.marquee().into_iter().collect();
        if self.crop_handles_shown() {
            frames.push(self.crop().into());
        }
        if self.resizing {
            frames.push(self.shown().into());
        }
        for &index in &self.selection {
            let annotation = &self.document().annotations[index];
            // The two handles of a single line show enough.
            let line = matches!(annotation.shape, Shape::Arrow { .. } | Shape::Line { .. });
            if !line || self.selection.len() > 1 {
                let frame = annotation.shape.frame();
                frames.push(
                    frame.unwrap_or_else(|| self.document().painted(index, self.capture, canvas)),
                );
            }
        }
        let frame_color = if self.writes_on() {
            ACCENT.with_alpha(110)
        } else {
            ACCENT
        };
        for frame in frames {
            canvas.stroke(&Path::rect(self.to_surface(frame)), line, frame_color);
        }
        for (_, at) in self.handles() {
            let at = self.to_surface(Rect::new(at.x, at.y, 0.0, 0.0));
            let dot = Path::ellipse(at.inset(-HANDLE_RADIUS * self.scale));
            canvas.fill(&dot, Color::WHITE);
            canvas.stroke(&dot, line, ACCENT);
        }
        if self.resizing {
            for grip in grips(self.frame(), self.free) {
                let at = grip.at;
                let dot = Rect::new(at.x, at.y, 0.0, 0.0).inset(-GRIP_RADIUS * self.scale);
                let dot = Path::ellipse(dot);
                canvas.fill(&dot, Color::WHITE);
                canvas.stroke(&dot, line, ACCENT);
            }
        }
    }

    /// Handwriting: the next stroke may begin on the last one, so that is not in its way.
    fn writes_on(&self) -> bool {
        self.fresh && matches!(self.settings.tool, Tool::Pen | Tool::Highlighter)
    }

    fn crop_handles_shown(&self) -> bool {
        self.crop_resizable || self.cropping && self.has_crop()
    }

    fn handles(&self) -> Vec<(Handle, Point)> {
        let mut handles = self.annotation_handles();
        if self.crop_handles_shown() {
            handles.extend(gesture::box_handles(self.crop().into(), Handle::Crop));
        }
        handles
    }

    fn annotation_handles(&self) -> Vec<(Handle, Point)> {
        let [index] = self.selection[..] else {
            return Vec::new();
        };
        if self.writes_on() {
            return Vec::new();
        }
        match &self.document().annotations[index].shape {
            Shape::Arrow { from, to } | Shape::Line { from, to } => {
                vec![(Handle::From, *from), (Handle::To, *to)]
            }
            Shape::Label {
                pointer: Some(tip), ..
            } => vec![(Handle::To, *tip)],
            shape => {
                let handles = |frame| gesture::box_handles(frame, Handle::Box);
                shape.frame().map(handles).unwrap_or_default()
            }
        }
    }
}

fn map_rect(map: Transform, area: Rect) -> Rect {
    Rect::from_corners(
        map.apply(Point::new(area.x, area.y)),
        map.apply(Point::new(area.right(), area.bottom())),
    )
}

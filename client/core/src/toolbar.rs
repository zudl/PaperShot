mod icons;

use std::rc::Rc;

use crate::canvas::{Canvas, Color, Font, Path, Stroke, TextMeasure};
use crate::document::{OPAQUE, PALETTE, RedactLook, allowed, is_opaque, union};
use crate::event::{Button as PointerButton, Event, View};
use crate::geometry::{PixelSize, Point, Rect, Size};
use crate::keymap::{Keymap, Platform};
use crate::surface::{Effect, Menu, TextField};
use crate::title::Title;
use crate::tools::{Fill, OPACITIES, TOOLS, Tool, ToolStyle, WIDTHS};
use crate::widgets::{Button, Face, Theme};
pub(crate) use icons::action as icon;

/// Logical.
const MARGIN: f64 = 8.0;
const PADDING: f64 = 10.0;
const PANEL_PADDING: f64 = 6.0;
const GROUP_GAP: f64 = 8.0;
const TOOL_HEIGHT: f64 = 26.0;
const SLIDER: f64 = 122.0;
const SAMPLE: f64 = 48.0;
/// Every tool gets the room of two options: with less, buttons would move from tool to tool.
const OPTIONS: f64 = 2.0 * Theme::CONTROL_HEIGHT;
/// For four digits by four; longer ones get smaller type.
const SIZE: f64 = 92.0;
const PERCENTAGE: f64 = 48.0;
const OPACITY_STEP: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Action(&'static str),
    Palette,
    Colour(Color),
    Opacity,
    /// Says the opacity; a click makes it full.
    Percentage,
    Width,
    Dashed,
    Fill,
    Look,
    WholeCapture,
    /// Stands at the crop, not in the row.
    ApplyCrop,
    Size,
    Percent(u32),
    Caption(&'static str),
    Field(Field),
    Lock,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Perform(&'static str),
    Colour(Color),
    Width(f64),
    ShowWidth(f64),
    /// Percent.
    Opacity(u8),
    ShowOpacity(u8),
    Dashed,
    Fill(Fill),
    Look(RedactLook),
    WholeCapture,
    ApplyCrop,
    Percent(u32),
    Field(Field),
    Lock,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    Colour,
    Width,
    Height,
}

#[derive(Clone, Copy, PartialEq)]
enum Popover {
    Palette,
    Size,
}

impl Popover {
    fn owner(self) -> Part {
        match self {
            Self::Palette => Part::Palette,
            Self::Size => Part::Size,
        }
    }
}

const FILLS: [Fill; 3] = [Fill::Outline, Fill::Filled, Fill::Spotlight];
const LOOKS: [RedactLook; 3] = [RedactLook::Blur, RedactLook::Mosaic, RedactLook::Solid];

const PERCENTS: [u32; 6] = [200, 150, 100, 75, 50, 25];

type Groups = Vec<Vec<Part>>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct State {
    pub tool: Tool,
    pub target: Tool,
    pub style: ToolStyle,
    /// The crop on the surface that waits for its button.
    pub waiting: Option<Rect>,
    pub output: PixelSize,
    pub full: PixelSize,
    pub undo: bool,
    pub redo: bool,
    /// Physical pixels per pixel of the capture, and whether all of it is shown; only in a window,
    /// whose title row has the actions.
    pub window: bool,
    pub free: bool,
    pub limited: bool,
    /// Physical pixels of a mark one wide, when no mark is selected that would show its width.
    pub sample: Option<f64>,
}

impl State {
    fn resized(&self) -> bool {
        self.output != self.full
    }

    fn percent(&self) -> Option<u32> {
        let of = |length: u32, percent: u32| {
            ((f64::from(length) * f64::from(percent) / 100.0).round() as u32).max(1)
        };
        PERCENTS.into_iter().find(|percent| {
            self.output.width == of(self.full.width, *percent)
                && self.output.height == of(self.full.height, *percent)
        })
    }

    fn has_colour(&self) -> bool {
        !matches!(self.target, Tool::Redact | Tool::Select | Tool::Crop)
    }

    /// Of what is drawn; nothing that hides or shades can be seen through.
    fn has_opacity(&self) -> bool {
        self.has_colour() && !(self.target == Tool::Rectangle && self.style.fill == Fill::Spotlight)
    }

    fn options(&self) -> Vec<Part> {
        match self.target {
            Tool::Arrow | Tool::Line => vec![Part::Dashed],
            Tool::Rectangle | Tool::Ellipse => vec![Part::Dashed, Part::Fill],
            Tool::Redact => vec![Part::Look],
            Tool::Crop => vec![Part::WholeCapture],
            _ => Vec::new(),
        }
    }

    fn row(&self) -> [Groups; 2] {
        let action = Part::Action;
        let tools = |tools: std::ops::Range<usize>| -> Vec<Part> {
            TOOLS[tools].iter().map(|(_, id)| action(id)).collect()
        };
        let left = vec![
            vec![Part::Palette, Part::Width],
            tools(0..5),
            tools(5..7),
            tools(7..9),
            tools(9..12),
            self.options(),
        ];
        let right = if self.window {
            vec![vec![Part::Size]]
        } else {
            vec![
                vec![Part::Size],
                vec![action("edit.undo"), action("edit.redo")],
                vec![action("edit.save"), action("edit.upload")],
                vec![action("edit.copy")],
            ]
        };
        [left, right]
    }

    /// Under the row of the popover, as wide as that.
    fn below(&self, popover: Popover) -> &'static [Part] {
        if popover == Popover::Palette && self.has_opacity() {
            &[Part::Opacity, Part::Percentage]
        } else {
            &[]
        }
    }

    fn popover(&self, popover: Popover) -> Groups {
        match popover {
            Popover::Palette => vec![
                PALETTE.into_iter().map(Part::Colour).collect(),
                vec![Part::Field(Field::Colour)],
            ],
            Popover::Size => vec![
                [
                    Part::Caption("Resize"),
                    Part::Field(Field::Width),
                    Part::Field(Field::Height),
                ]
                .into_iter()
                // The overlay could not show a stretched picture.
                .chain(self.window.then_some(Part::Lock))
                .collect(),
                PERCENTS.map(Part::Percent).to_vec(),
            ],
        }
    }

    fn selected(&self, part: Part) -> bool {
        match part {
            Part::Action(id) => TOOLS.contains(&(self.tool, id)),
            Part::Colour(color) => self.style.color == color,
            Part::Dashed => self.style.dashed,
            Part::Percent(percent) => self.percent() == Some(percent),
            Part::Lock => !self.free,
            _ => false,
        }
    }

    fn enabled(&self, part: Part) -> bool {
        match part {
            Part::Action("edit.undo") => self.undo,
            Part::Action("edit.redo") => self.redo,
            Part::Palette | Part::Width => self.has_colour(),
            // It only says the size of the crop.
            Part::Size => self.tool != Tool::Crop,
            Part::Caption(_) => false,
            Part::Percent(percent) => {
                let of = |length: u32| f64::from(length) * f64::from(percent) / 100.0;
                !allowed(of(self.full.width), of(self.full.height), self.full).1
            }
            _ => true,
        }
    }

    fn value(&self, field: Field) -> String {
        match field {
            Field::Colour => self.style.color.hex(),
            Field::Width => self.output.width.to_string(),
            Field::Height => self.output.height.to_string(),
        }
    }

    fn face(&self, part: Part) -> Face {
        match part {
            Part::Action("edit.copy") => Face::Primary("Copy".to_owned()),
            Part::Action("edit.save") => Face::Quiet("Save As…".to_owned()),
            Part::Action("edit.upload") => Face::Quiet("Upload".to_owned()),
            Part::ApplyCrop => Face::Primary("Crop".to_owned()),
            Part::Percentage => Face::Quiet(format!("{}%", self.style.opacity)),
            Part::Percent(percent) => Face::Quiet(format!("{percent}%")),
            Part::Size => {
                let text = format!("{} × {}", self.output.width, self.output.height);
                if self.resized() {
                    Face::Lit(text)
                } else {
                    Face::Quiet(text)
                }
            }
            Part::Lock => Face::Icon(icons::lock(self.free)),
            _ => Face::Icon(icons::of(part, &self.style)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dock {
    Bottom,
    /// A panel outside this area when there is room, else over it.
    Beside(Rect),
}

struct Item {
    part: Part,
    button: Button,
}

type Choices = Vec<(Act, String)>;

pub struct Toolbar {
    platform: Platform,
    keymap: Rc<Keymap>,
    theme: Theme,
    surface: Rect,
    items: Vec<Item>,
    shown: Option<(State, Dock)>,
    panel: Rect,
    popover: Option<(Popover, Rect)>,
    menu: Option<Choices>,
    sliding: Option<f64>,
    fading: Option<u8>,
    hovered: Option<Part>,
    /// The press that is held has opened the palette.
    opening: bool,
    entry: Option<(Field, String)>,
}

impl Toolbar {
    /// Logical.
    pub const HEIGHT: f64 = 36.0;
    /// Logical, of a row with everything in it.
    pub const WIDTH: f64 = 2.0 * PADDING
        + Theme::CONTROL_HEIGHT
        + SLIDER
        + 12.0 * Theme::CONTROL_HEIGHT
        + OPTIONS
        + SIZE
        + 6.0 * GROUP_GAP;

    pub fn new(platform: Platform, keymap: Rc<Keymap>) -> Self {
        let view = View {
            dark: true,
            ..View::default()
        };
        Self {
            platform,
            keymap,
            theme: Theme::new(view),
            surface: Rect::default(),
            items: Vec::new(),
            shown: None,
            panel: Rect::default(),
            popover: None,
            menu: None,
            sliding: None,
            fading: None,
            hovered: None,
            opening: false,
            entry: None,
        }
    }

    pub fn set_view(&mut self, view: View) {
        self.theme = Theme::new(view);
        self.surface = Rect::new(0.0, 0.0, view.size.width, view.size.height);
        self.shown = None;
    }

    pub fn rebind(&mut self, keymap: Rc<Keymap>) {
        self.keymap = keymap;
    }

    pub fn popover_top(&self) -> Option<f64> {
        self.popover.map(|(_, area)| area.y)
    }

    pub fn contains(&self, at: Point) -> bool {
        self.panel.contains(at)
            || self.popover.is_some_and(|(_, area)| area.contains(at))
            || self
                .rect_of(Part::ApplyCrop)
                .is_some_and(|area| area.contains(at))
    }

    pub fn part_at(&self, at: Point) -> Option<Part> {
        // The popover is over the picture only.
        let item = self
            .items
            .iter()
            .find(|item| item.button.control.rect.contains(at));
        item.map(|item| item.part)
    }

    pub fn is_grip(&self, at: Point) -> bool {
        matches!(self.shown, Some((_, Dock::Bottom)))
            && self.panel.contains(at)
            && self.part_at(at).is_none()
    }

    /// With hint and popover.
    fn area(&self) -> Rect {
        let around = self.panel.inset(-self.theme.px(Theme::HINT + 2.0 * MARGIN));
        let popover = self.popover.map(|(_, area)| area);
        let floating = [popover, self.rect_of(Part::ApplyCrop)];
        let floating = floating.into_iter().flatten();
        floating.fold(around, |all, area| {
            union(all, area.inset(-self.theme.px(Theme::HINT + MARGIN)))
        })
    }

    pub fn show<C>(
        &mut self,
        mut state: State,
        dock: Dock,
        measure: &dyn TextMeasure,
        out: &mut Vec<Effect<C>>,
    ) {
        state.style.opacity = self.fading.unwrap_or(state.style.opacity);
        if self.shown == Some((state, dock)) {
            return;
        }
        let before = self.area();
        if state.tool == Tool::Crop && self.sizing() {
            self.popover = None;
        }
        let row = state.row();
        let popover = self.popover.map(|(popover, _)| popover);
        let floating = popover.map(|popover| state.popover(popover));
        let below = popover.map_or(&[][..], |popover| state.below(popover));
        let mut old = std::mem::take(&mut self.items);
        // Those of the popover come last.
        let at_crop = state.waiting.map(|_| vec![vec![Part::ApplyCrop]]);
        let parts = row.iter().chain(&at_crop).chain(&floating);
        let parts = parts.flatten().flatten().chain(below);
        for part in parts.copied() {
            let face = state.face(part);
            // Kept: it knows that it is hovered or pressed.
            let known = old.iter().position(|item| item.part == part);
            let mut button = known.map_or_else(
                || Button::new(face.clone()),
                |index| old.swap_remove(index).button,
            );
            button.face = face;
            button.selected = state.selected(part);
            button.control.enabled = state.enabled(part);
            self.items.push(Item { part, button });
        }
        self.lay_out(&row, dock, measure);
        if let Some(area) = state.waiting {
            self.lay_out_apply(area, measure);
        }
        if let Some((popover, groups)) = popover.zip(floating) {
            self.lay_out_popover(popover, &groups, below, measure);
        }
        self.shown = Some((state, dock));
        out.push(Effect::Redraw(union(before, self.area())));
    }

    fn line(
        &mut self,
        first: usize,
        groups: &Groups,
        (mut x, y): (f64, f64),
        measure: &dyn TextMeasure,
    ) -> f64 {
        let theme = self.theme;
        let px = |logical| theme.px(logical);
        let mut items = self.items[first..].iter_mut();
        for (index, group) in groups.iter().enumerate() {
            x += if index > 0 { px(GROUP_GAP) } else { 0.0 };
            for (index, part) in group.iter().enumerate() {
                let button = &mut items.next().expect("an item for every part").button;
                x += match part {
                    _ if index == 0 => 0.0,
                    Part::Field(Field::Height) => px(16.0),
                    Part::Field(_) | Part::Lock => px(6.0),
                    _ => 0.0,
                };
                let width = match part {
                    Part::Width => px(SLIDER),
                    Part::Size => px(SIZE),
                    Part::Caption(text) => theme.measure(measure, text).width.ceil(),
                    Part::Field(Field::Colour) => px(76.0),
                    Part::Field(_) => px(48.0),
                    _ => button.width(&theme, measure),
                };
                button.control.rect = Rect::new(x, y, width, px(TOOL_HEIGHT));
                x += width;
            }
        }
        x
    }

    fn lay_out(&mut self, [left, right]: &[Groups; 2], dock: Dock, measure: &dyn TextMeasure) {
        let theme = self.theme;
        let first = left.iter().flatten().count();
        let mut wide = self.line(first, right, (0.0, 0.0), measure);
        let (padding, height) = match dock {
            Dock::Bottom => {
                let height = theme.px(Self::HEIGHT);
                let top = self.surface.bottom() - height;
                self.panel = Rect::new(0.0, top, self.surface.width, height);
                (theme.px(PADDING), height)
            }
            Dock::Beside(area) => {
                let padding = theme.px(PANEL_PADDING);
                let options = left.last().map_or(0, Vec::len) as f64;
                let free = theme.px(OPTIONS) - options * theme.px(Theme::CONTROL_HEIGHT);
                let used = self.line(0, left, (0.0, 0.0), measure);
                let rest = used + free + theme.px(GROUP_GAP) + 2.0 * padding;
                if rest + wide + 2.0 * theme.px(MARGIN) > self.surface.width {
                    // A narrow screen has no room for the words.
                    for item in &mut self.items[first..] {
                        if let Part::Action(id @ ("edit.save" | "edit.upload")) = item.part {
                            item.button.face = Face::Icon(icon(id));
                        }
                    }
                    wide = self.line(first, right, (0.0, 0.0), measure);
                }
                let size = Size {
                    width: rest + wide,
                    height: theme.px(TOOL_HEIGHT) + 2.0 * padding,
                };
                self.panel = place(size, area, self.surface, theme.px(MARGIN), theme.px(40.0));
                (padding, size.height)
            }
        };
        let inside = ((height - theme.px(TOOL_HEIGHT)) / 2.0).round();
        let y = self.panel.y + inside;
        self.line(0, left, (self.panel.x + padding, y), measure);
        let start = self.panel.right() - padding - wide;
        self.line(first, right, (start, y), measure);
    }

    fn lay_out_apply(&mut self, area: Rect, measure: &dyn TextMeasure) {
        let theme = self.theme;
        let room = Rect {
            height: self.panel.y,
            ..self.surface
        };
        let top = theme.px(Title::HEIGHT + MARGIN);
        let apply = self.items.iter_mut().find(|i| i.part == Part::ApplyCrop);
        if let Some(Item { button, .. }) = apply {
            let size = Size {
                width: button.width(&theme, measure),
                height: theme.px(Theme::CONTROL_HEIGHT),
            };
            button.control.rect = place(size, area, room, theme.px(MARGIN), top);
        }
    }

    fn lay_out_popover(
        &mut self,
        popover: Popover,
        groups: &Groups,
        below: &[Part],
        measure: &dyn TextMeasure,
    ) {
        let theme = self.theme;
        let (margin, padding) = (theme.px(MARGIN), theme.px(PANEL_PADDING));
        let count: usize = groups.iter().map(Vec::len).sum();
        let first = self.items.len() - count - below.len();
        let width = self.line(first, groups, (0.0, 0.0), measure) + 2.0 * padding;
        let row = theme.px(TOOL_HEIGHT) + padding;
        let rows = if below.is_empty() { 1.0 } else { 2.0 };
        let height = rows * row + padding;
        let owner = self.rect_of(popover.owner()).unwrap_or(self.panel);
        let above = self.panel.y - margin - height;
        let y = if above >= margin {
            above
        } else {
            self.panel.bottom() + margin
        };
        let end = self.surface.width - margin - width;
        let x = (owner.x - padding).min(end).max(margin);
        self.line(first, groups, (x + padding, y + padding), measure);
        if let [slider, percentage] = &mut self.items[first + count..] {
            let line = Rect::new(
                x + padding,
                y + padding + row,
                width - 2.0 * padding,
                theme.px(TOOL_HEIGHT),
            );
            let number = theme.px(PERCENTAGE);
            slider.button.control.rect = Rect {
                width: line.width - number,
                ..line
            };
            percentage.button.control.rect = Rect {
                x: line.right() - number,
                width: number,
                ..line
            };
        }
        self.popover = Some((popover, Rect::new(x, y, width, height)));
    }

    fn open<C>(&mut self, popover: Option<Popover>, out: &mut Vec<Effect<C>>) {
        out.push(Effect::Redraw(self.area()));
        self.popover = popover.map(|popover| (popover, Rect::default()));
        self.shown = None;
    }

    /// `false`: no popover was open.
    pub fn close_popover<C>(&mut self, out: &mut Vec<Effect<C>>) -> bool {
        let open = self.popover.is_some();
        if open {
            self.open(None, out);
        }
        open
    }

    fn choices(&self, part: Part) -> Option<(Choices, Option<usize>)> {
        let (state, _) = self.shown.as_ref()?;
        Some(match part {
            Part::Fill => {
                let count = if state.target == Tool::Ellipse { 2 } else { 3 };
                let fills = FILLS[..count].iter();
                let choices = fills.map(|fill| (Act::Fill(*fill), format!("{fill:?}")));
                let checked = FILLS.iter().position(|fill| *fill == state.style.fill);
                (choices.collect(), checked)
            }
            Part::Look => {
                let choices = LOOKS.map(|look| (Act::Look(look), format!("{look:?}")));
                let checked = LOOKS.iter().position(|look| *look == state.style.redact);
                (choices.to_vec(), checked)
            }
            _ => return None,
        })
    }

    fn width_at(&self, at: Point) -> Option<f64> {
        let track = self.track(Part::Width)?;
        let steps = (WIDTHS.len() - 1) as f64;
        let step = (at.x - track.x) / track.width * steps;
        Some(WIDTHS[step.clamp(0.0, steps).round() as usize])
    }

    fn slide<C>(&mut self, at: Point, out: &mut Vec<Effect<C>>) -> Option<Act> {
        let width = self.width_at(at)?;
        if self.sliding == Some(width) {
            return None;
        }
        self.sliding = Some(width);
        out.push(Effect::Redraw(self.sample_room()));
        Some(Act::ShowWidth(width))
    }

    fn fade(&mut self, at: Point) -> Option<Act> {
        let track = self.track(Part::Opacity)?;
        let (least, most) = (f64::from(*OPACITIES.start()), f64::from(*OPACITIES.end()));
        let part = ((at.x - track.x) / track.width).clamp(0.0, 1.0);
        let step = f64::from(OPACITY_STEP);
        let opacity = (((least + part * (most - least)) / step).round() * step) as u8;
        (self.fading.replace(opacity) != Some(opacity)).then_some(Act::ShowOpacity(opacity))
    }

    /// `true`: a slider was held; its value is not used.
    pub fn stop_sliding<C>(&mut self, out: &mut Vec<Effect<C>>) -> bool {
        if self.fading.take().is_some() {
            return true;
        }
        let held = self.sliding.take().is_some();
        if held {
            out.push(Effect::Redraw(self.sample_room()));
        }
        held
    }

    /// The panel and what `paint_sample` can cover.
    fn sample_room(&self) -> Rect {
        let above = self.theme.px(2.0 * SAMPLE);
        Rect::new(
            self.panel.x,
            self.panel.y - above,
            self.panel.width,
            self.panel.height + above,
        )
    }

    fn paint_sample(&self, canvas: &mut dyn Canvas, state: &State) {
        let shown = self.sliding.zip(state.sample).zip(self.track(Part::Width));
        let Some(((width, scale), track)) = shown else {
            return;
        };
        let theme = &self.theme;
        let mark = (width * scale).clamp(theme.px(1.0), theme.px(SAMPLE));
        let side = (mark + theme.px(12.0)).max(theme.px(28.0));
        let middle = Point::new(
            (track.x + track.width / 2.0).max(self.panel.x + side / 2.0),
            self.panel.y - theme.px(8.0) - side / 2.0,
        );
        let around = |size: f64| Rect::new(middle.x, middle.y, 0.0, 0.0).inset(-size / 2.0);
        theme.float(canvas, around(side));
        canvas.fill(&Path::ellipse(around(mark)), state.style.color);
    }

    fn track(&self, slider: Part) -> Option<Rect> {
        let rect = self.rect_of(slider)?;
        let (left, right) = if slider == Part::Width {
            (22.0, 24.0)
        } else {
            (8.0, 8.0)
        };
        let (left, right) = (self.theme.px(left), self.theme.px(right));
        let middle = rect.y + rect.height / 2.0;
        let width = rect.width - left - right;
        Some(Rect::new(rect.x + left, middle, width, 0.0))
    }

    pub fn event<C>(&mut self, event: &Event, out: &mut Vec<Effect<C>>) -> Option<Act> {
        if let Event::Menu(picked) = *event {
            let menu = self.menu.take()?;
            return Some(menu.get(picked?)?.0);
        }
        let hovered = match *event {
            Event::PointerMove { at, .. } => self.part_at(at),
            Event::PointerLeave => None,
            _ => self.hovered,
        };
        if hovered != self.hovered {
            self.hovered = hovered;
            out.push(Effect::Redraw(self.area()));
        }
        let mut clicked = None;
        for item in &mut self.items {
            if item.button.event(event, out) {
                clicked = Some(item.part);
            }
        }
        match *event {
            Event::PointerDown {
                at,
                button: PointerButton::Primary,
                clicks,
                ..
            } => {
                let part = self.part_at(at);
                let shown = self.shown.as_ref().zip(part);
                if !shown.is_some_and(|((state, _), part)| state.enabled(part)) {
                    return None;
                }
                if part == Some(Part::Width) {
                    return self.slide(at, out);
                }
                if part == Some(Part::Opacity) {
                    return if clicks == 2 {
                        Some(Act::Opacity(OPAQUE))
                    } else {
                        self.fade(at)
                    };
                }
                // On the press, as native pop-up buttons: one gesture chooses.
                let palette = self
                    .popover
                    .is_some_and(|(open, _)| open == Popover::Palette);
                if part == Some(Part::Palette) && !palette {
                    self.opening = true;
                    self.open(Some(Popover::Palette), out);
                }
                if let Some((choices, checked)) = part.and_then(|part| self.choices(part)) {
                    let rect = part.and_then(|part| self.rect_of(part))?;
                    out.push(Effect::Menu(Menu {
                        at: Point::new(rect.x, rect.bottom() + self.theme.px(4.0)),
                        items: choices.iter().map(|(_, title)| title.clone()).collect(),
                        checked: checked.into_iter().collect(),
                        lines: Vec::new(),
                    }));
                    self.menu = Some(choices);
                }
                return None;
            }
            Event::PointerMove { at, .. } if self.sliding.is_some() => {
                return self.slide(at, out);
            }
            Event::PointerMove { at, .. } if self.fading.is_some() => return self.fade(at),
            Event::PointerUp { at, .. } => {
                if std::mem::take(&mut self.opening) {
                    // Released on the swatch it stays open for a click.
                    clicked = self.part_at(at).filter(|part| *part != Part::Palette);
                }
                if let Some(width) = self.sliding {
                    self.stop_sliding(out);
                    return Some(Act::Width(width));
                }
                if let Some(opacity) = self.fading.take() {
                    return Some(Act::Opacity(opacity));
                }
            }
            _ => {}
        }
        let popover = self.popover.map(|(popover, _)| popover);
        let mut toggle = |wanted: Popover| {
            let next = (popover != Some(wanted)).then_some(wanted);
            self.open(next, out);
        };
        match clicked? {
            Part::Palette => toggle(Popover::Palette),
            Part::Size => {
                toggle(Popover::Size);
                return (popover != Some(Popover::Size)).then_some(Act::Field(Field::Width));
            }
            Part::Action(id) => return Some(Act::Perform(id)),
            Part::Colour(color) => {
                self.close_popover(out);
                return Some(Act::Colour(color));
            }
            Part::Dashed => return Some(Act::Dashed),
            Part::WholeCapture => return Some(Act::WholeCapture),
            Part::ApplyCrop => return Some(Act::ApplyCrop),
            Part::Percent(percent) => {
                self.close_popover(out);
                return Some(Act::Percent(percent));
            }
            Part::Field(field) => return Some(Act::Field(field)),
            Part::Lock => return Some(Act::Lock),
            Part::Percentage => return Some(Act::Opacity(OPAQUE)),
            Part::Opacity | Part::Width | Part::Fill | Part::Look | Part::Caption(_) => {}
        }
        None
    }

    pub fn sizing(&self) -> bool {
        let size = |(popover, _)| popover == Popover::Size;
        self.popover.is_some_and(size)
    }

    pub fn typing(&self) -> bool {
        self.entry.is_some()
    }

    pub fn typed(&mut self, content: &str) {
        if let Some((_, text)) = &mut self.entry {
            *text = content.to_owned();
        }
    }

    pub fn edit<C>(&mut self, field: Field, out: &mut Vec<Effect<C>>) {
        let shown = self.shown.as_ref().zip(self.rect_of(Part::Field(field)));
        let Some(((state, _), rect)) = shown else {
            return;
        };
        let text = state.value(field);
        let font = Font {
            size: 13.0 * self.theme.scale,
            bold: false,
        };
        let line = self.theme.px(17.0);
        let left = rect.x + self.theme.px(6.0);
        out.push(Effect::Redraw(rect));
        out.push(Effect::EditText(Some(TextField {
            rect: Rect::new(
                left,
                (rect.y + (rect.height - line) / 2.0).round(),
                rect.right() - left,
                line,
            ),
            text: text.clone(),
            font,
            color: self.theme.text,
            multiline: false,
        })));
        self.entry = Some((field, text));
    }

    /// The text only when it was changed.
    pub fn finish<C>(&mut self, out: &mut Vec<Effect<C>>) -> Option<(Field, Option<String>)> {
        let (field, text) = self.entry.take()?;
        out.push(Effect::EditText(None));
        if let Some(rect) = self.rect_of(Part::Field(field)) {
            out.push(Effect::Redraw(rect));
        }
        let shown = self.shown.as_ref().map(|(state, _)| state.value(field));
        Some((
            field,
            Some(text).filter(|text| shown.as_ref() != Some(text)),
        ))
    }

    pub fn next(field: Field) -> Field {
        match field {
            Field::Colour => Field::Colour,
            Field::Width => Field::Height,
            Field::Height => Field::Width,
        }
    }

    pub(crate) fn rect_of(&self, part: Part) -> Option<Rect> {
        let item = self.items.iter().find(|item| item.part == part)?;
        Some(item.button.control.rect)
    }

    pub fn paint(&self, canvas: &mut dyn Canvas) {
        let Some((state, dock)) = self.shown.as_ref() else {
            return;
        };
        let theme = &self.theme;
        match dock {
            Dock::Bottom => {
                theme.bar(canvas, self.panel);
                let edge = Rect {
                    height: theme.px(1.0),
                    ..self.panel
                };
                canvas.fill(&Path::rect(edge), theme.edge());
            }
            Dock::Beside(_) => theme.float(canvas, self.panel),
        }
        if let Some((_, area)) = self.popover {
            theme.float(canvas, area);
        }
        let options = state.options();
        if let Some(rect) = options.first().and_then(|part| self.rect_of(*part)) {
            let line = Rect::new(
                rect.x - theme.px(GROUP_GAP / 2.0),
                rect.y + theme.px(6.0),
                theme.px(1.0),
                rect.height - 2.0 * theme.px(6.0),
            );
            canvas.fill(&Path::rect(line), theme.text.with_alpha(50));
        }
        for group in self.items.chunk_by(|a, b| {
            let left = a.button.control.rect;
            let right = b.button.control.rect;
            left.right() == right.x && left.y == right.y
        }) {
            let first = &group[0];
            if matches!(
                first.part,
                Part::Action(_) | Part::Dashed | Part::WholeCapture | Part::Look | Part::Size
            ) && !matches!(first.button.face, Face::Primary(_))
                && !(first.part == Part::Size && !first.button.control.enabled)
            {
                theme.group(
                    canvas,
                    union(
                        first.button.control.rect,
                        group[group.len() - 1].button.control.rect,
                    ),
                );
            }
        }
        for Item { part, button } in &self.items {
            self.paint_part(canvas, state, *part, button);
        }
        self.paint_sample(canvas, state);
        let sizes = self.popover.filter(|_| self.sizing());
        let hovered = self.hovered.filter(|part| {
            let floats = matches!(part, Part::Lock | Part::Percent(_));
            self.sliding.is_none() && (floats || self.popover.is_none())
        });
        let hint = hovered.and_then(|part| self.hint(part).zip(self.rect_of(part)));
        if let Some((hint, rect)) = hint {
            let bar = sizes.map_or(self.panel, |(_, area)| self.above(area));
            theme.hint(canvas, &hint, rect, bar, self.surface);
        } else if let Some((_, area)) = sizes.filter(|_| state.limited) {
            theme.hint(canvas, LARGEST, area, self.above(area), self.surface);
        }
    }

    /// The bar whose hints stand over `area` instead of over the row.
    fn above(&self, area: Rect) -> Rect {
        Rect {
            height: self.surface.bottom() - area.y,
            ..area
        }
    }

    fn paint_part(&self, canvas: &mut dyn Canvas, state: &State, part: Part, button: &Button) {
        let theme = &self.theme;
        let rect = button.control.rect;
        let middle = rect.y + rect.height / 2.0;
        let line = Stroke {
            width: theme.px(1.0),
            dash: None,
        };
        let centred = |canvas: &mut dyn Canvas, text: &str, color: Color| {
            let width = theme.measure(canvas, text).width;
            let left = rect.x + (rect.width - width) / 2.0;
            theme.text(canvas, text, left, middle, color);
        };
        let centre = Rect::new(rect.x + rect.width / 2.0, middle, 0.0, 0.0);
        match part {
            Part::Palette => {
                button.paint(canvas, theme);
                let alpha = if button.control.enabled { 255 } else { 70 };
                let swatch = Path::rounded_rect(centre.inset(-theme.px(8.0)), theme.px(5.0));
                canvas.fill(&swatch, state.style.color.with_alpha(alpha));
                if state.has_opacity() && !is_opaque(&state.style.opacity) {
                    let area = centre.inset(-theme.px(8.0));
                    let corner = [
                        (area.right(), area.y),
                        (area.right(), area.bottom()),
                        (area.x, area.bottom()),
                    ];
                    canvas.save();
                    canvas.clip(&swatch);
                    canvas.clip(&Path::polygon(&corner.map(|(x, y)| Point::new(x, y))));
                    self.paint_checkers(canvas, area);
                    canvas.fill(
                        &Path::rect(area),
                        faded(state.style.color, state.style.opacity),
                    );
                    canvas.restore();
                }
                canvas.stroke(&swatch, line, theme.text.with_alpha(alpha / 4));
            }
            Part::Colour(color) => {
                let disc = |radius: f64| Path::ellipse(centre.inset(-theme.px(radius)));
                let radius = if self.hovered == Some(part) {
                    theme.px(10.0)
                } else {
                    theme.px(8.0)
                };
                theme.raised(canvas, centre.inset(-radius), radius, color);
                if button.selected {
                    let ring = Stroke {
                        width: theme.px(2.0),
                        ..line
                    };
                    canvas.stroke(&disc(11.0), ring, theme.accent);
                }
            }
            Part::Width => self.paint_slider(canvas, state),
            Part::Opacity => self.paint_opacity(canvas, state),
            Part::Size if !button.control.enabled => {
                let PixelSize { width, height } = state.output;
                centred(canvas, &format!("{width} × {height}"), theme.text);
            }
            Part::Caption(text) => centred(canvas, text, theme.secondary),
            Part::Field(field) => {
                let shape = Path::rounded_rect(rect, theme.px(7.0));
                canvas.fill(&shape, theme.text.with_alpha(20));
                if self.entry.as_ref().is_some_and(|(open, _)| *open == field) {
                    canvas.stroke(&shape, line, theme.accent);
                } else {
                    centred(canvas, &state.value(field), theme.text);
                }
                if field == Field::Height {
                    let width = theme.measure(canvas, "×").width;
                    let left = rect.x - (theme.px(16.0) + width) / 2.0;
                    theme.text(canvas, "×", left, middle, theme.secondary);
                }
            }
            Part::Fill | Part::Look => {
                button.paint(canvas, theme);
                let (x, y) = (rect.right() - theme.px(4.0), rect.bottom() - theme.px(4.0));
                let side = theme.px(4.0);
                let corner = [(x, y - side), (x, y), (x - side, y)];
                let corner = corner.map(|(x, y)| Point::new(x, y));
                canvas.fill(&Path::polygon(&corner), theme.secondary);
            }
            _ => button.paint(canvas, theme),
        }
    }

    fn paint_checkers(&self, canvas: &mut dyn Canvas, area: Rect) {
        let side = self.theme.px(4.0);
        canvas.fill(&Path::rect(area), Color::WHITE);
        let count = |length: f64| (length / side).ceil() as usize;
        let mut dark = Path::default();
        for row in 0..count(area.height) {
            for column in (row % 2..count(area.width)).step_by(2) {
                let (x, y) = (area.x + column as f64 * side, area.y + row as f64 * side);
                dark.0.extend(Path::rect(Rect::new(x, y, side, side)).0);
            }
        }
        canvas.fill(&dark, Color::rgb(0xBE, 0xBE, 0xC2));
    }

    fn paint_opacity(&self, canvas: &mut dyn Canvas, state: &State) {
        let Some(track) = self.track(Part::Opacity) else {
            return;
        };
        let theme = &self.theme;
        let half = theme.px(5.0);
        let bar = track.inset(-half);
        let shape = Path::rounded_rect(bar, half);
        let (least, most) = (f64::from(*OPACITIES.start()), f64::from(*OPACITIES.end()));
        canvas.save();
        canvas.clip(&shape);
        self.paint_checkers(canvas, bar);
        // Whole pixels: edges of slices would show.
        let left = bar.x.floor();
        let slice = theme.px(1.0);
        for index in 0..((bar.right() - left) / slice).ceil() as usize {
            let x = left + index as f64 * slice;
            let part = ((x + slice / 2.0 - track.x) / track.width).clamp(0.0, 1.0);
            let color = faded(state.style.color, (least + part * (most - least)) as u8);
            canvas.fill(&Path::rect(Rect::new(x, bar.y, slice, bar.height)), color);
        }
        canvas.restore();
        let line = Stroke {
            width: theme.px(1.0),
            dash: None,
        };
        canvas.stroke(&shape, line, theme.text.with_alpha(60));
        let part = (f64::from(state.style.opacity) - least) / (most - least);
        self.paint_knob(
            canvas,
            track.x + track.width * part.clamp(0.0, 1.0),
            track.y,
        );
    }

    fn paint_knob(&self, canvas: &mut dyn Canvas, x: f64, y: f64) {
        let r = self.theme.px(6.0);
        let area = Rect::new(x, y, 0.0, 0.0).inset(-r);
        self.theme.raised(canvas, area, r, Color::WHITE);
    }

    fn paint_slider(&self, canvas: &mut dyn Canvas, state: &State) {
        let Some(track) = self.track(Part::Width) else {
            return;
        };
        let theme = &self.theme;
        let enabled = state.has_colour();
        let ink = |alpha: u8| {
            let alpha = if enabled { alpha } else { alpha / 3 };
            theme.text.with_alpha(alpha)
        };
        let dot = |x: f64, radius: f64| {
            Path::ellipse(Rect::new(x, track.y, 0.0, 0.0).inset(-theme.px(radius)))
        };
        canvas.fill(&dot(track.x - theme.px(12.0), 2.0), ink(150));
        canvas.fill(&dot(track.right() + theme.px(14.0), 5.0), ink(150));
        let bar = Rect::new(track.x, track.y, track.width, 0.0).inset(-theme.px(1.0));
        canvas.fill(&Path::rounded_rect(bar, theme.px(1.0)), ink(60));
        if enabled {
            let width = self.sliding.unwrap_or(state.style.width);
            let above = WIDTHS.iter().position(|step| *step >= width);
            let step = above.unwrap_or(WIDTHS.len() - 1) as f64;
            let x = track.x + track.width * step / (WIDTHS.len() - 1) as f64;
            canvas.fill(
                &Path::rounded_rect(
                    Rect {
                        width: x - track.x + theme.px(1.0),
                        ..bar
                    },
                    theme.px(1.0),
                ),
                theme.accent,
            );
            self.paint_knob(canvas, x, track.y);
        }
    }

    fn hint(&self, part: Part) -> Option<String> {
        let title = match part {
            Part::Action(id) => return Some(self.keymap.hint(id, self.platform)),
            Part::Palette => "Color",
            Part::Width => "Width",
            Part::Dashed => "Dashed",
            Part::Fill => "Fill",
            Part::Look => "Redaction Style",
            Part::WholeCapture => "Remove Crop",
            Part::Size
                if self
                    .shown
                    .is_some_and(|(state, _)| state.tool == Tool::Crop) =>
            {
                "Crop Size"
            }
            Part::Size => "Resize Image",
            Part::Lock if self.shown.is_some_and(|(state, _)| state.free) => "Keep Proportions",
            Part::Lock => "Unlock Proportions",
            Part::Percent(_) if self.shown.is_some_and(|(state, _)| !state.enabled(part)) => {
                LARGEST
            }
            Part::Percent(_)
            | Part::Colour(_)
            | Part::Opacity
            | Part::Percentage
            | Part::Caption(_)
            | Part::Field(_)
            | Part::ApplyCrop => return None,
        };
        Some(title.to_owned())
    }
}

/// Of `document::allowed`.
const LARGEST: &str = "Maximum size: 60 megapixels, 16,384 px per side";

fn faded(color: Color, opacity: u8) -> Color {
    color.with_alpha((u32::from(opacity) * 255 / u32::from(OPAQUE)) as u8)
}

/// Of a panel for `area`. `top`: what the camera housing of a display can hide.
fn place(size: Size, area: Rect, surface: Rect, margin: f64, top: f64) -> Rect {
    let limit = |at: f64, start: f64, end: f64| at.min(end).max(start).round();
    let below = area.bottom() + margin;
    let above = area.y - margin - size.height;
    let y = if below + size.height + margin <= surface.height {
        below
    } else if above >= top {
        above
    } else {
        area.bottom().min(surface.height) - margin - size.height
    };
    let x = area.x + (area.width - size.width) / 2.0;
    Rect::new(
        limit(x, margin, surface.width - margin - size.width),
        limit(y, margin, surface.height - margin - size.height),
        size.width,
        size.height,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::recording::RecordingCanvas;

    #[test]
    fn the_overlay_has_words_only_where_the_whole_row_fits() {
        let measure = RecordingCanvas::default();
        let shown = |width: f64| {
            let mut bar = Toolbar::new(Platform::Mac, Rc::new(Keymap::new(Platform::Mac)));
            let size = Size {
                width,
                height: 600.0,
            };
            bar.set_view(View {
                size,
                ..View::default()
            });
            let px = PixelSize {
                width: 9,
                height: 9,
            };
            let state = State {
                tool: Tool::Arrow,
                target: Tool::Arrow,
                style: ToolStyle {
                    color: Color::BLACK,
                    width: 2.0,
                    dashed: false,
                    fill: Fill::Outline,
                    redact: RedactLook::Blur,
                    opacity: OPAQUE,
                },
                waiting: None,
                output: px,
                full: px,
                undo: false,
                redo: false,
                window: false,
                free: false,
                limited: false,
                sample: None,
            };
            let at = Dock::Beside(Rect::new(width / 2.0, 100.0, 9.0, 9.0));
            bar.show::<()>(state, at, &measure, &mut Vec::new());
            let of = |part| bar.items.iter().find(|item| item.part == part).unwrap();
            let words = matches!(of(Part::Action("edit.save")).button.face, Face::Quiet(_));
            let slider = of(Part::Width).button.control.rect.width;
            (words, slider == SLIDER, bar.panel.width)
        };
        let (words, whole, needs) = shown(2000.0);
        assert!(words && whole);
        assert!(shown(needs + 2.0 * MARGIN).0);
        let (words, whole, panel) = shown(needs + 2.0 * MARGIN - 1.0);
        assert!(!words && whole && panel < needs);
    }
}

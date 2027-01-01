use std::path::PathBuf;
use std::time::Duration;

use crate::canvas::{Canvas, Color, Font, Image, Path, Sampling, Stroke, TextMeasure};
use crate::event::Event;
use crate::geometry::{Point, Rect};

/// A painted window. Input only one surface has (upload progress, history items, recording state)
/// goes through methods of its own type, which return effects as `event` does.
pub trait Surface {
    type Command;

    /// The canvas starts transparent, clipped to the part to repaint.
    fn paint(&mut self, canvas: &mut dyn Canvas);

    /// `Some`: `paint` shows these and nothing else. A canvas as large as a monitor is expensive.
    fn plates(&self) -> Option<Plates> {
        None
    }

    /// What `Plates::painted` holds.
    fn paint_over(&mut self, _: &mut dyn Canvas) {}

    fn event(&mut self, event: &Event, text: &dyn TextMeasure) -> Vec<Effect<Self::Command>>;

    /// The user closes the window with its native button, after `Event::Focus(false)`.
    fn close(&mut self, _: &dyn TextMeasure) -> Vec<Effect<Self::Command>> {
        vec![Effect::Close]
    }
}

/// Flat parts of a surface, which a shell can show without a canvas. On whole pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Plate {
    /// Not scaled, at the origin.
    Image(Image),
    Fill(Rect, Color),
    /// Inside the edges.
    Border(Rect, f64, Color),
}

impl Plate {
    pub fn paint(&self, canvas: &mut dyn Canvas) {
        match self {
            Self::Image(image) => canvas.image(image, image.size.into(), Sampling::Nearest),
            Self::Fill(rect, color) => canvas.fill(&Path::rect(*rect), *color),
            Self::Border(rect, width, color) => {
                let line = Stroke {
                    width: *width,
                    dash: None,
                };
                canvas.stroke(&Path::rect(rect.inset(width / 2.0)), line, *color);
            }
        }
    }
}

pub struct Plates {
    /// Back to front.
    pub flat: Vec<Plate>,
    /// Over them: the only part that needs a canvas.
    pub painted: Option<Rect>,
}

/// The handle of an open surface. Does not keep it open.
pub trait Window<S: Surface>: Clone + 'static {
    fn update(&self, change: impl FnOnce(&mut S) -> Vec<Effect<S::Command>>);
    /// In front, with the keyboard: the user asked for it.
    fn show(&self);
    /// Visible again after `hide` or `leave`. Another application keeps the keyboard and the front.
    fn bring_back(&self);
    /// Out of sight; a drag that started in it goes on.
    fn hide(&self);
    /// Gone for the user, keyboard included, until `show` or `close`.
    fn leave(&self);
    /// Without asking the surface.
    fn close(&self);
    fn is_open(&self) -> bool;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect<Command> {
    Redraw(Rect),
    Close,
    Cursor(Cursor),
    /// Opens, moves or restyles the native text field; `None` removes it. `TextField::text` counts
    /// only when the field opens.
    EditText(Option<TextField>),
    /// Opens a native menu, answered by `Event::Menu`.
    Menu(Menu),
    /// Replaces the wake-up already pending.
    WakeAfter(Duration),
    /// One `Event::Frame` with the next picture of the display. Comes with a `Redraw`.
    Animate,
    Copy(Clip),
    StartDrag(Vec<PathBuf>),
    /// The press just reported moves the window; a double click does what it does on a title bar.
    MoveWindow,
    /// Of the native window: what the system lists it as.
    Title(String),
    Command(Command),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Clip {
    Text(String),
    Files(Vec<PathBuf>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cursor {
    Arrow,
    Crosshair,
    Move,
    Moving,
    Text,
    ResizeHorizontal,
    ResizeVertical,
    /// Top left to bottom right.
    ResizeFalling,
    /// Bottom left to top right.
    ResizeRising,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    /// Top left of the menu.
    pub at: Point,
    /// A tab comes before a shortcut.
    pub items: Vec<String>,
    pub checked: Vec<usize>,
    /// The items that have a line above them.
    pub lines: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextField {
    pub rect: Rect,
    pub text: String,
    pub font: Font,
    pub color: Color,
    pub multiline: bool,
}

/// Physical pixels, of the caret in a line of this height. The usual one is lost on a picture.
pub fn caret_width(line: f64, scale: f64) -> f64 {
    (line / 12.0).clamp(2.0 * scale, 4.0 * scale)
}

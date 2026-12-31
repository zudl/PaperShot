//! Questions and messages in a window of ours. On the main thread.

use std::cell::Cell;
use std::rc::Rc;

use papershot_core::brand::NAME;
use papershot_core::canvas::{Canvas, Font, TextMeasure};
use papershot_core::captures::{Answer, Question};
use papershot_core::event::{Event, Key, View};
use papershot_core::geometry::{PixelRect, Point, Rect, Size, Transform};
use papershot_core::surface::{Effect, Surface, Window as _};
use papershot_core::widgets::{Button, Face, Theme, move_focus};

use crate::host::{self, Host, Kind, WindowId};

/// Logical; wider when the buttons need it.
const WIDTH: f64 = 420.0;
const EDGE: f64 = 20.0;
const GAP: f64 = 8.0;
const LINE: f64 = 18.0;
const TITLE: Font = Font {
    size: 14.0,
    bold: true,
};

/// `owner` takes no input meanwhile. Runs the main loop until the answer; closed otherwise: `Leave`.
pub fn ask(question: &Question, owner: Option<WindowId>) -> Answer {
    let mut buttons = vec![(question.leave.to_owned(), Answer::Leave)];
    buttons.extend(question.more.map(|more| (more.to_owned(), Answer::More)));
    buttons.push((question.act.to_owned(), Answer::Act));
    let sheet = Sheet::new(
        &question.title,
        &question.details,
        buttons,
        question.careful,
    );
    run(sheet, owner)
}

/// For what no notification can say.
pub fn tell(what: &str, why: &str) {
    let ok = vec![("OK".into(), Answer::Act)];
    run(Sheet::new(what, why, ok, false), None);
}

fn run(mut sheet: Sheet, owner: Option<WindowId>) -> Answer {
    let answer = Rc::new(Cell::new(Answer::Leave));
    let ends = glib::MainLoop::new(None, false);
    let opened = (|| {
        let monitor = host::current_monitor()?;
        let size = sheet.lay_out(monitor.scale, &*host::shared_drawing()?);
        let over = owner.and_then(host::bounds_of).unwrap_or(monitor.room);
        let bounds = PixelRect {
            x: over.x + (over.width as i32 - size.width as i32) / 2,
            y: over.y + (over.height as i32 - size.height as i32) / 2,
            width: size.width as u32,
            height: size.height as u32,
        };
        let (answered, quits, closes) = (answer.clone(), ends.clone(), ends.clone());
        let command = move |_: &Host<Sheet>, pressed| {
            answered.set(pressed);
            quits.quit();
        };
        let kind = Kind::FixedWindow { title: NAME };
        Host::open(kind, bounds, sheet, command, move || closes.quit())
    })();
    match opened {
        Ok(window) => {
            window.ask_over(owner);
            window.show();
            ends.run();
            if let Some(owner) = owner {
                host::block(owner, false);
            }
            window.close();
        }
        Err(error) => eprintln!("{error}"),
    }
    answer.get()
}

struct Sheet {
    title: String,
    details: String,
    lines: Vec<(String, bool)>,
    /// The last one acts.
    buttons: Vec<Button>,
    answers: Vec<Answer>,
    careful: bool,
    theme: Theme,
    bounds: Rect,
}

impl Sheet {
    fn new(title: &str, details: &str, buttons: Vec<(String, Answer)>, careful: bool) -> Self {
        let (buttons, answers): (Vec<_>, Vec<_>) = buttons.into_iter().unzip();
        let last = buttons.len() - 1;
        let face = |(index, label)| {
            Button::new(if index == last && !careful {
                Face::Primary(label)
            } else {
                Face::Plain(label)
            })
        };
        Self {
            title: title.to_owned(),
            details: details.to_owned(),
            lines: Vec::new(),
            buttons: buttons.into_iter().enumerate().map(face).collect(),
            answers,
            careful,
            theme: Theme::new(View::default()),
            bounds: Rect::default(),
        }
    }

    /// The size it needs.
    fn lay_out(&mut self, scale: f64, text: &dyn TextMeasure) -> Size {
        self.theme = Theme::new(View {
            scale,
            ..View::default()
        });
        let theme = self.theme;
        let least = theme.px(76.0);
        let widths = self.buttons.iter();
        let widths: Vec<_> = widths
            .map(|button| button.width(&theme, text).max(least))
            .collect();
        let row = widths.iter().sum::<f64>() / scale + GAP * (widths.len() - 1) as f64;
        let whole = WIDTH.max(row + 2.0 * EDGE);
        let room = whole - 2.0 * EDGE;
        let bold = |line: &str| text.measure(line, TITLE).width;
        let plain = |line: &str| theme.measure(text, line).width / scale;
        self.lines = wrapped(&self.title, room, &bold)
            .into_iter()
            .map(|line| (line, true))
            .collect();
        let details = wrapped(&self.details, room, &plain);
        self.lines
            .extend(details.into_iter().map(|line| (line, false)));
        let height = EDGE * 2.0 + LINE * self.lines.len() as f64 + EDGE + Theme::CONTROL_HEIGHT;
        let size = Size {
            width: theme.px(whole),
            height: theme.px(height),
        };
        let mut right = size.width - theme.px(EDGE);
        for (button, &width) in self.buttons.iter_mut().zip(&widths).rev() {
            let height = theme.px(Theme::CONTROL_HEIGHT);
            let top = size.height - theme.px(EDGE) - height;
            button.control.rect = Rect::new(right - width, top, width, height);
            right -= width + theme.px(GAP);
        }
        size
    }
}

/// Lines no longer than `room`; a word that is goes on in the next.
fn wrapped(text: &str, room: f64, width: &dyn Fn(&str) -> f64) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let longer = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if width(&longer) <= room {
                line = longer;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            for char in word.chars() {
                line.push(char);
                if width(&line) > room {
                    line.pop();
                    lines.push(std::mem::replace(&mut line, char.to_string()));
                }
            }
        }
        lines.push(line);
    }
    lines
}

impl Surface for Sheet {
    type Command = Answer;

    fn paint(&mut self, canvas: &mut dyn Canvas) {
        let theme = self.theme;
        let left = theme.px(EDGE);
        let mut top = theme.px(EDGE);
        for (line, bold) in &self.lines {
            if *bold {
                canvas.save();
                canvas.transform(Transform {
                    scale_x: theme.scale,
                    scale_y: theme.scale,
                    dx: left,
                    dy: top,
                });
                canvas.text(line, TITLE, Point::default(), theme.text, None);
                canvas.restore();
            } else {
                let middle = top + theme.px(LINE) / 2.0 + theme.px(4.0);
                theme.text(canvas, line, left, middle, theme.secondary);
            }
            top += theme.px(LINE);
        }
        for button in &self.buttons {
            button.paint(canvas, &theme);
        }
    }

    fn event(&mut self, event: &Event, text: &dyn TextMeasure) -> Vec<Effect<Answer>> {
        let mut out = Vec::new();
        match event {
            Event::View(view) => {
                self.lay_out(view.scale, text);
                self.theme = Theme::new(*view);
                self.bounds = Rect::new(0.0, 0.0, view.size.width, view.size.height);
                out.push(Effect::Redraw(self.bounds));
            }
            Event::KeyDown {
                key: Key::Escape,
                repeat: false,
                ..
            } => out.push(Effect::Command(Answer::Leave)),
            Event::KeyDown {
                key: Key::Enter | Key::NumpadEnter,
                repeat: false,
                ..
            } if !self.careful => out.push(Effect::Command(Answer::Act)),
            _ => {}
        }
        for (button, &answer) in self.buttons.iter_mut().zip(&self.answers) {
            if button.event(event, &mut out) {
                out.push(Effect::Command(answer));
            }
        }
        let mut controls: Vec<_> = self.buttons.iter_mut().map(|b| &mut b.control).collect();
        move_focus(event, &mut controls, &mut out);
        out
    }
}

mod film;
mod mp4;
mod record;
mod sound;

use std::cell::RefCell;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;
use std::{env, process, thread};

use gstreamer as gst;
use gstreamer::prelude::*;
use papershot_core::settings::{Format, Recording};
use papershot_linux::media::wire::{Answer, Order, Request};

pub fn run() {
    let answered = answer();
    if let Err(error) = answered {
        tell(&Answer::Failed {
            nothing: error.kind() == io::ErrorKind::InvalidData,
            why: error.to_string(),
        });
        process::exit(1);
    }
}

fn answer() -> io::Result<()> {
    let request = env::args().nth(1).unwrap_or_default();
    // Not of the kind that says that a file has nothing to play.
    let request =
        serde_json::from_str(&request).map_err(|error| io::Error::other(error.to_string()))?;
    gst::init().map_err(io::Error::other)?;
    match request {
        Request::Missing(settings) => tell(&Answer::Packages(missing(&settings))),
        Request::Microphones => tell(&Answer::Microphones(sound::microphones()?)),
        Request::Record {
            pipewire,
            node,
            area,
            density,
            settings,
            file,
        } => {
            let screen = record::Screen::open(pipewire, node, area)?;
            tell(&record::run(screen, density, &settings, &file, &orders())?);
        }
        Request::Whole(file) => tell(&Answer::Whole(mp4::whole(&file)?)),
        Request::Index(file) => tell(&mp4::index(&file)?),
        Request::Pictures { file, at, inside } => film::pictures(&file, &at, inside)?,
        Request::Trim {
            file,
            to,
            range,
            bit_rate,
        } => {
            mp4::copy(&file, &to, range, bit_rate)?;
            tell(&Answer::Done);
        }
        Request::Play { file, inside } => film::play(&file, inside, &orders())?,
    }
    Ok(())
}

/// Without the application nobody reads it, and `orders` ends.
fn tell(answer: &Answer) {
    tell_with(answer, &[]);
}

fn tell_with(answer: &Answer, bytes: &[u8]) {
    let mut line = serde_json::to_vec(answer).expect("plain data");
    line.push(b'\n');
    let mut out = io::stdout().lock();
    let _ = out
        .write_all(&line)
        .and_then(|()| out.write_all(bytes))
        .and_then(|()| out.flush());
}

/// With the time each came: a slow picture must not make an end later. Ends with the application.
fn orders() -> Receiver<(Instant, Order)> {
    let (sender, orders) = channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Some(order) = line.ok().and_then(|line| serde_json::from_str(&line).ok()) else {
                return;
            };
            if sender.send((Instant::now(), order)).is_err() {
                return;
            }
        }
    });
    orders
}

/// Packages of Ubuntu.
fn missing(settings: &Recording) -> Vec<String> {
    let has = |name: &str| gst::ElementFactory::find(name).is_some();
    let mut needed = vec![
        ("pipewire", has("pipewiresrc")),
        ("plugins-base", has("appsink") && has("videoconvertscale")),
    ];
    if settings.format == Format::Mp4 {
        needed.extend([
            ("plugins-good", has("mp4mux") && has("qtdemux")),
            ("plugins-bad", has("h264parse")),
            ("plugins-ugly", mp4::ENCODERS.into_iter().any(has)),
            ("libav", mp4::decoder().is_some()),
        ]);
        if settings.system_sound || settings.microphone.is_some() {
            needed.extend([
                ("plugins-good", has("pulsesrc")),
                ("libav", mp4::SOUND_ENCODERS.into_iter().any(has)),
            ]);
        }
    }
    let mut packages = Vec::new();
    for (package, there) in needed {
        let package = format!("gstreamer1.0-{package}");
        if !there && !packages.contains(&package) {
            packages.push(package);
        }
    }
    packages
}

/// A pipeline that stops when it goes, and why it failed: the bus tells that only once.
struct Pipeline(gst::Pipeline, RefCell<Option<String>>);

impl Pipeline {
    fn new(pipeline: gst::Pipeline) -> Self {
        Self(pipeline, RefCell::default())
    }

    fn parse(description: &str) -> io::Result<Self> {
        let pipeline = gst::parse::launch(description).map_err(io::Error::other)?;
        let pipeline = pipeline
            .downcast()
            .map_err(|_| io::Error::other("One element."))?;
        Ok(Self::new(pipeline))
    }

    fn element<T: IsA<gst::Element>>(&self, name: &str) -> T {
        let element = self.0.by_name(name).and_then(|one| one.downcast().ok());
        element.expect("an element of the description")
    }

    fn state(&self, state: gst::State) -> io::Result<()> {
        let changed = self.0.set_state(state);
        changed.map(drop).map_err(|error| self.why(error))
    }

    fn failure(&self) -> Option<io::Error> {
        let message = self.0.bus()?.pop_filtered(&[gst::MessageType::Error]);
        let mut known = self.1.borrow_mut();
        if let Some(message) = message {
            known.get_or_insert(told(&message));
        }
        known.clone().map(io::Error::other)
    }

    /// What the bus says about `error`.
    fn why(&self, error: impl std::error::Error + Send + Sync + 'static) -> io::Error {
        self.failure().unwrap_or_else(|| io::Error::other(error))
    }

    /// Until `what` or an error.
    fn wait(&self, what: gst::MessageType) -> io::Result<()> {
        // Not `failure`: it drops every other message, and `what` may be there already.
        if let Some(known) = &*self.1.borrow() {
            return Err(io::Error::other(known.clone()));
        }
        let bus = self.0.bus().expect("a pipeline has one");
        let ends = [what, gst::MessageType::Error];
        match bus.timed_pop_filtered(gst::ClockTime::NONE, &ends) {
            Some(message) if message.type_() == what => Ok(()),
            Some(message) => Err(io::Error::other(told(&message))),
            None => Err(io::Error::other("GStreamer failed.")),
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

fn told(message: &gst::Message) -> String {
    let gst::MessageView::Error(error) = message.view() else {
        return "GStreamer failed.".into();
    };
    eprintln!("{}: {:?}", error.error(), error.debug());
    error.error().message().to_owned()
}

fn path(file: &Path) -> io::Result<&str> {
    let path = file.to_str();
    path.ok_or_else(|| io::Error::other("The name of the folder is not in UTF-8."))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn an_end_that_comes_before_the_wait_is_not_lost() {
        gst::init().unwrap();
        let pipeline = Pipeline::parse("fakesrc num-buffers=1 ! fakesink").unwrap();
        pipeline
            .0
            .bus()
            .unwrap()
            .post(gst::message::Eos::new())
            .unwrap();
        let (done, waited) = channel();
        thread::spawn(move || done.send(pipeline.wait(gst::MessageType::Eos).is_ok()));
        assert_eq!(waited.recv_timeout(Duration::from_secs(5)), Ok(true));
    }
}

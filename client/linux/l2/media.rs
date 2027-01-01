//! Records a screen that this program draws itself into PipeWire, then cuts, repairs and plays the
//! files. In the bed: `l2-media <folder>`, beside `papershot-media`. It plays a tone meanwhile,
//! and needs the codecs of the package and a microphone (`pactl load-module module-null-sink
//! media.class=Audio/Source/Virtual sink_name=l2-microphone`), which it removes.
//! `l2-media <folder> <node>` records a stream of the desktop instead.

fn main() {
    #[cfg(target_os = "linux")]
    bed::run();
}

#[cfg(target_os = "linux")]
mod bed {
    use std::cell::RefCell;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};
    use std::{env, fs, io, thread};

    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app::AppSrc;
    use papershot_core::canvas::Image;
    use papershot_core::editor::trim::{Media as _, Range, SECOND};
    use papershot_core::geometry::{PixelRect, PixelSize};
    use papershot_core::recorder::Taken;
    use papershot_core::settings::{Format, Recording};
    use papershot_linux::media::{self, Handle, Player};
    use papershot_linux::screen;

    const SIZE: PixelSize = PixelSize {
        width: 640,
        height: 400,
    };
    /// Inside a green frame of 40: a wrong place would show it.
    const AREA: PixelRect = PixelRect {
        x: 40,
        y: 40,
        width: 560,
        height: 320,
    };
    const STILL: u32 = u32::MAX;

    /// A stream like that of a monitor: `grey` is what it shows, `STILL` sends nothing.
    fn screen(grey: Arc<AtomicU32>) -> gst::Pipeline {
        let pipeline = gst::parse::launch(&format!(
            "appsrc name=screen is-live=true do-timestamp=true format=time \
             caps=video/x-raw,format=BGRx,width={},height={},framerate=30/1 \
             ! pipewiresink mode=provide sync=false stream-properties=props,node.name=l2-screen \
             audiotestsrc is-live=true freq=440 volume=0.5 ! audioconvert ! pulsesink device=l2",
            SIZE.width, SIZE.height
        ));
        let pipeline: gst::Pipeline = pipeline.unwrap().downcast().unwrap();
        let source: AppSrc = pipeline.by_name("screen").unwrap().downcast().unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(12));
                let grey = grey.load(Ordering::Relaxed);
                if grey == STILL {
                    continue;
                }
                let mut pixels = Vec::new();
                for y in 0..SIZE.height {
                    for x in 0..SIZE.width {
                        let inside = (40..600).contains(&x) && (40..360).contains(&y);
                        let grey = grey as u8;
                        pixels.extend(if inside {
                            [grey, grey, grey, 0]
                        } else {
                            [0, 255, 0, 0]
                        });
                    }
                }
                if source.push_buffer(gst::Buffer::from_slice(pixels)).is_err() {
                    return;
                }
            }
        });
        pipeline
    }

    fn node() -> u32 {
        for _ in 0..50 {
            let dump = Command::new("pw-dump").output().unwrap().stdout;
            let all: Vec<serde_json::Value> = serde_json::from_slice(&dump).unwrap_or_default();
            let ours = |one: &&serde_json::Value| one["info"]["props"]["node.name"] == "l2-screen";
            if let Some(node) = all.iter().find(ours) {
                return node["id"].as_u64().unwrap() as u32;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("the test screen is not in PipeWire");
    }

    fn cast(node: u32) -> screen::Cast {
        let daemon = Path::new(&env::var_os("XDG_RUNTIME_DIR").unwrap()).join("pipewire-0");
        screen::Cast {
            pipewire: UnixStream::connect(daemon).unwrap().into(),
            node,
            size: SIZE,
            scale: 1.0,
            session: None,
        }
    }

    /// `act` runs from the first picture on.
    fn record(
        node: u32,
        settings: &Recording,
        file: &Path,
        act: impl FnOnce(&Handle) + Send + 'static,
    ) -> Result<Option<Taken>, String> {
        let (handle, orders) = media::control();
        let act = RefCell::new(Some(act));
        let started = || {
            let (act, handle) = (act.take().unwrap(), handle.clone());
            thread::spawn(move || act(&handle));
        };
        let silent = || panic!("no system sound");
        media::record(cast(node), AREA, settings, file, orders, &started, &silent)
    }

    fn grey(image: &Image) -> i32 {
        let pixels = image.pixels.as_chunks::<4>().0;
        let corners = [0, image.size.width as usize - 1, pixels.len() - 1];
        for at in corners {
            let [b, g, r, _] = pixels[at].map(i32::from);
            assert!(
                (b - g).abs() < 8 && (r - g).abs() < 8,
                "not grey: {:?}",
                pixels[at]
            );
        }
        pixels[pixels.len() / 2][1].into()
    }

    fn near(what: &str, value: f64, wanted: f64, by: f64) {
        println!("{what}: {value:.3}, wanted {wanted:.3} ± {by}");
        assert!((value - wanted).abs() <= by, "{what}");
    }

    fn greys(file: &Path) -> Vec<i32> {
        let (timeline, _) = media::index(file).unwrap();
        media::strip(file, &timeline)
            .unwrap()
            .iter()
            .map(grey)
            .collect()
    }

    fn seconds(file: &Path) -> f64 {
        let (picture, seconds) = media::still(
            file,
            PixelSize {
                width: 280,
                height: 280,
            },
        )
        .unwrap();
        assert_eq!((picture.size.width, picture.size.height), (280, 160));
        seconds
    }

    fn kill_helper() {
        let mut found = Command::new("pkill");
        assert!(
            found
                .args(["-9", "-f", "papershot-media .*Record"])
                .status()
                .unwrap()
                .success()
        );
    }

    pub fn run() {
        let folder = PathBuf::from(env::args().nth(1).expect("a folder for the files"));
        let file = |name: &str| {
            let file = folder.join(name);
            let _ = fs::remove_file(&file);
            file
        };
        gst::init().unwrap();
        if let Some(node) = env::args().nth(2) {
            return desktop(node.parse().unwrap(), &file("desktop.mp4"));
        }
        let level = Arc::new(AtomicU32::new(40));
        let screen = screen(level.clone());
        let node = node();
        let sound = Recording {
            system_sound: true,
            ..Recording::default()
        };
        assert_eq!(media::missing(&sound), None);

        let movie = file("movie.mp4");
        let shows = level.clone();
        // 3 s of change, 2.5 s of a still screen, then what the user must not find in it.
        let taken = record(node, &sound, &movie, move |handle| {
            let began = Instant::now();
            while began.elapsed() < Duration::from_secs(3) {
                shows.store(
                    40 + began.elapsed().as_millis() as u32 / 25,
                    Ordering::Relaxed,
                );
                thread::sleep(Duration::from_millis(10));
            }
            shows.store(STILL, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(2500));
            handle.hold(true);
            shows.store(250, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(700));
            handle.stop();
        });
        let taken = taken.unwrap().unwrap();
        assert_eq!((taken.finished, taken.why), (None, None));
        assert_eq!(
            media::whole(&movie).unwrap(),
            PixelSize {
                width: 560,
                height: 320
            }
        );
        assert_eq!(
            media::whole(&movie).unwrap().width,
            560,
            "a finished one again"
        );
        near("length", seconds(&movie), 5.5, 0.15);
        let strip = greys(&movie);
        println!("strip: {strip:?}");
        assert!(strip.len() == 12 && strip.is_sorted_by(|a, b| *a <= b + 2));
        assert!(*strip.last().unwrap() < 175, "taken after the end");

        let (timeline, index) = media::index(&movie).unwrap();
        let frames: Vec<_> = timeline.thumbs().collect();
        for (name, start, end) in [
            ("cut.mp4", frames[3], frames[5]),
            ("start.mp4", 0, frames[2]),
        ] {
            let range = Range { start, end };
            let cut = file(name);
            media::trim(&movie, &cut, range, &index, &Default::default()).unwrap();
            near(
                name,
                seconds(&cut),
                (range.end - range.start) as f64 / 1e9,
                0.03,
            );
            let shown = greys(&cut);
            println!("{name}: {shown:?}");
            near(
                "its first picture",
                f64::from(shown[0]),
                40.0 + start as f64 / 25e6,
                7.0,
            );
        }

        level.store(90, Ordering::Relaxed);
        let killed = file("killed.mp4");
        let taken = record(node, &sound, &killed, |_| {
            thread::sleep(Duration::from_secs(6));
            kill_helper();
        });
        println!("killed: {:?}", taken.unwrap().unwrap().why);
        media::whole(&killed).unwrap();
        near("what a kill leaves of 6 s", seconds(&killed), 4.5, 1.5);

        let early = file("early.mp4");
        let _ = record(node, &sound, &early, |_| {
            thread::sleep(Duration::from_millis(300));
            kill_helper();
        });
        let nothing = media::whole(&early).unwrap_err();
        assert_eq!(nothing.kind(), io::ErrorKind::InvalidData, "{nothing}");

        let gone = file("gone.mp4");
        assert!(
            record(node, &sound, &gone, |handle| handle.discard())
                .unwrap()
                .is_none()
        );

        let gif = file("picture.gif");
        let settings = Recording {
            format: Format::Gif,
            ..Recording::default()
        };
        let absent = Recording {
            microphone: Some("absent".into()),
            ..Recording::default()
        };
        let early = |settings, first: fn(&Handle), started: fn(&Handle)| {
            let (handle, orders) = media::control();
            first(&handle);
            let (late, started) = (file("late"), || started(&handle));
            media::record(cast(node), AREA, settings, &late, orders, &started, &|| {})
        };
        // A helper would fail without the microphone.
        let discarded = early(&absent, Handle::discard, |_| {});
        assert!(discarded.unwrap().is_none(), "opened after the end");
        let held = early(&sound, |handle| handle.hold(true), Handle::stop);
        assert!(held.unwrap().is_none(), "held before the first picture");
        let shows = level.clone();
        let taken = record(node, &settings, &gif, move |handle| {
            for grey in 0..20 {
                shows.store(60 + 5 * grey, Ordering::Relaxed);
                thread::sleep(Duration::from_millis(100));
            }
            handle.stop();
        });
        assert_eq!(taken.unwrap().unwrap().finished.unwrap().width, 560);
        let timeline = papershot_core::gif::timeline(&gif).unwrap();
        near("GIF", timeline.range().end as f64 / 1e9, 2.0, 0.15);

        play(&movie);

        // `Audio/Source` "l2-microphone" of the bed; it goes while it is in use.
        let found = media::microphones().unwrap();
        println!(
            "microphones: {found:?}, default {:?}",
            media::default_microphone()
        );
        let microphone = Recording {
            microphone: Some(found[0].0.clone()),
            ..Recording::default()
        };
        let refused = record(node, &absent, &file("absent.mp4"), |_| {}).err();
        println!("no such microphone: {:?}", refused.unwrap());
        let spoken = file("spoken.mp4");
        let taken = record(node, &microphone, &spoken, |_| {
            thread::sleep(Duration::from_secs(2));
            let mut gone = Command::new("pactl");
            gone.args(["unload-module", "module-null-sink"])
                .status()
                .unwrap();
        });
        println!(
            "the microphone goes: {:?}",
            taken.unwrap().unwrap().why.unwrap()
        );
        media::whole(&spoken).unwrap();

        let lost = file("lost.mp4");
        let taken = record(node, &sound, &lost, move |_| {
            thread::sleep(Duration::from_secs(3));
            screen.set_state(gst::State::Null).unwrap();
        });
        println!(
            "the screen goes: {:?}",
            taken.unwrap().unwrap().why.unwrap()
        );
        media::whole(&lost).unwrap();
        println!("all right");
    }

    fn desktop(node: u32, movie: &Path) {
        let stop = |handle: &Handle| {
            thread::sleep(Duration::from_secs(4));
            handle.stop();
        };
        let taken = record(node, &Recording::default(), movie, stop);
        assert_eq!(taken.unwrap().unwrap().why, None);
        media::whole(movie).unwrap();
        near("length", seconds(movie), 4.0, 0.15);
    }

    fn play(movie: &Path) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let shown = seen.clone();
        let size = PixelSize {
            width: 280,
            height: 200,
        };
        let show = move |picture: io::Result<Image>| {
            let picture = picture.unwrap();
            assert_eq!((picture.size.width, picture.size.height), (280, 160));
            shown.borrow_mut().push(grey(&picture));
        };
        let mut player = Player::open(movie, size, show).unwrap();
        let context = gst::glib::MainContext::default();
        let run = |time: u64| {
            let until = Instant::now() + Duration::from_millis(time);
            while Instant::now() < until {
                context.iteration(false);
                thread::sleep(Duration::from_millis(1));
            }
            seen.take()
        };
        println!("first: {:?}", run(1000));
        for at in 0..20 {
            player.seek(at * SECOND / 10);
        }
        let sought = run(700);
        println!("many seeks: {sought:?}");
        near(
            "the last one",
            f64::from(*sought.last().unwrap()),
            40.0 + 1900.0 / 25.0,
            6.0,
        );
        let range = Range {
            start: SECOND / 2,
            end: 2 * SECOND,
        };
        player.play(range, SECOND);
        let half = run(700);
        let at = player.tick().unwrap() as f64 / 1e9;
        near("position after 0.7 s", at, 1.6, 0.15);
        assert!(
            half.len() > 10 && half.is_sorted_by(|a, b| *a <= b + 2),
            "{half:?}"
        );
        let rest = run(1000);
        assert_eq!(player.tick(), Some(range.end));
        assert!(
            rest.iter().all(|grey| *grey < 40 + 80 + 7),
            "after the cut: {rest:?}"
        );
        println!("played {} pictures", half.len() + rest.len());
        player.pause();
        assert_eq!(player.tick(), None);
    }
}

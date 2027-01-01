//! Screen checks of the app: l2 <exe> <home> <scale> <scenario...>. Run through run.sh.
//! Exit: 0 passed, 1 a check failed, 3 stopped (PaperShot runs, a foreign window under the pointer or
//! owner of a shortcut, a clipboard that cannot be put back).

#![cfg_attr(not(windows), allow(unused))]

#[cfg(windows)]
mod screen;
#[cfg(windows)]
mod sound;
#[cfg(windows)]
mod stub;

#[cfg(windows)]
mod checks {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Instant;

    use papershot_core::brand::FOLDER;
    use papershot_core::canvas::Image;
    use papershot_win::{has_output, pictures, still};
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    use crate::screen::*;
    use crate::sound::{Beeps, heard, volume};
    use crate::stub::Stub;

    pub struct Run {
        pub app: App,
        pub stub: Stub,
        pub home: PathBuf,
        pub scale: f64,
        pub failed: bool,
    }

    struct Film {
        file: PathBuf,
        /// From the release of the button to the stop.
        time: f64,
        released: u32,
        top: i32,
    }

    /// With the test pattern. Large enough for the encoder of a graphics card.
    const LARGE: i32 = 350;
    /// A strip. That of AMD ends the process with one.
    const SMALL: i32 = 10;

    const PATTERN: (i32, i32) = (500, 300);
    const LATENCY_SAMPLES: usize = 10;

    impl Run {
        fn check(&mut self, name: &str, passed: bool, detail: impl std::fmt::Display) {
            println!("{} {name} {detail}", if passed { "PASS" } else { "FAIL" });
            self.failed |= !passed;
        }

        fn px(&self, logical: i32) -> i32 {
            (f64::from(logical) * self.scale).round() as i32
        }

        fn history(&self) -> Vec<PathBuf> {
            let items = fs::read_dir(self.home.join(FOLDER).join("history"));
            let mut items: Vec<_> = items
                .into_iter()
                .flatten()
                .flatten()
                .map(|item| item.path())
                .collect();
            items.sort();
            items
        }

        fn overlay(&self) -> bool {
            self.app.windows().iter().any(Window::is_overlay)
        }

        /// Of a screenshot; it has the name of the file.
        fn opened(&self) -> Option<Window> {
            let mut open = self.app.windows().into_iter();
            open.find(|window| is_file(&window.title))
        }

        fn tab(&self) -> Option<Window> {
            self.sized(33, 132)
        }

        fn sized(&self, width: i32, height: i32) -> Option<Window> {
            let size = (self.px(width), self.px(height));
            let mut open = self.app.windows().into_iter();
            open.find(|window| {
                (window.width - size.0).abs() < 3 && (window.height - size.1).abs() < 3
            })
        }

        /// Of the Editor and Trim: they have the name of the file.
        fn window(&self, title: impl Fn(&str) -> bool) -> Done<Window> {
            until("window", 8.0, || {
                let mut open = self.app.windows().into_iter();
                open.find(|window| title(&window.title) && window.is_front())
            })
        }

        fn select(&self, digit: u16) -> Done<f64> {
            let start = chord(digit)?;
            until("overlay", 8.0, || self.overlay().then_some(()))?;
            Ok(ms(start))
        }

        fn closed(&self) -> bool {
            until("closed overlay", 5.0, || (!self.overlay()).then_some(())).is_ok()
        }

        fn copied(&self, act: impl FnOnce() -> Done<()>) -> Done<(Image, f64)> {
            let before = clipboard::count();
            act()?;
            let start = Instant::now();
            let png = until("image on the clipboard", 10.0, || {
                (clipboard::count() != before)
                    .then(clipboard::png)
                    .flatten()
            })?;
            let time = ms(start);
            Ok((picture(&png)?, time))
        }

        pub fn capture(&mut self, core: bool) -> Done<()> {
            let (from, to) = (on_pattern(20, 20), on_pattern(120, 100));
            self.select(VK_5.0)?;
            let (area, _) = self.copied(|| drag(from, to, None))?;
            let ok = size(&area) == (101, 81) && like_pattern(&area, 20, 20, None) > 0.99;
            let closed = self.closed();
            self.check("drag", ok && closed, format_args!("{:?}", size(&area)));
            let dib = clipboard::has_bitmap();
            self.check("the bitmap is there too", dib, "");
            let first = until("window", 5.0, || self.opened())?.handle;

            self.select(VK_5.0)?;
            let (whole, _) = self.copied(|| click(on_pattern(250, 150)))?;
            let ok = size(&whole) == (500, 300) && like_pattern(&whole, 0, 0, None) > 0.99;
            let closed = self.closed();
            self.check(
                "window click",
                ok && closed,
                format_args!("{:?}", size(&whole)),
            );
            // The next scenario would take a window that opens late for its own.
            until("window of the click", 5.0, || {
                self.opened().filter(|window| window.handle != first)
            })?;
            if core {
                return Ok(());
            }

            let framed = Framed::open()?;
            self.select(VK_5.0)?;
            let (alone, _) = self.copied(|| click(framed.centre()))?;
            self.closed();
            drop(framed);
            let (width, height) = size(&alone);
            let alpha = |x: i32, y: i32| alone.pixels[((y * width + x) * 4 + 3) as usize];
            let shadow = (1..255).contains(&alpha(width / 2, height - self.px(20)));
            let ok = alpha(0, 0) == 0 && shadow && alpha(width / 2, height / 2) == 255;
            self.check("window with a frame: shadow, transparent around", ok, "");

            self.select(VK_5.0)?;
            self.copied(|| drag(from, to, None))?;
            self.closed();
            self.select(VK_5.0)?;
            let (again, _) = self.copied(|| self.app.press(&[], VK_R))?;
            let ok = size(&again) == (101, 81) && like_pattern(&again, 20, 20, None) > 0.99;
            let closed = self.closed();
            self.check("previous area", ok && closed, "");

            let before = clipboard::count();
            self.select(VK_5.0)?;
            self.app.press(&[], VK_ESCAPE)?;
            let closed = self.closed();
            self.check("Esc", closed, "");
            self.select(VK_5.0)?;
            click_right(to)?;
            let closed = self.closed();
            pause(300);
            let same = clipboard::count() == before;
            self.check("right click; the ways out copy nothing", closed && same, "");
            Ok(())
        }

        pub fn latency(&mut self) -> Done<()> {
            let (mut opening, mut copying) = (Vec::new(), Vec::new());
            for _ in 0..LATENCY_SAMPLES {
                let old = self.opened().map(|window| window.handle);
                opening.push(self.select(VK_5.0)?);
                let (from, to) = (on_pattern(0, 0), on_pattern(499, 299));
                copying.push(self.copied(|| drag(from, to, None))?.1);
                self.closed();
                until("new window", 5.0, || {
                    self.opened().filter(|window| Some(window.handle) != old)
                })?;
                // While it opens, the next shortcut waits for the main thread.
                pause(300);
            }
            for (name, mut times, limit) in [
                ("shortcut to overlay", opening, 120.0),
                ("release to image", copying, 150.0),
            ] {
                times.sort_by(f64::total_cmp);
                let middle = times.len() / 2;
                let median = (times[middle - 1] + times[middle]) / 2.0;
                let maximum = times[times.len() - 1];
                let text = format!(
                    "median {median:.0}, max {maximum:.0} of {limit} ms (n={LATENCY_SAMPLES})"
                );
                self.check(name, maximum <= limit, text);
            }
            Ok(())
        }

        pub fn drag_out(&mut self) -> Done<()> {
            let old = self.opened().map(|window| window.handle);
            self.select(VK_5.0)?;
            self.copied(|| drag(on_pattern(20, 20), on_pattern(220, 140), None))?;
            let window = until("new window", 5.0, || {
                self.opened().filter(|window| Some(window.handle) != old)
            })?;
            let front = until("front", 2.0, || window.is_front().then_some(())).is_ok();
            self.check("the window has the keyboard", front, "");
            let (x, y) = window.centre();
            drag((x - 30, y - 20), (x + 30, y + 20), None)?;
            let tab = until("tab", 5.0, || {
                // That of the window before it goes a moment later.
                self.tab().filter(|tab| tab.is_owned_by(&window))
            })?;
            let folder = self.home.join(format!("l2-drop-{}", std::process::id()));
            fs::create_dir(&folder).map_err(failure)?;
            let explorer = explorer(&folder)?;
            let to = explorer.centre();
            let dropped = drag(tab.centre(), to, Some(&explorer)).and_then(|()| {
                until("dropped file", 8.0, || {
                    let file = fs::read_dir(&folder).ok()?.flatten().next()?.path();
                    picture(&fs::read(file).ok()?).ok()
                })
            });
            explorer.close();
            let dropped = dropped?;
            let same = like_pattern(&dropped, 20, 20, None);
            let ok = size(&dropped) == (201, 121) && (0.8..0.999).contains(&same);
            self.check(
                "the tab gives the file with the drawn mark to Explorer",
                ok,
                format_args!("{:?}, unchanged {same:.3}", size(&dropped)),
            );
            let gone = until("closed window", 5.0, || (!window.is_open()).then_some(())).is_ok();
            self.check("the window closes after the drop", gone, "");
            Ok(())
        }

        pub fn own(&mut self) -> Done<()> {
            const WHOLE: [i32; 4] = [20, 20, 370, 280];
            let alike = |image: &Image| near_pattern(image, -10, -10, WHOLE, 40);
            let film = self.recorded(1500, LARGE)?;
            let all = pictures(&film.file).map_err(failure)?;
            let middle = &all[all.len() / 2];
            let (mut least, mut most) = (1.0_f64, 0.0_f64);
            for image in &all {
                least = least.min(alike(image));
                most = most.max(unlike(image, middle, LARGE - 10));
            }
            let text = format!("{} pictures, {least:.3}, off {most:.4}", all.len());
            let bare = least > 0.97 && most < 0.002;
            self.check("nothing of a recording in it, first to last", bare, text);

            let window = until("window", 5.0, || self.opened())?;
            window.cover(on_pattern(-20, -20));
            pause(200);
            let covered = self.capture_for_editor()?;
            let covered = like_pattern(&covered, 10, 10, None);
            let text = format!("like what is behind: {covered:.2}");
            self.check("our window in a screenshot", covered < 0.5, text);

            let mut reached = false;
            let film = self.recorded_with(LARGE, |run| {
                pause(700);
                let old = run.opened().map(|window| window.handle);
                run.select(VK_5.0)?;
                let bar = until("Stop", 2.0, || run.bar())?;
                // It is raised right after the overlay has opened.
                reached = until("Stop in front", 1.0, || {
                    (window_at(bar.centre()).handle == bar.handle).then_some(())
                })
                .is_ok();
                pause(700);
                drag(on_pattern(10, 10), on_pattern(410, 290), None)?;
                let window = until("new window", 5.0, || {
                    run.opened().filter(|window| Some(window.handle) != old)
                })?;
                pause(300);
                window.cover(on_pattern(-20, -20));
                pause(700);
                run.select(VK_5.0)?;
                pause(400);
                Ok(())
            })?;
            self.app.press(&[], VK_ESCAPE)?;
            let all = pictures(&film.file).map_err(failure)?;
            let shaded = all.iter().filter(|image| shaded(image, WHOLE) > 0.35);
            let shaded = shaded.count();
            let hidden = all
                .iter()
                .filter(|image| alike(image) < 0.4 && self::shaded(image, WHOLE) < 0.3);
            let hidden = hidden.count();
            let text = format!("{} pictures, {shaded} shaded, {hidden} with it", all.len());
            let ok = shaded > 5 && hidden > 5 && alike(&all[0]) > 0.97;
            self.check("a selection and our window in a recording", ok, text);
            self.check("Stop above the selection", reached, "");
            Ok(())
        }

        pub fn focus(&mut self) -> Done<()> {
            let other = Framed::open()?;
            click(other.centre())?;
            let other = other.window();
            until("front", 2.0, || other.is_front().then_some(()))?;
            let back = || until("front", 2.0, || other.is_front().then_some(())).is_ok();
            let next = |old: Option<&Window>| {
                until("new window in front", 5.0, || {
                    let window = self.opened()?;
                    let new = old.is_none_or(|old| window.handle != old.handle);
                    (new && window.is_front()).then_some(window)
                })
            };
            let old = self.opened();
            // Its digit is let go only after the window is there.
            let first = with_held_digit(VK_6, || next(old.as_ref()))?;
            let tab = until("tab", 2.0, || {
                self.tab().filter(|tab| tab.is_owned_by(&first))
            })?;
            let buttons = first.has_button() && !tab.has_button();
            self.select(VK_5.0)?;
            let overlays = self.app.windows().into_iter().filter(Window::is_overlay);
            let buttons = buttons && !overlays.into_iter().any(|window| window.has_button());
            self.copied(|| drag(on_pattern(10, 10), on_pattern(410, 290), None))?;
            let second = next(Some(&first))?;
            pause(300);
            let replaced = !first.is_open();
            click(other.centre())?;
            back();
            alt_tab(1);
            let mut found = until("front", 2.0, || second.is_front().then_some(())).is_ok();
            second.minimise();
            pause(300);
            // Behind what the system took for the next one.
            found &= (1..=4).any(|steps| {
                if click(other.centre()).is_err() || !back() {
                    return false;
                }
                alt_tab(steps);
                until("front", 0.7, || second.is_front().then_some(())).is_ok()
            });
            let restored = until("restored window", 2.0, || {
                second.is_restored().then_some(())
            });
            found &= restored.is_ok();
            self.app.press(&[], VK_ESCAPE)?;
            let escaped = back();
            let copies = clipboard::count();
            self.copied(|| {
                self.select(VK_5.0)?;
                drag(on_pattern(10, 10), on_pattern(410, 290), None)
            })?;
            next(Some(&second))?;
            self.app.press(&[], VK_RETURN)?;
            let entered = back() && clipboard::count() > copies + 1;
            self.check("a taskbar button for the window alone", buttons, "");
            self.check("Alt+Tab leads to the window, minimised too", found, "");
            self.check("a key of the shortcut does nothing in it", replaced, "");
            self.check("Esc gives the keyboard back", escaped, "");
            self.check("Return too", entered, "");
            Ok(())
        }

        /// 401 x 281 at (10, 10) of the pattern.
        fn capture_for_editor(&self) -> Done<Image> {
            self.select(VK_5.0)?;
            let (plain, _) =
                self.copied(|| drag(on_pattern(10, 10), on_pattern(410, 290), None))?;
            until("window", 5.0, || self.opened())?;
            pause(300);
            Ok(plain)
        }

        /// Covers the middle of the picture, which the rows move down.
        fn redact(&self, editor: &Window) -> Done<()> {
            self.app.press(&[], VK_B)?;
            let (x, y) = editor.centre();
            drag((x - 120, y - 60), (x + 120, y + 110), None)?;
            pause(200);
            Ok(())
        }

        fn check_redacted(&mut self, name: &str, image: &Image) {
            let (width, height) = size(image);
            let middle = [width / 2 - 40, height / 2 - 20, 80, 40];
            let middle = like_pattern(image, 10, 10, Some(middle));
            let corner = [0, 0, width / 8, height / 8];
            let corner = like_pattern(image, 10, 10, Some(corner));
            let ok = (width, height) == (401, 281) && middle < 0.1 && corner > 0.99;
            let text = format!("unchanged: middle {middle:.2}, corner {corner:.2}");
            self.check(name, ok, text);
        }

        pub fn editor(&mut self) -> Done<()> {
            self.capture_for_editor()?;
            chord(VK_0.0)?;
            let editor = self.window(is_file)?;
            self.redact(&editor)?;
            let (copy, _) = self.copied(|| self.app.press(&[VK_CONTROL], VK_C))?;
            self.check_redacted("Editor redacts and copies", &copy);
            editor.close();
            until("closed Editor", 5.0, || (!editor.is_open()).then_some(()))?;
            let plain = self.capture_for_editor()?;
            let editor = self.window(is_file)?;
            self.redact(&editor)?;
            let before = clipboard::count();
            editor.close();
            pause(1500);
            let whole = like_pattern(&plain, 10, 10, None) > 0.99;
            let ok = whole && clipboard::count() == before;
            self.check(
                "closing the Editor leaves the capture on the clipboard",
                ok,
                "",
            );
            Ok(())
        }

        /// Of an area with the counter `top` pixels below its upper edge.
        fn recorded(&self, length: u64, top: i32) -> Done<Film> {
            self.recorded_with(top, |_| {
                pause(length);
                Ok(())
            })
        }

        fn bar(&self) -> Option<Window> {
            self.sized(88, 34).or_else(|| self.sized(124, 34))
        }

        /// The area around the counter, before Record.
        fn area(&self, top: i32) -> Done<()> {
            chord(VK_9.0)?;
            until("overlay", 8.0, || self.overlay().then_some(()))?;
            drag(
                on_counter(-10, -top),
                on_counter(COUNTER.0 + 10, COUNTER.1 + 10),
                None,
            )?;
            until("Record on the area", 10.0, || self.sized(120, 40)).map(drop)
        }

        fn recorded_with(&self, top: i32, act: impl FnOnce(&Self) -> Done<()>) -> Done<Film> {
            self.area(top)?;
            let (released, start) = (counter(), Instant::now());
            chord(VK_9.0)?;
            // From its first picture on.
            until("Stop beside the area", 10.0, || self.bar())?;
            act(self)?;
            let before = clipboard::count();
            chord(VK_9.0)?;
            let time = ms(start);
            let file = until("recording on the clipboard", 20.0, || {
                let file = (clipboard::count() != before).then(clipboard::file);
                let said = self.app.why("no recording");
                let refused = tells_of_recording(&said.said).then_some(Err(said));
                file.flatten().map(Ok).or(refused)
            });
            let file =
                file.map_err(|_| self.app.why("no recording on the clipboard in 20 s"))??;
            Ok(Film {
                file,
                time,
                released,
                top,
            })
        }

        /// The first picture has to be of the time after Record, the last of the stop.
        fn check_film(&mut self, name: &str, film: &Film) -> Done<(u32, f64)> {
            let (image, seconds) = still(&film.file).map_err(failure)?;
            let first = read_counter(&image, 10, film.top);
            let Some(first) = first else {
                self.check(name, false, "no counter in the first picture");
                return Ok((0, seconds));
            };
            let begun = f64::from(first) - f64::from(film.released);
            let ended = begun + seconds * 1000.0 - film.time;
            let ok = (-20.0..2500.0).contains(&begun) && ended.abs() < 100.0;
            let text =
                format!("{seconds:.2} s, from {begun:.0} ms after Record, end {ended:+.0} ms");
            self.check(name, ok, text);
            Ok((first, seconds))
        }

        fn check_sound(
            &mut self,
            film: &Film,
            first: u32,
            seconds: f64,
            silent: bool,
            begun: &[u32],
        ) -> Done<()> {
            if volume().map_err(failure)? == 0.0 {
                println!("NOT CHECKED system sound: the output is muted or at volume 0");
                return Ok(());
            }
            let end = first + (seconds * 1000.0) as u32;
            let begun = begun
                .iter()
                .filter(|at| (first + 50..end - 50).contains(at));
            let begun: Vec<_> = begun.map(|at| at - first).collect();
            let heard = heard(&film.file)?;
            let late = |at: &u32| {
                let late = heard.iter().map(|heard| i64::from(*heard) - i64::from(*at));
                late.min_by_key(|late| late.abs()).unwrap_or(i64::MAX)
            };
            let late: Vec<_> = begun.iter().map(late).collect();
            let ok = late.len() > 3 && late.iter().all(|late| late.abs() < 40);
            let text = format!("beeps {late:?} ms after their pictures");
            self.check("system sound", ok && !silent, text);
            Ok(())
        }

        pub fn record(&mut self, core: bool) -> Done<()> {
            if core {
                let film = self.recorded(3000, LARGE)?;
                self.check_film("MP4", &film)?;
                return Ok(());
            }
            let beeps = has_output().then(Beeps::start);
            let film = self.recorded(3000, LARGE)?;
            let (first, seconds) = self.check_film("MP4", &film)?;
            let silent = self.app.said().contains("without system sound");
            let (image, _) = still(&film.file).map_err(failure)?;
            let pattern = near_pattern(&image, -10, -10, [14, 14, 480, 280], 12);
            self.check(
                "colours of the MP4",
                pattern > 0.6,
                format_args!("{pattern:.2}"),
            );
            if let Some(beeps) = beeps {
                let begun = beeps.stop()?;
                self.check_sound(&film, first, seconds, silent, &begun)?;
            } else {
                self.check("system sound", silent, "no output here, told");
            }
            self.app.configure("mp4", false)?;
            let film = self.recorded(2000, SMALL)?;
            self.check_film("MP4 of a strip", &film)?;
            // A quick start has a picture by then.
            let (kept, said) = match self.recorded(0, LARGE) {
                Ok(film) => (film.file.exists(), String::new()),
                Err(stop) => (false, stop.said),
            };
            let told = said.contains("before the first picture");
            let text = format!("kept: {kept}, told: {said:?}");
            self.check("stopped at once", kept || told, text);
            self.app.remove_icon()?;
            self.area(LARGE)?;
            chord(VK_9.0)?;
            // Before its first picture.
            chord(VK_9.0)?;
            let dialog = self.dialog();
            self.check("told without a tray icon", dialog.is_ok(), "");
            dialog?;
            self.app.press(&[], VK_ESCAPE)?;
            self.app.configure("gif", false)?;
            let film = self.recorded(3000, LARGE)?;
            let is_gif = film.file.extension().is_some_and(|kind| kind == "gif");
            self.check_film("GIF", &film)?;
            self.check("the file is a GIF", is_gif, "");
            self.app.configure("mp4", false)
        }

        fn dialog(&self) -> Done<Window> {
            until("dialog", 5.0, || {
                let mut open = self.app.windows().into_iter();
                open.find(|window| window.class == "#32770" && window.is_front())
            })
        }

        pub fn trim(&mut self) -> Done<()> {
            let film = self.recorded(3000, LARGE)?;
            let (first, seconds) = self.check_film("recording to trim", &film)?;
            chord(VK_0.0)?;
            let trim = self.window(is_file)?;
            // Beside the button that plays.
            let points = |points: f64| (points * self.scale) as i32;
            let (x, y) = (trim.x + points(53.0), trim.y + trim.height - points(28.0));
            drag((x, y), (x + trim.width / 4, y), None)?;
            let before = clipboard::count();
            self.app.press(&[VK_CONTROL], VK_C)?;
            let cut = until("trimmed file", 15.0, || {
                (clipboard::count() != before)
                    .then(clipboard::file)
                    .flatten()
            })?;
            let (image, left) = still(&cut).map_err(failure)?;
            let moved = read_counter(&image, 10, LARGE).map_or(0, |at| at.saturating_sub(first));
            let gone = seconds - left;
            let ok = gone > 0.3 && (gone - f64::from(moved) / 1000.0).abs() < 0.08;
            let text = format!("first picture {moved} ms later, {left:.2} of {seconds:.2} s");
            self.check("Trim", ok && cut != film.file, text);

            let sent = self.linked(|| self.app.press(&[VK_CONTROL], VK_U))?;
            let sent = sent == std::fs::read(&cut).map_err(failure)?;
            let poster = self.stub.poster().unwrap_or_default();
            let ok = poster.starts_with(&[0xff, 0xd8]) && {
                let poster = picture(&poster)?;
                let at = |image: &Image| read_counter(image, 10, LARGE);
                size(&poster) == size(&image) && at(&poster) == at(&image)
            };
            let text = format!("{} KB, a JPEG of the first picture", poster.len() / 1024);
            self.check("what Trim uploads, with a poster", sent && ok, text);
            trim.close();
            Ok(())
        }

        fn linked(&self, act: impl FnOnce() -> Done<()>) -> Done<Vec<u8>> {
            let before = clipboard::count();
            act()?;
            until("link", 10.0, || {
                let link = (clipboard::count() != before).then(clipboard::text);
                self.stub.published(&link.flatten()?)
            })
        }

        pub fn link(&mut self) -> Done<()> {
            self.select(VK_7.0)?;
            let start = Instant::now();
            let area = (on_pattern(10, 10), on_pattern(410, 290));
            let sent = picture(&self.linked(|| drag(area.0, area.1, None))?)?;
            let ok = size(&sent) == (401, 281) && like_pattern(&sent, 10, 10, None) > 0.99;
            self.check("link in one step", ok, format_args!("{:.0} ms", ms(start)));

            self.capture_for_editor()?;
            chord(VK_0.0)?;
            let editor = self.window(is_file)?;
            self.redact(&editor)?;
            let sent = self.linked(|| self.app.press(&[VK_CONTROL], VK_U))?;
            let sent = picture(&sent)?;
            self.check_redacted("what an Editor uploads", &sent);
            editor.close();
            until("closed Editor", 5.0, || (!editor.is_open()).then_some(()))?;

            self.stub.refuse(true);
            self.select(VK_7.0)?;
            self.copied(|| drag(on_pattern(10, 10), on_pattern(210, 190), None))?;
            pause(1000);
            let kept = clipboard::png().is_some() && clipboard::text().is_none();
            self.stub.refuse(false);
            self.check(
                "a refused upload leaves the picture",
                kept && self.opened().is_some(),
                "",
            );
            // From now on there is no account: the next upload would open the browser.
            self.app.connect()?;
            self.app.restart()
        }

        /// Opens the browser of the user, where a tab stays.
        pub fn connect(&mut self) -> Done<()> {
            self.app.disconnect();
            self.app.restart()?;
            self.select(VK_7.0)?;
            let area = (on_pattern(10, 10), on_pattern(410, 290));
            let before = clipboard::count();
            drag(area.0, area.1, None)?;
            // The browser can have to start first.
            let sent = until("link", 30.0, || {
                let link = (clipboard::count() != before).then(clipboard::text);
                self.stub.published(&link.flatten()?)
            });
            let ended = self.app.ended();
            let text = format!("ended by itself: {ended:?}");
            self.check("link after a sign-in in the browser", sent.is_ok(), text);
            self.app.connect()?;
            self.app.restart()
        }

        pub fn library(&mut self) -> Done<()> {
            while self.history().len() < 3 {
                self.capture_for_editor()?;
            }
            let all = self.history();
            hotkey(&[VK_CONTROL, VK_MENU, VK_SHIFT], VK_0.0)?;
            let library = self.window(|title| title == "Library")?;
            self.app.press(&[], VK_RIGHT)?;
            self.app.press(&[VK_SHIFT], VK_RIGHT)?;
            // Delete does nothing before the list is there.
            pause(500);
            let ask = |run: &Self| {
                run.app.press(&[], VK_DELETE)?;
                run.dialog()?;
                pause(200);
                Ok(())
            };
            for (name, key) in [("Esc", VK_ESCAPE), ("Return", VK_RETURN)] {
                ask(self)?;
                self.app.press(&[], key)?;
                pause(500);
                let same = self.history() == all;
                self.check("the question", same, format_args!("{name} deletes nothing"));
            }
            ask(self)?;
            self.app.press(&[], VK_LEFT)?;
            self.app.press(&[], VK_RETURN)?;
            let deleted = until("deletion", 8.0, || {
                (self.history().len() == all.len() - 2).then_some(())
            });
            self.check("delete two", deleted.is_ok(), "");
            let left = self.history();
            restore(all.iter().filter(|item| !left.contains(item)))?;
            let back = until("restored items", 8.0, || {
                (self.history() == all).then_some(())
            });
            self.check("back from the Recycle Bin", back.is_ok(), "");
            library.close();
            Ok(())
        }

        pub fn soak(&mut self) -> Done<()> {
            let rounds = std::env::var("L2_ROUNDS").ok();
            let rounds = rounds.and_then(|text| text.parse().ok()).unwrap_or(30);
            // Without a sound output it would say so each time.
            self.app.configure("mp4", false)?;
            let _load = Load::start();
            let (mut kept, mut silent) = (0, 0);
            for round in 0..rounds {
                // The first one of a process takes longest to begin.
                if round % 3 == 0 {
                    self.app.restart()?;
                }
                self.app.said();
                match self.recorded(2000 + round * 700 % 2001, LARGE) {
                    Ok(film) => {
                        let seconds = still(&film.file).map_err(failure)?.1;
                        println!("{round}: {seconds:.2} s of {:.2}", film.time / 1000.0);
                        kept += 1;
                    }
                    Err(stop) if stop.code == 3 => return Err(stop),
                    Err(stop) => {
                        println!("{round}: {}; told: {:?}", stop.why, stop.said.trim());
                        silent += usize::from(!tells_of_recording(&stop.said));
                    }
                }
                pause(300);
            }
            let text = format!("{kept} of {rounds} kept, {silent} vanished without a word");
            self.check("recordings under load", silent == 0, text);
            Ok(())
        }
    }

    fn tells_of_recording(said: &str) -> bool {
        said.contains("Could not record the screen.")
            || said.contains("Could not finish the recording.")
    }

    fn is_file(title: &str) -> bool {
        title.starts_with(|first: char| first.is_ascii_digit())
    }

    fn like_pattern(image: &Image, x: i32, y: i32, area: Option<[i32; 4]>) -> f64 {
        let (width, height) = size(image);
        near_pattern(image, x, y, area.unwrap_or([0, 0, width, height]), 3)
    }

    /// Up to `most` off in a colour.
    fn near_pattern(image: &Image, x: i32, y: i32, area: [i32; 4], most: u8) -> f64 {
        let (width, _) = size(image);
        let [left, top, wide, high] = area;
        let (mut good, mut all) = (0, 0);
        for row in (top..top + high).step_by(7) {
            for column in (left..left + wide).step_by(7) {
                let at = ((row * width + column) * 4) as usize;
                let wanted = pattern(column + x, row + y);
                let mut pairs = image.pixels[at..at + 3].iter().zip(wanted);
                good += u32::from(pairs.all(|(a, b)| a.abs_diff(b) <= most));
                all += 1;
            }
        }
        f64::from(good) / f64::from(all)
    }

    fn shaded(image: &Image, [left, top, wide, high]: [i32; 4]) -> f64 {
        let (width, _) = size(image);
        let (mut good, mut all) = (0, 0);
        for row in (top..top + high).step_by(7) {
            for column in (left..left + wide).step_by(7) {
                let at = ((row * width + column) * 4) as usize;
                let wanted = pattern(column - 10, row - 10).map(f64::from);
                let sum = |colour: [f64; 3]| colour.iter().sum::<f64>();
                let got = [0, 1, 2].map(|part| f64::from(image.pixels[at + part]));
                let bright = sum(got) / sum(wanted).max(1.0);
                good += u32::from((0.3..0.92).contains(&bright));
                all += 1;
            }
        }
        f64::from(good) / f64::from(all)
    }

    fn unlike(image: &Image, other: &Image, rows: i32) -> f64 {
        let (width, _) = size(image);
        let end = (rows * width * 4) as usize;
        let pairs = image.pixels[..end]
            .chunks(4)
            .zip(other.pixels[..end].chunks(4));
        let far = |(a, b): &(&[u8], &[u8])| (0..3).any(|part| a[part].abs_diff(b[part]) > 40);
        pairs.filter(far).count() as f64 / f64::from(rows * width)
    }

    fn on_pattern(x: i32, y: i32) -> (i32, i32) {
        assert!(x < PATTERN.0 && y < PATTERN.1);
        (PATTERN_AT.0 + x, PATTERN_AT.1 + y)
    }

    fn on_counter(x: i32, y: i32) -> (i32, i32) {
        (COUNTER_AT.0 + x, COUNTER_AT.1 + y)
    }

    /// From the Recycle Bin, by the shell: a program has no other way.
    fn restore<'a>(items: impl Iterator<Item = &'a PathBuf>) -> Done<()> {
        let script = "$ErrorActionPreference='Stop'; \
            $b=(New-Object -ComObject Shell.Application).Namespace(10); \
            $i=@($b.Items() | ? { $_.Name -ceq $env:L2_NAME -and \
            $b.GetDetailsOf($_,1) -ceq $env:L2_FOLDER }); \
            if ($i.Count -ne 1) { throw \"$($i.Count) such items\" }; \
            $i[0].InvokeVerb('undelete')";
        for item in items {
            let (Some(name), Some(folder)) = (item.file_name(), item.parent()) else {
                return Err(failure("no item"));
            };
            let status = Command::new("powershell.exe")
                .args(["-NoProfile", "-Command", script])
                .env("L2_NAME", name)
                .env("L2_FOLDER", folder)
                .status();
            if !status.map_err(failure)?.success() {
                return Err(failure("the Recycle Bin does not give the item back"));
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn main() {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let [exe, home, scale, scenarios @ ..] = &arguments[..] else {
        eprintln!("usage: l2 <exe> <home> <scale> <scenario...>");
        std::process::exit(2);
    };
    std::process::exit(match run(exe, home, scale, scenarios) {
        Ok(false) => 0,
        Ok(true) => 1,
        Err(stop) => {
            println!("STOPPED: {} {}", stop.why, stop.said.trim());
            stop.code
        }
    });
}

#[cfg(windows)]
fn run(exe: &str, home: &str, scale: &str, scenarios: &[String]) -> screen::Done<bool> {
    use screen::{Session, failure};

    if scenarios.is_empty() {
        return Err(failure("no scenarios"));
    }
    if !std::path::Path::new(home).is_absolute() || !std::path::Path::new(home).is_dir() {
        return Err(failure(format!("{home:?} is no home")));
    }
    let start = std::time::Instant::now();
    let session = Session::start(scale.parse().map_err(failure)?)?;
    let result = check(&session, exe, home, scenarios);
    session.end()?;
    let elapsed = start.elapsed().as_secs_f64();
    println!("TOTAL {elapsed:.2} s");
    if scenarios.iter().all(|name| name.ends_with("-core")) && elapsed > 45.0 {
        println!("Core time over 45 s");
    }
    result
}

#[cfg(windows)]
fn check(
    session: &screen::Session,
    exe: &str,
    home: &str,
    scenarios: &[String],
) -> screen::Done<bool> {
    use screen::{App, failure};

    let stub = stub::Stub::start().map_err(failure)?;
    let mut run = checks::Run {
        app: App::start(exe, home.as_ref(), &stub.base)?,
        stub,
        home: home.into(),
        scale: session.scale,
        failed: false,
    };
    for name in scenarios {
        println!("START {name}");
        let start = std::time::Instant::now();
        session.show();
        match name.as_str() {
            "capture" | "capture-core" => run.capture(name == "capture-core"),
            "latency" => run.latency(),
            "drag" | "drag-core" => run.drag_out(),
            "focus" => run.focus(),
            "own" => run.own(),
            "editor" => run.editor(),
            "record" | "record-core" => run.record(name == "record-core"),
            "trim" => run.trim(),
            "link" => run.link(),
            "connect" => run.connect(),
            "library" => run.library(),
            "soak" => run.soak(),
            _ => Err(failure(format!("unknown scenario {name}"))),
        }
        .map_err(|stop| {
            if let Some(status) = run.app.ended() {
                println!("PaperShot ended by itself: {status}");
            }
            for window in run.app.windows() {
                println!("open: {window:?}, in front: {}", window.is_front());
            }
            screen::Stop {
                said: stop.said + &run.app.said(),
                ..stop
            }
        })?;
        let said = run.app.said();
        println!(
            "END {name} {:.2} s {}",
            start.elapsed().as_secs_f64(),
            said.trim()
        );
    }
    Ok(run.failed)
}

#[cfg(not(windows))]
fn main() {}

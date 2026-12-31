use objc2::MainThreadMarker;
use objc2_app_kit::{NSScreen, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use papershot_core::ear::{Command, Ear, SIZE};
use papershot_core::surface::Surface;
use papershot_core::title::Title;

use crate::host::{Host, Kind};

/// Below the title row of `owner`, which keeps it at its side.
pub fn attach<S: Surface + 'static>(
    mtm: MainThreadMarker,
    owner: &Host<S>,
    command: impl Fn(Command) + 'static,
) -> Option<Host<Ear>> {
    let window = owner.window()?;
    let (frame, left) = place(mtm, &window);
    let mut ear = Ear::new();
    ear.turn(left);
    let kind = Kind::Tab(&window);
    let ear = Host::open(mtm, kind, frame, ear, move |_, asked| command(asked), || {});
    let (tab, owner) = (ear.clone(), owner.clone());
    owner.clone().on_move(move || {
        if let Some((window, own)) = owner.window().zip(tab.window()) {
            let (frame, left) = place(mtm, &window);
            if own.frame() != frame {
                own.setFrame_display(frame, true);
                tab.update(|ear| ear.turn(left));
            }
        }
    });
    Some(ear)
}

/// On the left when the display ends on the right; `true`: left.
fn place(mtm: MainThreadMarker, window: &NSWindow) -> (NSRect, bool) {
    let owner = window.frame();
    let (start, end) = (owner.origin.x, owner.origin.x + owner.size.width);
    let screen = window.screen().or_else(|| NSScreen::mainScreen(mtm));
    let left = screen.is_some_and(|screen| {
        let room = screen.frame();
        let right = room.origin.x + room.size.width;
        end + SIZE.width > right && start - SIZE.width >= room.origin.x
    });
    let top = owner.origin.y + owner.size.height - Title::HEIGHT - 8.0;
    let x = if left { start - SIZE.width } else { end };
    let size = NSSize::new(SIZE.width, SIZE.height);
    (NSRect::new(NSPoint::new(x, top - SIZE.height), size), left)
}

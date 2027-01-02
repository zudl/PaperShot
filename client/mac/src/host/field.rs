use std::ptr::null_mut;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSColor, NSEvent, NSFont, NSFontWeightRegular, NSFontWeightSemibold, NSMutableParagraphStyle,
    NSScrollView, NSTextDelegate, NSTextInputClient, NSTextView, NSTextViewDelegate,
};
use objc2_core_graphics::CGColor;
use objc2_foundation::{
    NSArray, NSNotification, NSNumber, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    NSUserDefaults, ns_string,
};
use objc2_quartz_core::{
    CAKeyframeAnimation, CALayer, CAMediaTiming, CATransaction, kCAAnimationDiscrete,
};
use papershot_core::canvas::{Color, Font, TextMeasure};
use papershot_core::document::contrast;
use papershot_core::event::{Event, Key};
use papershot_core::surface::{TextField, caret_width};

use super::{SurfaceView, keys};
use crate::canvas::CoreText;

/// Never wraps, as `Canvas::text` does not.
const UNLIMITED: f64 = 1.0e7;
/// Points, on each side of the caret.
const CARET_EDGE: f64 = 1.0;

pub struct Ivars {
    owner: Weak<SurfaceView>,
    multiline: bool,
    /// Around its only sublayer it is the edge.
    caret: Retained<CALayer>,
}

define_class!(
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[name = "ShotTextView"]
    #[ivars = Ivars]
    pub struct TextView;

    unsafe impl NSObjectProtocol for TextView {}

    impl TextView {
        /// `caret` stands for the native one, which is too thin to be found on a picture.
        #[unsafe(method(shouldDrawInsertionPoint))]
        fn draws_caret(&self) -> bool {
            false
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let became: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            self.place_caret();
            became
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !self.key(event) {
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
            }
        }

        // The chords of the application's menus would otherwise come first.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            self.key(event)
        }
    }

    unsafe impl NSTextDelegate for TextView {
        #[unsafe(method(textDidChange:))]
        fn text_did_change(&self, _: &NSNotification) {
            let mut text = self.string().to_string();
            if text.contains('\r') {
                text = text.replace("\r\n", "\n").replace('\r', "\n");
            }
            if !self.ivars().multiline && text.contains('\n') {
                text = text.replace('\n', " ");
                self.setString(&NSString::from_str(&text));
            }
            if let Some(owner) = self.ivars().owner.load() {
                owner.dispatch(Event::Text(text));
            }
        }
    }

    unsafe impl NSTextViewDelegate for TextView {
        #[unsafe(method(textViewDidChangeSelection:))]
        fn selection_changed(&self, _: &NSNotification) {
            self.place_caret();
        }
    }
);

impl TextView {
    /// Where the next character goes; seen at once, and only then blinking.
    fn place_caret(&self) {
        let Some(owner) = self.ivars().owner.load() else {
            return;
        };
        let caret = &self.ivars().caret;
        let selected = self.selectedRange();
        let window = self.window().filter(|_| selected.length == 0);
        let Some(window) = window else {
            return caret.setHidden(true);
        };
        let on_screen =
            unsafe { self.firstRectForCharacterRange_actualRange(selected, null_mut()) };
        let line = owner.convertRect_fromView(window.convertRectFromScreen(on_screen), None);
        let scale = owner.scale();
        let physical = |points: f64| (points * scale).round() / scale;
        let edge = physical(CARET_EDGE);
        let width = physical(caret_width(line.size.height * scale, scale) / scale);
        let place = NSRect::new(
            NSPoint::new(physical(line.origin.x) - edge, physical(line.origin.y)),
            NSSize::new(width + 2.0 * edge, physical(line.size.height)),
        );
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        caret.setFrame(place);
        caret.setHidden(false);
        for core in unsafe { caret.sublayers() }.iter().flatten() {
            core.setFrame(NSRect::new(
                NSPoint::new(edge, edge),
                NSSize::new(width, place.size.height - 2.0 * edge),
            ));
        }
        CATransaction::commit();
        caret.removeAllAnimations();
        if let Some(blink) = blink() {
            caret.addAnimation_forKey(&blink, Some(ns_string!("blink")));
        }
    }

    fn paint_caret(&self, color: Color) {
        let native = |color: Color| {
            let unit = |channel: u8| f64::from(channel) / 255.0;
            CGColor::new_srgb(unit(color.r), unit(color.g), unit(color.b), 1.0)
        };
        let caret = &self.ivars().caret;
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        caret.setBackgroundColor(Some(&native(contrast(color))));
        for core in unsafe { caret.sublayers() }.iter().flatten() {
            core.setBackgroundColor(Some(&native(color)));
        }
        CATransaction::commit();
    }

    fn key(&self, event: &NSEvent) -> bool {
        // An input method is composing: every key belongs to it.
        if self.hasMarkedText() {
            return false;
        }
        let Some(key) = keys::key(event) else {
            return false;
        };
        let held = keys::modifiers(event);
        if held.meta && !held.control && !held.alt && !held.shift {
            let selected = self.selectedRange().length > 0;
            let edit: Option<unsafe fn(&Self, Option<&AnyObject>)> = match key {
                Key::KeyA => Some(|text, sender| unsafe { text.selectAll(sender) }),
                Key::KeyV => Some(|text, sender| unsafe { text.pasteAsPlainText(sender) }),
                Key::KeyX if selected => Some(|text, sender| unsafe { text.cut(sender) }),
                Key::KeyC if selected => Some(|text, sender| unsafe { text.copy(sender) }),
                _ => None,
            };
            if let Some(edit) = edit {
                unsafe { edit(self, None) };
                return true;
            }
        }
        let line_edit = matches!(key, Key::ArrowLeft | Key::ArrowRight | Key::Backspace);
        if held.meta && !held.control && !held.alt && line_edit {
            return false;
        }
        let single = !self.ivars().multiline;
        let taken = held.meta
            || held.control
            || match key {
                Key::Escape => true,
                Key::Enter | Key::NumpadEnter => single || !held.shift,
                Key::Tab | Key::ArrowUp | Key::ArrowDown => single,
                _ => false,
            };
        if taken && let Some(owner) = self.ivars().owner.load() {
            owner.key_down(event);
        }
        taken
    }
}

/// As long as the system has it shown and hidden. `None`: it does not blink there.
fn blink() -> Option<Retained<CAKeyframeAnimation>> {
    let defaults = NSUserDefaults::standardUserDefaults();
    let period = |name: &NSString| {
        let set = defaults.objectForKey(name).is_some();
        let seconds = defaults.doubleForKey(name) / 1000.0;
        if set { seconds } else { 0.5 }
    };
    let on = period(ns_string!("NSTextInsertionPointBlinkPeriodOn"));
    let off = period(ns_string!("NSTextInsertionPointBlinkPeriodOff"));
    // Turned off by a time to hide of nothing, or a time to show of hours.
    if off <= 0.0 || on <= 0.0 || on > 10.0 {
        return None;
    }
    let blink = CAKeyframeAnimation::animationWithKeyPath(Some(ns_string!("opacity")));
    let numbers = |numbers: &[f64]| {
        let numbers: Vec<_> = numbers.iter().map(|n| NSNumber::new_f64(*n)).collect();
        NSArray::from_retained_slice(&numbers)
    };
    let values = numbers(&[1.0, 0.0]);
    unsafe {
        blink.setValues(Some(values.cast_unchecked::<AnyObject>()));
        blink.setCalculationMode(kCAAnimationDiscrete);
    }
    blink.setKeyTimes(Some(&numbers(&[0.0, on / (on + off), 1.0])));
    blink.setDuration(on + off);
    blink.setRepeatCount(f32::INFINITY);
    Some(blink)
}

/// The native editor of a `TextField`, laid out in physical pixels: the font looks as the same one
/// painted on the canvas, whose glyph spacing depends on the size.
pub struct Field {
    scroll: Retained<NSScrollView>,
    text: Retained<TextView>,
    multiline: bool,
}

impl Field {
    pub fn open(mtm: MainThreadMarker, owner: &SurfaceView, field: &TextField) -> Self {
        let ivars = Ivars {
            owner: Weak::new(owner),
            multiline: field.multiline,
            caret: CALayer::new(),
        };
        ivars.caret.addSublayer(&CALayer::new());
        ivars.caret.setZPosition(1.0);
        if let Some(layer) = owner.layer() {
            layer.addSublayer(&ivars.caret);
        }
        let text = TextView::alloc(mtm).set_ivars(ivars);
        let text: Retained<TextView> =
            unsafe { msg_send![super(text), initWithFrame: NSRect::ZERO] };
        // Asked for it, the view draws by TextKit 1: the layers of TextKit 2 paint on the GPU, as
        // in `make_backing_layer`.
        let _ = unsafe { text.layoutManager() };
        text.setDelegate(Some(ProtocolObject::from_ref(&*text)));
        text.setRichText(false);
        text.setImportsGraphics(false);
        text.setDrawsBackground(false);
        text.setAutomaticQuoteSubstitutionEnabled(false);
        text.setAutomaticDashSubstitutionEnabled(false);
        text.setAutomaticTextReplacementEnabled(false);
        text.setAutomaticSpellingCorrectionEnabled(false);
        text.setContinuousSpellCheckingEnabled(false);
        text.setTextContainerInset(NSSize::ZERO);
        text.setHorizontallyResizable(true);
        text.setVerticallyResizable(true);
        text.setMaxSize(NSSize::new(UNLIMITED, UNLIMITED));
        if let Some(container) = unsafe { text.textContainer() } {
            container.setLineFragmentPadding(0.0);
            container.setWidthTracksTextView(false);
            container.setSize(NSSize::new(UNLIMITED, UNLIMITED));
        }

        let scroll = NSScrollView::new(mtm);
        scroll.setAutomaticallyAdjustsContentInsets(false);
        scroll.setDrawsBackground(false);
        scroll.setMinMagnification(0.1);
        scroll.setDocumentView(Some(&text));
        owner.addSubview(&scroll);

        let opened = Self {
            scroll,
            text,
            multiline: field.multiline,
        };
        opened.text.setString(&NSString::from_str(&field.text));
        opened.restyle(owner.scale(), field);
        if !field.multiline {
            unsafe { opened.text.selectAll(None) };
        }
        if let Some(window) = owner.window() {
            window.makeFirstResponder(Some(&opened.text));
        }
        opened
    }

    /// `false`: this editor cannot become `field`.
    pub fn restyle(&self, scale: f64, field: &TextField) -> bool {
        if self.multiline != field.multiline {
            return false;
        }
        let Font { size, bold } = field.font;
        let weight = unsafe {
            if bold {
                NSFontWeightSemibold
            } else {
                NSFontWeightRegular
            }
        };
        let font = NSFont::systemFontOfSize_weight(size, weight);
        let unit = |channel: u8| f64::from(channel) / 255.0;
        let color = field.color;
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(
            unit(color.r),
            unit(color.g),
            unit(color.b),
            unit(color.a),
        );
        let line = CoreText.measure("", field.font).height;
        let paragraph = NSMutableParagraphStyle::new();
        paragraph.setMinimumLineHeight(line);
        paragraph.setMaximumLineHeight(line);

        self.scroll.setFrame(super::to_points(field.rect, scale));
        self.scroll.setMagnification(1.0 / scale);
        self.text
            .setMinSize(NSSize::new(field.rect.width, field.rect.height));
        // Restyling would break the composition of an input method or a dead key.
        if !self.text.hasMarkedText() {
            self.text.setDefaultParagraphStyle(Some(&paragraph));
            self.text.setFont(Some(&font));
            self.text.setTextColor(Some(&color));
            self.text
                .setInsertionPointColor(Some(&NSColor::clearColor()));
        }
        self.text.sizeToFit();
        self.text.paint_caret(field.color);
        self.text.place_caret();
        true
    }

    pub fn contains(&self, at: objc2_foundation::NSPoint) -> bool {
        let frame = self.scroll.frame();
        at.x >= frame.min().x
            && at.x < frame.max().x
            && at.y >= frame.min().y
            && at.y < frame.max().y
    }

    pub fn close(self) {
        // The delegate must not report changes of a field that is gone.
        self.text.setDelegate(None);
        self.text.ivars().caret.removeFromSuperlayer();
        self.scroll.removeFromSuperview();
        // This may run inside a key event of the text view: it has to outlive the event.
        let _ = Retained::autorelease_ptr(self.scroll);
        let _ = Retained::autorelease_ptr(self.text);
    }
}

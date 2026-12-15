//! Conversion from UIKit events to GPUI input events.

use std::time::Duration;

use gpui::{
    BackGestureEvent, BackGesturePhase, Capslock, Instant, KeyDownEvent, KeyUpEvent, Keystroke,
    Modifiers, ModifiersChangedEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent,
    ScrollSource, TouchId, TouchPhase, px,
};
use objc2_core_foundation::CGPoint;
use objc2_foundation::NSProcessInfo;
use objc2_ui_kit::{
    UIGestureRecognizerState, UIKey, UIKeyModifierFlags, UIKeyboardHIDUsage,
    UIPanGestureRecognizer, UIRectEdge, UIScreenEdgePanGestureRecognizer, UITouch, UITouchPhase,
    UIView,
};

/// A release faster than this, in points per second toward going back, commits
/// a back gesture regardless of how far it travelled.
const BACK_COMMIT_VELOCITY: f64 = 300.;

/// Converts a step of the screen-edge back gesture, whose `Started` phase was
/// already delivered when the recognizer asked to begin.
///
/// Like `UINavigationController`, a release commits when the gesture is past
/// halfway without flicking back, or when it flicks forward quickly. Returns
/// `None` for states that carry no step.
pub(super) fn back_event(
    recognizer: &UIScreenEdgePanGestureRecognizer,
    view: &UIView,
    start_position: Point<Pixels>,
) -> Option<BackGestureEvent> {
    // Gestures from the right edge move content leftward toward going back.
    let direction = if recognizer.edges() == UIRectEdge::Right {
        -1.
    } else {
        1.
    };
    let width = view.bounds().size.width.max(1.);
    let travel = recognizer.translationInView(Some(view)).x * direction;
    let progress = (travel / width).clamp(0., 1.);
    let phase = match recognizer.state() {
        UIGestureRecognizerState::Began | UIGestureRecognizerState::Changed => {
            BackGesturePhase::Progressed
        }
        UIGestureRecognizerState::Ended => {
            let velocity = recognizer.velocityInView(Some(view)).x * direction;
            if velocity > BACK_COMMIT_VELOCITY
                || (progress > 0.5 && velocity > -BACK_COMMIT_VELOCITY)
            {
                BackGesturePhase::Committed
            } else {
                BackGesturePhase::Cancelled
            }
        }
        UIGestureRecognizerState::Cancelled | UIGestureRecognizerState::Failed => {
            BackGesturePhase::Cancelled
        }
        _ => return None,
    };
    Some(BackGestureEvent {
        phase,
        start_position,
        progress: progress as f32,
    })
}

pub(super) fn touch_location_in_view(touch: &UITouch, view: &UIView) -> Point<Pixels> {
    let location = touch.locationInView(Some(view));
    Point::new(px(location.x as f32), px(location.y as f32))
}

pub(super) fn touch_phase(touch: &UITouch) -> TouchPhase {
    match touch.phase() {
        UITouchPhase::Began => TouchPhase::Started,
        UITouchPhase::Moved | UITouchPhase::Stationary => TouchPhase::Moved,
        UITouchPhase::Ended => TouchPhase::Ended,
        _ => TouchPhase::Cancelled,
    }
}

pub(super) fn touch_id(touch: &UITouch) -> TouchId {
    TouchId(touch as *const UITouch as usize as u64)
}

/// Converts one step of a trackpad or mouse-wheel scroll gesture.
///
/// The recognizer's translation is reset after each step, so every event carries
/// only the movement since the previous one. UIKit reports the translation in
/// the direction the content should move, which matches GPUI's pixel deltas.
/// Returns `None` for states that carry no scroll.
pub(super) fn scroll_event(
    recognizer: &UIPanGestureRecognizer,
    view: &UIView,
) -> Option<ScrollEvent> {
    let touch_phase = match recognizer.state() {
        UIGestureRecognizerState::Began => TouchPhase::Started,
        UIGestureRecognizerState::Changed => TouchPhase::Moved,
        UIGestureRecognizerState::Ended => TouchPhase::Ended,
        UIGestureRecognizerState::Cancelled | UIGestureRecognizerState::Failed => {
            TouchPhase::Cancelled
        }
        _ => return None,
    };
    let translation = recognizer.translationInView(Some(view));
    recognizer.setTranslation_inView(CGPoint::ZERO, Some(view));
    let location = recognizer.locationInView(Some(view));
    Some(ScrollEvent {
        position: Point::new(px(location.x as f32), px(location.y as f32)),
        delta: ScrollDelta::Pixels(Point::new(
            px(translation.x as f32),
            px(translation.y as f32),
        )),
        modifiers: modifiers(recognizer.modifierFlags()),
        touch_phase,
        source: ScrollSource::Pointer,
    })
}

fn modifiers(flags: UIKeyModifierFlags) -> Modifiers {
    Modifiers {
        control: flags.contains(UIKeyModifierFlags::Control),
        alt: flags.contains(UIKeyModifierFlags::Alternate),
        shift: flags.contains(UIKeyModifierFlags::Shift),
        platform: flags.contains(UIKeyModifierFlags::Command),
        function: false,
    }
}

/// When UIKit sampled `touch`, as an [`Instant`].
///
/// `UITouch.timestamp` counts from system boot, as
/// `NSProcessInfo.systemUptime` does, so their difference is the sample's
/// age, which is taken off [`Instant::now`].
pub(super) fn touch_sampled_at(touch: &UITouch) -> Option<Instant> {
    let age = NSProcessInfo::processInfo().systemUptime() - touch.timestamp();
    let age = Duration::try_from_secs_f64(age.max(0.)).ok()?;
    Instant::now().checked_sub(age)
}

pub(super) fn touch_force(touch: &UITouch) -> Option<f32> {
    let maximum_force = touch.maximumPossibleForce();
    if maximum_force <= 0.0 {
        return None;
    }
    Some((touch.force() / maximum_force).clamp(0.0, 1.0) as f32)
}

/// Whether a key of a hardware keyboard went down or up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyPhase {
    /// The key went down.
    Down,
    /// The key went up, or UIKit cancelled its press.
    Up,
}

/// Converts the press of a hardware keyboard key into a GPUI event: a modifier key changes
/// the modifiers, and any other key goes down or up.
pub(super) fn key_input(key: &UIKey, phase: KeyPhase) -> Option<PlatformInput> {
    key_input_from_parts(
        key.keyCode(),
        &key.characters().to_string(),
        &key.charactersIgnoringModifiers().to_string(),
        key.modifierFlags(),
        phase,
    )
}

/// [`key_input`] for the parts of a `UIKey`: its HID usage, the characters it types, those it
/// types without modifiers, and the modifier flags held with it.
fn key_input_from_parts(
    key_code: UIKeyboardHIDUsage,
    characters: &str,
    characters_ignoring_modifiers: &str,
    flags: UIKeyModifierFlags,
    phase: KeyPhase,
) -> Option<PlatformInput> {
    let mut modifiers = modifiers(flags);
    let mut capslock = flags.contains(UIKeyModifierFlags::AlphaShift);
    let down = phase == KeyPhase::Down;
    let modifier = match key_code {
        UIKeyboardHIDUsage::KeyboardLeftShift | UIKeyboardHIDUsage::KeyboardRightShift => {
            Some(&mut modifiers.shift)
        }
        UIKeyboardHIDUsage::KeyboardLeftControl | UIKeyboardHIDUsage::KeyboardRightControl => {
            Some(&mut modifiers.control)
        }
        UIKeyboardHIDUsage::KeyboardLeftAlt | UIKeyboardHIDUsage::KeyboardRightAlt => {
            Some(&mut modifiers.alt)
        }
        UIKeyboardHIDUsage::KeyboardLeftGUI | UIKeyboardHIDUsage::KeyboardRightGUI => {
            Some(&mut modifiers.platform)
        }
        UIKeyboardHIDUsage::KeyboardCapsLock => Some(&mut capslock),
        _ => None,
    };
    // The flags of a modifier key's own press may or may not include it, so its phase decides.
    if let Some(modifier) = modifier {
        *modifier = down;
        return Some(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
            modifiers,
            capslock: Capslock { on: capslock },
        }));
    }

    let (key, key_char) = match named_key(key_code) {
        Some((key, key_char)) => (key.to_string(), key_char.map(str::to_string)),
        None => {
            if characters_ignoring_modifiers.is_empty() {
                return None;
            }
            let key = if characters_ignoring_modifiers
                .chars()
                .all(|character| character.is_alphabetic())
            {
                // Shift stays a modifier of letters, as in `cmd-shift-p`.
                characters_ignoring_modifiers.to_lowercase()
            } else if modifiers.shift
                && !modifiers.control
                && !modifiers.alt
                && !modifiers.platform
                && !characters.is_empty()
            {
                // Other keys name the character that Shift types, as in `?`.
                modifiers.shift = false;
                characters.to_string()
            } else {
                characters_ignoring_modifiers.to_string()
            };
            let key_char = (!modifiers.control
                && !modifiers.platform
                && !characters.is_empty()
                && !characters.chars().any(char::is_control))
            .then(|| characters.to_string());
            (key, key_char)
        }
    };
    let keystroke = Keystroke {
        modifiers,
        key,
        key_char,
    };
    Some(match phase {
        KeyPhase::Down => PlatformInput::KeyDown(KeyDownEvent {
            keystroke,
            is_held: false,
            prefer_character_input: false,
        }),
        KeyPhase::Up => PlatformInput::KeyUp(KeyUpEvent { keystroke }),
    })
}

/// The GPUI name of a key that types no character or a whitespace, and what it types.
fn named_key(key_code: UIKeyboardHIDUsage) -> Option<(&'static str, Option<&'static str>)> {
    let key = match key_code {
        UIKeyboardHIDUsage::KeyboardReturnOrEnter | UIKeyboardHIDUsage::KeypadEnter => {
            return Some(("enter", Some("\n")));
        }
        UIKeyboardHIDUsage::KeyboardTab => return Some(("tab", Some("\t"))),
        UIKeyboardHIDUsage::KeyboardSpacebar => return Some(("space", Some(" "))),
        UIKeyboardHIDUsage::KeyboardEscape => "escape",
        UIKeyboardHIDUsage::KeyboardDeleteOrBackspace => "backspace",
        UIKeyboardHIDUsage::KeyboardDeleteForward => "delete",
        UIKeyboardHIDUsage::KeyboardInsert => "insert",
        UIKeyboardHIDUsage::KeyboardHome => "home",
        UIKeyboardHIDUsage::KeyboardEnd => "end",
        UIKeyboardHIDUsage::KeyboardPageUp => "pageup",
        UIKeyboardHIDUsage::KeyboardPageDown => "pagedown",
        UIKeyboardHIDUsage::KeyboardUpArrow => "up",
        UIKeyboardHIDUsage::KeyboardDownArrow => "down",
        UIKeyboardHIDUsage::KeyboardLeftArrow => "left",
        UIKeyboardHIDUsage::KeyboardRightArrow => "right",
        UIKeyboardHIDUsage::KeyboardF1 => "f1",
        UIKeyboardHIDUsage::KeyboardF2 => "f2",
        UIKeyboardHIDUsage::KeyboardF3 => "f3",
        UIKeyboardHIDUsage::KeyboardF4 => "f4",
        UIKeyboardHIDUsage::KeyboardF5 => "f5",
        UIKeyboardHIDUsage::KeyboardF6 => "f6",
        UIKeyboardHIDUsage::KeyboardF7 => "f7",
        UIKeyboardHIDUsage::KeyboardF8 => "f8",
        UIKeyboardHIDUsage::KeyboardF9 => "f9",
        UIKeyboardHIDUsage::KeyboardF10 => "f10",
        UIKeyboardHIDUsage::KeyboardF11 => "f11",
        UIKeyboardHIDUsage::KeyboardF12 => "f12",
        UIKeyboardHIDUsage::KeyboardF13 => "f13",
        UIKeyboardHIDUsage::KeyboardF14 => "f14",
        UIKeyboardHIDUsage::KeyboardF15 => "f15",
        UIKeyboardHIDUsage::KeyboardF16 => "f16",
        UIKeyboardHIDUsage::KeyboardF17 => "f17",
        UIKeyboardHIDUsage::KeyboardF18 => "f18",
        UIKeyboardHIDUsage::KeyboardF19 => "f19",
        UIKeyboardHIDUsage::KeyboardF20 => "f20",
        UIKeyboardHIDUsage::KeyboardF21 => "f21",
        UIKeyboardHIDUsage::KeyboardF22 => "f22",
        UIKeyboardHIDUsage::KeyboardF23 => "f23",
        UIKeyboardHIDUsage::KeyboardF24 => "f24",
        _ => return None,
    };
    Some((key, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::OperatingSystem;

    fn keystroke(
        key_code: UIKeyboardHIDUsage,
        characters: &str,
        characters_ignoring_modifiers: &str,
        flags: UIKeyModifierFlags,
    ) -> Keystroke {
        match key_input_from_parts(
            key_code,
            characters,
            characters_ignoring_modifiers,
            flags,
            KeyPhase::Down,
        ) {
            Some(PlatformInput::KeyDown(event)) => event.keystroke,
            _ => panic!("expected a key down"),
        }
    }

    #[test]
    fn keys_become_keystrokes() {
        let command_shift = UIKeyModifierFlags::Command | UIKeyModifierFlags::Shift;
        assert_eq!(
            keystroke(UIKeyboardHIDUsage::KeyboardP, "P", "p", command_shift)
                .unparse(OperatingSystem::Ios),
            "cmd-shift-p"
        );
        assert_eq!(
            keystroke(UIKeyboardHIDUsage::KeyboardP, "P", "P", command_shift)
                .unparse(OperatingSystem::Ios),
            "cmd-shift-p"
        );
        let typed = keystroke(
            UIKeyboardHIDUsage::KeyboardA,
            "a",
            "a",
            UIKeyModifierFlags::empty(),
        );
        assert_eq!(
            (typed.key.as_str(), typed.key_char.as_deref()),
            ("a", Some("a"))
        );
        let question_mark = keystroke(
            UIKeyboardHIDUsage::KeyboardSlash,
            "?",
            "/",
            UIKeyModifierFlags::Shift,
        );
        assert_eq!(question_mark.unparse(OperatingSystem::Ios), "?");
        let escape = keystroke(
            UIKeyboardHIDUsage::KeyboardEscape,
            "UIKeyInputEscape",
            "UIKeyInputEscape",
            UIKeyModifierFlags::empty(),
        );
        assert_eq!((escape.key.as_str(), escape.key_char), ("escape", None));
        assert_eq!(
            keystroke(
                UIKeyboardHIDUsage::KeyboardUpArrow,
                "UIKeyInputUpArrow",
                "UIKeyInputUpArrow",
                UIKeyModifierFlags::Command,
            )
            .unparse(OperatingSystem::Ios),
            "cmd-up"
        );
    }

    #[test]
    fn modifier_keys_change_the_modifiers() {
        let pressed = key_input_from_parts(
            UIKeyboardHIDUsage::KeyboardLeftGUI,
            "",
            "",
            UIKeyModifierFlags::empty(),
            KeyPhase::Down,
        );
        let Some(PlatformInput::ModifiersChanged(event)) = pressed else {
            panic!("expected a modifiers change");
        };
        assert!(event.modifiers.platform);
        let released = key_input_from_parts(
            UIKeyboardHIDUsage::KeyboardLeftGUI,
            "",
            "",
            UIKeyModifierFlags::Command,
            KeyPhase::Up,
        );
        let Some(PlatformInput::ModifiersChanged(event)) = released else {
            panic!("expected a modifiers change");
        };
        assert!(!event.modifiers.platform);
    }
}

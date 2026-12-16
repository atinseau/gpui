//! When the text input view of a window becomes the first responder, which shows the software
//! keyboard unless a hardware keyboard is attached. This module uses no UIKit, so that its tests
//! run on any platform.

/// Decides whether the text input view asks to become the first responder while a text input
/// has the focus.
///
/// Focusing a text input does not show the software keyboard. The app shows it with
/// `PlatformWindow::show_soft_keyboard`, from a gesture that starts editing, as the
/// documentation of `EntityInputHandler` asks. While a hardware keyboard is attached, iOS shows
/// no software keyboard, so the view becomes the first responder as soon as a text input has the
/// focus, and the keys typed on that keyboard reach it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TextInputResponder {
    keyboard_requested: bool,
    hardware_keyboard: bool,
    released: bool,
}

impl TextInputResponder {
    /// The app asks for the software keyboard.
    pub(crate) fn request_keyboard(&mut self) {
        self.keyboard_requested = true;
        self.released = false;
    }

    /// The app dismisses the software keyboard. The keys of an attached hardware keyboard still
    /// reach the focused text input.
    pub(crate) fn dismiss_keyboard(&mut self) {
        self.keyboard_requested = false;
    }

    /// A text input takes the focus. A software keyboard that the app asked for stays, as UIKit
    /// keeps it when the first responder moves from one text input to another.
    pub(crate) fn focus_gained(&mut self) {
        self.released = false;
    }

    /// No text input has the focus anymore.
    pub(crate) fn focus_lost(&mut self) {
        self.keyboard_requested = false;
        self.released = false;
    }

    /// UIKit ended editing, or gave the first responder to another view, while the text input
    /// kept the focus. The view does not take it back until a text input takes the focus or the
    /// app asks for the keyboard again.
    pub(crate) fn resigned(&mut self) {
        self.keyboard_requested = false;
        self.released = true;
    }

    /// Records whether a hardware keyboard is attached, and returns whether that changed.
    pub(crate) fn set_hardware_keyboard(&mut self, attached: bool) -> bool {
        let changed = self.hardware_keyboard != attached;
        self.hardware_keyboard = attached;
        changed
    }

    /// Whether the view asks to become the first responder, provided that the focused text input
    /// accepts text.
    pub(crate) fn wants_first_responder(&self) -> bool {
        self.keyboard_requested || (self.hardware_keyboard && !self.released)
    }

    #[cfg(test)]
    pub(crate) fn keyboard_requested(&self) -> bool {
        self.keyboard_requested
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_alone_does_not_show_the_software_keyboard() {
        let mut responder = TextInputResponder::default();
        responder.focus_gained();
        assert!(!responder.wants_first_responder());

        responder.request_keyboard();
        assert!(responder.wants_first_responder());

        // The keyboard stays when the focus moves to another text input.
        responder.focus_gained();
        assert!(responder.wants_first_responder());

        responder.dismiss_keyboard();
        assert!(!responder.wants_first_responder());
    }

    #[test]
    fn losing_the_focus_ends_the_request() {
        let mut responder = TextInputResponder::default();
        responder.request_keyboard();
        responder.focus_lost();
        responder.focus_gained();
        assert!(!responder.wants_first_responder());
    }

    #[test]
    fn a_hardware_keyboard_types_into_the_focused_text_input() {
        let mut responder = TextInputResponder::default();
        assert!(responder.set_hardware_keyboard(true));
        assert!(!responder.set_hardware_keyboard(true));
        responder.focus_gained();
        assert!(responder.wants_first_responder());

        // Dismissing the software keyboard leaves the keys of the hardware keyboard.
        responder.request_keyboard();
        responder.dismiss_keyboard();
        assert!(responder.wants_first_responder());

        assert!(responder.set_hardware_keyboard(false));
        assert!(!responder.wants_first_responder());
    }

    #[test]
    fn a_native_resignation_holds_until_the_focus_or_a_request() {
        let mut responder = TextInputResponder::default();
        responder.set_hardware_keyboard(true);
        responder.request_keyboard();
        responder.resigned();
        assert!(!responder.wants_first_responder());
        assert!(!responder.keyboard_requested());

        responder.focus_gained();
        assert!(responder.wants_first_responder());

        responder.resigned();
        responder.request_keyboard();
        assert!(responder.wants_first_responder());

        responder.resigned();
        responder.focus_lost();
        responder.focus_gained();
        assert!(responder.wants_first_responder());
    }
}

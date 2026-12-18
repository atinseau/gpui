#[cfg(target_os = "ios")]
#[path = "../src/ios/text_input.rs"]
mod text_input;

#[cfg(target_os = "ios")]
#[path = "../src/backward_deletion.rs"]
#[allow(
    unused_imports,
    reason = "without libtest, the unit tests of the module leave only their imports"
)]
mod backward_deletion;

#[cfg(target_os = "ios")]
#[path = "../src/accessory_keys.rs"]
#[allow(
    unused_imports,
    reason = "without libtest, the unit tests of the module leave only their imports"
)]
mod accessory_keys;

#[cfg(target_os = "ios")]
#[path = "../src/text_input_responder.rs"]
#[allow(
    unused_imports,
    reason = "without libtest, the unit tests of the module leave only their imports"
)]
mod text_input_responder;

#[cfg(target_os = "ios")]
mod events {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum KeyPhase {
        Down,
        Up,
    }
}

// Native protocol construction does not need a GPUI window, renderer, or a
// second text model. This fixture deliberately has no registered input handler.
#[cfg(target_os = "ios")]
mod window {
    use gpui::PlatformInputHandler;
    use objc2::{Message as _, rc::Retained};
    use objc2_foundation::NSSet;
    use objc2_ui_kit::UIPress;
    use std::{
        cell::{Cell, RefCell},
        rc::Weak,
    };

    thread_local! {
        static HANDLER_QUERIES: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn handler_queries() -> usize {
        HANDLER_QUERIES.with(Cell::get)
    }

    pub(crate) struct IosWindowState;

    impl IosWindowState {
        pub(crate) fn with_input_handler<R>(
            &self,
            _callback: impl FnOnce(&mut PlatformInputHandler) -> R,
        ) -> Option<R> {
            None
        }

        // The fixture handles no key, so every press goes on to UIKit.
        pub(crate) fn handle_presses(
            &self,
            presses: &NSSet<UIPress>,
            _phase: crate::events::KeyPhase,
        ) -> Retained<NSSet<UIPress>> {
            presses.retain()
        }

        pub(crate) fn receive_key_presses(&self) {}

        pub(crate) fn press_key(&self, _keystroke: gpui::Keystroke) {}
    }

    #[derive(Default)]
    pub(crate) struct WindowReference(pub(crate) RefCell<Weak<IosWindowState>>);

    impl WindowReference {
        pub(crate) fn with_window<R>(
            &self,
            callback: impl FnOnce(&IosWindowState) -> R,
        ) -> Option<R> {
            HANDLER_QUERIES.with(|queries| queries.set(queries.get() + 1));
            self.0.borrow().upgrade().map(|window| callback(&window))
        }
    }
}

fn main() {
    #[cfg(target_os = "ios")]
    {
        let main_thread = objc2::MainThreadMarker::new().expect("native test runs on main thread");
        text_input::tests::native_protocol_smoke_test(main_thread);
        text_input::tests::stale_objects_do_not_route_to_handler(
            main_thread,
            window::handler_queries,
        );
        println!("UIKit text input native protocol smoke test passed");
    }
}

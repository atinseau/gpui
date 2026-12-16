//! Checks of iOS windows, which need UIKit and therefore the main thread, so this test has no
//! libtest harness. The iOS simulator runs it with `xcrun simctl spawn`.

#[cfg(target_os = "ios")]
mod window_stack {
    use gpui::{
        AnyWindowHandle, Bounds, Context, Empty, IntoElement, Platform as _, PlatformWindow,
        Render, Window, WindowBounds, WindowHandle, WindowId, WindowKind, WindowParams,
    };
    use gpui_platform_ios::IosPlatform;

    struct Root;

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Empty
        }
    }

    fn handle(id: u64) -> AnyWindowHandle {
        WindowHandle::<Root>::new(WindowId::from(id)).into()
    }

    fn open(platform: &IosPlatform, id: u64) -> Box<dyn PlatformWindow> {
        let params = WindowParams {
            window_bounds: WindowBounds::Windowed(Bounds::default()),
            titlebar: None,
            kind: WindowKind::Normal,
            is_movable: false,
            app_owns_titlebar_drag: false,
            is_resizable: false,
            is_minimizable: false,
            focus: true,
            show: true,
            icon: None,
            display_id: None,
            app_id: None,
            window_min_size: None,
        };
        platform
            .open_window(handle(id), params)
            .expect("UIKit opens the window")
    }

    pub(super) fn follows_the_windows_brought_to_the_front() {
        let platform = IosPlatform::new();
        let first = open(&platform, 1);
        let second = open(&platform, 2);
        let third = open(&platform, 3);
        // A new window shows in front of the others.
        assert_eq!(
            platform.window_stack(),
            Some(vec![handle(3), handle(2), handle(1)])
        );
        assert!(third.is_active());

        first.activate();
        assert_eq!(
            platform.window_stack(),
            Some(vec![handle(1), handle(3), handle(2)])
        );
        assert!(first.is_active());

        // The window in front of the others takes keyboard input in place of a closed one.
        drop(first);
        assert_eq!(platform.window_stack(), Some(vec![handle(3), handle(2)]));
        assert!(third.is_active());

        drop(third);
        drop(second);
        assert_eq!(platform.window_stack(), Some(Vec::new()));
    }
}

fn main() {
    #[cfg(target_os = "ios")]
    {
        window_stack::follows_the_windows_brought_to_the_front();
        println!("UIKit window stack test passed");
    }
}

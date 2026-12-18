gpui_platform_ios: `active_window` returns the key window instead of `None`, so `App::is_action_available`, menu validation and menu actions use the window that has the focus.

//! The application menus of an iOS app.
//!
//! iOS has no menu bar on iPhone. The menus that an app sets show in a menu behind a "more"
//! item of the navigation bar of each window, which the vertical bar holds on the side of an
//! iPhone Duo. The menu is built each time it opens, so that the availability of each action
//! is current, as it is when a macOS menu opens.

use super::platform::IosPlatformState;
use gpui::{Action, OwnedMenu, OwnedMenuItem};
use objc2::{MainThreadMarker, rc::Retained};
use objc2_foundation::{NSArray, NSString};
use objc2_ui_kit::{
    UIAction, UIDeferredMenuElement, UIMenu, UIMenuElement, UIMenuElementAttributes,
    UIMenuElementState, UIMenuOptions,
};
use std::{
    ptr::NonNull,
    rc::{Rc, Weak},
};

/// Builds the menu that shows the application menus of `platform`.
pub(super) fn build(
    platform: &Rc<IosPlatformState>,
    main_thread: MainThreadMarker,
) -> Retained<UIMenu> {
    let weak_platform = Rc::downgrade(platform);
    let provider = block2::RcBlock::new(
        move |completion: NonNull<block2::DynBlock<dyn Fn(NonNull<NSArray<UIMenuElement>>)>>| {
            let elements = match weak_platform.upgrade() {
                Some(platform) => menu_elements(&platform, main_thread),
                None => NSArray::new(),
            };
            // SAFETY: UIKit passes a live completion block, which takes the menu elements.
            unsafe { completion.as_ref().call((NonNull::from(&*elements),)) };
        },
    );
    // SAFETY: The provider is a live block, which UIKit copies.
    let deferred =
        unsafe { UIDeferredMenuElement::elementWithUncachedProvider(&provider, main_thread) };
    UIMenu::menuWithTitle_children(
        &NSString::new(),
        &NSArray::from_retained_slice(&[Retained::into_super(deferred)]),
        main_thread,
    )
}

fn menu_elements(
    platform: &Rc<IosPlatformState>,
    main_thread: MainThreadMarker,
) -> Retained<NSArray<UIMenuElement>> {
    platform.will_open_menu.with(|callback| callback());
    let menus = platform.menus.borrow().clone().unwrap_or_default();
    let elements: Vec<_> = menus
        .iter()
        .filter(|menu| !menu.disabled)
        .map(|menu| Retained::into_super(submenu(platform, menu, main_thread)))
        .collect();
    NSArray::from_retained_slice(&elements)
}

fn submenu(
    platform: &Rc<IosPlatformState>,
    menu: &OwnedMenu,
    main_thread: MainThreadMarker,
) -> Retained<UIMenu> {
    // UIKit has no separator item. It separates the inline menus that a menu contains.
    let mut groups: Vec<Vec<Retained<UIMenuElement>>> = vec![Vec::new()];
    for item in &menu.items {
        match item {
            OwnedMenuItem::Separator => groups.push(Vec::new()),
            OwnedMenuItem::Submenu(menu) if !menu.disabled => {
                let submenu = submenu(platform, menu, main_thread);
                if let Some(group) = groups.last_mut() {
                    group.push(Retained::into_super(submenu));
                }
            }
            OwnedMenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => {
                let action = menu_action(
                    platform,
                    name,
                    action.as_ref(),
                    *checked,
                    *disabled,
                    main_thread,
                );
                if let Some(group) = groups.last_mut() {
                    group.push(Retained::into_super(action));
                }
            }
            OwnedMenuItem::Submenu(_) | OwnedMenuItem::SystemMenu(_) => {}
        }
    }
    let children: Vec<Retained<UIMenuElement>> = groups
        .into_iter()
        .filter(|group| !group.is_empty())
        .map(|group| {
            Retained::into_super(UIMenu::menuWithTitle_image_identifier_options_children(
                &NSString::new(),
                None,
                None,
                UIMenuOptions::DisplayInline,
                &NSArray::from_retained_slice(&group),
                main_thread,
            ))
        })
        .collect();
    UIMenu::menuWithTitle_children(
        &NSString::from_str(&menu.name),
        &NSArray::from_retained_slice(&children),
        main_thread,
    )
}

fn menu_action(
    platform: &Rc<IosPlatformState>,
    name: &str,
    action: &dyn Action,
    checked: bool,
    disabled: bool,
    main_thread: MainThreadMarker,
) -> Retained<UIAction> {
    // UIKit asks for the menu outside GPUI's updates, as AppKit validates its menus.
    let enabled = !disabled
        && platform
            .validate_menu_command
            .with(|validate| validate(action))
            .unwrap_or(true);
    let weak_platform: Weak<IosPlatformState> = Rc::downgrade(platform);
    let action = action.boxed_clone();
    let handler = block2::RcBlock::new(move |_: NonNull<UIAction>| {
        if let Some(platform) = weak_platform.upgrade() {
            platform.perform_menu_action(action.boxed_clone());
        }
    });
    // SAFETY: The handler is a live block, which UIKit copies.
    let ui_action = unsafe {
        UIAction::actionWithTitle_image_identifier_handler(
            &NSString::from_str(name),
            None,
            None,
            block2::RcBlock::as_ptr(&handler),
            main_thread,
        )
    };
    if !enabled {
        ui_action.setAttributes(UIMenuElementAttributes::Disabled);
    }
    if checked {
        ui_action.setState(UIMenuElementState::On);
    }
    ui_action
}

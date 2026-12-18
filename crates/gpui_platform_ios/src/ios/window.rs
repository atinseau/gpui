//! iOS Window implementation using UIWindow and UIViewController.
//!
//! iOS windows are fundamentally different from desktop windows:
//! - Always fullscreen (or split-screen on iPad)
//! - No title bar or window chrome
//! - Touch-based input
//! - Safe area insets for notch/home indicator
//!
//! The window is backed by a UIWindow containing a UIViewController
//! whose view hosts a CAMetalLayer.

use super::accessibility_elements::{AccessibilityElement, WindowAccessibility};
use super::events::*;
use super::native_views::NativeViews;
use super::text_input::TextInputView;
use super::{CallbackSlot, IosDisplay, platform::IosPlatformState};
use crate::key_repeat::KeyRepeat;
use crate::window_geometry::WindowGeometry;

use gpui::{
    AnyWindowHandle, BackGestureEvent, BackGesturePhase, Bounds, Capslock, Corners, DevicePixels,
    DispatchEventResult, DisplayId, Edges, GpuSpecs, KeyDownEvent, KeyUpEvent, Keystroke,
    Modifiers, Pixels, PlatformAtlas, PlatformDisplay, PlatformInput, PlatformInputHandler,
    PlatformWindow, Point, PromptButton, PromptLevel, RequestFrameOptions, Scene, Size,
    TextInputConfiguration, TextInputStateChange, TouchEvent, TouchId, TouchPhase,
    WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowInsets,
    WindowParams, WindowVisibility, px, size,
};
use gpui_platform_apple::main_thread_marker;
use gpui_renderer_metal::{Context as MetalContext, MetalRenderer};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ProtocolObject};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSNotification, NSNotificationCenter, NSObjectProtocol, NSOperationQueue, NSSet,
    NSString, NSValue,
};
use objc2_quartz_core::CAMetalLayer;
use objc2_ui_kit::UICoordinateSpace as _;
use objc2_ui_kit::UIPopoverPresentationControllerSourceItem as _;
use objc2_ui_kit::{
    NSValueUIGeometryExtensions, UIKeyboardFrameEndUserInfoKey, UIKeyboardHIDUsage,
    UIKeyboardWillChangeFrameNotification, UIKeyboardWillHideNotification, UIStatusBarStyle,
};
use objc2_ui_kit::{
    UIAccessibilityContrast, UIAction, UIBarButtonItem, UICornerConfiguration, UICornerRadius,
    UIEvent, UIFontMetrics, UIGestureRecognizer, UIGestureRecognizerDelegate, UIImage, UIMenu,
    UIMenuElement, UIMenuElementState, UIMenuOptions, UINavigationController,
    UIPanGestureRecognizer, UIPress, UIPressesEvent, UIRectCorner, UIRectEdge, UIScreen,
    UIScreenEdgePanGestureRecognizer, UIScrollTypeMask, UITouch, UITraitCollection,
    UITraitEnvironment, UIUserInterfaceLayoutDirection, UIUserInterfaceStyle, UIView,
    UIViewAutoresizing, UIViewController, UIWindow, UIWindowScene,
};
use parking_lot::Mutex;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, UiKitDisplayHandle, UiKitWindowHandle};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr::NonNull,
    rc::{Rc, Weak},
    sync::Arc,
};

const KEYBOARD_DISMISS_DISTANCE: Pixels = px(24.);

/// How long a key of a hardware keyboard stays down before it repeats. iOS does not give apps
/// the Key Repeat settings of the user, so this is their default.
const KEY_REPEAT_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// How often a held key repeats, once it does. This is the default of the Key Repeat settings
/// of iOS, as for [`KEY_REPEAT_DELAY`].
const KEY_REPEAT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

#[derive(Clone, Copy)]
struct KeyboardDismissTouch {
    id: TouchId,
    start_position: Point<Pixels>,
}

// The items of GameController that tell whether a hardware keyboard is attached. iOS coalesces
// all the attached keyboards into one, so it reports a connection when the first one attaches
// and a disconnection when the last one detaches.
#[link(name = "GameController", kind = "framework")]
unsafe extern "C" {
    static GCKeyboardDidConnectNotification: &'static NSString;
    static GCKeyboardDidDisconnectNotification: &'static NSString;
}

objc2::extern_class!(
    #[unsafe(super(objc2_foundation::NSObject))]
    struct GCKeyboard;
);

impl GCKeyboard {
    objc2::extern_methods!(
        /// The keyboard that stands for all the attached hardware keyboards, if any.
        #[unsafe(method(coalescedKeyboard))]
        fn coalesced_keyboard() -> Option<Retained<GCKeyboard>>;
    );
}

/// Global storage for the current status bar style.
/// 0 = default (dark content), 1 = light content.
/// Accessed from the main thread only.
static STATUS_BAR_STYLE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

#[derive(Default)]
pub(super) struct WindowReference(pub(super) RefCell<Weak<IosWindowState>>);

impl WindowReference {
    pub(super) fn with_window<R>(&self, callback: impl FnOnce(&IosWindowState) -> R) -> Option<R> {
        let window = self.0.borrow().upgrade()?;
        // Keep callback storage and native objects alive even if the callback
        // synchronously closes the platform window.
        Some(callback(&window))
    }
}

define_class!(
    #[unsafe(super = UIViewController)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUIViewController"]
    #[ivars = WindowReference]
    struct ViewController;

    impl ViewController {
        #[unsafe(method(preferredStatusBarStyle))]
        fn preferred_status_bar_style(&self) -> UIStatusBarStyle {
            let style = STATUS_BAR_STYLE.load(std::sync::atomic::Ordering::Relaxed);
            if style == 1 {
                UIStatusBarStyle::LightContent
            } else {
                UIStatusBarStyle::DarkContent
            }
        }

        #[unsafe(method(viewDidLayoutSubviews))]
        fn view_did_layout_subviews(&self) {
            unsafe {
                let _: () = msg_send![super(self), viewDidLayoutSubviews];
            }
            self.ivars().with_window(IosWindowState::handle_layout_change);
        }

        // The view controller takes the keys of a hardware keyboard while no text input does.
        #[unsafe(method(canBecomeFirstResponder))]
        fn can_become_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(viewDidAppear:))]
        fn view_did_appear(&self, animated: bool) {
            unsafe {
                let _: () = msg_send![super(self), viewDidAppear: animated];
            }
            self.ivars().with_window(IosWindowState::receive_key_presses);
        }

        #[unsafe(method(pressesBegan:withEvent:))]
        fn presses_began(&self, presses: &NSSet<UIPress>, event: Option<&UIPressesEvent>) {
            let presses = self.unhandled_presses(presses, KeyPhase::Down);
            unsafe {
                let _: () = msg_send![super(self), pressesBegan: &*presses, withEvent: event];
            }
        }

        #[unsafe(method(pressesEnded:withEvent:))]
        fn presses_ended(&self, presses: &NSSet<UIPress>, event: Option<&UIPressesEvent>) {
            let presses = self.unhandled_presses(presses, KeyPhase::Up);
            unsafe {
                let _: () = msg_send![super(self), pressesEnded: &*presses, withEvent: event];
            }
        }

        #[unsafe(method(pressesCancelled:withEvent:))]
        fn presses_cancelled(&self, presses: &NSSet<UIPress>, event: Option<&UIPressesEvent>) {
            let presses = self.unhandled_presses(presses, KeyPhase::Up);
            unsafe {
                let _: () = msg_send![super(self), pressesCancelled: &*presses, withEvent: event];
            }
        }
    }
);

impl ViewController {
    fn new(main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(WindowReference::default());
        unsafe { msg_send![super(this), init] }
    }

    /// Delivers presses to GPUI while the view controller is the first responder. Otherwise
    /// they come from the text input view, which already delivered them, on their way up the
    /// responder chain.
    fn unhandled_presses(
        &self,
        presses: &NSSet<UIPress>,
        phase: KeyPhase,
    ) -> Retained<NSSet<UIPress>> {
        if !self.isFirstResponder() {
            return presses.retain();
        }
        self.ivars()
            .with_window(|window| window.handle_presses(presses, phase))
            .unwrap_or_else(|| presses.retain())
    }
}

define_class!(
    /// Hosts a window's view controller, so that iOS shows the items of its navigation bar,
    /// such as in the vertical bar on the side of an iPhone Duo.
    #[unsafe(super = UINavigationController)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUINavigationController"]
    struct NavigationController;

    impl NavigationController {
        // A navigation controller takes the status bar style from its navigation bar.
        #[unsafe(method_id(childViewControllerForStatusBarStyle))]
        fn child_view_controller_for_status_bar_style(&self) -> Option<Retained<UIViewController>> {
            self.topViewController()
        }
    }
);

impl NavigationController {
    fn new(root: &ViewController, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(());
        unsafe { msg_send![super(this), initWithRootViewController: root] }
    }
}

/// Whether iOS shows bars vertically on a side of the window's scene, as on an iPhone Duo.
/// Elsewhere, a navigation bar would take a row at the top of the window.
fn has_vertical_bar(view: &UIView) -> bool {
    let trait_collection = view.traitCollection();
    // `verticalBarEdge` arrived in iOS 27.1.
    let responds: bool =
        unsafe { msg_send![&*trait_collection, respondsToSelector: sel!(verticalBarEdge)] };
    if !responds {
        return false;
    }
    let edge: isize = unsafe { msg_send![&*trait_collection, verticalBarEdge] };
    edge != 0
}

/// An item of a window's navigation bar, which iOS shows in the vertical bar of an iPhone
/// Duo. See [`set_leading_navigation_bar_item`] and [`set_trailing_navigation_bar_items`].
pub struct NavigationBarItem {
    /// The name of the SF Symbol that the item shows.
    pub system_image: String,
    /// What the item does, for VoiceOver, for the long press on an item without a menu, and
    /// as the title of its menu.
    pub title: String,
    pub enabled: bool,
    /// Whether the item shows as selected, such as the item of a panel that is open.
    pub selected: bool,
    /// Called when the user presses the item. UIKit calls it outside GPUI's event dispatch,
    /// so it must not update the app synchronously. Send the press to a task instead.
    pub on_press: Box<dyn Fn()>,
    /// The menu that a long press on the item shows, as a right click on the same control
    /// would on the desktop, in groups that UIKit separates. Empty for an item without a menu.
    pub menu: Vec<Vec<NavigationBarMenuItem>>,
}

/// An entry of the menu of a navigation bar item, see [`NavigationBarItem::menu`].
pub struct NavigationBarMenuItem {
    pub title: String,
    /// Whether the entry shows a checkmark, such as the entry of the current choice.
    pub checked: bool,
    /// Called when the user picks the entry. Like [`NavigationBarItem::on_press`], UIKit calls
    /// it outside GPUI's event dispatch.
    pub on_select: Box<dyn Fn()>,
}

/// Sets the item at the leading edge of the navigation bar of `window`, such as a back
/// button, or removes it for `None`. iOS only shows the navigation bar of windows that have
/// a vertical bar, see [`has_vertical_bar`].
///
/// Changing the bar can lay out the window again, which calls into GPUI, so UIKit applies the
/// change on the next turn of the main run loop. This can therefore be called while GPUI
/// updates the app, as from `render`.
pub fn set_leading_navigation_bar_item(
    window: &impl HasWindowHandle,
    item: Option<NavigationBarItem>,
) -> anyhow::Result<()> {
    update_window_on_next_turn(window, move |window, main_thread| {
        let item = item.map(|item| bar_button_item(item, main_thread));
        window
            .view_controller
            .navigationItem()
            .setLeftBarButtonItem(item.as_deref());
        window.notify_bar_items_changed();
    })
}

/// Sets the items at the trailing end of the navigation bar of `window`, in groups that each
/// share a background, in reading order, which is from top to bottom in a vertical bar. The
/// item that shows the application menus ends the first group. Like
/// [`set_leading_navigation_bar_item`], this applies on the next turn of the main run loop.
///
/// Items that keep their symbol and title at the same place are updated in place, so that
/// UIKit does not animate them as new items when only their state changes.
pub fn set_trailing_navigation_bar_items(
    window: &impl HasWindowHandle,
    groups: Vec<Vec<NavigationBarItem>>,
) -> anyhow::Result<()> {
    update_window_on_next_turn(window, move |window, main_thread| {
        let groups = {
            let previous = window.trailing_bar_items.borrow();
            groups
                .into_iter()
                .enumerate()
                .map(|(group_index, group)| {
                    group
                        .into_iter()
                        .enumerate()
                        .map(|(index, item)| {
                            let reusable = previous
                                .get(group_index)
                                .and_then(|group| group.get(index))
                                .filter(|previous| previous.shows_the_same_as(&item));
                            match reusable {
                                Some(previous) => {
                                    update_bar_button_item(&previous.native, item, main_thread);
                                    previous.clone()
                                }
                                None => BarItem::new(item, main_thread),
                            }
                        })
                        .collect()
                })
                .collect()
        };
        *window.trailing_bar_items.borrow_mut() = groups;
        window.update_trailing_bar_items(main_thread);
    })
}

/// Calls `update` with the state of `window` on the next turn of the main run loop, unless
/// the window has closed by then.
fn update_window_on_next_turn(
    window: &impl HasWindowHandle,
    update: impl FnOnce(&IosWindowState, MainThreadMarker) + 'static,
) -> anyhow::Result<()> {
    let window_handle = window
        .window_handle()
        .map_err(|error| anyhow::anyhow!("no window handle: {error}"))?;
    let raw_window_handle::RawWindowHandle::UiKit(handle) = window_handle.as_raw() else {
        anyhow::bail!("not a UIKit window");
    };
    let view = handle.ui_view.as_ptr().cast_const();
    on_next_main_run_loop_turn(move || {
        let (Some(main_thread), Some(platform)) =
            (main_thread_marker(), super::application::current_platform())
        else {
            return;
        };
        let mut update = Some(update);
        platform.application.with_windows(|window| {
            if Retained::as_ptr(&window.view).cast::<c_void>() == view
                && let Some(update) = update.take()
            {
                update(window, main_thread);
            }
        });
    });
    Ok(())
}

/// Runs `work` on the next turn of the main run loop, outside any update of GPUI.
pub(super) fn on_next_main_run_loop_turn(work: impl FnOnce() + 'static) {
    let work = RefCell::new(Some(work));
    let block = block2::RcBlock::new(move || {
        if let Some(work) = work.borrow_mut().take() {
            work();
        }
    });
    // SAFETY: The block is live, and the queue copies it.
    unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&block) };
}

/// A trailing item of a navigation bar, with what it shows, to tell when it can be reused.
#[derive(Clone)]
struct BarItem {
    system_image: String,
    title: String,
    native: Retained<UIBarButtonItem>,
}

impl BarItem {
    fn new(item: NavigationBarItem, main_thread: MainThreadMarker) -> Self {
        Self {
            system_image: item.system_image.clone(),
            title: item.title.clone(),
            native: bar_button_item(item, main_thread),
        }
    }

    fn shows_the_same_as(&self, item: &NavigationBarItem) -> bool {
        self.system_image == item.system_image && self.title == item.title
    }
}

fn bar_button_item(
    item: NavigationBarItem,
    main_thread: MainThreadMarker,
) -> Retained<UIBarButtonItem> {
    let bar_button_item = UIBarButtonItem::init(UIBarButtonItem::alloc(main_thread));
    update_bar_button_item(&bar_button_item, item, main_thread);
    bar_button_item
}

/// Gives `bar_button_item` the action, the state, the symbol and the menu of `item`.
fn update_bar_button_item(
    bar_button_item: &UIBarButtonItem,
    item: NavigationBarItem,
    main_thread: MainThreadMarker,
) {
    let NavigationBarItem {
        system_image,
        title,
        enabled,
        selected,
        on_press,
        menu,
    } = item;
    let handler = block2::RcBlock::new(move |_: NonNull<UIAction>| on_press());
    let image = UIImage::systemImageNamed(&NSString::from_str(&system_image));
    // SAFETY: The handler is a live block, which UIKit copies.
    let action = unsafe {
        UIAction::actionWithTitle_image_identifier_handler(
            &NSString::from_str(&title),
            image.as_deref(),
            None,
            block2::RcBlock::as_ptr(&handler),
            main_thread,
        )
    };
    bar_button_item.setPrimaryAction(Some(&action));
    // With a primary action, UIKit shows the menu on a long press and performs the action on
    // a tap.
    bar_button_item.setMenu(bar_item_menu(&title, menu, main_thread).as_deref());
    bar_button_item.setEnabled(enabled);
    bar_button_item.setSelected(selected);
}

/// The menu of a bar item titled `title`, with an inline menu for each group of entries, as
/// UIKit separates them. `None` without entries.
fn bar_item_menu(
    title: &str,
    groups: Vec<Vec<NavigationBarMenuItem>>,
    main_thread: MainThreadMarker,
) -> Option<Retained<UIMenu>> {
    let groups: Vec<Retained<UIMenuElement>> = groups
        .into_iter()
        .filter(|group| !group.is_empty())
        .map(|group| {
            let entries: Vec<Retained<UIMenuElement>> = group
                .into_iter()
                .map(|entry| Retained::into_super(bar_item_menu_action(entry, main_thread)))
                .collect();
            Retained::into_super(UIMenu::menuWithTitle_image_identifier_options_children(
                &NSString::new(),
                None,
                None,
                UIMenuOptions::DisplayInline,
                &NSArray::from_retained_slice(&entries),
                main_thread,
            ))
        })
        .collect();
    if groups.is_empty() {
        return None;
    }
    Some(UIMenu::menuWithTitle_children(
        &NSString::from_str(title),
        &NSArray::from_retained_slice(&groups),
        main_thread,
    ))
}

fn bar_item_menu_action(
    entry: NavigationBarMenuItem,
    main_thread: MainThreadMarker,
) -> Retained<UIAction> {
    let NavigationBarMenuItem {
        title,
        checked,
        on_select,
    } = entry;
    let handler = block2::RcBlock::new(move |_: NonNull<UIAction>| on_select());
    // SAFETY: The handler is a live block, which UIKit copies.
    let action = unsafe {
        UIAction::actionWithTitle_image_identifier_handler(
            &NSString::from_str(&title),
            None,
            None,
            block2::RcBlock::as_ptr(&handler),
            main_thread,
        )
    };
    if checked {
        action.setState(UIMenuElementState::On);
    }
    action
}

/// Set the iOS status bar content style (light or dark text/icons).
///
/// This updates the stored style and asks the root view controller
/// to re-query `preferredStatusBarStyle`.
pub fn set_status_bar_style(style: crate::StatusBarContentStyle) {
    use crate::StatusBarContentStyle;

    let value = match style {
        StatusBarContentStyle::Light => 1,
        StatusBarContentStyle::Dark => 0,
    };
    STATUS_BAR_STYLE.store(value, std::sync::atomic::Ordering::Relaxed);

    // This public free function predates explicit platform ownership.
    // Keep its single-application behavior without making runtime events global.
    if let Some(platform) = super::application::current_platform() {
        platform.application.with_windows(|window| {
            window
                .navigation_controller
                .setNeedsStatusBarAppearanceUpdate();
        });
    }
}

define_class!(
    #[unsafe(super = UIView)]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUIMetalView"]
    #[ivars = WindowReference]
    struct MetalView;

    unsafe impl NSObjectProtocol for MetalView {}

    impl MetalView {
        #[unsafe(method(layerClass))]
        fn layer_class() -> &'static AnyClass {
            CAMetalLayer::class()
        }

        // This callback also covers iOS 15/16, before UIKit's trait-registration API.
        #[unsafe(method(traitCollectionDidChange:))]
        fn trait_collection_did_change(&self, previous: Option<&UITraitCollection>) {
            unsafe {
                let _: () = msg_send![super(self), traitCollectionDidChange: previous];
                let traits = self.traitCollection();
                // The text size and the contrast of the system settings are part of the
                // appearance of the window, see `PlatformWindow::text_scale_factor`.
                let text_preferences_changed = previous.is_none_or(|previous| {
                    previous.accessibilityContrast() != traits.accessibilityContrast()
                        || !previous
                            .preferredContentSizeCategory()
                            .isEqualToString(&traits.preferredContentSizeCategory())
                });
                if traits.hasDifferentColorAppearanceComparedToTraitCollection(previous)
                    || text_preferences_changed
                {
                    self.ivars()
                        .with_window(IosWindowState::notify_appearance_changed);
                }
                self.ivars()
                    .with_window(IosWindowState::update_navigation_bar_visibility);
            }
        }

        #[unsafe(method(touchesBegan:withEvent:))]
        fn touches_began(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            self.handle_touches(touches, event);
        }

        #[unsafe(method(touchesMoved:withEvent:))]
        fn touches_moved(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            self.handle_touches(touches, event);
        }

        #[unsafe(method(touchesEnded:withEvent:))]
        fn touches_ended(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            self.handle_touches(touches, event);
        }

        #[unsafe(method(touchesCancelled:withEvent:))]
        fn touches_cancelled(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
            self.handle_touches(touches, event);
        }

        #[unsafe(method(handleScroll:))]
        fn handle_scroll(&self, recognizer: &UIPanGestureRecognizer) {
            self.ivars()
                .with_window(|window| window.handle_scroll(recognizer));
        }

        #[unsafe(method(handleBackGesture:))]
        fn handle_back_gesture(&self, recognizer: &UIScreenEdgePanGestureRecognizer) {
            self.ivars()
                .with_window(|window| window.handle_back_gesture(recognizer));
        }

        // VoiceOver reads the elements of the AccessKit tree of the window instead of the
        // subviews of this view.
        #[unsafe(method_id(accessibilityElements))]
        fn accessibility_elements(&self) -> Option<Retained<NSArray<AccessibilityElement>>> {
            self.ivars()
                .with_window(IosWindowState::accessibility_elements)
                .flatten()
        }
    }

    unsafe impl UIGestureRecognizerDelegate for MetalView {
        // Only the back-gesture recognizer uses this view as its delegate.
        #[unsafe(method(gestureRecognizerShouldBegin:))]
        fn gesture_recognizer_should_begin(&self, recognizer: &UIGestureRecognizer) -> bool {
            self.ivars()
                .with_window(|window| window.begin_back_gesture(recognizer))
                .unwrap_or(false)
        }
    }
);

impl MetalView {
    fn new(frame: CGRect, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(WindowReference::default());
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn handle_touches(&self, touches: &NSSet<UITouch>, event: Option<&UIEvent>) {
        for touch in touches {
            self.ivars()
                .with_window(|window| window.handle_touch(&touch, event));
        }
    }
}

pub(crate) struct IosWindow {
    state: Rc<IosWindowState>,
}

impl std::ops::Deref for IosWindow {
    type Target = IosWindowState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

pub(crate) struct IosWindowState {
    platform: Weak<IosPlatformState>,
    handle: AnyWindowHandle,
    keyboard_observers:
        RefCell<Vec<Retained<objc2::runtime::ProtocolObject<dyn NSObjectProtocol>>>>,
    /// The UIWindow object
    window: Retained<UIWindow>,
    /// The UIViewController
    view_controller: Retained<ViewController>,
    /// The root view controller of the window, which hosts `view_controller`.
    navigation_controller: Retained<NavigationController>,
    /// The items that the app shows at the trailing end of the navigation bar, see
    /// [`set_trailing_navigation_bar_items`].
    trailing_bar_items: RefCell<Vec<Vec<BarItem>>>,
    /// The Metal-backed UIView
    view: Retained<MetalView>,
    /// The hidden text input view for keyboard input
    text_input_view: Retained<TextInputView>,
    /// The size of the view and the scale of its screen, at which GPUI lays the window out and
    /// the Metal layer draws it.
    geometry: Cell<WindowGeometry>,
    /// Input handler for text input
    input_handler: CallbackSlot<PlatformInputHandler>,
    request_frame_callback: CallbackSlot<Box<dyn FnMut(RequestFrameOptions)>>,
    force_next_frame: Cell<bool>,
    /// Callback for input events
    input_callback: CallbackSlot<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    /// Callback for active status changes
    active_status_callback: CallbackSlot<Box<dyn FnMut(bool)>>,
    visibility: Cell<WindowVisibility>,
    visibility_callback: CallbackSlot<Box<dyn FnMut(WindowVisibility)>>,
    /// Callback for hover status changes (not really applicable on iOS)
    hover_status_callback: CallbackSlot<Box<dyn FnMut(bool)>>,
    /// Callback for resize events
    resize_callback: CallbackSlot<Box<dyn FnMut(Size<Pixels>, f32)>>,
    display_id: Cell<DisplayId>,
    display_changed_callback: CallbackSlot<Box<dyn FnMut()>>,
    /// Callback for move events (not applicable on iOS)
    moved_callback: CallbackSlot<Box<dyn FnMut()>>,
    /// Callback for should close
    should_close_callback: CallbackSlot<Box<dyn FnMut() -> bool>>,
    /// Callback for hit test
    hit_test_callback: CallbackSlot<Box<dyn FnMut() -> Option<WindowControlArea>>>,
    /// Callback for close
    close_callback: CallbackSlot<Box<dyn FnOnce()>>,
    /// Callback for appearance changes
    appearance_changed_callback: CallbackSlot<Box<dyn FnMut()>>,
    insets_changed_callback: CallbackSlot<Box<dyn FnMut(WindowInsets)>>,
    keyboard_dismiss_touch: Cell<Option<KeyboardDismissTouch>>,
    /// Where the back gesture an element claimed started, while it runs.
    back_gesture_start: Cell<Option<Point<Pixels>>>,
    /// Where the software keyboard ends up, in the coordinates of the screen, as its latest
    /// frame change reported. `None` once it hides.
    keyboard_frame: Cell<Option<CGRect>>,
    /// Current mouse position (from touch)
    mouse_position: Cell<Point<Pixels>>,
    /// Current modifiers
    modifiers: Cell<Modifiers>,
    /// The held key of a hardware keyboard that repeats, see [`Self::repeat_key`].
    key_repeat: RefCell<KeyRepeat<UIKeyboardHIDUsage>>,
    renderer: Mutex<MetalRenderer>,
    native_views: Rc<NativeViews>,
    /// The tree and the elements that VoiceOver reads, once GPUI initializes accessibility.
    accessibility: RefCell<Option<WindowAccessibility>>,
}

impl IosWindow {
    #[allow(deprecated)] // Window construction can precede scene connection.
    pub(super) fn new(
        handle: AnyWindowHandle,
        _params: WindowParams,
        platform: &Rc<IosPlatformState>,
    ) -> anyhow::Result<Self> {
        let main_thread = main_thread_marker().expect("UIKit requires the main thread");
        // Create UIWindow
        let window_scene = platform.application.window_scene();
        let window_scene = window_scene.as_deref();
        let (window, screen_bounds_cg, scale) = if let Some(scene) = window_scene {
            let screen = scene.screen();
            let bounds = screen.bounds();
            let window = UIWindow::initWithWindowScene(UIWindow::alloc(main_thread), scene);
            window.setFrame(bounds);
            (window, bounds, screen.scale())
        } else {
            let screen = UIScreen::mainScreen(main_thread);
            let bounds = screen.bounds();
            let window = UIWindow::initWithFrame(UIWindow::alloc(main_thread), bounds);
            (window, bounds, screen.scale())
        };
        // The window fills the screen of its scene, which is not always the main screen: an
        // iPhone Duo reports its outer screen as the main screen, also while the scene shows on
        // the inner screen. GPUI lays out the first frame at this geometry before UIKit lays out
        // the view, and the drawable must have the same size, or that frame shows only in part.
        let geometry = WindowGeometry {
            width: screen_bounds_cg.size.width as f32,
            height: screen_bounds_cg.size.height as f32,
            scale: scale as f32,
        };

        let metal_frame = CGRect::new(CGPoint::ZERO, screen_bounds_cg.size);
        let view = MetalView::new(metal_frame, main_thread);

        let layer = view.layer();
        layer.setContentsScale(scale);
        let mut renderer = MetalRenderer::from_layer(
            MetalContext::default(),
            layer
                .downcast_ref::<CAMetalLayer>()
                .ok_or_else(|| anyhow::anyhow!("UIKit view must have a CAMetalLayer"))?,
            false,
        )?;
        renderer.update_drawable_size(drawable_size(geometry));

        // Auto-resize the Metal view when the parent view changes size
        // (e.g. rotation). UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight
        view.setAutoresizingMask(
            UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight,
        );

        // Enable user interaction on the Metal view for touch handling
        view.setUserInteractionEnabled(true);
        view.setMultipleTouchEnabled(true);

        // UIKit has no public API for the display's corner radius, but since
        // iOS 26 a view filling the window with a container-concentric corner
        // configuration resolves its radii to the display's. This only sets the
        // layer's corner radius; without `masksToBounds` the Metal drawable is
        // not clipped.
        if reports_corner_radii(&view) {
            view.setCornerConfiguration(&UICornerConfiguration::configurationWithRadius(
                &UICornerRadius::containerConcentricRadius(),
            ));
        }

        // Trackpad and mouse-wheel scrolling reaches UIKit apps only through a
        // pan recognizer that accepts scroll types. With no allowed touch types
        // it never claims finger touches, so those keep reaching `touchesBegan`
        // and GPUI's own recognizer.
        let scroll_target: &AnyObject = &view;
        // SAFETY: `MetalView` implements `handleScroll:` and owns the recognizer.
        let scroll_recognizer = unsafe {
            UIPanGestureRecognizer::initWithTarget_action(
                UIPanGestureRecognizer::alloc(main_thread),
                Some(scroll_target),
                Some(sel!(handleScroll:)),
            )
        };
        scroll_recognizer.setAllowedScrollTypesMask(UIScrollTypeMask::All);
        scroll_recognizer.setAllowedTouchTypes(&NSArray::new());
        scroll_recognizer.setCancelsTouchesInView(false);
        view.addGestureRecognizer(&scroll_recognizer);

        // The leading-edge swipe is iOS's back gesture. The delegate lets it
        // begin only when an element claims it; it then cancels the touches it
        // took over, so GPUI's own recognizer abandons any pan it had started.
        let back_target: &AnyObject = &view;
        // SAFETY: `MetalView` implements `handleBackGesture:` and owns the recognizer.
        let back_recognizer = unsafe {
            UIScreenEdgePanGestureRecognizer::initWithTarget_action(
                UIScreenEdgePanGestureRecognizer::alloc(main_thread),
                Some(back_target),
                Some(sel!(handleBackGesture:)),
            )
        };
        back_recognizer.setEdges(
            if view.effectiveUserInterfaceLayoutDirection()
                == UIUserInterfaceLayoutDirection::RightToLeft
            {
                UIRectEdge::Right
            } else {
                UIRectEdge::Left
            },
        );
        back_recognizer.setDelegate(Some(ProtocolObject::from_ref(&*view)));
        view.addGestureRecognizer(&back_recognizer);

        let view_controller = ViewController::new(main_thread);
        view_controller.setView(Some(&view));
        let navigation_controller = NavigationController::new(&view_controller, main_thread);
        // The navigation bar shows once the app gives it items.
        navigation_controller.setNavigationBarHidden(true);
        window.setRootViewController(Some(&navigation_controller));

        // Make the window visible
        window.makeKeyAndVisible();

        // Create a hidden text input view for keyboard handling.
        // Uses our custom GPUITextInputView which implements UIKeyInput
        // so iOS actually routes keyboard text to us.
        let text_input_frame = CGRect::new(CGPoint::ZERO, CGSize::new(1.0, 1.0));
        let text_input_view = TextInputView::new(text_input_frame, main_thread);
        text_input_view.setAlpha(0.01);
        text_input_view.setUserInteractionEnabled(true);
        view.addSubview(&text_input_view);

        let state = IosWindowState {
            platform: Rc::downgrade(platform),
            handle,
            keyboard_observers: RefCell::default(),
            display_id: Cell::new(IosDisplay::from_screen(window.screen()).id()),
            display_changed_callback: CallbackSlot::default(),
            window,
            view_controller,
            navigation_controller,
            trailing_bar_items: RefCell::default(),
            view,
            text_input_view,
            geometry: Cell::new(geometry),
            input_handler: CallbackSlot::default(),
            request_frame_callback: CallbackSlot::default(),
            force_next_frame: Cell::new(true),
            input_callback: CallbackSlot::default(),
            active_status_callback: CallbackSlot::default(),
            visibility: Cell::new(WindowVisibility::Visible),
            visibility_callback: CallbackSlot::default(),
            hover_status_callback: CallbackSlot::default(),
            resize_callback: CallbackSlot::default(),
            moved_callback: CallbackSlot::default(),
            should_close_callback: CallbackSlot::default(),
            hit_test_callback: CallbackSlot::default(),
            close_callback: CallbackSlot::default(),
            appearance_changed_callback: CallbackSlot::default(),
            insets_changed_callback: CallbackSlot::default(),
            keyboard_dismiss_touch: Cell::new(None),
            back_gesture_start: Cell::new(None),
            keyboard_frame: Cell::new(None),
            mouse_position: Cell::new(Point::default()),
            modifiers: Cell::new(Modifiers::default()),
            key_repeat: RefCell::default(),
            renderer: Mutex::new(renderer),
            native_views: Rc::default(),
            accessibility: RefCell::new(None),
        };

        Ok(Self {
            state: Rc::new(state),
        })
    }

    pub(crate) fn register(&self) {
        if let Some(platform) = self.platform.upgrade() {
            platform.application.register_window(&self.state);
        }
        self.state.apply_appearance_override();

        let window = Rc::downgrade(&self.state);
        *self.view_controller.ivars().0.borrow_mut() = window.clone();
        *self.view.ivars().0.borrow_mut() = window.clone();
        self.text_input_view.set_window(window);

        self.state.register_keyboard_observers();

        // A window opened after the app set its menus shows them too.
        let window = Rc::downgrade(&self.state);
        on_next_main_run_loop_turn(move || {
            if let (Some(window), Some(main_thread)) = (window.upgrade(), main_thread_marker()) {
                window.update_trailing_bar_items(main_thread);
            }
        });
    }
}

impl IosWindowState {
    pub(super) fn attach_to_scene(&self, scene: &UIWindowScene) {
        self.window.setWindowScene(Some(scene));
        self.window.makeKeyAndVisible();
        self.update_navigation_bar_visibility();
        self.handle_layout_change();
    }

    fn update_navigation_bar_visibility(&self) {
        let navigation_item = self.view_controller.navigationItem();
        let has_items = [
            navigation_item.leftBarButtonItems(),
            navigation_item.rightBarButtonItems(),
        ]
        .into_iter()
        .flatten()
        .any(|items| !items.is_empty());
        let hidden = !has_items;
        if self.navigation_controller.isNavigationBarHidden() != hidden {
            self.navigation_controller.setNavigationBarHidden(hidden);
        }
    }

    /// Applies the appearance that the app forces on its windows, if any, so that UIKit draws
    /// the native controls of the window in the matching style.
    pub(super) fn apply_appearance_override(&self) {
        let appearance = self
            .platform
            .upgrade()
            .and_then(|platform| platform.appearance_override.get());
        let style = match appearance {
            None => UIUserInterfaceStyle::Unspecified,
            Some(WindowAppearance::Light | WindowAppearance::VibrantLight) => {
                UIUserInterfaceStyle::Light
            }
            Some(WindowAppearance::Dark | WindowAppearance::VibrantDark) => {
                UIUserInterfaceStyle::Dark
            }
        };
        self.window.setOverrideUserInterfaceStyle(style);
    }

    /// Shows the app's trailing items in the navigation bar, and the application menus in its
    /// overflow menu once the app has set them. The overflow menu also holds the items that
    /// have no room in the bar, so a single item opens both.
    pub(super) fn update_trailing_bar_items(&self, main_thread: MainThreadMarker) {
        let app_menu = self
            .platform
            .upgrade()
            .and_then(|platform| platform.app_menu.borrow().clone());
        let navigation_item = self.view_controller.navigationItem();
        navigation_item.setAdditionalOverflowItems(app_menu.as_deref());
        let groups = self.trailing_bar_items.borrow();
        let mut reading_order: Vec<Retained<UIBarButtonItem>> = Vec::new();
        for (index, group) in groups.iter().enumerate() {
            if index > 0 {
                // A fixed space of zero width ends the shared background of the previous group.
                reading_order.push(UIBarButtonItem::fixedSpaceItem(main_thread));
            }
            reading_order.extend(group.iter().map(|item| item.native.clone()));
        }
        // UIKit places the right bar button items from the trailing edge, so the last item
        // in reading order comes first.
        reading_order.reverse();
        navigation_item.setRightBarButtonItems(Some(&NSArray::from_retained_slice(&reading_order)));
        self.notify_bar_items_changed();
    }

    /// Lays out the navigation bar items that changed, and reports where they are.
    fn notify_bar_items_changed(&self) {
        self.update_navigation_bar_visibility();
        self.window.layoutIfNeeded();
        self.notify_insets_changed();
    }

    /// Where the items of the navigation bar are, in the vertical bar or in the navigation bar
    /// at the top of the window. Items without bounds are left out.
    fn bar_item_bounds(&self) -> Vec<Bounds<Pixels>> {
        if self.navigation_controller.isNavigationBarHidden() {
            return Vec::new();
        }
        let navigation_item = self.view_controller.navigationItem();
        [
            navigation_item.leftBarButtonItems(),
            navigation_item.rightBarButtonItems(),
        ]
        .into_iter()
        .flatten()
        .flat_map(|items| items.to_vec())
        .filter_map(|item| {
            let frame = item.frameInView(&self.view);
            (frame.size.width > 0. && frame.size.height > 0.).then(|| Bounds {
                origin: Point::new(px(frame.origin.x as f32), px(frame.origin.y as f32)),
                size: size(px(frame.size.width as f32), px(frame.size.height as f32)),
            })
        })
        .collect()
    }

    fn register_keyboard_observers(self: &Rc<Self>) {
        unsafe {
            let notification_center = NSNotificationCenter::defaultCenter();

            let window = Rc::downgrade(self);
            let frame_change_block =
                block2::RcBlock::new(move |notification: NonNull<NSNotification>| {
                    let Some(user_info) = notification.as_ref().userInfo() else {
                        return;
                    };
                    let Some(frame_value) = user_info.objectForKey(UIKeyboardFrameEndUserInfoKey)
                    else {
                        return;
                    };
                    let Some(frame_value) = frame_value.downcast_ref::<NSValue>() else {
                        return;
                    };
                    let frame = frame_value.CGRectValue();
                    if let Some(window) = window.upgrade() {
                        window.set_keyboard_frame(Some(frame));
                    }
                });

            let window = Rc::downgrade(self);
            let hide_block = block2::RcBlock::new(move |_notification: NonNull<NSNotification>| {
                if let Some(window) = window.upgrade() {
                    window.set_keyboard_frame(None);
                }
            });

            let frame_observer = notification_center.addObserverForName_object_queue_usingBlock(
                Some(UIKeyboardWillChangeFrameNotification),
                None,
                None,
                &frame_change_block,
            );
            let hide_observer = notification_center.addObserverForName_object_queue_usingBlock(
                Some(UIKeyboardWillHideNotification),
                None,
                None,
                &hide_block,
            );

            // While a hardware keyboard is attached, the text input view takes the keys typed
            // into the focused text input. GameController may post its notifications on another
            // thread, so they run on the main queue.
            let main_queue = NSOperationQueue::mainQueue();
            let window = Rc::downgrade(self);
            let connect_block =
                block2::RcBlock::new(move |_notification: NonNull<NSNotification>| {
                    if let Some(window) = window.upgrade() {
                        window.text_input_view.set_hardware_keyboard(true);
                    }
                });
            let window = Rc::downgrade(self);
            let disconnect_block =
                block2::RcBlock::new(move |_notification: NonNull<NSNotification>| {
                    if let Some(window) = window.upgrade() {
                        window.text_input_view.set_hardware_keyboard(false);
                    }
                });
            let connect_observer = notification_center.addObserverForName_object_queue_usingBlock(
                Some(GCKeyboardDidConnectNotification),
                None,
                Some(&main_queue),
                &connect_block,
            );
            let disconnect_observer = notification_center
                .addObserverForName_object_queue_usingBlock(
                    Some(GCKeyboardDidDisconnectNotification),
                    None,
                    Some(&main_queue),
                    &disconnect_block,
                );
            self.text_input_view
                .set_hardware_keyboard(GCKeyboard::coalesced_keyboard().is_some());

            self.keyboard_observers.borrow_mut().extend([
                frame_observer,
                hide_observer,
                connect_observer,
                disconnect_observer,
            ]);
        }
    }

    /// Delivers a UIKit touch through GPUI's platform-neutral touch API.
    fn handle_touch(&self, touch: &UITouch, _event: Option<&UIEvent>) {
        // Only the newest sample is delivered; UIKit's coalesced samples are
        // not replayed.
        let id = touch_id(touch);
        self.handle_touch_sample(touch, id);
    }

    fn handle_touch_sample(&self, touch: &UITouch, id: TouchId) {
        let position = touch_location_in_view(touch, &self.view);
        self.mouse_position.set(position);

        let event = TouchEvent {
            id,
            phase: touch_phase(touch),
            position,
            predicted_position: None,
            force: touch_force(touch),
            timestamp: touch_sampled_at(touch),
        };
        self.handle_keyboard_dismiss_touch(&event);
        self.input_callback
            .with(|callback| callback(PlatformInput::Touch(event)));
    }

    /// Delivers one step of a trackpad or mouse-wheel scroll gesture.
    fn handle_scroll(&self, recognizer: &UIPanGestureRecognizer) {
        let Some(event) = scroll_event(recognizer, &self.view) else {
            return;
        };
        self.mouse_position.set(event.position);
        self.modifiers.set(event.modifiers);
        self.input_callback
            .with(|callback| callback(PlatformInput::Scroll(event)));
    }

    /// Offers a starting back gesture to GPUI, returning whether an element
    /// claimed it.
    fn begin_back_gesture(&self, recognizer: &UIGestureRecognizer) -> bool {
        let location = recognizer.locationInView(Some(&self.view));
        let start_position = Point::new(px(location.x as f32), px(location.y as f32));
        let claimed = self
            .input_callback
            .with(|callback| {
                callback(PlatformInput::BackGesture(BackGestureEvent {
                    phase: BackGesturePhase::Started,
                    start_position,
                    progress: 0.,
                }))
            })
            .is_some_and(|result| result.default_prevented);
        self.back_gesture_start
            .set(claimed.then_some(start_position));
        claimed
    }

    /// Delivers a step of a claimed back gesture.
    fn handle_back_gesture(&self, recognizer: &UIScreenEdgePanGestureRecognizer) {
        let Some(start_position) = self.back_gesture_start.get() else {
            return;
        };
        let Some(event) = back_event(recognizer, &self.view, start_position) else {
            return;
        };
        if matches!(
            event.phase,
            BackGesturePhase::Committed | BackGesturePhase::Cancelled
        ) {
            self.back_gesture_start.set(None);
        }
        self.input_callback
            .with(|callback| callback(PlatformInput::BackGesture(event)));
    }

    fn handle_keyboard_dismiss_touch(&self, event: &TouchEvent) {
        if self.keyboard_overlap() <= 0. {
            self.keyboard_dismiss_touch.set(None);
            return;
        }

        match event.phase {
            TouchPhase::Started if self.keyboard_dismiss_touch.get().is_none() => {
                self.keyboard_dismiss_touch.set(Some(KeyboardDismissTouch {
                    id: event.id,
                    start_position: event.position,
                }));
            }
            TouchPhase::Moved => {
                let Some(touch) = self
                    .keyboard_dismiss_touch
                    .get()
                    .filter(|touch| touch.id == event.id)
                else {
                    return;
                };
                let delta = event.position - touch.start_position;
                if delta.y >= KEYBOARD_DISMISS_DISTANCE && delta.y.abs() > delta.x.abs() * 1.25 {
                    self.keyboard_dismiss_touch.set(None);
                    self.hide_keyboard();
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self
                    .keyboard_dismiss_touch
                    .get()
                    .is_some_and(|touch| touch.id == event.id)
                {
                    self.keyboard_dismiss_touch.set(None);
                }
            }
            TouchPhase::Started => {}
        }
    }

    pub(super) fn request_frame(&self) {
        self.request_frame_callback.with(|callback| {
            let force_render = self.force_next_frame.replace(false);
            callback(RequestFrameOptions {
                force_render,
                ..Default::default()
            });
        });
    }

    /// Query the safe area insets of the window.
    ///
    /// Returns `(top, bottom, left, right)` in logical points.
    /// These represent the areas occupied by system UI (status bar,
    /// home indicator, camera notch, navigation bar) that content should avoid.
    ///
    /// A navigation bar at the top of the window takes room, which the insets of the view
    /// include. In the vertical bar, it takes no room of its own, but the insets of the view
    /// still reserve a row below where a horizontal status bar would be, so they come from the
    /// `UIWindow` instead.
    fn safe_area_insets(&self) -> (f32, f32, f32, f32) {
        let horizontal_navigation_bar =
            !self.navigation_controller.isNavigationBarHidden() && !has_vertical_bar(&self.view);
        let insets = if horizontal_navigation_bar {
            self.view.safeAreaInsets()
        } else {
            self.window.safeAreaInsets()
        };
        (
            insets.top as f32,
            insets.bottom as f32,
            insets.left as f32,
            insets.right as f32,
        )
    }

    fn current_insets(&self) -> WindowInsets {
        let (top, bottom, left, right) = self.safe_area_insets();
        WindowInsets {
            safe_area: Edges {
                top: px(top),
                right: px(right),
                bottom: px(bottom),
                left: px(left),
            },
            ime: Edges {
                bottom: px(self.keyboard_overlap()),
                ..Default::default()
            },
            corner_radii: self.display_corner_radii(),
            bar_items: self.bar_item_bounds(),
        }
    }

    fn display_corner_radii(&self) -> Corners<Pixels> {
        if !reports_corner_radii(&self.view) {
            return Corners::default();
        }
        let radius = |corner| px(self.view.effectiveRadiusForCorner(corner) as f32);
        Corners {
            top_left: radius(UIRectCorner::TopLeft),
            top_right: radius(UIRectCorner::TopRight),
            bottom_right: radius(UIRectCorner::BottomRight),
            bottom_left: radius(UIRectCorner::BottomLeft),
        }
    }

    fn notify_insets_changed(&self) {
        self.insets_changed_callback
            .with(|callback| callback(self.current_insets()));
    }

    fn notify_appearance_changed(&self) {
        self.appearance_changed_callback.with(|callback| callback());
    }

    fn set_keyboard_frame(&self, frame: Option<CGRect>) {
        let previous_overlap = self.keyboard_overlap();
        self.keyboard_frame.set(frame);
        let overlap = self.keyboard_overlap();
        if (previous_overlap - overlap).abs() <= 0.5 {
            return;
        }
        if overlap <= 0. {
            self.keyboard_dismiss_touch.set(None);
        }
        self.notify_insets_changed();
    }

    /// How much of the bottom of the view the software keyboard covers. Its frame can lie
    /// partly or entirely off the screen, such as when a hardware keyboard is attached, and
    /// the view can change size while the keyboard stays, such as when an iPhone Duo unfolds,
    /// so this measures the overlap with the current bounds of the view.
    fn keyboard_overlap(&self) -> f32 {
        let Some(frame) = self.keyboard_frame.get() else {
            return 0.;
        };
        let screen_space = self.window.screen().coordinateSpace();
        let frame = self
            .view
            .convertRect_fromCoordinateSpace(frame, &screen_space);
        bottom_overlap(self.view.bounds(), frame)
    }

    fn show_keyboard(&self) {
        self.text_input_view.show_keyboard();
    }

    fn hide_keyboard(&self) {
        self.text_input_view.hide_keyboard();
    }

    pub(super) fn with_input_handler<R>(
        &self,
        callback: impl FnOnce(&mut PlatformInputHandler) -> R,
    ) -> Option<R> {
        self.input_handler.with(callback)
    }

    /// Delivers the presses of hardware keyboard keys to GPUI, and returns those that it did not
    /// handle, which UIKit then gives to the text input and to the next responders. While the
    /// text input composes text, its keys go to UIKit only, as they go to the input method first
    /// on macOS.
    pub(super) fn handle_presses(
        &self,
        presses: &NSSet<UIPress>,
        phase: KeyPhase,
    ) -> Retained<NSSet<UIPress>> {
        let composing = self
            .with_input_handler(|handler| handler.marked_text_range())
            .flatten()
            .is_some();
        let main_thread = self.view.mtm();
        let unhandled = presses
            .iter()
            .filter(|press| {
                if composing {
                    self.key_repeat.borrow_mut().stop();
                    return true;
                }
                let Some(key) = press.key(main_thread) else {
                    return true;
                };
                let Some(input) = key_input(&key, phase) else {
                    return true;
                };
                let key_code = key.keyCode();
                let repeated_keystroke = match &input {
                    PlatformInput::KeyDown(event) => Some(event.keystroke.clone()),
                    PlatformInput::KeyUp(_) => {
                        self.key_repeat.borrow_mut().release(&key_code);
                        None
                    }
                    PlatformInput::ModifiersChanged(event) => {
                        self.modifiers.set(event.modifiers);
                        self.key_repeat.borrow_mut().stop();
                        None
                    }
                    _ => None,
                };
                let handled = self
                    .input_callback
                    .with(|callback| !callback(input).propagate)
                    .unwrap_or(false);
                if let Some(keystroke) = repeated_keystroke {
                    if handled {
                        self.repeat_key(key_code, keystroke);
                    } else {
                        self.key_repeat.borrow_mut().stop();
                    }
                }
                !handled
            })
            .collect::<Vec<_>>();
        NSSet::from_retained_slice(&unhandled)
    }

    /// Repeats a held key whose press GPUI handled, until it goes up, another key goes down, a
    /// modifier changes, the window stops receiving keys or GPUI stops handling it. UIKit sends
    /// a single press for a held key, and repeats only the text that it types itself, which
    /// GPUI's unhandled keys reach.
    fn repeat_key(&self, key_code: UIKeyboardHIDUsage, keystroke: Keystroke) {
        let generation = self.key_repeat.borrow_mut().start(key_code);
        let Some(platform) = self.platform.upgrade() else {
            return;
        };
        let background_executor = platform.foreground_executor.background_executor();
        let window = self.view.ivars().0.borrow().clone();
        platform
            .foreground_executor
            .spawn(async move {
                let mut delay = KEY_REPEAT_DELAY;
                loop {
                    background_executor.timer(delay).await;
                    delay = KEY_REPEAT_INTERVAL;
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    if !window.key_repeat.borrow().repeats(generation) {
                        return;
                    }
                    let input = PlatformInput::KeyDown(KeyDownEvent {
                        keystroke: keystroke.clone(),
                        is_held: true,
                        prefer_character_input: false,
                    });
                    let handled = window
                        .input_callback
                        .with(|callback| !callback(input).propagate)
                        .unwrap_or(false);
                    if !handled {
                        window.key_repeat.borrow_mut().stop();
                        return;
                    }
                }
            })
            .detach();
    }

    /// Presses and releases a key for GPUI, as a hardware keyboard does, for a key of the
    /// software keyboard that UIKit reports as an edit that the focused text input cannot make.
    pub(super) fn press_key(&self, keystroke: Keystroke) {
        for input in [
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
            PlatformInput::KeyUp(KeyUpEvent { keystroke }),
        ] {
            self.input_callback.with(|callback| callback(input));
        }
    }

    /// Makes the view controller the first responder while the text input is not, so that the
    /// keys of a hardware keyboard reach GPUI without a focused text input.
    pub(super) fn receive_key_presses(&self) {
        if !self.text_input_view.isFirstResponder() && !self.view_controller.isFirstResponder() {
            self.view_controller.becomeFirstResponder();
        }
    }

    /// The elements that VoiceOver reads, of which the first request activates the tree of
    /// GPUI. `None` until GPUI initializes accessibility.
    pub(super) fn accessibility_elements(&self) -> Option<Retained<NSArray<AccessibilityElement>>> {
        let window = self.view.ivars().0.borrow().clone();
        self.accessibility
            .borrow_mut()
            .as_mut()
            .map(|accessibility| {
                accessibility.elements(&self.view, &window, self.geometry.get().scale)
            })
    }

    /// Asks GPUI to perform an action that VoiceOver requests on a node, which it does later.
    pub(super) fn request_accessibility_action(
        &self,
        node: gpui::accesskit::NodeId,
        action: gpui::accesskit::Action,
    ) -> bool {
        let accessibility = self.accessibility.borrow();
        let Some(accessibility) = accessibility.as_ref() else {
            return false;
        };
        accessibility.request_action(node, action);
        true
    }

    /// Notify the window when its UIKit scene becomes active or inactive.
    pub(super) fn notify_active_status_change(&self, is_active: bool) {
        log::info!("GPUI iOS: Window active status changed to: {}", is_active);

        if !is_active {
            // The window no longer receives the key going up.
            self.key_repeat.borrow_mut().stop();
        }
        self.active_status_callback
            .with(|callback| callback(is_active));
    }

    /// Returns this window's handle when UIKit sends keyboard input to it.
    pub(super) fn handle_if_key(&self) -> Option<AnyWindowHandle> {
        self.window.isKeyWindow().then_some(self.handle)
    }

    pub(super) fn handle(&self) -> AnyWindowHandle {
        self.handle
    }

    pub(crate) fn notify_visibility_change(&self, visibility: WindowVisibility) {
        if self.visibility.replace(visibility) != visibility {
            self.visibility_callback
                .with(|callback| callback(visibility));
        }
    }

    fn handle_layout_change(&self) {
        let view_bounds = self.view.bounds();
        let display = IosDisplay::from_screen(self.window.screen());
        if self.display_id.replace(display.id()) != display.id() {
            self.display_changed_callback.with(|callback| callback());
        }
        let geometry = WindowGeometry {
            width: view_bounds.size.width as f32,
            height: view_bounds.size.height as f32,
            scale: display.scale(),
        };
        let old_geometry = self.geometry.get();
        self.notify_insets_changed();

        if !old_geometry.differs_from(geometry) {
            return;
        }

        log::info!(
            "GPUI iOS: Layout changed — {:?} @{:.1}x → {:?} @{:.1}x",
            layout_size(old_geometry),
            old_geometry.scale,
            layout_size(geometry),
            geometry.scale,
        );

        self.geometry.set(geometry);
        // Update the Metal layer's contentsScale so the drawable has the
        // correct pixel dimensions.
        self.view
            .layer()
            .setContentsScale(f64::from(geometry.scale));
        self.renderer
            .lock()
            .update_drawable_size(drawable_size(geometry));

        self.resize_callback
            .with(|callback| callback(layout_size(geometry), geometry.scale));
    }
}

/// The size that GPUI lays out a window of `geometry` at.
fn layout_size(geometry: WindowGeometry) -> Size<Pixels> {
    size(px(geometry.width), px(geometry.height))
}

/// The size of the drawable of a window of `geometry`.
fn drawable_size(geometry: WindowGeometry) -> Size<DevicePixels> {
    let (width, height) = geometry.drawable_size();
    size(DevicePixels(width), DevicePixels(height))
}

/// Whether UIKit can resolve corner configurations, which arrived in iOS 26.
fn reports_corner_radii(view: &UIView) -> bool {
    view.respondsToSelector(sel!(effectiveRadiusForCorner:))
}

/// How tall the part of `bounds` that `frame` covers is, both in the same coordinates.
fn bottom_overlap(bounds: CGRect, frame: CGRect) -> f32 {
    let overlaps_horizontally = frame.origin.x < bounds.origin.x + bounds.size.width
        && bounds.origin.x < frame.origin.x + frame.size.width;
    if !overlaps_horizontally {
        return 0.;
    }
    let top = frame.origin.y.max(bounds.origin.y);
    let bottom = (frame.origin.y + frame.size.height).min(bounds.origin.y + bounds.size.height);
    (bottom - top).max(0.) as f32
}

impl Drop for IosWindow {
    fn drop(&mut self) {
        if let Some(platform) = self.platform.upgrade() {
            platform.application.unregister_window(&self.state);
        }
        let observers = std::mem::take(&mut *self.keyboard_observers.borrow_mut());
        for observer in observers {
            unsafe { NSNotificationCenter::defaultCenter().removeObserver((&*observer).as_ref()) };
        }

        *self.view_controller.ivars().0.borrow_mut() = Weak::new();
        *self.view.ivars().0.borrow_mut() = Weak::new();
        self.text_input_view.set_window(Weak::new());
        self.text_input_view.removeFromSuperview();
        // The scene keeps its windows on screen until they are hidden. The window
        // in front of the others takes keyboard input in its place.
        let was_key = self.window.isKeyWindow();
        self.window.setHidden(true);
        if was_key && let Some(platform) = self.platform.upgrade() {
            let mut frontmost = None;
            platform
                .application
                .with_windows(|window| frontmost = Some(window.window.clone()));
            if let Some(frontmost) = frontmost {
                frontmost.makeKeyAndVisible();
            }
        }
    }
}

impl HasWindowHandle for IosWindow {
    fn window_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
    {
        let view = NonNull::new(Retained::as_ptr(&self.view).cast_mut().cast::<c_void>())
            .ok_or(raw_window_handle::HandleError::Unavailable)?;
        let handle = UiKitWindowHandle::new(view);
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(handle.into()) })
    }
}

impl HasDisplayHandle for IosWindow {
    fn display_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError>
    {
        let handle = UiKitDisplayHandle::new();
        Ok(unsafe { raw_window_handle::DisplayHandle::borrow_raw(handle.into()) })
    }
}

impl PlatformWindow for IosWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        Bounds {
            origin: Point::default(),
            size: self.content_size(),
        }
    }

    fn is_maximized(&self) -> bool {
        true // iOS windows are always "maximized"
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Fullscreen(self.bounds())
    }

    fn content_size(&self) -> Size<Pixels> {
        layout_size(self.geometry.get())
    }

    fn resize(&mut self, _size: Size<Pixels>) {
        // iOS windows cannot be resized programmatically
    }

    fn scale_factor(&self) -> f32 {
        self.geometry.get().scale
    }

    fn appearance(&self) -> WindowAppearance {
        match unsafe { self.view.traitCollection().userInterfaceStyle() } {
            UIUserInterfaceStyle::Dark => WindowAppearance::Dark,
            _ => WindowAppearance::Light,
        }
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(IosDisplay::from_screen(self.window.screen())))
    }

    fn on_display_changed(&self, callback: Box<dyn FnMut()>) {
        self.display_changed_callback.set(callback);
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.mouse_position.get()
    }

    fn modifiers(&self) -> Modifiers {
        self.modifiers.get()
    }

    fn capslock(&self) -> Capslock {
        // Would need to check UIKeyModifierFlags
        Capslock { on: false }
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.text_input_view
            .set_input_field(input_handler.focus_id());
        self.input_handler.set(input_handler);
        self.text_input_view.refresh_keyboard();
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        let handler = self.input_handler.take();
        // A draw takes the handler every frame. With none to take, nothing the
        // reconciliation reads has changed, so don't schedule one per frame.
        if handler.is_some() {
            self.text_input_view.refresh_keyboard();
        }
        handler
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        None
    }

    fn activate(&self) {
        self.window.makeKeyAndVisible();
        if let Some(platform) = self.platform.upgrade() {
            platform.application.bring_to_front(&self.state);
        }
    }

    fn is_active(&self) -> bool {
        self.window.isKeyWindow()
    }

    fn is_hovered(&self) -> bool {
        // Hover isn't really applicable on iOS
        false
    }

    fn set_title(&mut self, _title: &str) {
        // iOS apps don't have window titles
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }

    fn set_background_appearance(&self, _background_appearance: WindowBackgroundAppearance) {
        // Could adjust view background color
    }

    fn minimize(&self) {
        // iOS apps cannot be minimized
    }

    fn zoom(&self) {
        // iOS apps cannot be zoomed
    }

    fn toggle_fullscreen(&self) {
        // iOS apps are always fullscreen
    }

    fn is_fullscreen(&self) -> bool {
        true
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.request_frame_callback.set(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.input_callback.set(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.active_status_callback.set(callback);
    }

    fn visibility(&self) -> WindowVisibility {
        self.visibility.get()
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.visibility_callback.set(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.hover_status_callback.set(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.resize_callback.set(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.moved_callback.set(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.should_close_callback.set(callback);
    }

    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
        self.hit_test_callback.set(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.close_callback.set(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.appearance_changed_callback.set(callback);
    }

    fn draw(&self, scene: &Scene) {
        self.renderer.lock().draw(scene);
        self.native_views.apply(scene, self.geometry.get().scale);
    }

    unsafe fn attach_native_view(
        &self,
        id: gpui::NativeViewId,
        view: NonNull<c_void>,
    ) -> Option<Box<dyn std::any::Any>> {
        // SAFETY: The caller upholds the requirements for `view`, and GPUI windows
        // live on the main thread.
        unsafe { NativeViews::attach(&self.native_views, &self.view, id, view) }
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.renderer.lock().sprite_atlas().clone()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        None
    }

    fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        self.text_input_view.move_to_caret(bounds);
    }

    fn insets(&self) -> WindowInsets {
        self.current_insets()
    }

    fn on_insets_changed(&self, callback: Box<dyn FnMut(WindowInsets)>) {
        self.insets_changed_callback.set(callback);
    }

    /// iOS windows take touches from a finger, also when a pointing device is connected.
    fn primary_pointer_is_coarse(&self) -> bool {
        true
    }

    fn text_scale_factor(&self) -> f32 {
        // The default metrics scale the body text style, as the text size of the system
        // settings asks.
        let traits = self.view.traitCollection();
        let scaled = UIFontMetrics::defaultMetrics()
            .scaledValueForValue_compatibleWithTraitCollection(100., Some(&traits));
        (scaled / 100.) as f32
    }

    fn prefers_increased_contrast(&self) -> bool {
        // SAFETY: Windows run on the main thread, where UIKit reads trait collections.
        unsafe {
            self.view.traitCollection().accessibilityContrast() == UIAccessibilityContrast::High
        }
    }

    fn a11y_init(&self, callbacks: gpui::A11yCallbacks) {
        *self.accessibility.borrow_mut() = Some(WindowAccessibility::new(callbacks));
    }

    fn a11y_tree_update(&self, tree_update: gpui::accesskit::TreeUpdate) {
        let window = self.view.ivars().0.borrow().clone();
        if let Some(accessibility) = self.accessibility.borrow_mut().as_mut() {
            accessibility.update(tree_update, &self.view, &window, self.geometry.get().scale);
        }
    }

    fn show_soft_keyboard(&self) {
        self.show_keyboard();
    }

    fn hide_soft_keyboard(&self) {
        self.hide_keyboard();
    }

    fn text_input_state_changed(&self, change: TextInputStateChange) {
        self.text_input_view.state_changed(change);
    }

    fn set_text_input_configuration(&mut self, configuration: TextInputConfiguration) {
        self.text_input_view.set_configuration(&configuration);
    }
}

#[cfg(test)]
mod tests {
    use super::{CallbackSlot, bottom_overlap};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};

    #[test]
    fn keyboard_covers_only_the_part_of_the_view_it_overlaps() {
        let rect =
            |x, y, width, height| CGRect::new(CGPoint::new(x, y), CGSize::new(width, height));
        let view = rect(0., 0., 669., 951.);
        // A docked keyboard.
        assert_eq!(bottom_overlap(view, rect(0., 691., 669., 260.)), 260.);
        // The keyboard that iOS reports below the screen while a hardware keyboard is attached.
        assert_eq!(bottom_overlap(view, rect(0., 951., 669., 260.)), 0.);
        // A keyboard whose frame was reported for a taller view than the current one.
        assert_eq!(
            bottom_overlap(rect(0., 0., 466., 678.), rect(0., 691., 669., 260.)),
            0.
        );
        // A keyboard beside the view.
        assert_eq!(bottom_overlap(view, rect(700., 691., 300., 260.)), 0.);
    }

    #[test]
    fn callback_is_unavailable_during_dispatch_and_restored_afterward() {
        let slot = CallbackSlot::default();
        slot.set(1);
        assert_eq!(
            slot.with(|value| {
                *value += 1;
                assert!(
                    slot.with(|_| panic!("reentered the same handler"))
                        .is_none()
                );
                *value
            }),
            Some(2)
        );
        assert_eq!(slot.with(|value| *value), Some(2));
    }

    #[test]
    fn callback_replacement_during_dispatch_is_preserved() {
        let slot = CallbackSlot::default();
        slot.set(1);
        slot.with(|_| {
            slot.set(2);
            slot.with(|value| *value += 1);
        });
        assert_eq!(slot.take(), Some(3));
    }

    #[test]
    fn withdrawing_an_in_flight_handler_does_not_restore_it() {
        let slot = CallbackSlot::default();
        slot.set(1);
        slot.with(|_| assert!(slot.take().is_none()));
        assert!(
            slot.with(|_| panic!("restored a withdrawn handler"))
                .is_none()
        );
    }

    #[test]
    fn removing_a_replacement_does_not_resurrect_the_previous_handler() {
        let slot = CallbackSlot::default();
        slot.set(1);
        slot.with(|_| {
            slot.set(2);
            assert_eq!(slot.take(), Some(2));
        });
        assert!(slot.take().is_none());
    }
}

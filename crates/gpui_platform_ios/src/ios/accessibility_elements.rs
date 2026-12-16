//! VoiceOver support: the iOS backend keeps the AccessKit tree of a window and exposes its
//! elements, see [`crate::accessibility`], as `UIAccessibilityElement`s of the Metal view.

use super::window::{IosWindowState, WindowReference};
use crate::accessibility::{AccessibleElement, accessible_elements};
use accesskit::{Action, ActionRequest, NodeId, TreeId, TreeUpdate};
use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use gpui::A11yCallbacks;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSObjectProtocol, NSString};
use objc2_ui_kit::{
    UIAccessibilityElement, UIAccessibilityLayoutChangedNotification,
    UIAccessibilityPostNotification, UIAccessibilityScreenChangedNotification,
    UIAccessibilityTraitAdjustable, UIAccessibilityTraitButton, UIAccessibilityTraitHeader,
    UIAccessibilityTraitImage, UIAccessibilityTraitLink, UIAccessibilityTraitNotEnabled,
    UIAccessibilityTraitSearchField, UIAccessibilityTraitSelected, UIAccessibilityTraitStaticText,
    UIAccessibilityTraits, UIView,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Weak;

pub(super) struct AccessibilityElementIvars {
    window: WindowReference,
    node: Cell<NodeId>,
    activation: Cell<Option<Action>>,
}

define_class!(
    /// An element of the AccessKit tree of a window, which VoiceOver reads and activates.
    #[unsafe(super(UIAccessibilityElement))]
    #[thread_kind = MainThreadOnly]
    #[name = "GPUIAccessibilityElement"]
    #[ivars = AccessibilityElementIvars]
    pub(super) struct AccessibilityElement;

    unsafe impl NSObjectProtocol for AccessibilityElement {}

    impl AccessibilityElement {
        #[unsafe(method(accessibilityActivate))]
        fn accessibility_activate(&self) -> bool {
            match self.ivars().activation.get() {
                Some(action) => self.request(action),
                None => false,
            }
        }

        #[unsafe(method(accessibilityIncrement))]
        fn accessibility_increment(&self) {
            self.request(Action::Increment);
        }

        #[unsafe(method(accessibilityDecrement))]
        fn accessibility_decrement(&self) {
            self.request(Action::Decrement);
        }
    }
);

impl AccessibilityElement {
    fn new(container: &UIView, window: Weak<IosWindowState>, node: NodeId) -> Retained<Self> {
        let main_thread = MainThreadMarker::from(container);
        let this = Self::alloc(main_thread).set_ivars(AccessibilityElementIvars {
            window: WindowReference(RefCell::new(window)),
            node: Cell::new(node),
            activation: Cell::new(None),
        });
        // SAFETY: The container is the view that lists this element, as UIKit expects.
        unsafe { msg_send![super(this), initWithAccessibilityContainer: container as &AnyObject] }
    }

    fn update(&self, element: &AccessibleElement) {
        self.ivars().node.set(element.node);
        self.ivars().activation.set(element.activation);
        self.setIsAccessibilityElement(true);
        self.setAccessibilityLabel(Some(&NSString::from_str(&element.label)));
        self.setAccessibilityValue(element.value.as_deref().map(NSString::from_str).as_deref());
        self.setAccessibilityTraits(traits(element));
        self.setAccessibilityFrameInContainerSpace(CGRect::new(
            CGPoint::new(element.bounds.x0, element.bounds.y0),
            CGSize::new(element.bounds.width(), element.bounds.height()),
        ));
    }

    fn request(&self, action: Action) -> bool {
        let node = self.ivars().node.get();
        self.ivars()
            .window
            .with_window(|window| window.request_accessibility_action(node, action))
            .unwrap_or(false)
    }
}

fn traits(element: &AccessibleElement) -> UIAccessibilityTraits {
    let flags = element.traits;
    // SAFETY: UIKit defines these constants before any app code runs.
    unsafe {
        [
            (flags.button, UIAccessibilityTraitButton),
            (flags.link, UIAccessibilityTraitLink),
            (flags.header, UIAccessibilityTraitHeader),
            (flags.selected, UIAccessibilityTraitSelected),
            (flags.not_enabled, UIAccessibilityTraitNotEnabled),
            (flags.adjustable, UIAccessibilityTraitAdjustable),
            (flags.search_field, UIAccessibilityTraitSearchField),
            (flags.static_text, UIAccessibilityTraitStaticText),
            (flags.image, UIAccessibilityTraitImage),
        ]
        .into_iter()
        .filter(|(set, _)| *set)
        .fold(0, |traits, (_, trait_)| traits | trait_)
    }
}

/// The accessibility state of a window: the callbacks of GPUI, and once an assistive technology
/// asks for the elements of the window, its tree and their elements.
pub(super) struct WindowAccessibility {
    callbacks: A11yCallbacks,
    tree: Option<Tree>,
    elements: HashMap<NodeId, Retained<AccessibilityElement>>,
    ordered: Retained<NSArray<AccessibilityElement>>,
    reported: Vec<AccessibleElement>,
    dialog: Option<NodeId>,
}

impl WindowAccessibility {
    pub(super) fn new(callbacks: A11yCallbacks) -> Self {
        Self {
            callbacks,
            tree: None,
            elements: HashMap::new(),
            ordered: NSArray::new(),
            reported: Vec::new(),
            dialog: None,
        }
    }

    /// The elements of the window in reading order. The first call activates the tree of GPUI,
    /// which then sends its updates, so the elements start empty. `scale_factor` is the one of
    /// the window, with which GPUI computes the bounds of the tree.
    pub(super) fn elements(
        &mut self,
        container: &UIView,
        window: &Weak<IosWindowState>,
        scale_factor: f32,
    ) -> Retained<NSArray<AccessibilityElement>> {
        if self.tree.is_none()
            && let Some(initial_tree) = (self.callbacks.activation)()
        {
            self.tree = Some(Tree::new(initial_tree, true));
            self.refresh(container, window, scale_factor);
        }
        self.ordered.clone()
    }

    pub(super) fn update(
        &mut self,
        update: TreeUpdate,
        container: &UIView,
        window: &Weak<IosWindowState>,
        scale_factor: f32,
    ) {
        let Some(tree) = self.tree.as_mut() else {
            return;
        };
        tree.update_and_process_changes(update, &mut IgnoredChanges);
        self.refresh(container, window, scale_factor);
    }

    pub(super) fn request_action(&self, node: NodeId, action: Action) {
        (self.callbacks.action)(ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: node,
            data: None,
        });
    }

    /// Rebuilds the elements from the tree, and tells VoiceOver when they changed: a new dialog
    /// is a new screen, and other changes are layout changes.
    fn refresh(&mut self, container: &UIView, window: &Weak<IosWindowState>, scale_factor: f32) {
        let Some(tree) = self.tree.as_ref() else {
            return;
        };
        let state = tree.state();
        let reported = accessible_elements(state, f64::from(scale_factor));
        let dialog = state.active_dialog().map(|dialog| dialog.locate().0);
        if reported == self.reported && dialog == self.dialog {
            return;
        }

        let mut elements = HashMap::new();
        let ordered = reported
            .iter()
            .map(|element| {
                let native = self.elements.remove(&element.node).unwrap_or_else(|| {
                    AccessibilityElement::new(container, window.clone(), element.node)
                });
                native.update(element);
                elements.insert(element.node, native.clone());
                native
            })
            .collect::<Vec<_>>();
        self.elements = elements;
        self.ordered = NSArray::from_retained_slice(&ordered);
        self.reported = reported;

        let notification = if dialog != self.dialog {
            self.dialog = dialog;
            // SAFETY: UIKit defines this constant before any app code runs.
            unsafe { UIAccessibilityScreenChangedNotification }
        } else {
            // SAFETY: Same as above.
            unsafe { UIAccessibilityLayoutChangedNotification }
        };
        // SAFETY: These notifications take no argument or an element, and none is passed.
        unsafe { UIAccessibilityPostNotification(notification, None) };
    }
}

/// The elements are rebuilt from the whole tree, so the individual changes do not matter.
struct IgnoredChanges;

impl TreeChangeHandler for IgnoredChanges {
    fn node_added(&mut self, _node: &NodeRef) {}
    fn node_updated(&mut self, _old_node: &NodeRef, _new_node: &NodeRef) {}
    fn focus_moved(&mut self, _old_node: Option<&NodeRef>, _new_node: Option<&NodeRef>) {}
    fn node_removed(&mut self, _node: &NodeRef) {}
}

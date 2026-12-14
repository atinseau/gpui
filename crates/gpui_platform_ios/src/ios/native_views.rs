//! Shows platform views inside a window's GPUI content.
//!
//! On macOS, native views sit beneath the window's GPUI view, which leaves
//! openings for them. A UIKit view cannot be put beneath the window's Metal
//! view, which is the root view of its view controller, so here each native
//! view sits inside a container added on top of the Metal view. Elements that
//! GPUI paints over a native view's element therefore don't cover the view,
//! and touches over the view go to the view only.
//!
//! The container shows the scene's background color for the view, so the
//! opening that the renderer leaves for the view never shows through.

use gpui::{Hsla, NativeViewId, Rgba, Scene};
use objc2::{MainThreadMarker, rc::Retained};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_ui_kit::{UIColor, UIView};
use std::{
    any::Any,
    cell::RefCell,
    ffi::c_void,
    ptr::NonNull,
    rc::{Rc, Weak},
};

#[derive(Default)]
pub(super) struct NativeViews {
    views: RefCell<Vec<AttachedView>>,
}

struct AttachedView {
    id: NativeViewId,
    view: Retained<UIView>,
    container: Retained<UIView>,
    placement: Option<Placement>,
}

/// Where a native view shows, in points of the Metal view.
#[derive(Clone, Copy, PartialEq)]
struct Placement {
    /// The view's bounds clipped by its content mask.
    container: CGRect,
    /// The view's bounds, relative to the container.
    view: CGRect,
    background: Hsla,
}

impl Placement {
    fn new(native_view: &gpui::PaintNativeView, scale_factor: f32) -> Option<Self> {
        let bounds = native_view.bounds;
        let visible = bounds.intersect(&native_view.content_mask.bounds);
        if visible.size.width.0 <= 0. || visible.size.height.0 <= 0. {
            return None;
        }
        let to_points = |value: gpui::ScaledPixels| (value.0 / scale_factor) as f64;
        let container = CGRect::new(
            CGPoint::new(to_points(visible.origin.x), to_points(visible.origin.y)),
            CGSize::new(
                to_points(visible.size.width),
                to_points(visible.size.height),
            ),
        );
        let view = CGRect::new(
            CGPoint::new(
                to_points(bounds.origin.x) - container.origin.x,
                to_points(bounds.origin.y) - container.origin.y,
            ),
            CGSize::new(to_points(bounds.size.width), to_points(bounds.size.height)),
        );
        Some(Self {
            container,
            view,
            background: native_view.background,
        })
    }
}

impl NativeViews {
    /// Adds `view` on top of `metal_view`, hidden until a scene shows it.
    ///
    /// # Safety
    ///
    /// `view` must point to a live `UIView` that is not in another view
    /// hierarchy, and this must be called on the main thread.
    pub(super) unsafe fn attach(
        this: &Rc<Self>,
        metal_view: &UIView,
        id: NativeViewId,
        view: NonNull<c_void>,
    ) -> Option<Box<dyn Any>> {
        let main_thread = MainThreadMarker::new()?;
        // SAFETY: The caller guarantees `view` is a live `UIView`.
        let view = unsafe { Retained::retain(view.as_ptr().cast::<UIView>()) }?;
        let container = UIView::new(main_thread);
        container.setClipsToBounds(true);
        container.setHidden(true);
        container.addSubview(&view);
        metal_view.addSubview(&container);
        this.views.borrow_mut().push(AttachedView {
            id,
            view,
            container,
            placement: None,
        });
        Some(Box::new(Attachment {
            views: Rc::downgrade(this),
            id,
        }))
    }

    /// Moves, shows and hides the attached views as `scene` lays them out.
    pub(super) fn apply(&self, scene: &Scene, scale_factor: f32) {
        // UIKit doesn't call back into GPUI when a subview's frame changes, so
        // the views can stay borrowed.
        let mut views = self.views.borrow_mut();
        for attached in views.iter_mut() {
            let placement = scene
                .native_views
                .iter()
                .find(|native_view| native_view.id == attached.id)
                .and_then(|native_view| Placement::new(native_view, scale_factor));
            if attached.placement == placement {
                continue;
            }
            attached.placement = placement;
            match placement {
                Some(placement) => {
                    attached.container.setFrame(placement.container);
                    attached.view.setFrame(placement.view);
                    let Rgba { r, g, b, a } = Rgba::from(placement.background);
                    let background = (a > 0.).then(|| {
                        UIColor::colorWithRed_green_blue_alpha(
                            r as f64, g as f64, b as f64, a as f64,
                        )
                    });
                    attached.container.setBackgroundColor(background.as_deref());
                    attached.container.setHidden(false);
                }
                None => attached.container.setHidden(true),
            }
        }
    }
}

struct Attachment {
    views: Weak<NativeViews>,
    id: NativeViewId,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let Some(views) = self.views.upgrade() else {
            return;
        };
        let attached = {
            let mut views = views.views.borrow_mut();
            let Some(index) = views.iter().position(|attached| attached.id == self.id) else {
                return;
            };
            views.remove(index)
        };
        attached.view.removeFromSuperview();
        attached.container.removeFromSuperview();
    }
}

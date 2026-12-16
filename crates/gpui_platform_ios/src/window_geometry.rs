//! The size that an iOS window is laid out at and drawn at. This module uses no UIKit, so that
//! its tests run on any platform.

/// The size of a window's view in points, with the scale of the screen that shows the view.
///
/// GPUI lays a window out at its size in points, and the Metal layer of the window draws at its
/// size in pixels. Both come from this geometry, which the window takes from its view: a frame
/// laid out at another size than its drawable shows only in part, or leaves part of the drawable
/// empty.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowGeometry {
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) scale: f32,
}

impl WindowGeometry {
    /// The size of the drawable of the window, in pixels.
    pub(crate) fn drawable_size(self) -> (i32, i32) {
        (
            (self.width * self.scale) as i32,
            (self.height * self.scale) as i32,
        )
    }

    /// Whether a window laid out at this geometry needs a new layout at `other`. Scales that
    /// differ by less than 0.01 count as the same.
    pub(crate) fn differs_from(self, other: Self) -> bool {
        self.width != other.width
            || self.height != other.height
            || (self.scale - other.scale).abs() >= 0.01
    }
}

#[cfg(test)]
mod tests {
    use super::WindowGeometry;

    // An iPhone Duo, unfolded in landscape, and folded in portrait.
    const UNFOLDED: WindowGeometry = WindowGeometry {
        width: 951.,
        height: 669.,
        scale: 3.,
    };
    const FOLDED: WindowGeometry = WindowGeometry {
        width: 466.,
        height: 678.,
        scale: 3.,
    };

    #[test]
    fn the_drawable_has_the_size_of_the_window_in_pixels() {
        assert_eq!(UNFOLDED.drawable_size(), (2853, 2007));
        assert_eq!(FOLDED.drawable_size(), (1398, 2034));
        let split = WindowGeometry {
            width: 375.5,
            height: 667.,
            scale: 2.,
        };
        assert_eq!(split.drawable_size(), (751, 1334));
    }

    #[test]
    fn a_new_size_or_scale_needs_a_new_layout() {
        assert!(!UNFOLDED.differs_from(UNFOLDED));
        assert!(!UNFOLDED.differs_from(WindowGeometry {
            scale: 3.001,
            ..UNFOLDED
        }));
        assert!(UNFOLDED.differs_from(FOLDED));
        assert!(UNFOLDED.differs_from(WindowGeometry {
            width: 669.,
            height: 951.,
            ..UNFOLDED
        }));
        assert!(UNFOLDED.differs_from(WindowGeometry {
            scale: 2.,
            ..UNFOLDED
        }));
    }
}

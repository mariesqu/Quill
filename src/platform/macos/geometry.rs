//! Pure coordinate conversions.
//!
//! macOS has one global desktop measured in points, whatever the scale of
//! each display. Accessibility, Core Graphics and winit put the origin at the
//! top left of the primary display with y growing down; AppKit puts it at the
//! bottom left with y growing up.
//!
//! A [`ScreenRect`] is that top-left space multiplied by one *reference
//! scale*, the scale factor of the overlay window. Shared placement code adds
//! `logical size × overlay scale` to these coordinates, so both sides must
//! use the same factor. Multiplying by each display's own scale would make
//! displays overlap and is never correct here.

use crate::platform::traits::ScreenRect;

/// A rectangle in global points, origin at the top left of the primary display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointRect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl PointRect {
    pub fn new(left: f64, top: f64, width: f64, height: f64) -> Self {
        Self {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    /// From an AppKit rect, whose `y` is its bottom edge measured upwards from
    /// the bottom of the primary display.
    pub fn from_appkit(x: f64, y: f64, width: f64, height: f64, primary_height: f64) -> Self {
        Self::new(x, primary_height - y - height, width, height)
    }

    pub fn from_screen(rect: ScreenRect, reference_scale: f64) -> Self {
        Self {
            left: f64::from(rect.left) / reference_scale,
            top: f64::from(rect.top) / reference_scale,
            right: f64::from(rect.right) / reference_scale,
            bottom: f64::from(rect.bottom) / reference_scale,
        }
    }

    pub fn to_screen(self, reference_scale: f64) -> ScreenRect {
        let scaled = |value: f64| (value * reference_scale).round() as i32;
        ScreenRect {
            left: scaled(self.left),
            top: scaled(self.top),
            right: scaled(self.right),
            bottom: scaled(self.bottom),
        }
    }

    fn overlap_area(&self, other: &Self) -> f64 {
        let width = self.right.min(other.right) - self.left.max(other.left);
        let height = self.bottom.min(other.bottom) - self.top.max(other.top);
        width.max(0.0) * height.max(0.0)
    }

    fn distance_squared(&self, other: &Self) -> f64 {
        let dx = (other.left - self.right)
            .max(self.left - other.right)
            .max(0.0);
        let dy = (other.top - self.bottom)
            .max(self.top - other.bottom)
            .max(0.0);
        dx * dx + dy * dy
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Display {
    pub frame: PointRect,
    /// `frame` without the menu bar and the Dock.
    pub work_area: PointRect,
}

/// The display showing most of `rect`, else the nearest one. An empty rect,
/// such as a caret, has no overlap and is matched by distance.
pub fn display_for(displays: &[Display], rect: PointRect) -> Option<&Display> {
    let by_overlap = displays
        .iter()
        .map(|d| (d.frame.overlap_area(&rect), d))
        .filter(|(area, _)| *area > 0.0)
        .max_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((_, display)) = by_overlap {
        return Some(display);
    }
    displays.iter().min_by(|a, b| {
        a.frame
            .distance_squared(&rect)
            .total_cmp(&b.frame.distance_squared(&rect))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY_HEIGHT: f64 = 900.0;

    fn display(x: f64, y: f64, width: f64, height: f64, menu_bar: f64, dock: f64) -> Display {
        Display {
            frame: PointRect::from_appkit(x, y, width, height, PRIMARY_HEIGHT),
            work_area: PointRect::from_appkit(
                x,
                y + dock,
                width,
                height - menu_bar - dock,
                PRIMARY_HEIGHT,
            ),
        }
    }

    /// A Retina laptop screen (primary), a taller display left of it whose
    /// AppKit origin is below the primary's, and one above it.
    fn desk() -> [Display; 3] {
        [
            display(0.0, 0.0, 1440.0, 900.0, 25.0, 70.0),
            display(-1920.0, -180.0, 1920.0, 1080.0, 25.0, 0.0),
            display(200.0, 900.0, 1280.0, 720.0, 25.0, 0.0),
        ]
    }

    #[test]
    fn appkit_rects_are_flipped_around_the_primary_display() {
        let [primary, left, above] = desk();
        assert_eq!(primary.work_area, PointRect::new(0.0, 25.0, 1440.0, 805.0));
        assert_eq!(left.frame, PointRect::new(-1920.0, 0.0, 1920.0, 1080.0));
        assert_eq!(above.frame, PointRect::new(200.0, -720.0, 1280.0, 720.0));
        assert_eq!(
            above.work_area,
            PointRect::new(200.0, -695.0, 1280.0, 695.0)
        );
    }

    #[test]
    fn a_rect_belongs_to_the_display_showing_most_of_it() {
        let desk = desk();
        let on_left = PointRect::new(-300.0, 950.0, 200.0, 20.0);
        assert_eq!(display_for(&desk, on_left), Some(&desk[1]));
        let mostly_primary = PointRect::new(-10.0, 100.0, 200.0, 20.0);
        assert_eq!(display_for(&desk, mostly_primary), Some(&desk[0]));
        let above = PointRect::new(300.0, -100.0, 50.0, 20.0);
        assert_eq!(display_for(&desk, above), Some(&desk[2]));
    }

    #[test]
    fn carets_and_offscreen_rects_use_the_nearest_display() {
        let desk = desk();
        let caret = PointRect::new(-500.0, 300.0, 0.0, 16.0);
        assert_eq!(display_for(&desk, caret), Some(&desk[1]));
        let off_right = PointRect::new(1500.0, 400.0, 10.0, 10.0);
        assert_eq!(display_for(&desk, off_right), Some(&desk[0]));
        assert_eq!(display_for(&[], caret), None);
    }

    #[test]
    fn screen_rects_scale_every_display_by_the_same_reference() {
        let [_, left, above] = desk();
        let scaled = left.frame.to_screen(2.0);
        assert_eq!(
            (scaled.left, scaled.top, scaled.right, scaled.bottom),
            (-3840, 0, 0, 2160)
        );
        for scale in [1.0, 2.0] {
            let there = above.work_area.to_screen(scale);
            assert_eq!(PointRect::from_screen(there, scale), above.work_area);
        }
    }
}

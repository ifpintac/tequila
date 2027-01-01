//! Where in a window something is being dragged to, or was dropped.
//!
//! While files are dragged in from another program the windowing library
//! says that they are, and which, but not where: neither Windows nor a Mac
//! sends the window pointer moves during such a drag, so the last position
//! egui knows is from before it began. The system itself always knows where
//! the pointer is, and is asked here.

/// Where the pointer is, in the window `ctx` is drawing. The last position
/// egui saw where the system does not say.
pub fn in_window(ctx: &egui::Context) -> Option<egui::Pos2> {
    let (seen, inner, native) = ctx.input(|i| (i.pointer.latest_pos(), i.viewport().inner_rect, i.viewport().native_pixels_per_point));
    match (on_screen(), inner) {
        (Some(screen), Some(inner)) => Some(place(screen, units(ctx.pixels_per_point(), native), inner.min)),
        _ => seen,
    }
}

/// How many of the system's units go to one of egui's points: a Mac counts
/// in points of its own, which only Tequila's interface size changes;
/// Windows in pixels.
fn units(pixels_per_point: f32, native: Option<f32>) -> f32 {
    if cfg!(target_os = "macos") {
        pixels_per_point / native.unwrap_or(pixels_per_point)
    } else {
        pixels_per_point
    }
}

/// A position on the screen, in a window whose contents begin at `inner`.
fn place(screen: [f32; 2], units: f32, inner: egui::Pos2) -> egui::Pos2 {
    egui::pos2(screen[0] / units, screen[1] / units) - inner.to_vec2()
}

/// The pointer on the whole desktop, from the top left of the main display.
#[cfg(target_os = "macos")]
fn on_screen() -> Option<[f32; 2]> {
    use std::ffi::c_void;
    #[repr(C)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGEventCreate(source: *const c_void) -> *const c_void;
        fn CGEventGetLocation(event: *const c_void) -> Point;
        fn CFRelease(object: *const c_void);
    }
    // SAFETY: an event made from no source holds the pointer's position as
    // it is now; it is checked for null, and let go of once read.
    unsafe {
        let event = CGEventCreate(std::ptr::null());
        if event.is_null() {
            return None;
        }
        let at = CGEventGetLocation(event);
        CFRelease(event);
        Some([at.x as f32, at.y as f32])
    }
}

#[cfg(windows)]
fn on_screen() -> Option<[f32; 2]> {
    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetCursorPos(point: *mut Point) -> i32;
    }
    let mut at = Point::default();
    // SAFETY: the call fills in the point it is given, which outlives it.
    (unsafe { GetCursorPos(&mut at) } != 0).then_some([at.x as f32, at.y as f32])
}

#[cfg(not(any(windows, target_os = "macos")))]
fn on_screen() -> Option<[f32; 2]> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_on_the_screen_is_placed_in_the_window() {
        // A window whose contents begin at 100, 60 of egui's own points.
        let inner = egui::pos2(100.0, 60.0);
        assert_eq!(place([300.0, 200.0], 1.0, inner), egui::pos2(200.0, 140.0));
        // An interface drawn half as large again: egui's points are larger,
        // so there are fewer of them to the same place.
        assert_eq!(place([300.0, 150.0], 1.5, inner), egui::pos2(100.0, 40.0));
        // A window on a display to the left of the main one.
        assert_eq!(place([-900.0, 200.0], 1.0, egui::pos2(-1200.0, 0.0)), egui::pos2(300.0, 200.0));
    }

    #[test]
    fn a_mac_counts_in_points_and_windows_in_pixels() {
        // A display of two pixels to a point, the interface at 125%.
        let units = units(2.5, Some(2.0));
        assert_eq!(units, if cfg!(target_os = "macos") { 1.25 } else { 2.5 });
    }

    /// The system answers where there is a display to have a pointer on; a
    /// build machine may have none, so only that asking is safe is checked.
    #[test]
    fn asking_the_system_does_no_harm() {
        if let Some([x, y]) = on_screen() {
            assert!(x.is_finite() && y.is_finite());
        }
    }
}

// TEQUILA PATCH: whether finished frames are put up (see `TEQUILA-PATCH.md`).

use std::sync::atomic::{AtomicBool, Ordering};

static PRESENTING: AtomicBool = AtomicBool::new(true);

/// Whether the windows' finished frames go to the screen, as they do unless
/// told otherwise. While they do not, the application is updated and drawn as
/// ever, and the windows keep the last picture put up: for a screen that is
/// off, where putting one up only keeps the graphics card from other work.
/// Ask for a repaint when setting it again.
pub fn set_presenting(presenting: bool) {
    PRESENTING.store(presenting, Ordering::Relaxed);
}

/// What [`set_presenting`] last said.
pub fn presenting() -> bool {
    PRESENTING.load(Ordering::Relaxed)
}

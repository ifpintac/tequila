//! Whether the screen is on, so that no picture is put up while it is off.
//!
//! With the window drawn by the NVIDIA card that renders, every picture put
//! up while the screen was off kept the driver from taking other work for a
//! quarter of a second and more: a final render of the Headphones on Tequila's
//! renderer on the graphics card, left to itself, took 40 s in place of 13.5 s
//! once the screen had gone off, the card idle for most of it (`docs/07` 2.6
//! item 12). The window goes on being updated, so renders, scripts and
//! autosaves do too; what it looks like now is put up when the screen is back.

use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};

/// As Windows last said. On until it says otherwise, and always elsewhere.
static ON: AtomicBool = AtomicBool::new(true);

/// Whether a frame is put up: while the screen is on, and whenever somebody
/// is at the window - should Windows have it wrong, a window that answers
/// nothing would be worse than a slow render.
fn puts_up(on: bool, somebody: bool) -> bool {
    on || somebody
}

/// Before each frame, with whether the keyboard or the mouse did anything in
/// the window since the last.
pub fn before_frame(somebody: bool) {
    eframe::set_presenting(puts_up(ON.load(Ordering::Relaxed), somebody));
}

/// Follow the screen from now on, for the window of `ctx`.
#[cfg(windows)]
pub fn watch(ctx: &egui::Context) {
    if let Err(code) = windows::watch(ctx.clone()) {
        eprintln!("Tequila cannot tell when the screen is off (error {code})");
    }
}

#[cfg(not(windows))]
pub fn watch(_ctx: &egui::Context) {}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(PartialEq)]
    struct Guid(u32, u16, u16, [u8; 8]);

    /// GUID_SESSION_DISPLAY_STATUS: the screen this session is shown on. Not
    /// the computer's own (GUID_CONSOLE_DISPLAY_STATE), which is off while
    /// somebody works on it from another computer.
    const SESSION_DISPLAY_STATUS: Guid = Guid(0x2b84_c20e, 0xad23, 0x4ddf, [0x93, 0xdb, 0x05, 0xff, 0xbd, 0x7e, 0xfc, 0xa5]);
    const DEVICE_NOTIFY_CALLBACK: u32 = 2;
    const PBT_POWERSETTINGCHANGE: u32 = 0x8013;

    #[repr(C)]
    struct PowerSetting {
        guid: Guid,
        length: u32,
        data: u32,
    }

    #[repr(C)]
    struct Subscription {
        callback: unsafe extern "system" fn(*mut c_void, u32, *const PowerSetting) -> u32,
        context: *mut c_void,
    }

    #[link(name = "powrprof")]
    extern "system" {
        fn PowerSettingRegisterNotification(setting: *const Guid, flags: u32, recipient: *const Subscription, handle: *mut *mut c_void) -> u32;
    }

    /// Whether the screen is on, where that is what `setting` says: 0 is off,
    /// 1 on and 2 dimmed.
    fn said(event: u32, setting: &PowerSetting) -> Option<bool> {
        (event == PBT_POWERSETTINGCHANGE && setting.guid == SESSION_DISPLAY_STATUS && setting.length == 4).then_some(setting.data != 0)
    }

    unsafe extern "system" fn changed(context: *mut c_void, event: u32, setting: *const PowerSetting) -> u32 {
        // SAFETY: Windows hands over the setting that changed, whole, for
        // this call; the context is the one `watch` leaked.
        let (setting, ctx) = unsafe { (setting.as_ref(), &*context.cast::<egui::Context>()) };
        if let Some(on) = setting.and_then(|setting| said(event, setting)) {
            if !ON.swap(on, Ordering::Relaxed) && on {
                // What the window looks like by now.
                ctx.request_repaint();
            }
        }
        0
    }

    /// Windows says how the screen is at once, and then at every change, on
    /// a thread of its own. For as long as the program runs, so neither the
    /// context nor the handle is let go of.
    pub fn watch(ctx: egui::Context) -> Result<(), u32> {
        let subscription = Subscription { callback: changed, context: Box::into_raw(Box::new(ctx)).cast() };
        let mut handle = std::ptr::null_mut();
        // SAFETY: the subscription is read during the call, and what it
        // points to is never freed.
        match unsafe { PowerSettingRegisterNotification(&SESSION_DISPLAY_STATUS, DEVICE_NOTIFY_CALLBACK, &subscription, &mut handle) } {
            0 => Ok(()),
            code => Err(code),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_a_screen_that_is_off_is_off() {
            let setting = |guid, data| PowerSetting { guid, length: 4, data };
            for (data, on) in [(0, false), (1, true), (2, true)] {
                assert_eq!(said(PBT_POWERSETTINGCHANGE, &setting(SESSION_DISPLAY_STATUS, data)), Some(on), "state {data}");
            }
            // Another setting, and another event, say nothing of it.
            assert_eq!(said(PBT_POWERSETTINGCHANGE, &setting(Guid(1, 2, 3, [0; 8]), 0)), None);
            assert_eq!(said(0x0a, &setting(SESSION_DISPLAY_STATUS, 0)), None);
        }

        #[test]
        fn windows_takes_the_request() {
            assert_eq!(watch(egui::Context::default()), Ok(()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_somebody_uses_is_never_left_as_it_was() {
        assert!(puts_up(true, false) && puts_up(true, true) && puts_up(false, true));
        assert!(!puts_up(false, false), "pictures go to a screen that is off");
    }
}

//! A laptop with two graphics cards draws a program's window with the one in
//! its processor, unless the program asks for the other: two words exported
//! from its file, which the drivers read before it starts (`build.rs` has the
//! linker export them). On a Core i9-14900HX and an RTX 4070 with a 3200 x
//! 2000 screen, turning the Headphones sample in the Solid view drew 20
//! pictures a second with the processor's and the screen's 165 with the
//! RTX's (`docs/07` 2.6 item 12). A computer with one card, and any but
//! Windows, reads neither.

/// For NVIDIA's driver.
#[no_mangle]
#[used]
#[allow(non_upper_case_globals)]
pub static NvOptimusEnablement: u32 = 1;

/// For AMD's.
#[no_mangle]
#[used]
#[allow(non_upper_case_globals)]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

#[cfg(test)]
mod tests {
    use std::ffi::{c_char, c_void};

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *const u32;
    }

    /// The drivers look in the program's list of exports, which an
    /// executable has none of unless the linker is told: without it the two
    /// words are in the program and nobody finds them.
    #[test]
    fn the_program_asks_for_the_fast_graphics_card() {
        for name in [c"NvOptimusEnablement", c"AmdPowerXpressRequestHighPerformance"] {
            // SAFETY: the module is this program, which stays loaded; the
            // address, if there is one, is one of the words above.
            let asked = unsafe {
                let word = GetProcAddress(GetModuleHandleW(std::ptr::null()), name.as_ptr());
                (!word.is_null()).then(|| *word)
            };
            assert_eq!(asked, Some(1), "{name:?} is not exported");
        }
    }
}

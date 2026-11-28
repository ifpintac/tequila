# Tequila's change to wgpu-hal 30.0.1

Tequila's renderer on the graphics card (`crates/tequila-render-gpu`) is held
to the processor's arithmetic: its kernels carry sums in two floats, round
their logarithms, powers and arctangents correctly, and correct quotients and
roots by their remainders, so that a path on the card is the processor's path
(`docs/07` §3). That needs IEEE arithmetic. Vulkan gives it; Metal does not by
default.

wgpu-hal compiles every Metal shader with a fresh `MTLCompileOptions`, whose
defaults are fast math: division to 2.5 ulps, `metal::fast` logarithms,
powers and arctangents, reassociation (which turns a two-float sum's error
term into nought), and no NaN or infinity. wgpu offers no way to change it
(upstream issue gfx-rs/wgpu#10867). On an M3 Max, main at 659d8ae failed 15
of the card's differential tests this way, as GitHub's macos-15 job did.

The change, in `src/metal/device.rs` (marked "TEQUILA PATCH"): the options
for a shader compiled from naga's output ask for `MTLMathModeSafe` and
`MTLMathFloatingPointFunctionsPrecise` on macOS 15 and later, and
`fastMathEnabled = NO` before (its deprecated equivalent). Precise functions
were measured against fast ones with safe arithmetic: the precise ones pass
more of the differential tests (fast ones broke the graphs' and OpenPBR's).

The example targets were dropped from `Cargo.toml` because their files are
not vendored; the library is otherwise upstream's, unchanged. Licence: MIT OR
Apache-2.0 (the texts in `LICENSE.MIT` and `LICENSE.APACHE`). Only wgpu 30,
the GPU renderer's, is patched; the app's viewport is on wgpu 22, from
crates.io.

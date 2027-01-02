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

Safe math still lets Metal fuse a multiply and an add into one rounding
(`a * b + c` as `fma`). Measured on the M3 Max: 20% of 100,000 random
`a * b + c` came back fused, none rounded twice. The processor rounds twice,
and whether the compiler fuses depends on the code around the sum, so a
scene's trimmed kernel and the whole kernel could disagree by one sample
(four parity scenes did, at 16 to 31 pixels). So the same patch puts
`#pragma METAL fp contract(off)` in front of naga's source on macOS 15 and
later (Metal 3.2): afterwards all 100,000 rounded twice, and an `fma()` the
shader writes itself is still fused.

A second change, in `src/metal/conv.rs` (marked "TEQUILA PATCH"): the
descriptor of an acceleration structure leaves a buffer it is not given unset,
where upstream unwraps it and panics. Tequila asks the driver what a scene's
structures take before it makes any buffer of them
(`crates/tequila-render-gpu/src/memory.rs`), which Vulkan allows, and on Metal
every scene failed to be set up on the card. Metal reads no buffer to give
sizes: on an M3 Max (macOS 27) meshes of 1 to 2,000,000 triangles and scenes
of 1 to 1,000 instances have the same sizes with their buffers and without,
Metal's own API validation silent. Building is as it was: wgpu always gives
the buffers there, and for its own size queries a stand-in.

The example targets were dropped from `Cargo.toml` because their files are
not vendored; the library is otherwise upstream's, unchanged. Licence: MIT OR
Apache-2.0 (the texts in `LICENSE.MIT` and `LICENSE.APACHE`). Only wgpu 30,
the GPU renderer's, is patched; the app's viewport is on wgpu 22, from
crates.io.

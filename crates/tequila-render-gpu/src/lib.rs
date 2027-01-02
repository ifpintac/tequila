//! Tequila's renderer on the graphics card (`docs/07-OWN-GPU-RENDERER.md`).
//!
//! Through wgpu: Vulkan on Windows and Linux, Metal on the Mac. Rays are
//! traced by the card's ray queries, or on a card without them by the
//! kernel's own walk of a tree made on the processor ([`tree`]). The kernels
//! are hand-written WGSL in `src/wgsl/`, one file per
//! module, each checked against its Rust twin in the processor renderer:
//! the processor renderer stays the reference, and a card picture is right
//! when it is the processor's picture.
//!
//! What is here so far (R2.1-R2.4):
//! - [`device`]: choosing the adapter, what it must have, and why one was
//!   refused.
//! - [`shader`]: the WGSL modules and the step that joins a module to the
//!   ones it includes.
//! - [`tables`]: the read-only tables every kernel shares, at
//!   `@group(1)`: the Sobol′ sampler's, the GGX energy tables and the
//!   sheen's.
//! - [`material`]: a material as the card reads it, for the OpenPBR stack in
//!   `openpbr.wgsl` (R3: so far its opaque part).
//! - [`program`]: a material's graph as the card runs it (R3, stage 1): its
//!   compiled program lowered to the bytecode `program.wgsl` interprets,
//!   the nodes of `nodes.wgsl`, and the height bump; what the card cannot
//!   run yet it refuses, and says why.
//! - [`harness`]: running a WGSL function over a buffer of inputs, which is
//!   how every port is tested against the Rust it was ported from.
//! - [`scene`]: a snapshot's triangles, acceleration structures and the
//!   records a hit leads back to (R2.1), their layouts held to the WGSL's
//!   by test (R2.2).
//! - [`tree`]: the shapes as a tree of boxes, for a card that cannot trace
//!   rays in hardware (R5.1).
//! - [`check`]: a kernel's first picture on a kind of card Tequila has not
//!   been tried on, held against the processor's (R5.3).
//! - [`lights`]: the scene's analytic lamps and the way the processor
//!   chooses one, as `LightSet` built it (R3).
//! - [`emitters`]: the scene's glowing triangles as lights, the tree of
//!   them as `Emitters` built it (R3).
//! - [`cutaways`]: the scene's cutaway volumes, which every walk's query
//!   steps past, their caps met (R3).
//! - [`textures`]: the pictures a scene's programs sample, every level as
//!   `tequila-texture` keeps it, for `textures.wgsl` to filter as `mip.rs`
//!   does (R3).
//! - [`environment`] and [`transport`]: the transport (R2.5, R3), opaque
//!   OpenPBR surfaces under the environment and the lamps, on a shadow
//!   catcher's floor, the processor's path draw for draw, its samples
//!   accumulated by the processor's `Framebuffer`.
//! - [`variants`]: the transport kernel built with only the parts a scene
//!   uses, which the driver compiles in a fraction of the whole kernel's
//!   time, and gives the whole kernel's picture.
//! - [`passes`]: a render's passes and light groups, kept by a kernel of
//!   their own (R4).
//! - [`differences`]: what of a render the card would make otherwise than
//!   the processor, gathered before anything is uploaded, for an
//!   application to give such a render to the processor (R4.2).

pub mod check;
pub mod cutaways;
pub mod device;
pub mod differences;
pub mod emitters;
pub mod environment;
pub mod harness;
pub mod lanes;
pub mod lights;
pub mod material;
pub mod memory;
pub mod passes;
pub mod photons;
pub mod program;
pub mod scene;
pub mod shader;
pub mod tables;
pub mod textures;
pub mod transport;
pub mod tree;
pub mod variants;

pub use device::{GpuDevice, Needs};

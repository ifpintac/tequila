//! What of a render the card would make otherwise than the processor
//! (`docs/07` R4.2), gathered before anything is uploaded: the refusals and
//! limits the renderer says at its first pass, and what of the frame its
//! buffers cannot hold. An application hands such a render to the processor
//! instead, since a picture the card would make otherwise is not the card's
//! to make. Empty, the card's picture is the processor's.

use tequila_render_core::camera::Camera;
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_core::settings::IntegratorConfig;

use crate::textures::CardPictures;
use crate::transport::{camera_limits, floor_limits, glass_limits, lower_programs_with, part_limits, pictures_on, PixelSums};

/// One way the card would render a scene otherwise than the processor.
#[derive(Clone, Debug, PartialEq)]
pub struct Difference {
    /// The material it is about, by its index in the scene's materials,
    /// where it is about one.
    pub material: Option<usize>,
    /// What, in a sentence: "its Wave Texture node is not on the card yet".
    pub what: String,
}

/// Each way the card, with `limits`, would render a `width` by `height`
/// frame of `scene` from `camera` under `config` otherwise than the
/// processor: what each material's graph asks that the card does not run
/// (`crate::program::lower`), each of the `*_limits`, and a frame too large
/// for the card's buffers.
pub fn differences(scene: &SceneSnapshot, camera: &Camera, config: &IntegratorConfig, limits: &wgpu::Limits, width: usize, height: usize) -> Vec<Difference> {
    let mut found = Vec::new();
    let pictures = CardPictures::of(scene);
    for (index, lowered) in lower_programs_with(scene, pictures_on(&pictures, limits)).into_iter().enumerate() {
        if let Err(refusal) = lowered {
            found.push(Difference { material: Some(index), what: refusal.to_string() });
        }
    }
    let said = floor_limits(scene, config)
        .into_iter()
        .chain(crate::lights::lamp_limits(scene, config))
        .chain(glass_limits(scene, config))
        .chain(crate::textures::texture_limits(scene, config))
        .chain(part_limits(scene, config))
        .chain(camera_limits(camera, config));
    found.extend(said.map(|what| Difference { material: None, what: what.to_string() }));
    // Each pixel's sums are on the card for the whole pass
    // (`GpuRenderer::render_pass`), in one buffer.
    let bytes = (width as u64) * (height as u64) * std::mem::size_of::<PixelSums>() as u64;
    let most = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
    if bytes > most {
        found.push(Difference {
            material: None,
            what: format!("a {width} by {height} picture takes {} MB on the card, more than the {} MB it binds", bytes.div_ceil(1 << 20), most / (1 << 20)),
        });
    }
    if config.floor_reflection_only {
        found.push(Difference { material: None, what: "the floor's reflection alone is the processor's to make".to_string() });
    }
    found
}

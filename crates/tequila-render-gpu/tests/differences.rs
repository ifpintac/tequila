//! What of a render the card would make otherwise than the processor, said
//! before anything is uploaded (`tequila_render_gpu::differences`, `docs/07`
//! R4.2): nothing for the parity set, which the card renders as the
//! processor does (`tests/parity.rs` holds it to that); what the card
//! leaves out where a render asks it; and a frame too large for the card's
//! buffers. No card is needed: the card's limits are given.

use tequila_render_gpu::differences::differences;
use tequila_scene::parity;
use tequila_scene::snapshot::snapshot;

/// A card's buffers as a desktop card's driver gives them: two gigabytes a
/// binding.
fn limits() -> wgpu::Limits {
    wgpu::Limits { max_storage_buffer_binding_size: 2 << 30, max_buffer_size: 2 << 30, ..wgpu::Limits::default() }
}

fn snapshot_of(name: &str) -> (tequila_render_core::scene::SceneSnapshot, tequila_render_core::camera::Camera, tequila_render_core::settings::IntegratorConfig) {
    let scene = parity::scene(name).expect("the parity set has it");
    let document = scene.document();
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut snap, _) = snapshot(&document, environment, &mut scene.cache());
    snap.background = parity::background(&document);
    (snap, scene.camera(&document), parity::config(&document))
}

#[test]
fn the_parity_set_has_none() {
    for scene in parity::SET {
        let (snap, camera, config) = snapshot_of(scene.name);
        let found = differences(&snap, &camera, &config, &limits(), scene.width, scene.height);
        assert!(found.is_empty(), "{}: {found:?}", scene.name);
    }
}

#[test]
fn what_the_card_leaves_out_is_said() {
    let (snap, camera, mut config) = snapshot_of("grey_product");
    config.caustics = true;
    assert!(differences(&snap, &camera, &config, &limits(), 64, 48).is_empty(), "the card traces caustic photons");
    config.caustics_method = tequila_render_core::settings::CausticsMethod::Manifold;
    let found = differences(&snap, &camera, &config, &limits(), 64, 48);
    assert!(found.iter().any(|d| d.material.is_none() && d.what.contains("caustic")), "{found:?}");
    config.caustics = false;
    // Its pixels' sums and guides are 80 bytes each: 2 GiB holds about 26
    // million.
    let found = differences(&snap, &camera, &config, &limits(), 10_000, 10_000);
    assert!(found.iter().any(|d| d.what.starts_with("a 10000 by 10000 picture takes")), "{found:?}");
    assert!(differences(&snap, &camera, &config, &limits(), 3840, 2160).is_empty(), "a 4K picture fits");
}

/// A card that walks trees holds them in one buffer; one that traces rays in
/// hardware has the driver's structures, whatever they take.
#[test]
fn shapes_too_large_for_one_buffer_are_said() {
    let (snap, camera, config) = snapshot_of("grey_product");
    let small = wgpu::Limits { max_storage_buffer_binding_size: 64 << 10, ..limits() };
    let said = |limits: &wgpu::Limits| differences(&snap, &camera, &config, limits, 16, 16).iter().any(|d| d.what.starts_with("its shapes take about"));
    assert!(said(&small));
    assert!(!said(&wgpu::Limits { max_tlas_instance_count: 1 << 20, ..small }));
    assert!(!said(&limits()));
}

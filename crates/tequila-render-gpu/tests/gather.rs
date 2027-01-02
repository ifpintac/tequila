//! The light the product sends onto the floor, traced by the workgroup
//! together (`gather.wgsl`, `docs/07` §2.6 item 33), makes the picture the
//! kernel does that traces it lane by lane, to the bit: the same paths and
//! the same draws, whichever lane works them out, and each pixel's samples
//! added up in the same order. Every card is asked, the ones that keep to
//! the plain kernel too (`device::gathers`).

use tequila_render_core::camera::Camera;
use tequila_render_core::framebuffer::{Framebuffer, Pixel};
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::shader;
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_render_gpu::variants::KernelFeatures;
use tequila_scene::parity;
use tequila_scene::snapshot::{snapshot, MeshCache};
use tequila_scene::SceneDocument;

fn bits(p: &Pixel) -> [u32; 10] {
    [
        p.sum.r.to_bits(),
        p.sum.g.to_bits(),
        p.sum.b.to_bits(),
        p.background_sum.r.to_bits(),
        p.background_sum.g.to_bits(),
        p.background_sum.b.to_bits(),
        p.coverage_sum.to_bits(),
        p.clamped_energy.to_bits(),
        p.samples,
        (p.sum_squared_luminance as f32).to_bits(),
    ]
}

/// Parity scene `name`'s picture gathered and lane by lane.
fn the_same_picture(name: &str) {
    let scene = parity::scene(name).expect("the parity set has it");
    let document = scene.document();
    let camera = scene.camera(&document);
    gathered_is_alone(name, &document, &mut scene.cache(), camera, scene.seed, (scene.width, scene.height, scene.samples.min(32)));
}

/// `document`'s picture gathered and lane by lane, with the processor
/// adding the samples up and on the card, drawn whole and in dispatches of
/// a few rows, whose lanes run out of samples at different times.
fn gathered_is_alone(name: &str, document: &SceneDocument, cache: &mut MeshCache, camera: Camera, scene_seed: u32, (width, height, samples): (usize, usize, u32)) {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut snapshot, _) = snapshot(document, environment, cache);
    snapshot.background = parity::background(document);
    let settings = FrameSettings {
        camera,
        config: parity::config(document),
        scene_seed,
        reject_fireflies: true,
        clamp_direct: None,
        clamp_indirect: None,
    };
    let mut renderer = GpuRenderer::new(gpu, &snapshot);
    renderer.set_split(false);
    let kernel = renderer.kernel;
    assert!(kernel.contains(KernelFeatures::PRODUCT_LIGHT), "{name}: no light from the product onto its floor ({})", kernel.names());
    let whole = (width * height) as u64 * samples as u64;
    let mut draw = |gathered: bool, on_card: bool, work: u64| {
        let source = || if gathered { shader::gathered_source("transport") } else { shader::source("transport") };
        renderer.set_kernel_edited(kernel, &|_| source());
        renderer.accumulate_on_card = on_card;
        renderer.set_dispatch_work(work);
        let mut frame = Framebuffer::new(width, height);
        renderer.render_pass(&mut frame, &settings, samples);
        frame
    };
    for on_card in [false, true] {
        let alone = draw(false, on_card, whole);
        let light: f32 = alone.pixels().iter().map(|p| p.mean()).map(|c| c.r + c.g + c.b).sum();
        assert!(light > 0.0, "{name}: the picture is drawn");
        for (cut, work) in [("whole", whole), ("cut finely", 2 * width as u64)] {
            let gathered = draw(true, on_card, work);
            let apart = alone.pixels().iter().zip(gathered.pixels()).filter(|(a, b)| bits(a) != bits(b)).count();
            assert_eq!(apart, 0, "{name}: {apart} of {} pixels are another picture gathered ({cut}, on the card: {on_card})", width * height);
        }
    }
}

macro_rules! gathered {
    ($($test:ident: $scene:expr),* $(,)?) => {$(
        #[test]
        fn $test() {
            the_same_picture($scene);
        }
    )*};
}

gathered! {
    a_lamp_in_the_product_gathered: "product_light",
    the_product_on_its_floor_gathered: "product_floor",
    every_look_over_a_lit_floor_gathered: "looks_over_a_lit_floor",
}

/// The sample product: its materials worked out at each hit, bumps among
/// them, on both sides of the queue.
#[test]
fn the_headphones_gathered() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let camera = document.cameras.active().camera;
    gathered_is_alone("the Headphones", &document, &mut MeshCache::new(), camera, 2, (192, 108, 16));
}

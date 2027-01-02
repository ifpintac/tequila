//! A window of a larger frame drawn alone (`transport.rs`'s `Window`), as a
//! render's region is: the whole frame's pixels, to the bit.

use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer, KeptPixels, Window};
use tequila_scene::parity;
use tequila_scene::snapshot::{snapshot, MeshCache};

#[test]
fn a_window_is_the_whole_frames_pixels() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (width, height, samples) = (160, 90, 24);
    let window = Window { x: 51, y: 22, width, height };
    // Glass whose lens is open, a floor, a backplate: what reads where a
    // pixel is.
    for name in ["cut_glass", "shallow_focus", "backplate"] {
        let scene = parity::scene(name).unwrap_or_else(|| panic!("the parity set has {name}"));
        let document = scene.document();
        let mut environments = tequila_scene::environment::EnvironmentCache::new();
        let environment = environments.environment(&document.environment);
        let (mut snap, _) = snapshot(&document, environment, &mut MeshCache::new());
        snap.background = parity::background(&document);
        let mut settings = FrameSettings { camera: scene.camera(&document), config: parity::config(&document), scene_seed: scene.seed, reject_fireflies: true, clamp_direct: None, clamp_indirect: None };
        let renderer = GpuRenderer::new(gpu.clone(), &snap);
        let mut whole = Framebuffer::new(width, height);
        renderer.render_pass(&mut whole, &settings, samples);
        let mut part = Framebuffer::new(61, 47);
        let mut kept = KeptPixels::of(window);
        renderer.render_pass_kept(&mut kept, &mut part, &settings, 7, false, false);
        renderer.render_pass_kept(&mut kept, &mut part, &settings, samples - 7, true, false);
        let bits = |p: &tequila_render_core::framebuffer::Pixel| {
            [p.sum.r, p.sum.g, p.sum.b, p.background_sum.r, p.coverage_sum, p.albedo_sum.g, p.normal_sum.x, p.normal_sum.y].map(f32::to_bits)
        };
        for y in 0..part.height {
            for x in 0..part.width {
                let (a, b) = (part.pixel(x, y), whole.pixel(window.x + x, window.y + y));
                assert_eq!((a.samples, bits(a)), (b.samples, bits(b)), "{name} at {x}, {y}");
            }
        }
        // Settling, the window's own pixels alone are judged: every one has
        // settled or holds them all.
        settings.config.adaptive_sampling_threshold = 0.05;
        let mut kept = KeptPixels::of(window);
        let mut part = Framebuffer::new(61, 47);
        renderer.render_pass_kept(&mut kept, &mut part, &settings, 96, true, true);
        let settled = part.pixels().iter().filter(|p| p.retired).count();
        assert!(part.pixels().iter().all(|p| p.retired || p.samples == 96));
        assert!(settled > 0, "{name}: none settled");
        assert_eq!(kept.settled(), Some(settled as f32 / (61.0 * 47.0)));
    }
}

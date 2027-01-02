//! A walk under a surface or through a medium takes its steps on the spot
//! (`docs/07` §2.6 item 24): the same picture as a step to each turn of the
//! path's loop, to the bit, and faster.

use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_scene::snapshot::{snapshot, MeshCache};

/// The Headphones with their parts in `presets` in turn, from the
/// document's camera.
fn headphones_in(presets: &[&str]) -> (SceneSnapshot, FrameSettings) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    let mut document = tequila_format::load(&path).expect("the Headphones sample loads").document;
    let (entries, _) = tequila_format::library::read_directory(&tequila_format::library::standard_directory());
    let keys: Vec<_> = document.materials.keys().collect();
    for (key, name) in keys.iter().zip(presets.iter().cycle()) {
        let entry = entries.iter().find(|e| e.name == *name).unwrap_or_else(|| panic!("no preset is called {name}"));
        document.materials.insert_with_key(*key, entry.definition());
    }
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut scene, _) = snapshot(&document, environment, &mut MeshCache::new());
    scene.background = environments.background(&document.environment);
    let mut config = document.lighting.config();
    config.adaptive_sampling_threshold = 0.0;
    let camera = document.cameras.active().camera;
    (scene, FrameSettings { camera, config, scene_seed: 7, reject_fireflies: true, clamp_direct: None, clamp_indirect: None })
}

/// The scene's renderer as it is, and with each step of a walk a turn of the
/// path's loop.
fn both_ways(scene: &SceneSnapshot, settings: &FrameSettings, width: usize, height: usize) -> Option<[GpuRenderer; 2]> {
    let as_it_is = GpuRenderer::new(device::for_test(Needs::RayQueries)?, scene);
    let mut by_turns = GpuRenderer::new(device::for_test(Needs::RayQueries)?, scene);
    let parts = by_turns.kernel_now() | by_turns.frame_features(settings, width, height);
    by_turns.set_kernel_edited(parts, &|source| {
        let line = source.lines().find(|l| l.starts_with("const WALK_RUN: u32 = ")).expect("the kernel says how many steps a walk takes at once").to_string();
        source.replacen(&line, "const WALK_RUN: u32 = 0u;", 1)
    });
    Some([as_it_is, by_turns])
}

#[test]
fn a_walk_taken_on_the_spot_is_the_walk_a_step_at_a_time() {
    let (scene, settings) = headphones_in(&["Silicone Keypad White", "Diffuser White", "Silicone Pad Translucent", "Milk Whole", "POM White"]);
    let (width, height) = (160, 90);
    let Some(ways) = both_ways(&scene, &settings, width, height) else { return };
    let [a, b] = ways.map(|renderer| {
        let mut frame = Framebuffer::new(width, height);
        renderer.render_pass(&mut frame, &settings, 32);
        frame
    });
    let bits = |f: &Framebuffer| f.pixels().iter().map(|p| [p.sum.r.to_bits(), p.sum.g.to_bits(), p.sum.b.to_bits()]).collect::<Vec<_>>();
    let apart = bits(&a).iter().zip(&bits(&b)).filter(|(a, b)| a != b).count();
    assert_eq!(apart, 0, "of {} pixels", width * height);
    assert!(a.pixels().iter().any(|p| p.sum.r > 0.0), "a black picture");
}

/// What a sample of each waxy preset costs, all the Headphones in it, at
/// 1920 x 1080 as the kernel is and with a step to a turn, taking turns,
/// `TEQUILA_ROUNDS` (3) times. The first is to be a good deal faster: a step
/// to a turn, the lanes beside a walk wait for every one of them.
#[test]
#[ignore]
fn what_a_walk_costs() {
    let rounds: usize = std::env::var("TEQUILA_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let (width, height, samples) = (1920, 1080, 8);
    for preset in ["Silicone Keypad White", "Diffuser White", "POM White", "Silicone Pad Translucent"] {
        let (scene, settings) = headphones_in(&[preset]);
        let Some(ways) = both_ways(&scene, &settings, width, height) else { return };
        for renderer in &ways {
            renderer.render_pass(&mut Framebuffer::new(width, height), &settings, 2);
        }
        let mut least = [f64::MAX; 2];
        for round in 0..rounds {
            for turn in 0..2 {
                let which = (round + turn) % 2;
                let mut frame = Framebuffer::new(width, height);
                let started = std::time::Instant::now();
                ways[which].render_pass(&mut frame, &settings, samples);
                least[which] = least[which].min(1e9 * started.elapsed().as_secs_f64() / (width * height) as f64 / samples as f64);
            }
        }
        eprintln!("{preset}: {:.1} ns a sample, {:.1} with a step to a turn", least[0], least[1]);
        assert!(least[0] * 1.2 < least[1], "{preset}: walks on the spot save too little");
    }
}

//! Every parity scene's picture as a number, for holding a change to the
//! kernel to the picture before it, to the bit, over everything the parity
//! set covers and in minutes: the parity set itself says whether the card's
//! picture is the processor's, which takes an hour once the kernel has
//! changed. By hand, on each of the two builds, and the two lists compared:
//! `cargo test --test fingerprints -- --ignored --nocapture`, with
//! `TEQUILA_SCENES` some of the scenes, a comma between them, and
//! `TEQUILA_FINGERPRINTS` a file for the list.

use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_scene::parity;
use tequila_scene::snapshot::snapshot;

/// How many kernels are built at a time: a cold one takes gigabytes.
const AT_A_TIME: usize = 3;

#[test]
#[ignore]
fn the_pictures_of_the_parity_set() {
    if device::for_test(Needs::RayQueries).is_none() {
        return;
    }
    let wanted = std::env::var("TEQUILA_SCENES").ok();
    let scenes: Vec<_> = parity::SET.iter().filter(|s| wanted.as_ref().is_none_or(|w| w.split(',').any(|n| n.trim() == s.name))).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let lines = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|threads| {
        for _ in 0..AT_A_TIME {
            threads.spawn(|| {
                while let Some(scene) = scenes.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let gpu = device::for_test(Needs::RayQueries).expect("the card");
                    let line = format!("{} {:016x}", scene.name, fingerprint(gpu, scene));
                    eprintln!("{line}");
                    lines.lock().unwrap().push(line);
                }
            });
        }
    });
    let mut lines = lines.into_inner().unwrap();
    lines.sort();
    assert_eq!(lines.len(), scenes.len());
    if let Ok(path) = std::env::var("TEQUILA_FINGERPRINTS") {
        std::fs::write(path, lines.join("\n") + "\n").expect("the list is written");
    }
}

/// The scene by its own kernel at its size and seed, sixteen samples or its
/// own count where that is fewer, every pixel's sums folded into one number.
fn fingerprint(gpu: tequila_render_gpu::GpuDevice, scene: &parity::ParityScene) -> u64 {
    let document = scene.document();
    let camera = scene.camera(&document);
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut snap, _) = snapshot(&document, environment, &mut scene.cache());
    snap.background = parity::background(&document);
    let settings = FrameSettings { camera, config: parity::config(&document), scene_seed: scene.seed, reject_fireflies: true, clamp_direct: None, clamp_indirect: None };
    let mut renderer = GpuRenderer::new(gpu, &snap);
    renderer.accumulate_on_card = false;
    let mut picture = Framebuffer::new(scene.width, scene.height);
    renderer.render_pass(&mut picture, &settings, scene.samples.min(16));
    let mut fold = 0xcbf29ce484222325u64;
    let mut take = |v: u64| fold = (fold ^ v).wrapping_mul(0x100000001b3);
    for p in picture.pixels() {
        for v in [p.sum.r, p.sum.g, p.sum.b, p.background_sum.r, p.background_sum.g, p.background_sum.b, p.albedo_sum.r, p.albedo_sum.g, p.albedo_sum.b, p.normal_sum.x, p.normal_sum.y, p.normal_sum.z, p.coverage_sum] {
            take(v.to_bits() as u64);
        }
        take(p.samples as u64);
        take(p.first_instance as u64);
    }
    fold
}

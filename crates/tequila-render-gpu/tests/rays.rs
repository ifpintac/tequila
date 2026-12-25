//! What the transport's one ray query makes of a ray that is no ray.
//!
//! wgpu would guard every query against a start the card has no answer for -
//! an origin or a direction that is not finite, a reach below nought - by
//! keeping track of each query's state at run time, which cost a fifth of a
//! render (`docs/07` 2.6 item 21). The kernel turns such a ray away itself
//! (`walk_ray`), and this holds it to that: a broken ray meets nothing, and
//! the ray beside it, in the same warp, still meets the part it is aimed at.

use tequila_core::math::vec3;
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_scene::parity;
use tequila_scene::snapshot::{snapshot, MeshCache};

const KERNEL: &str = r#"
@compute @workgroup_size(64)
fn broken_rays_test(@builtin(global_invocation_id) id: vec3<u32>) {
    let k = id.x;
    if (k >= COUNTu) {
        return;
    }
    let o = frame_samples[2u * k];
    let d = frame_samples[2u * k + 1u];
    let found = walk_ray(walk_new(WALK_FIRST, o.xyz, d.xyz, o.w));
    let met = found.hit.kind != RAY_QUERY_INTERSECTION_NONE;
    frame_samples[2u * k] = vec4<f32>(select(0.0, 1.0, met), select(0.0, found.hit.t, met), 0.0, 0.0);
}
"#;

#[test]
fn a_broken_ray_meets_nothing() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let scene = parity::scene("scattering_volumes").expect("the parity set has it");
    let document = scene.document();
    let camera = scene.camera(&document);
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (snap, _) = snapshot(&document, environment, &mut MeshCache::new());
    let renderer = GpuRenderer::new(gpu, &snap);
    let settings = FrameSettings { camera, config: parity::config(&document), scene_seed: 7, reject_fireflies: true, clamp_direct: None, clamp_indirect: None };

    // From above a part, straight down at its middle: a ray that meets it.
    let ball = snap.instances.iter().find(|i| snap.material(i.material).volume_scattering().is_some()).expect("a volume");
    let bounds = snap.meshes[ball.mesh.index()].bounds().transformed(&ball.transform);
    let (middle, size) = (bounds.center(), bounds.max.z - bounds.min.z);
    let from = middle + vec3(0.0, 0.0, 2.0 * size);
    let sound = [from.x, from.y, from.z, 10.0 * size, 0.0, 0.0, -1.0, 0.0];
    // Each number of it broken each way, the reach too, and all at once.
    let mut rays: Vec<(String, [f32; 8], bool)> = Vec::new();
    for (name, value) in [("NaN", f32::NAN), ("infinite", f32::INFINITY), ("minus infinite", f32::NEG_INFINITY)] {
        for (place, k) in [("origin x", 0), ("origin y", 1), ("origin z", 2), ("direction x", 4), ("direction y", 5), ("direction z", 6)] {
            let mut ray = sound;
            ray[k] = value;
            rays.push((format!("{place} {name}"), ray, false));
        }
    }
    for (name, value) in [("NaN", f32::NAN), ("minus infinite", f32::NEG_INFINITY), ("below nought", -1.0)] {
        let mut ray = sound;
        ray[3] = value;
        rays.push((format!("reach {name}"), ray, false));
    }
    rays.push(("every number NaN".to_string(), [f32::NAN; 8], false));
    // A sound one after each, so every warp holds both kinds; and one that
    // may go on for ever.
    let mut lanes: Vec<(String, [f32; 8], bool)> = Vec::new();
    for ray in rays {
        lanes.push(ray);
        lanes.push(("a sound ray".to_string(), sound, true));
    }
    let mut endless = sound;
    endless[3] = f32::INFINITY;
    lanes.push(("a ray without an end".to_string(), endless, true));

    let words: Vec<u32> = lanes.iter().flat_map(|(_, ray, _)| ray.map(f32::to_bits)).collect();
    let kernel = KERNEL.replace("COUNT", &lanes.len().to_string());
    let card = renderer.run_on_scene(&settings, &kernel, "broken_rays_test", &words, (lanes.len() as u32).div_ceil(64));
    let first = f32::from_bits(card[8 + 1]);
    assert!(first > 0.0 && first < 10.0 * size, "the sound ray meets the part: at {first}");
    for (k, (name, _, meets)) in lanes.iter().enumerate() {
        let (met, t) = (f32::from_bits(card[8 * k]) == 1.0, f32::from_bits(card[8 * k + 1]));
        assert_eq!(met, *meets, "{name}: met {met} at {t}");
        assert_eq!(t.to_bits(), if *meets { first.to_bits() } else { 0 }, "{name}: at {t}, the sound ray at {first}");
    }
}

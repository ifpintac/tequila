//! The kernel's own walk of a tree, for cards that cannot trace rays in
//! hardware (`docs/07` R5.1), against the card's ray queries: the same rays
//! meet the same triangles, and the same scenes make the same pictures. On a
//! card with ray queries, which does both.
//!
//! The whole parity set by the walk is `tests/parity.rs` with
//! `TEQUILA_CARD_RAYS=tree`.

use tequila_core::math::vec3;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_gpu::device::{GpuDevice, Needs, Rays};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_scene::parity;
use tequila_scene::snapshot::{snapshot, MeshCache};

/// The card, tracing by its queries and by a walk; none where it has no
/// queries to hold the walk to.
fn both_ways() -> Option<[GpuDevice; 2]> {
    let ways = [Rays::Queries, Rays::Tree].map(|rays| GpuDevice::tracing(Needs::RayQueries, None, Some(rays)));
    match ways {
        [Ok(queries), Ok(tree)] => Some([queries, tree]),
        [Err(why), _] | [_, Err(why)] => {
            assert!(std::env::var("TEQUILA_REQUIRE_RAY_QUERIES").as_deref() != Ok("1"), "TEQUILA_REQUIRE_RAY_QUERIES is set and {why}");
            eprintln!("skipped: {why}");
            None
        }
    }
}

/// A scene of the parity set, and a frame of it.
fn shot(name: &str) -> (tequila_render_core::scene::SceneSnapshot, FrameSettings) {
    let scene = parity::scene(name).unwrap_or_else(|| panic!("the parity set has {name}"));
    let document = scene.document();
    let camera = scene.camera(&document);
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (snap, _) = snapshot(&document, environment, &mut MeshCache::new());
    let settings = FrameSettings { camera, config: parity::config(&document), scene_seed: 7, reject_fireflies: true, clamp_direct: None, clamp_indirect: None };
    (snap, settings)
}

const KERNEL: &str = r#"
@compute @workgroup_size(64)
fn the_same_rays(@builtin(global_invocation_id) id: vec3<u32>) {
    let k = id.x;
    if (k >= COUNTu) {
        return;
    }
    let o = frame_samples[2u * k];
    let d = frame_samples[2u * k + 1u];
    let found = walk_ray(walk_new(WALK_FIRST, o.xyz, d.xyz, o.w)).hit;
    let met = found.kind != RAY_QUERY_INTERSECTION_NONE;
    frame_samples[2u * k] = bitcast<vec4<f32>>(vec4<u32>(select(0u, 1u + found.instance_custom_data, met), select(0u, found.primitive_index, met), bitcast<u32>(select(0.0, found.t, met)), 0u));
    frame_samples[2u * k + 1u] = vec4<f32>(select(vec2<f32>(0.0), found.barycentrics, met), 0.0, 0.0);
}
"#;

/// Rays from all round a scene and inside it, each way of tracing them:
/// they meet the same part at the same place. A ray that passes an edge, or
/// two surfaces in one place, may be told of either.
#[test]
fn a_walk_meets_what_the_cards_queries_meet() {
    let Some(devices) = both_ways() else { return };
    for name in ["product_materials", "glass_ball_floor", "hidden_parts", "split_shell"] {
        let (snap, settings) = shot(name);
        let bounds = snap.bounds();
        let (middle, size) = (bounds.center(), (bounds.max - bounds.min).length());
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut roll = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        };
        let rays = 32_768;
        let mut words = Vec::with_capacity(rays * 8);
        for ray in 0..rays {
            let from = middle + vec3(roll(), roll(), roll()) * size * if ray % 2 == 0 { 0.6 } else { 2.0 };
            let to = middle + vec3(roll(), roll(), roll()) * size * 0.5;
            let way = to - from;
            let way = way / way.length();
            words.extend([from.x, from.y, from.z, 3.0e38, way.x, way.y, way.z, 0.0].map(f32::to_bits));
        }
        let kernel = KERNEL.replace("COUNT", &rays.to_string());
        let answers = devices.clone().map(|gpu| GpuRenderer::new(gpu, &snap).run_on_scene(&settings, &kernel, "the_same_rays", &words, (rays as u32).div_ceil(64)));
        let (mut met, mut elsewhere, mut furthest) = (0, 0, 0.0f32);
        for (a, b) in answers[0].chunks_exact(8).zip(answers[1].chunks_exact(8)) {
            met += (a[0] != 0) as usize;
            if (a[0] != 0) != (b[0] != 0) {
                elsewhere += 1;
            } else if a[0] != 0 {
                let (t, u) = (f32::from_bits(a[2]), f32::from_bits(b[2]));
                let apart = (t - u).abs() / size;
                if apart > 1e-4 {
                    elsewhere += 1;
                } else {
                    furthest = furthest.max(apart);
                }
            }
        }
        eprintln!("{name}: {met} of {rays} rays meet something, {elsewhere} something else by the walk, the rest within {furthest:.1e} of the scene's size");
        assert!(met > rays / 20, "{name}: too few rays meet anything to say");
        assert!(elsewhere <= rays / 10_000, "{name}: {elsewhere} of {rays} rays meet something else by the walk");
    }
}

/// A picture by the walk is the queries' own: the same paths, but for one
/// that passes an edge.
#[test]
fn a_picture_by_the_walk_is_the_cards_own() {
    let Some(devices) = both_ways() else { return };
    let (snap, settings) = shot("glass_ball_floor");
    let pictures = devices.map(|gpu| {
        let renderer = GpuRenderer::new(gpu, &snap);
        let mut framebuffer = Framebuffer::new(320, 180);
        renderer.render_pass(&mut framebuffer, &settings, 16);
        framebuffer.pixels().iter().map(|p| p.sum.luminance() / p.samples.max(1) as f32).collect::<Vec<f32>>()
    });
    let mean = |p: &[f32]| p.iter().map(|v| v.min(4.0) as f64).sum::<f64>() / p.len() as f64;
    let apart = pictures[0].iter().zip(&pictures[1]).filter(|(a, b)| (**a - **b).abs() > 0.02 * a.max(0.05)).count();
    let (queries, walk) = (mean(&pictures[0]), mean(&pictures[1]));
    eprintln!("the queries' picture {queries:.5} in the mean, the walk's {walk:.5}; {apart} of {} pixels more than 2% apart", pictures[0].len());
    assert!((queries - walk).abs() < 2e-3 * queries, "{queries} and {walk} in the mean");
    assert!(apart < pictures[0].len() / 50, "{apart} pixels apart");
}

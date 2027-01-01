//! Where a scene's time goes on the card (`docs/07` R3, G1.1): diagnostics
//! run by hand, outside the render path, each against the scene's own
//! variant at the bench's size (960 x 540), its settings as the bench reads
//! them. `cargo test --test speed -- --ignored --nocapture NAME`, with
//! `TEQUILA_SCENE` a bench scene's name or a shipped sample's ("palma P10";
//! the Headphones by default) and `TEQUILA_REFLECTION=0` for the Headphones with the floor's reflection
//! turned off, the bench's like-for-like row. `TEQUILA_ZOOM` narrows the
//! camera's view that many times (1), to measure the product without the
//! floor and the backdrop around it, whose pixels settle first.

use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_scene::snapshot::{snapshot, MeshCache};

const WIDTH: usize = 960;
const HEIGHT: usize = 540;

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// The scene `TEQUILA_SCENE` names, as the bench sets it up, with the seed.
fn shot(seed: u32) -> (SceneSnapshot, FrameSettings, String) {
    let (_, scene, settings, label) = opened(seed, &mut tequila_scene::environment::EnvironmentCache::new(), &mut MeshCache::new());
    (scene, settings, label)
}

/// [`shot`], its document with it, through caches that can then make the
/// document's next scene, as the application's do.
fn opened(seed: u32, environments: &mut tequila_scene::environment::EnvironmentCache, meshes: &mut MeshCache) -> (tequila_scene::document::SceneDocument, SceneSnapshot, FrameSettings, String) {
    let name = std::env::var("TEQUILA_SCENE").unwrap_or_else(|_| "first_headphones".to_string());
    let reflection = env_or("TEQUILA_REFLECTION", 1u32) != 0;
    let (mut document, generated) = match tequila_scene::bench::BenchScene::from_name(&name) {
        Some(scene) => (scene.build(), true),
        None => {
            // The first Headphones, which `docs/07`'s figures were taken on.
            let folder = if name == "first_headphones" { "../tequila-format/tests/data" } else { "../../assets/samples" };
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(folder).join(format!("{name}.tequila"));
            (tequila_format::load(&path).unwrap_or_else(|e| panic!("no bench scene and no sample is called {name}: {e}")).document, false)
        }
    };
    if !reflection {
        document.environment.ground.reflections = 0.0;
    }
    let environment = environments.environment(&document.environment);
    let (mut scene, _) = snapshot(&document, environment, meshes);
    scene.background = environments.background(&document.environment);
    let aspect = WIDTH as f32 / HEIGHT as f32;
    let mut camera = if generated { tequila_scene::bench::product_camera(&document, aspect) } else { document.cameras.active().camera };
    camera.sensor_width_mm /= env_or("TEQUILA_ZOOM", 1.0f32);
    let mut config = document.lighting.config();
    config.spectral = document.render.spectral;
    config.adaptive_sampling_threshold = 0.0;
    let (reject_fireflies, clamp_indirect, clamp_direct) =
        if generated { (true, None, None) } else { (document.render.reject_fireflies, document.render.clamp_indirect, document.render.clamp_direct) };
    let settings = FrameSettings { camera, config, scene_seed: seed, reject_fireflies, clamp_direct, clamp_indirect };
    let label = if reflection { name } else { format!("{name}, no floor reflection") };
    (document, scene, settings, label)
}

/// `from` replaced by `to` in the kernel's source, which must hold it once.
fn swap(source: &str, from: &str, to: &str) -> String {
    let n = source.matches(from).count();
    assert_eq!(n, 1, "{from:?} is in the kernel {n} times");
    source.replacen(from, to, 1)
}

/// The kernel's source with its lines ended by `\n` alone, which the edits
/// below are written against; the same SPIR-V, so the driver's cache holds
/// it as the unedited kernel.
fn plain(source: String) -> String {
    source.replace("\r\n", "\n")
}

/// The stand-ins a part is replaced by: the line, and what replaces it with
/// `{G}` the guard of the part's old code. Each is measured twice: the guard
/// `false`, so the compiler drops the part (what it costs to run and to
/// carry), and a guard the compiler cannot see is false (what it costs to
/// run alone). The picture is no longer the scene's.
const STAND_INS: &[(&str, &str, &str)] = &[
    // The material's program at the one place it runs, the material left as
    // its constants.
    (
        "program",
        "let shaded = material_at(wanted_entry(want, at), at, surf, along, ray, spread, rounded);",
        "var shaded = material; shaded.material.geometry_opacity = 1.0; if ({G}) { shaded = material_at(wanted_entry(want, at), at, surf, along, ray, spread, rounded); }",
    ),
    // The bump's two runs of the program.
    ("bump", "let bumps = FEATURE_BUMPS && (p.flags & PROGRAM_BUMPS) != 0u;", "let bumps = FEATURE_BUMPS && (p.flags & PROGRAM_BUMPS) != 0u && ({G});"),
    // The light sample: direct_light's call, no light added.
    ("light sample", "let direct = direct_light(&s, light);", "var direct: Direct; if ({G}) { direct = direct_light(&s, light); }"),
    // The light sample's shadow rays, every one unblocked.
    (
        "shadow rays",
        "let v = walk_ray(walk);",
        "var v: WalkEnd; v.through = vec3<f32>(1.0); v.bent = false; if ({G}) { v = walk_ray(walk); }",
    ),
    // The lamps and sky a ray meets: meet_and_escape's call, nothing met.
    (
        "meet and escape",
        "let met = meet_and_escape(&st, hit, at_i, at_step == 1u, found);",
        "var met: Paused; met.wants = false; met.carried = vec3<f32>(0.0); if ({G}) { met = meet_and_escape(&st, hit, at_i, at_step == 1u, found); }",
    ),
    // The floor's shadow where the camera sees the floor.
    ("floor shadow", "                        if (c.shadows != 0u) {", "                        if (c.shadows != 0u && ({G})) {"),
    // The light the product sends onto the floor: a path of its own at each
    // sample of the floor.
    ("product light", "if (FEATURE_PRODUCT_LIGHT && c.product_light != 0u && c.shadows != 0u) {", "if (FEATURE_PRODUCT_LIGHT && c.product_light != 0u && c.shadows != 0u && ({G})) {"),
    // A see-through body's own scattering, left clear.
    ("scattering", "fn medium_scatters(m: Medium) -> bool {\n", "fn medium_scatters(m: Medium) -> bool {\n    if (!({G})) { return false; }\n"),
    // The walk back from a fresh path's origin for the media it is inside.
    (
        "media at the start",
        "if (FEATURE_GLASS && (frame.glass_flags & SCENE_TRANSMITS) != 0u) {\n                        w = walk_new(WALK_MEDIA",
        "if (FEATURE_GLASS && (frame.glass_flags & SCENE_TRANSMITS) != 0u && ({G})) {\n                        w = walk_new(WALK_MEDIA",
    ),
    // The Noise Texture's instruction: its first operand times its second.
    (
        "noise node",
        "out = cy_noise_node(settings, a0.xyz, a1.x, a2.x, a3.x, a4.x, a5.x, a6.x, a7.x, a8.x);",
        "out = vec4<f32>(a0.x * a1.x); if ({G}) { out = cy_noise_node(settings, a0.xyz, a1.x, a2.x, a3.x, a4.x, a5.x, a6.x, a7.x, a8.x); }",
    ),
    // The Voronoi Texture's instruction: its operands as they are.
    (
        "voronoi node",
        "let cells = cy_voronoi_node(settings, a0.xyz, a1.x, a2.x, a3.x, a4.x, a5.x, a6.x, a7.x, a8.x);",
        "var cells: CyVoronoiOut; cells.a = a0; cells.b = a1; if ({G}) { cells = cy_voronoi_node(settings, a0.xyz, a1.x, a2.x, a3.x, a4.x, a5.x, a6.x, a7.x, a8.x); }",
    ),
    // One Perlin noise, wherever the fractals read one.
    ("perlin", "fn cy_snoise(p: vec4<f32>, dims: u32) -> f32 {\n", "fn cy_snoise(p: vec4<f32>, dims: u32) -> f32 {\n    if (!({G})) { return p.x * 0.1; }\n"),
    // A picture's look-up.
    ("picture", "scale_offset: vec4<f32>, turn: vec4<f32>, extra: vec4<f32>, pt: TexPoint) -> vec4<f32> {\n    let mode = settings & 3u;\n", "scale_offset: vec4<f32>, turn: vec4<f32>, extra: vec4<f32>, pt: TexPoint) -> vec4<f32> {\n    if (!({G})) { return vec4<f32>(0.5); }\n    let mode = settings & 3u;\n"),
    // The light sample's parts, whose light is no part of the path: the
    // sky's draw and the glowing triangles', the stack's value and its
    // densities towards the light.
    ("sky draw", "let e = env_sample_sky(select(facing, vec3<f32>(0.0), finite), here.u_sky);", "var e: EnvSample; e.ok = true; e.direction = surf.geometric; e.pdf = 1.0; e.radiance = vec3<f32>(1.0); if ({G}) { e = env_sample_sky(select(facing, vec3<f32>(0.0), finite), here.u_sky); }"),
    ("glow draw", "if (medium || (frame.glass_flags & SCENE_EMITTERS) == 0u) {", "if (medium || (frame.glass_flags & SCENE_EMITTERS) == 0u || !({G})) {"),
    ("light value", "let value = openpbr_eval_selective_given(bsdf, wo, wi, bsdf.into, diffuse, specular);", "var value = vec3<f32>(0.1); if ({G}) { value = openpbr_eval_selective_given(bsdf, wo, wi, bsdf.into, diffuse, specular); }"),
    ("light densities", "let densities = openpbr_densities(bsdf, wo, wi, SEEN_UP_TO, PASSED_FROM);", "var densities = vec3<f32>(0.3, 0.1, 0.3); if ({G}) { densities = openpbr_densities(bsdf, wo, wi, SEEN_UP_TO, PASSED_FROM); }"),
    // The share the layers over the substrate turn back, over all angles.
    ("stack transmittance", "coat_weight: f32, specular_average: f32, specular_scale: f32) -> f32 {\n    let has_coat = with_coat && b.has_coat;\n", "coat_weight: f32, specular_average: f32, specular_scale: f32) -> f32 {\n    if (!({G})) { return 0.9; }\n    let has_coat = with_coat && b.has_coat;\n"),
    // What the layers over a lobe let through, wherever it is asked.
    ("attenuation", "fn openpbr_attenuation(b: OpenPbr, depth: u32, into: vec3<f32>, out_of: vec3<f32>) -> f32 {\n", "fn openpbr_attenuation(b: OpenPbr, depth: u32, into: vec3<f32>, out_of: vec3<f32>) -> f32 {\n    if (!({G})) { return 0.9; }\n"),
];

/// Each stand-in as an edit, dropped and kept, by name ("program",
/// "program kept"); and the source from a file, if one is named.
fn edits() -> Vec<(String, Box<dyn Fn(String) -> String>)> {
    let mut out: Vec<(String, Box<dyn Fn(String) -> String>)> = Vec::new();
    // The kernel's whole source from each file `TEQUILA_SOURCE_FILE` names,
    // a semicolon between them: an earlier revision's, joined (shader.rs's
    // `source`), or a change being tried, for comparing what it costs to
    // compile or to run. Each goes by its file's name. `alone` is this
    // kernel tracing the floor's light lane by lane, `gathered` the
    // workgroup together (`gather.wgsl`), whichever the card takes.
    if let Ok(paths) = std::env::var("TEQUILA_SOURCE_FILE") {
        for path in paths.split(';') {
            let text = match path {
                "alone" => tequila_render_gpu::shader::source("transport"),
                "gathered" => tequila_render_gpu::shader::gathered_source("transport"),
                path => std::fs::read_to_string(path).expect("the source is there"),
            }
            .replace("\r\n", "\n");
            let name = std::path::Path::new(path).file_stem().unwrap().to_string_lossy().into_owned();
            out.push((name, Box::new(move |_: String| text.clone())));
        }
    }
    for &(name, from, to) in STAND_INS {
        for (suffix, guard) in [("", "false"), (" kept", "cy_zero == 7u")] {
            let to = to.replace("{G}", guard);
            out.push((format!("{name}{suffix}"), Box::new(move |s: String| swap(&plain(s), from, &to))));
        }
    }
    out
}

/// What each part of the scene's variant costs to render: the variant
/// against itself with each stand-in in turn, the same samples, interleaved
/// rounds, the first render of each a warm-up. `TEQUILA_EDITS` a comma list
/// of the edits' names (all), `TEQUILA_ROUNDS` (3), `TEQUILA_SAMPLES` (64).
#[test]
#[ignore]
fn what_the_parts_cost_to_render() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, settings, label) = shot(2);
    let rounds = env_or("TEQUILA_ROUNDS", 3usize);
    let samples = env_or("TEQUILA_SAMPLES", 64u32);
    let wanted = std::env::var("TEQUILA_EDITS").ok();
    let all = edits();
    let chosen: Vec<_> = all.iter().filter(|(name, _)| wanted.as_ref().is_none_or(|w| w.split(',').any(|n| n.trim() == name))).collect();
    let mut renderer = GpuRenderer::new(gpu, &scene);
    let variant = renderer.features;
    eprintln!("{label}: its kernel keeps {}", variant.names());
    // 0 the variant itself, then each edit; and each one's first picture,
    // to say whether an edit changed it.
    let mut times: Vec<Vec<f64>> = vec![Vec::new(); chosen.len() + 1];
    let mut pictures: Vec<Option<Vec<[f32; 3]>>> = vec![None; chosen.len() + 1];
    for round in 0..rounds {
        let mut order: Vec<usize> = (0..=chosen.len()).collect();
        let len = order.len();
        order.rotate_left(round % len);
        for which in order {
            if which == 0 {
                renderer.set_kernel_edited(variant, &plain);
            } else {
                renderer.set_kernel_edited(variant, &*chosen[which - 1].1);
            }
            let mut warm = Framebuffer::new(WIDTH, HEIGHT);
            renderer.render_pass(&mut warm, &settings, 4);
            let mut framebuffer = Framebuffer::new(WIDTH, HEIGHT);
            let started = std::time::Instant::now();
            renderer.render_pass(&mut framebuffer, &settings, samples);
            times[which].push(started.elapsed().as_secs_f64());
            if pictures[which].is_none() {
                pictures[which] = Some(framebuffer.pixels().iter().map(|p| [p.sum.r, p.sum.g, p.sum.b]).collect());
            }
        }
    }
    let apart = |which: usize| {
        let (a, b) = (pictures[0].as_ref().unwrap(), pictures[which].as_ref().unwrap());
        let differ = a.iter().zip(b).filter(|(x, y)| x.iter().zip(y.iter()).any(|(u, v)| u.to_bits() != v.to_bits())).count();
        let worst = a.iter().zip(b).flat_map(|(x, y)| x.iter().zip(y.iter()).map(|(u, v)| (u - v).abs() / samples as f32)).fold(0.0f32, f32::max);
        format!("{differ} pixels apart from the variant's picture (worst {worst:.2e})")
    };
    let rate = |t: f64| (WIDTH * HEIGHT) as f64 * samples as f64 / t / 1e6;
    let base = median(&times[0]);
    // The picture's bits, folded: the same in two builds, the same picture.
    let folded = pictures[0].as_ref().unwrap().iter().flatten().fold(0xcbf29ce484222325u64, |h, v| (h ^ v.to_bits() as u64).wrapping_mul(0x100000001b3));
    eprintln!("{label}, {samples} samples: the variant {base:.3} s ({:.1} M samples/s), {:?}; its picture {folded:016x}", rate(base), times[0]);
    for (i, (name, _)) in chosen.iter().enumerate() {
        let t = median(&times[i + 1]);
        eprintln!(
            "  {name}: {t:.3} s ({:.1} M samples/s), {:.1}% of the variant's time saved, {:?}; {}",
            rate(t),
            100.0 * (1.0 - t / base),
            times[i + 1],
            apart(i + 1)
        );
    }
}

/// What a change to the kernel buys where it changes the picture's grain:
/// the variant and each file `TEQUILA_SOURCE_FILE` names, in turns, each
/// render from two seeds, `TEQUILA_ROUNDS` (3) times at `TEQUILA_SAMPLES`
/// (64) samples. The noise is the two pictures' distance over the square root
/// of two, as the bench has it, of a plain curve's display values; the score
/// is the time to as clean a picture as the variant's, the variant's own time
/// 100. And whether the light stayed: the mean, and how far tiles of 30 x 30
/// pixels are from the variant's against how far its own two seeds' are; and
/// for a change that is to leave the picture alone, how many pixels are more
/// than a thousandth from the variant's, seed for seed.
/// `TEQUILA_SCENES`, names as `TEQUILA_SCENE` takes them with a semicolon
/// between, for several.
#[test]
#[ignore]
fn what_a_change_buys() {
    let names = std::env::var("TEQUILA_SCENES").ok();
    let names: Vec<String> = names.map_or_else(|| vec![std::env::var("TEQUILA_SCENE").unwrap_or_else(|_| "first_headphones".into())], |n| n.split(';').map(str::to_string).collect());
    let rounds = env_or("TEQUILA_ROUNDS", 3usize);
    let samples = env_or("TEQUILA_SAMPLES", 64u32);
    let files = std::env::var("TEQUILA_SOURCE_FILE").map_or(0, |paths| paths.split(';').count());
    let all = edits();
    for name in names {
        let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
        // SAFETY: the test's own thread reads it, in `opened`, just below.
        unsafe { std::env::set_var("TEQUILA_SCENE", &name) };
        let (scene, settings, label) = shot(1);
        let mut renderer = GpuRenderer::new(gpu, &scene);
        let variant = renderer.features;
        let mut times = vec![Vec::new(); files + 1];
        let mut pictures: Vec<[Vec<[f32; 3]>; 2]> = vec![[Vec::new(), Vec::new()]; files + 1];
        for _ in 0..rounds {
            for which in 0..=files {
                match which {
                    0 => renderer.set_kernel_edited(variant, &plain),
                    _ => renderer.set_kernel_edited(variant, &*all[which - 1].1),
                }
                renderer.render_pass(&mut Framebuffer::new(WIDTH, HEIGHT), &settings, 4);
                for seed in 0..2 {
                    let settings = FrameSettings { scene_seed: seed as u32 + 1, config: settings.config.clone(), ..settings };
                    let mut framebuffer = Framebuffer::new(WIDTH, HEIGHT);
                    let started = std::time::Instant::now();
                    renderer.render_pass(&mut framebuffer, &settings, samples);
                    times[which].push(started.elapsed().as_secs_f64());
                    pictures[which][seed] = framebuffer.pixels().iter().map(|p| [p.sum.r, p.sum.g, p.sum.b].map(|v| v / samples as f32)).collect();
                }
            }
        }
        let shown = |v: f32| ((1.0 - (-v.max(0.0)).exp()) as f64).powf(1.0 / 2.2);
        let noise = |[a, b]: &[Vec<[f32; 3]>; 2]| {
            let squares: f64 = a.iter().flatten().zip(b.iter().flatten()).map(|(x, y)| (shown(*x) - shown(*y)).powi(2)).sum();
            (squares / (3 * a.len()) as f64 / 2.0).sqrt()
        };
        let mean = |[a, b]: &[Vec<[f32; 3]>; 2]| a.iter().chain(b).flatten().map(|v| *v as f64).sum::<f64>() / (6 * a.len()) as f64;
        const TILE: usize = 30;
        let tiles = |pictures: &[&Vec<[f32; 3]>]| {
            let mut sums = vec![0.0f64; (WIDTH / TILE) * (HEIGHT / TILE)];
            for picture in pictures {
                for (i, p) in picture.iter().enumerate() {
                    sums[i / WIDTH / TILE * (WIDTH / TILE) + i % WIDTH / TILE] += (p[0] + p[1] + p[2]) as f64 / (3 * TILE * TILE * pictures.len()) as f64;
                }
            }
            sums
        };
        let apart = |a: &[f64], b: &[f64]| (a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum::<f64>() / a.len() as f64).sqrt();
        let own = tiles(&[&pictures[0][0], &pictures[0][1]]);
        let (first, clean) = (median(&times[0]), noise(&pictures[0]));
        eprintln!("{label}, {samples} samples; its two seeds' tiles {:.5} apart", apart(&tiles(&[&pictures[0][0]]), &tiles(&[&pictures[0][1]])));
        for which in 0..=files {
            let (t, n) = (median(&times[which]), noise(&pictures[which]));
            eprintln!(
                "  {:<24} {t:.3} s ({:.0}%), noise {n:.5} ({:.0}% of its square), score {:.0}; mean {:.5}, tiles {:.5} from the variant's, {} pixels",
                if which == 0 { "the variant" } else { &all[which - 1].0 },
                100.0 * t / first,
                100.0 * (n / clean).powi(2),
                100.0 * t / first * (n / clean).powi(2),
                mean(&pictures[which]),
                apart(&own, &tiles(&[&pictures[which][0], &pictures[which][1]])),
                (0..2).map(|seed| pictures[0][seed].iter().zip(&pictures[which][seed]).filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| (a - b).abs() > 1e-3 * a.abs().max(1e-3))).count()).sum::<usize>()
            );
        }
    }
}

/// What a call to `render_pass` costs beyond its samples (`docs/07` R4.2,
/// R4.6): the scene at 1920 x 1080, `TEQUILA_SAMPLES` (64) samples made in
/// one call, in four and in sixteen, taking turns, `TEQUILA_ROUNDS` (3)
/// times. Each call brings every pixel's sums to the card and back; the
/// application's final renders call it about twice a second.
#[test]
#[ignore]
fn what_a_call_costs() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, settings, label) = shot(2);
    let (width, height) = (1920, 1080);
    let rounds = env_or("TEQUILA_ROUNDS", 3usize);
    let samples = env_or("TEQUILA_SAMPLES", 64u32);
    let renderer = GpuRenderer::new(gpu, &scene);
    let mut warm = Framebuffer::new(width, height);
    renderer.render_pass(&mut warm, &settings, 4);
    let calls = [1u32, 4, 16];
    let mut times: Vec<Vec<f64>> = vec![Vec::new(); calls.len()];
    for round in 0..rounds {
        let mut order: Vec<usize> = (0..calls.len()).collect();
        order.rotate_left(round % calls.len());
        for which in order {
            let mut framebuffer = Framebuffer::new(width, height);
            let started = std::time::Instant::now();
            for _ in 0..calls[which] {
                renderer.render_pass(&mut framebuffer, &settings, samples / calls[which]);
            }
            times[which].push(started.elapsed().as_secs_f64());
        }
    }
    let one = median(&times[0]);
    eprintln!("{label} at {width} x {height}, {samples} samples:");
    for (i, n) in calls.iter().enumerate() {
        let t = median(&times[i]);
        let extra = if *n > 1 { format!(", {:.3} s a call more than one call's share", (t - one) / (*n - 1) as f64) } else { String::new() };
        eprintln!("  in {n} call(s): {t:.3} s{extra}, {:?}", times[i]);
    }
}

/// How fast each card here draws the scene, by its ray queries and by the
/// walk of a tree (`docs/07` R5.1), and the processor: the scene at 960 x
/// 540, taking turns, `TEQUILA_ROUNDS` (3) times, each as many samples as it
/// draws in about two seconds.
#[test]
#[ignore]
fn what_the_walk_costs() {
    use tequila_render_gpu::device::Rays;
    let (scene, settings, label) = shot(2);
    let mut ways: Vec<(String, GpuRenderer)> = Vec::new();
    for card in device::adapters(Needs::RayQueries).into_iter().filter(|a| a.refused.is_none()) {
        for rays in [Rays::Queries, Rays::Tree] {
            let Ok(gpu) = tequila_render_gpu::GpuDevice::tracing(Needs::RayQueries, Some((&card.name, 0)), Some(rays)) else { continue };
            if gpu.rays != rays {
                continue;
            }
            let renderer = GpuRenderer::new(gpu, &scene);
            ways.push((format!("{} by {rays:?} (kernel {:.1} s)", card.name, renderer.kernel_seconds), renderer));
        }
    }
    let intersector = tequila_render_cpu::EmbreeIntersector::build(&tequila_render_cpu::Device::shared().expect("an Embree device"), scene).expect("builds");
    let context = tequila_render_cpu::RenderContext { camera: settings.camera, config: settings.config.clone(), scene_seed: 2, ..Default::default() };
    let mut schedule = tequila_render_core::scheduler::ProgressiveSchedule::default();
    schedule.update(60_000);
    let draw = |which: usize, samples: u32| {
        let mut framebuffer = Framebuffer::new(WIDTH, HEIGHT);
        let started = std::time::Instant::now();
        match ways.get(which) {
            Some((_, renderer)) => renderer.render_pass(&mut framebuffer, &settings, samples),
            None => drop(tequila_render_cpu::render_pass(&intersector, &mut framebuffer, &context, &schedule, samples)),
        }
        started.elapsed().as_secs_f64()
    };
    let mut samples = vec![1u32; ways.len() + 1];
    for (which, samples) in samples.iter_mut().enumerate() {
        draw(which, 1);
        while draw(which, *samples) < 0.5 && *samples < 4096 {
            *samples *= 2;
        }
        *samples = (*samples * 3).max(2);
    }
    let mut paces: Vec<Vec<f64>> = vec![Vec::new(); samples.len()];
    for round in 0..env_or("TEQUILA_ROUNDS", 3usize) {
        for turn in 0..samples.len() {
            let which = (turn + round) % samples.len();
            paces[which].push(samples[which] as f64 / draw(which, samples[which]));
        }
    }
    eprintln!("{label} at {WIDTH} x {HEIGHT}, samples of every pixel a second:");
    for (which, paces) in paces.iter().enumerate() {
        let name = ways.get(which).map_or("the processor", |(name, _)| name.as_str());
        eprintln!("  {:.1} by {name}, {paces:.1?}", median(paces));
    }
}

/// What a call of the Rendered view costs beyond its samples (`docs/07`
/// R4.6): the scene at 1920 x 1079, its sums kept on the card and its pixels
/// settling, brought to `TEQUILA_FROM` (64) samples and then on in calls of
/// 1, 2, 4, 8, 16 and 32 taking turns, `TEQUILA_ROUNDS` (6) times: the
/// milliseconds a call, none bringing the picture back.
#[test]
#[ignore]
fn what_a_view_call_costs() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, mut settings, label) = shot(2);
    settings.config.adaptive_sampling_threshold = 0.01;
    let from = env_or("TEQUILA_FROM", 64u32);
    let renderer = GpuRenderer::new(gpu, &scene);
    let mut kept = tequila_render_gpu::transport::KeptPixels::new();
    let mut framebuffer = Framebuffer::new(1920, 1079);
    for samples in [1, 1, 2, 4, 8, from.saturating_sub(16)] {
        renderer.render_pass_kept(&mut kept, &mut framebuffer, &settings, samples, false, true);
    }
    let sizes = [1u32, 2, 4, 8, 16, 32];
    let mut times: Vec<Vec<f64>> = vec![Vec::new(); sizes.len()];
    for round in 0..env_or("TEQUILA_ROUNDS", 6usize) {
        for i in 0..sizes.len() {
            let which = (i + round) % sizes.len();
            let started = std::time::Instant::now();
            renderer.render_pass_kept(&mut kept, &mut framebuffer, &settings, sizes[which], false, true);
            times[which].push(started.elapsed().as_secs_f64() * 1e3);
        }
    }
    let settled = kept.settled().unwrap_or(0.0) * 100.0;
    eprintln!("{label} at 1920 x 1079 from {from} samples to {}, {settled:.1}% settled:", kept.samples().unwrap_or(0));
    for (samples, times) in sizes.iter().zip(&times) {
        eprintln!("  {samples:2} samples: {:6.1} ms, {:5.1} ms a sample, {:.0?}", median(times), median(times) / *samples as f64, times);
    }
}

/// What a picture of a turning Rendered view costs (`docs/07` R4.6): one
/// sample of the scene from a camera a little further round each time, its
/// sums kept on the card and brought back, `TEQUILA_ROUNDS` (100) times at
/// each size - 356 x 200 is a window's of 1500 x 900, a quarter each way -
/// with `TEQUILA_PAUSE` (0) milliseconds between two, as the denoiser takes
/// them in the application: the milliseconds a call.
#[test]
#[ignore]
fn what_a_moving_picture_costs() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, mut settings, label) = shot(2);
    let still = settings.camera.camera_to_world;
    let rounds = env_or("TEQUILA_ROUNDS", 100usize);
    let pause = std::time::Duration::from_secs_f64(env_or("TEQUILA_PAUSE", 0.0f64) / 1e3);
    let renderer = GpuRenderer::new(gpu, &scene);
    renderer.render_pass(&mut Framebuffer::new(512, 288), &settings, 2);
    for (width, height) in [(8usize, 8usize), (178, 100), (356, 200), (712, 400)] {
        let mut kept = tequila_render_gpu::transport::KeptPixels::new();
        let mut framebuffer = Framebuffer::new(width, height);
        let mut times = Vec::new();
        for round in 0..rounds + 10 {
            settings.camera.camera_to_world = tequila_core::math::Mat4::rotation(tequila_core::math::vec3(0.0, 1.0, 0.0), round as f32 * 0.01) * still;
            framebuffer.clear();
            kept.forget();
            let started = std::time::Instant::now();
            renderer.render_pass_kept(&mut kept, &mut framebuffer, &settings, 1, true, false);
            times.push(started.elapsed().as_secs_f64() * 1e3);
            std::thread::sleep(pause);
        }
        // The first few find the card's pace and wake it.
        let mut times = times.split_off(10);
        times.sort_by(f64::total_cmp);
        eprintln!("{label} at {width} x {height}: {:.2} ms a picture, {:.2} for the quickest tenth and {:.2} for the slowest", median(&times), times[times.len() / 10], times[times.len() * 9 / 10]);
    }
}

/// What settling pixels saves on the card (`docs/07` R4,
/// `GpuRenderer::render_pass_settling`): the scene at `TEQUILA_WIDTH` x
/// `TEQUILA_HEIGHT` (1920 x 1080), `TEQUILA_SAMPLES` (256) samples in calls
/// of `TEQUILA_CALL` (32) as the application's final render makes them,
/// settling pixels at `TEQUILA_THRESHOLD` (0.01, the Headphones' own) and
/// sampling every pixel, taking turns `TEQUILA_ROUNDS` (2) times: the
/// seconds, the samples drawn a pixel and how much settled.
#[test]
#[ignore]
fn what_settling_saves() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, mut settings, label) = shot(7);
    let (width, height) = (env_or("TEQUILA_WIDTH", 1920usize), env_or("TEQUILA_HEIGHT", 1080usize));
    let samples = env_or("TEQUILA_SAMPLES", 256u32);
    let call = env_or("TEQUILA_CALL", 32u32);
    let rounds = env_or("TEQUILA_ROUNDS", 2usize);
    settings.config.adaptive_sampling_threshold = env_or("TEQUILA_THRESHOLD", 0.01f32);
    let renderer = GpuRenderer::new(gpu, &scene);
    let mut warm = Framebuffer::new(width, height);
    renderer.render_pass_settling(&mut warm, &settings, 20);
    let mut times = [Vec::new(), Vec::new()];
    let mut last: [Option<Framebuffer>; 2] = [None, None];
    for round in 0..rounds {
        for settle in [round % 2 == 0, round % 2 == 1] {
            let mut framebuffer = Framebuffer::new(width, height);
            let started = std::time::Instant::now();
            // As the final render goes on: to the samples asked of every
            // pixel still sampling, or until every pixel has settled.
            while framebuffer.min_samples() < samples && framebuffer.converged_fraction() < 1.0 {
                if settle {
                    let more = call.min(samples - framebuffer.max_samples());
                    renderer.render_pass_settling(&mut framebuffer, &settings, more);
                } else {
                    let more = call.min(samples - framebuffer.min_samples());
                    renderer.render_pass(&mut framebuffer, &settings, more);
                }
            }
            times[usize::from(settle)].push(started.elapsed().as_secs_f64());
            last[usize::from(settle)] = Some(framebuffer);
        }
    }
    let pixels = (width * height) as f64;
    eprintln!("{label} at {width} x {height}, {samples} samples in calls of {call}, settling at {}:", settings.config.adaptive_sampling_threshold);
    for (which, name) in [(1, "settling"), (0, "every pixel")] {
        let framebuffer = last[which].as_ref().expect("rendered");
        let drawn = framebuffer.pixels().iter().map(|p| p.samples as f64).sum::<f64>() / pixels;
        eprintln!("  {name}: {:.2} s, {drawn:.1} samples a pixel, {:.1}% settled, {:?}", median(&times[which]), framebuffer.converged_fraction() * 100.0, times[which]);
    }
    // Where the samples went, for a person to see: each pixel's samples,
    // dark for few and bright for all of them, as a picture.
    if let Some(folder) = std::env::var_os("TEQUILA_PICTURES") {
        let framebuffer = last[1].as_ref().expect("rendered");
        let path = std::path::Path::new(&folder).join("samples-a-pixel.bmp");
        std::fs::write(&path, samples_map(framebuffer, samples)).unwrap();
        eprintln!("  each pixel's samples: {}", path.display());
    }
}

/// A picture of each pixel's samples, as a 24-bit BMP: the fewest the
/// settling allows (16) dark blue, `most` bright yellow.
fn samples_map(framebuffer: &Framebuffer, most: u32) -> Vec<u8> {
    let (width, height) = (framebuffer.width, framebuffer.height);
    let row = (width * 3).next_multiple_of(4);
    let size = 54 + row * height;
    let mut bmp = Vec::with_capacity(size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(size as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(width as i32).to_le_bytes());
    bmp.extend_from_slice(&(height as i32).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&24u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 24]);
    let (few, many) = ([40.0f32, 20.0, 70.0], [250.0f32, 220.0, 90.0]);
    for y in (0..height).rev() {
        for x in 0..width {
            let samples = framebuffer.pixels()[y * width + x].samples;
            let t = ((samples.max(16) - 16) as f32 / (most - 16).max(1) as f32).clamp(0.0, 1.0).sqrt();
            let [r, g, b] = std::array::from_fn(|c| (few[c] + (many[c] - few[c]) * t) as u8);
            bmp.extend_from_slice(&[b, g, r]);
        }
        bmp.resize(bmp.len() + row - width * 3, 0);
    }
    bmp
}

fn median(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// The counters a sample of the counting kernel hands back, in its six
/// channels: the segments its paths took (a turn of path()'s outer loop),
/// the turns of the segment's loop, the walks made at path()'s one place,
/// the light sample's shadow rays, the light samples, and the material
/// programs run.
const COUNTERS: [&str; 6] = ["segments", "turns", "walks", "shadow rays", "light samples", "programs"];

/// The kernel with each sample's counters as its radiance and background.
fn counting(source: String) -> String {
    let s = plain(source);
    let s = swap(&s, "fn path(x: u32, y: u32, sample_index: u32) -> PathOut {\n", "var<private> dbg: array<u32, 6>;\nfn path(x: u32, y: u32, sample_index: u32) -> PathOut {\n    dbg = array<u32, 6>(0u, 0u, 0u, 0u, 0u, 0u);\n");
    let s = swap(&s, "        var ended = true;\n", "        dbg[0] += 1u;\n        var ended = true;\n");
    let s = swap(&s, "            var found: WalkEnd;\n", "            var found: WalkEnd;\n            dbg[1] += 1u;\n");
    let s = swap(&s, "                found = walk_ray(w);\n", "                found = walk_ray(w);\n                dbg[2] += 1u;\n");
    let s = swap(
        &s,
        "let v = walk_ray(walk);",
        "let v = walk_ray(walk); dbg[3] += 1u;",
    );
    let s = swap(&s, "let direct = direct_light(&s, light);", "let direct = direct_light(&s, light); dbg[4] += 1u;");
    let s = swap(&s, "let shaded = material_at(wanted_entry(want, at), at, surf, along, ray, spread, rounded);", "let shaded = material_at(wanted_entry(want, at), at, surf, along, ray, spread, rounded); dbg[5] += 1u;");
    swap(
        &s,
        "    return out;\n}\n\n@compute",
        "    out.radiance = vec3<f32>(f32(dbg[0]), f32(dbg[1]), f32(dbg[2]));\n    out.background = vec3<f32>(f32(dbg[3]), f32(dbg[4]), f32(dbg[5]));\n    out.coverage = 1.0;\n    return out;\n}\n\n@compute",
    )
}

/// How the scene's paths run on the card: each counter's mean a sample, and
/// how evenly a warp's 32 threads (8 x 4 pixels of a workgroup's 8 x 8)
/// share the segment loop's turns - the share of the warp's turns its
/// threads are busy, with the samples each thread takes in turn as now (a
/// warp waits at each sample for its longest path) and as they would be
/// were a thread to start its next sample as soon as its path ends, over a
/// dispatch of 4 or 16 samples. `TEQUILA_SAMPLES` samples (16).
#[test]
#[ignore]
fn how_the_paths_run() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, mut settings, label) = shot(2);
    settings.reject_fireflies = false;
    settings.clamp_direct = None;
    settings.clamp_indirect = None;
    let samples = env_or("TEQUILA_SAMPLES", 16usize);
    let mut renderer = GpuRenderer::new(gpu, &scene);
    renderer.accumulate_on_card = false;
    let variant = renderer.features;
    renderer.set_kernel_edited(variant, &counting);
    let pixels = WIDTH * HEIGHT;
    // counts[k][sample][pixel]
    let mut counts = vec![vec![vec![0u32; pixels]; samples]; COUNTERS.len()];
    let mut framebuffer = Framebuffer::new(WIDTH, HEIGHT);
    let mut before = vec![[0f32; 6]; pixels];
    for i in 0..samples {
        renderer.render_pass(&mut framebuffer, &settings, 1);
        for (p, pixel) in framebuffer.pixels().iter().enumerate() {
            let now = [pixel.sum.r, pixel.sum.g, pixel.sum.b, pixel.background_sum.r, pixel.background_sum.g, pixel.background_sum.b];
            for k in 0..6 {
                counts[k][i][p] = (now[k] - before[p][k]).round() as u32;
            }
            before[p] = now;
        }
    }
    eprintln!("{label}, {samples} samples, its kernel {}:", variant.names());
    let n = (samples * pixels) as f64;
    for (k, name) in COUNTERS.iter().enumerate() {
        let total: u64 = counts[k].iter().flatten().map(|&c| c as u64).sum();
        let most = counts[k].iter().flatten().copied().max().unwrap_or(0);
        eprintln!("  {name}: {:.3} a sample, at most {most}", total as f64 / n);
    }
    // Histogram of turns a sample.
    let turns = &counts[1];
    let mut histogram = std::collections::BTreeMap::new();
    for &t in turns.iter().flatten() {
        *histogram.entry(t.min(40)).or_insert(0u64) += 1;
    }
    eprintln!("  turns a sample (40 = 40 or more): {:?}", histogram.iter().map(|(t, c)| format!("{t}:{:.4}", *c as f64 / n)).collect::<Vec<_>>().join(" "));
    // Warps: 8 x 4 pixels, within each 8 x 8 workgroup.
    let warps: Vec<Vec<usize>> = (0..HEIGHT.div_ceil(4))
        .flat_map(|wy| (0..WIDTH / 8).map(move |wx| (wx, wy)))
        .map(|(wx, wy)| (0..4).flat_map(|dy| (0..8).map(move |dx| (wx * 8 + dx, wy * 4 + dy))).filter(|&(_, y)| y < HEIGHT).map(|(x, y)| y * WIDTH + x).collect())
        .collect();
    for group in [1usize, 4, 16] {
        if group > samples {
            continue;
        }
        let (mut busy, mut held) = (0u64, 0u64);
        let (mut busy_merged, mut held_merged) = (0u64, 0u64);
        for warp in &warps {
            for start in (0..samples - samples % group).step_by(group) {
                // As now: each sample, the warp held for its longest path.
                for i in start..start + group {
                    let most = warp.iter().map(|&p| turns[i][p]).max().unwrap_or(0) as u64;
                    busy += warp.iter().map(|&p| turns[i][p] as u64).sum::<u64>();
                    held += most * warp.len() as u64;
                }
                // Merged: each thread's samples one after another.
                let sums: Vec<u64> = warp.iter().map(|&p| (start..start + group).map(|i| turns[i][p] as u64).sum()).collect();
                busy_merged += sums.iter().sum::<u64>();
                held_merged += sums.iter().copied().max().unwrap_or(0) * warp.len() as u64;
            }
        }
        eprintln!(
            "  {group} samples a dispatch: threads busy {:.1}% of their warp's turns as now; {:.1}% were each to start its next sample at once",
            100.0 * busy as f64 / held as f64,
            100.0 * busy_merged as f64 / held_merged as f64
        );
    }
}

/// How full a warp is at each of the segment loop's costly places: of the
/// warp's 32 threads, how many are at the place in the turns any of them is
/// - the turn itself, the material's program, the light sample, a walk -
/// and how often a warp goes there a sample, against the most any one of its
/// threads does, the least it could. The outer loop's turns are the warp's
/// together: its threads wait for each other as each segment ends.
/// `TEQUILA_SAMPLES` samples (4).
#[test]
#[ignore]
fn how_full_the_warps_run() {
    const PLACES: [&str; 4] = ["turns", "programs", "light samples", "walks"];
    // A pass hands back 144 bits a pixel: each place, three segments, twelve
    // turns of each; eight passes the first 24 segments.
    const PASSES: u32 = 8;
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, mut settings, label) = shot(2);
    settings.reject_fireflies = false;
    settings.clamp_direct = None;
    settings.clamp_indirect = None;
    let samples = env_or("TEQUILA_SAMPLES", 4u32);
    let mut renderer = GpuRenderer::new(gpu, &scene);
    renderer.accumulate_on_card = false;
    let variant = renderer.features;
    renderer.set_kernel_edited(variant, &|source: String| {
        let s = plain(source);
        let s = swap(
            &s,
            "fn path(x: u32, y: u32, sample_index: u32) -> PathOut {\n    var s = sampler_new(x, y, sample_index, frame.scene_seed);",
            "var<private> dbg: array<u32, 6>;\nvar<private> dbg_segment: u32;\nvar<private> dbg_turn: u32;\n\
             fn dbg_mark(place: u32) {\n    if (dbg_segment / 3u != frame.scene_seed % 8u) { return; }\n    let bit = place * 36u + (dbg_segment % 3u) * 12u + min(dbg_turn, 11u);\n    dbg[bit / 24u] |= 1u << (bit % 24u);\n}\n\
             fn path(x: u32, y: u32, sample_index: u32) -> PathOut {\n    dbg = array<u32, 6>(0u, 0u, 0u, 0u, 0u, 0u);\n    dbg_segment = 0xFFFFFFFFu;\n    var s = sampler_new(x, y, sample_index, frame.scene_seed / 8u);",
        );
        let s = swap(&s, "        var ended = true;\n", "        dbg_segment += 1u;\n        dbg_turn = 0xFFFFFFFFu;\n        var ended = true;\n");
        let s = swap(&s, "            var found: WalkEnd;\n", "            var found: WalkEnd;\n            dbg_turn += 1u;\n            dbg_mark(0u);\n");
        let s = swap(&s, "let shaded = material_at(wanted_entry(want, at), at, surf, along, ray, spread, rounded);", "let shaded = material_at(wanted_entry(want, at), at, surf, along, ray, spread, rounded); dbg_mark(1u);");
        let s = swap(&s, "let direct = direct_light(&s, light);", "let direct = direct_light(&s, light); dbg_mark(2u);");
        let s = swap(&s, "                found = walk_ray(w);\n", "                found = walk_ray(w);\n                dbg_mark(3u);\n");
        swap(
            &s,
            "    return out;\n}\n\n@compute",
            "    out.radiance = vec3<f32>(f32(dbg[0]), f32(dbg[1]), f32(dbg[2]));\n    out.background = vec3<f32>(f32(dbg[3]), f32(dbg[4]), f32(dbg[5]));\n    out.coverage = 1.0;\n    return out;\n}\n\n@compute",
        )
    });
    // Warps: 8 x 4 pixels, within each 8 x 8 workgroup.
    let warps: Vec<Vec<usize>> = (0..HEIGHT.div_ceil(4))
        .flat_map(|wy| (0..WIDTH / 8).map(move |wx| (wx, wy)))
        .map(|(wx, wy)| (0..4).flat_map(|dy| (0..8).map(move |dx| (wx * 8 + dx, wy * 4 + dy))).filter(|&(_, y)| y < HEIGHT).map(|(x, y)| y * WIDTH + x).collect())
        .collect();
    // A place's visits by threads, by warps, and the most by one thread,
    // summed over the warps' samples.
    let (mut threads, mut visits, mut least) = ([0u64; 4], [0u64; 4], [0u64; 4]);
    for sample in 0..samples {
        let mut mine = vec![[0u32; 4]; WIDTH * HEIGHT];
        for pass in 0..PASSES {
            settings.scene_seed = sample * PASSES + pass;
            let mut framebuffer = Framebuffer::new(WIDTH, HEIGHT);
            renderer.render_pass(&mut framebuffer, &settings, 1);
            let words = |p: usize| {
                let pixel = &framebuffer.pixels()[p];
                [pixel.sum.r, pixel.sum.g, pixel.sum.b, pixel.background_sum.r, pixel.background_sum.g, pixel.background_sum.b].map(|v| v as u32)
            };
            for warp in &warps {
                let held: Vec<[u32; 6]> = warp.iter().map(|&p| words(p)).collect();
                for bit in 0..144 {
                    let on = |w: &[u32; 6]| w[bit / 24] >> (bit % 24) & 1;
                    let n: u32 = held.iter().map(on).sum();
                    threads[bit / 36] += n as u64;
                    visits[bit / 36] += (n > 0) as u64;
                    if n > 0 {
                        warp.iter().zip(&held).for_each(|(&p, w)| mine[p][bit / 36] += on(w));
                    }
                }
            }
        }
        for warp in &warps {
            for place in 0..4 {
                least[place] += warp.iter().map(|&p| mine[p][place]).max().unwrap_or(0) as u64;
            }
        }
    }
    eprintln!("{label}, {samples} samples, its kernel {}:", variant.names());
    let n = (warps.len() * samples as usize) as f64;
    for (place, name) in PLACES.iter().enumerate() {
        eprintln!(
            "  {name}: {:.1} of 32 threads there; {:.2} times a sample for a warp, {:.2} the most by one of its threads",
            threads[place] as f64 / visits[place].max(1) as f64,
            visits[place] as f64 / n,
            least[place] as f64 / n
        );
    }
}

/// The scene's variant and each edit of it (`TEQUILA_EDITS`, all) written to
/// the folder `TEQUILA_KERNELS`: the joined source of each, by the edit's
/// name, and `constants.txt`, the pipeline's constants - for a tool that asks
/// the driver what it makes of a kernel.
#[test]
#[ignore]
fn the_kernels_written_out() {
    let folder = std::path::PathBuf::from(std::env::var("TEQUILA_KERNELS").expect("TEQUILA_KERNELS names a folder"));
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, _, label) = shot(2);
    let features = GpuRenderer::new(gpu, &scene).features;
    let wanted = std::env::var("TEQUILA_EDITS").ok();
    std::fs::write(folder.join("constants.txt"), features.constants().iter().map(|(name, v)| format!("{name} {v}\n")).collect::<String>()).expect("the constants are written");
    let source = plain(tequila_render_gpu::shader::source("transport"));
    std::fs::write(folder.join("variant.wgsl"), &source).expect("the source is written");
    for (name, edit) in edits().iter().filter(|(name, _)| wanted.as_ref().is_none_or(|w| w.split(',').any(|n| n.trim() == name))) {
        std::fs::write(folder.join(format!("{name}.wgsl")), edit(source.clone())).expect("the source is written");
    }
    eprintln!("{label}: {}", features.names());
}

/// What each material's program holds: its instructions in the order they
/// run, by opcode (program.wgsl's OP_*) and settings, the bump's after them,
/// and how many triangles glow.
#[test]
#[ignore]
fn what_the_programs_hold() {
    let (scene, _, label) = shot(2);
    let pictures = tequila_render_gpu::textures::CardPictures::of(&scene);
    let on_card = tequila_render_gpu::transport::pictures_on(&pictures, &wgpu::Limits::default());
    let lowered: Vec<_> = tequila_render_gpu::transport::lower_programs_with(&scene, on_card).into_iter().map(|l| l.ok().flatten()).collect();
    let table = tequila_render_gpu::program::ProgramTable::new(&lowered);
    let list = |start: u32, end: u32| {
        let (mut pc, mut out) = (start as usize, Vec::new());
        while pc < end as usize {
            let (head, settings) = (table.words[pc], table.words[pc + 1]);
            out.push(format!("{}:{settings:x}", head & 0xFF));
            pc += 2 + (head >> 24) as usize;
        }
        format!("{} ({})", out.len(), out.join(" "))
    };
    let glowing = tequila_render_gpu::emitters::EmitterRecords::of(&scene, &|n| n);
    eprintln!("{label}: {} instances, {} lights, a tree of {} nodes for its glowing triangles", scene.instances.len(), scene.lights.len(), glowing.nodes.len());
    for (i, h) in table.headers.iter().enumerate() {
        let used = scene.instances.iter().filter(|x| x.material.0 as usize == i).count();
        if h.flags == 0 {
            eprintln!("  material {i}, {used} parts: no program");
            continue;
        }
        eprintln!("  material {i}, {used} parts, flags {:x}: main {}; bump {}; {} writes", h.flags, list(h.main_start, h.main_end), list(h.bump_start, h.bump_end), h.writes_count);
    }
}

/// What the camera meets first at each pixel, one sample a pixel: the
/// instance (-1 for nothing) written to `TEQUILA_IDS` as little-endian i32s,
/// row by row, and each instance's material printed, for reading a noise
/// map by part.
#[test]
#[ignore]
fn what_the_camera_meets() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, mut settings, label) = shot(2);
    settings.reject_fireflies = false;
    settings.clamp_direct = None;
    settings.clamp_indirect = None;
    let mut renderer = GpuRenderer::new(gpu, &scene);
    renderer.accumulate_on_card = false;
    let variant = renderer.features;
    renderer.set_kernel_edited(variant, &|source: String| {
        let s = plain(source);
        let s = swap(&s, "fn path(x: u32, y: u32, sample_index: u32) -> PathOut {\n", "var<private> dbg_first: f32;\nfn path(x: u32, y: u32, sample_index: u32) -> PathOut {\n    dbg_first = -2.0;\n");
        let s = swap(
            &s,
            "            if (phase == PH_TRACED) {\n                let hit = seg_hit;\n",
            "            if (phase == PH_TRACED) {\n                let hit = seg_hit;\n                if (dbg_first == -2.0) { if (hit.kind == RAY_QUERY_INTERSECTION_NONE) { dbg_first = -1.0; } else { dbg_first = f32(scene_instances[hit.instance_custom_data].instance); } }\n",
        );
        swap(&s, "    return out;\n}\n\n@compute", "    out.radiance = vec3<f32>(dbg_first + 2.0, 0.0, 0.0);\n    out.background = vec3<f32>(0.0);\n    out.coverage = 1.0;\n    return out;\n}\n\n@compute")
    });
    let mut framebuffer = Framebuffer::new(WIDTH, HEIGHT);
    renderer.render_pass(&mut framebuffer, &settings, 1);
    let ids: Vec<i32> = framebuffer.pixels().iter().map(|p| p.sum.r.round() as i32 - 2).collect();
    if let Ok(path) = std::env::var("TEQUILA_IDS") {
        std::fs::write(&path, ids.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).expect("the ids are written");
    }
    eprintln!("{label}: {} instances", scene.instances.len());
    let mut seen = std::collections::BTreeMap::new();
    for &id in &ids {
        *seen.entry(id).or_insert(0usize) += 1;
    }
    for (id, n) in seen {
        if id < 0 {
            eprintln!("  nothing: {n} pixels");
            continue;
        }
        let instance = &scene.instances[id as usize];
        let m = &scene.materials[instance.material.0 as usize];
        eprintln!(
            "  {id}: {n} pixels, material {} (program {}), base {:.3} {:.3} {:.3} metal {:.2} diffuse rough {:.2}, specular {:.2} rough {:.3} ior {:.2}, coat {:.2}, fuzz {:.2}",
            instance.material.0,
            scene.programs.get(instance.material.0 as usize).is_some_and(|p| p.is_some()),
            m.base_color.r,
            m.base_color.g,
            m.base_color.b,
            m.base_metalness,
            m.base_diffuse_roughness,
            m.specular_weight,
            m.specular_roughness,
            m.specular_ior,
            m.coat_weight,
            m.fuzz_weight
        );
    }
}

/// What the edits `TEQUILA_EDITS` names cost the cold compile, against the
/// kernel as it is: the whole kernel, and the scene's variant with
/// `TEQUILA_VARIANT=1`; interleaved rounds (`TEQUILA_ROUNDS`, 3), each build
/// salted so nothing is cached.
#[test]
#[ignore]
fn what_the_edits_cost_to_compile() {
    use tequila_render_gpu::transport::cold_compile_time_edited_of;
    use tequila_render_gpu::variants::KernelFeatures;
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, _, label) = shot(2);
    let rounds = env_or("TEQUILA_ROUNDS", 3usize);
    let wanted = std::env::var("TEQUILA_EDITS").ok();
    let all = edits();
    let chosen: Vec<_> = all.iter().filter(|(name, _)| wanted.as_ref().is_none_or(|w| w.split(',').any(|n| n.trim() == name))).collect();
    let renderer = GpuRenderer::new(gpu, &scene);
    let kernel = if env_or("TEQUILA_VARIANT", 0u32) != 0 { renderer.features } else { KernelFeatures::ALL };
    eprintln!("{label}: cold compiles of the kernel keeping {}", kernel.names());
    let salt = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.subsec_nanos() ^ d.as_secs() as u32);
    let mut times: Vec<Vec<f64>> = vec![Vec::new(); chosen.len() + 1];
    let mut n = 0u32;
    for round in 0..rounds {
        let mut order: Vec<usize> = (0..=chosen.len()).collect();
        let len = order.len();
        order.rotate_left(round % len);
        for which in order {
            n += 1;
            let t = if which == 0 {
                cold_compile_time_edited_of(&renderer, salt.wrapping_add(n), &plain, kernel)
            } else {
                cold_compile_time_edited_of(&renderer, salt.wrapping_add(n), &*chosen[which - 1].1, kernel)
            };
            times[which].push(t.as_secs_f64());
            eprintln!("  round {round}: {} {:.1} s", if which == 0 { "as it is" } else { &chosen[which - 1].0 }, t.as_secs_f64());
        }
    }
    eprintln!("as it is: {:.1} s {:?}", median(&times[0]), times[0]);
    for (i, (name, _)) in chosen.iter().enumerate() {
        eprintln!("  {name}: {:.1} s {:?}", median(&times[i + 1]), times[i + 1]);
    }
}

/// The scene's variant built through a kernel cache in `TEQUILA_KEPT`, so
/// the driver's compiled pipeline (Vulkan's pipeline cache) is kept there
/// as a file, for reading what the driver made of it (its registers).
#[test]
#[ignore]
fn the_variant_kept() {
    use tequila_render_gpu::variants::KernelCache;
    let Ok(dir) = std::env::var("TEQUILA_KEPT") else { return };
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, _, label) = shot(2);
    let cache = KernelCache::new(&dir, &gpu.info);
    let renderer = GpuRenderer::with_cache(gpu, &scene, &cache);
    renderer.wait_for_aside();
    eprintln!("{label}: kernel {} kept in {dir}", renderer.kernel_now().names());
}

/// What an edit costs before its first picture (`docs/07` R4.3): the scene
/// after a material's colour changed, and after a part moved, made anew by
/// the application's caches, set up on the card from nothing and drawn at one
/// sample, by parts; and taken up by the renderer the scene had
/// (`GpuRenderer::edited`) and drawn, as the view does it. `TEQUILA_ROUNDS`
/// (3) of each.
#[test]
#[ignore]
fn what_an_edit_costs() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let mut meshes = MeshCache::new();
    let (mut document, scene, settings, label) = opened(2, &mut environments, &mut meshes);
    let folder = std::env::temp_dir().join("tequila-edit-kernels");
    let cache = tequila_render_gpu::variants::KernelCache::new(&folder, &gpu.info);
    let renderer = GpuRenderer::with_cache(gpu.clone(), &scene, &cache);
    renderer.wait_for_aside();
    let mut framebuffer = Framebuffer::new(WIDTH, HEIGHT);
    renderer.render_pass(&mut framebuffer, &settings, 4);
    let mut live = Some(renderer);
    let triangles: usize = scene.meshes.iter().map(|m| m.indices.len() / 3).sum();
    let edges = scene.meshes.len();
    eprintln!("{label}: {} parts, {edges} meshes, {triangles} triangles", scene.instances.len());
    let material = document.materials.keys().next().expect("a material");
    let part = document.tree.iter().find(|n| n.mesh().is_some()).map(|n| n.id).expect("a part");
    let mut bus = tequila_scene::command::CommandBus::new();
    let mut before = scene;
    let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
    for edit in ["a colour", "a part moved"] {
        for round in 0..env_or("TEQUILA_ROUNDS", 3usize) {
            if edit == "a colour" {
                let mut colour = document.materials.get(material).expect("the material").clone();
                colour.material_mut().base_color.r = 0.1 + 0.1 * round as f32;
                document.materials.insert_with_key(material, colour);
            } else {
                let step = tequila_core::math::Transform::translation(tequila_core::math::vec3(1e-4, 0.0, 0.0));
                let moved = step * document.tree.get(part).expect("the part").transform;
                bus.apply(&mut document, tequila_scene::command::Command::set_transform(part, moved)).expect("the part moved");
            }
            let t = std::time::Instant::now();
            let environment = environments.environment(&document.environment);
            let (mut scene, _) = snapshot(&document, environment, &mut meshes);
            scene.background = environments.background(&document.environment);
            let made = ms(t);
            let shared = scene.meshes.len() == before.meshes.len() && scene.meshes.iter().zip(&before.meshes).all(|(a, b)| std::sync::Arc::ptr_eq(a, b));
            let sky = std::sync::Arc::ptr_eq(&scene.environment, &before.environment);
            let done = |what: &str| {
                gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap_or_else(|e| panic!("{what}: {e}"));
            };
            let t = std::time::Instant::now();
            let renderer = live.take().expect("there throughout").edited(&scene, &cache);
            let taken_up = ms(t);
            let renderer = renderer.unwrap_or_else(|_| panic!("{edit} was not taken up"));
            let t = std::time::Instant::now();
            renderer.render_pass(&mut framebuffer, &settings, 1);
            let drawn = ms(t);
            live = Some(renderer);
            let t = std::time::Instant::now();
            drop(tequila_render_gpu::scene::GpuScene::upload(&gpu.device, &gpu.queue, &scene));
            done("shapes");
            let shapes = ms(t);
            let t = std::time::Instant::now();
            drop(tequila_render_gpu::environment::GpuEnvironment::upload(&gpu.device, &scene.environment, &scene.background));
            done("environment");
            let environment = ms(t);
            let t = std::time::Instant::now();
            drop(tequila_render_gpu::textures::CardPictures::of(&scene));
            let pictures = ms(t);
            let t = std::time::Instant::now();
            let renderer = GpuRenderer::with_cache(gpu.clone(), &scene, &cache);
            let set_up = ms(t);
            let t = std::time::Instant::now();
            renderer.render_pass(&mut framebuffer, &settings, 1);
            eprintln!(
                "  {edit}: the scene {made:.1} ms (shapes shared {shared}, sky {sky}); taken up in {taken_up:.1} ms, the first pass {drawn:.1}; from nothing, set up {set_up:.1} ms, of which about: shapes {shapes:.1}, environment {environment:.1}, pictures read {pictures:.1}, kernel {:.1}; the first pass {:.1} ms",
                renderer.kernel_seconds * 1000.0,
                ms(t)
            );
            before = scene;
        }
    }
}

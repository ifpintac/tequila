//! The transport split into its pipelines (`docs/07` D5,
//! `tequila_render_gpu::lanes`) renders the picture the whole kernel does,
//! to the bit: the same paths, the same draws in the same order, a lane's
//! variables carried from one pipeline to the next unchanged. Each scene
//! renders with its own variant, whole and split, the processor adding the
//! card's samples up (every sample compared), and then on the card.

use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_render_gpu::variants::KernelFeatures;
use tequila_scene::parity;
use tequila_scene::snapshot::snapshot;

fn bits(p: &tequila_render_core::framebuffer::Pixel) -> [u32; 10] {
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

/// How many pixels of `name`'s picture the split puts apart from the whole
/// kernel's: with the processor adding up, and on the card.
fn apart(name: &str) -> (usize, usize) {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return (0, 0) };
    let scene = parity::scene(name).expect("the parity set has it");
    let document = scene.document();
    let camera = scene.camera(&document);
    let mut cache = scene.cache();
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut snapshot, _) = snapshot(&document, environment, &mut cache);
    snapshot.background = parity::background(&document);
    let settings = FrameSettings {
        camera,
        config: parity::config(&document),
        scene_seed: scene.seed,
        reject_fireflies: true,
        clamp_direct: None,
        clamp_indirect: None,
    };
    let mut renderer = GpuRenderer::new(gpu, &snapshot);
    if !tequila_render_gpu::transport::split_fits(&renderer.gpu) {
        eprintln!("{name}: this card does not take the split's pipelines");
        return (0, 0);
    }
    let mut counted = [0usize; 2];
    for (k, on_card) in [false, true].into_iter().enumerate() {
        renderer.accumulate_on_card = on_card;
        renderer.set_split(false);
        let mut whole = Framebuffer::new(scene.width, scene.height);
        renderer.render_pass(&mut whole, &settings, scene.samples);
        renderer.set_split(true);
        let mut split = Framebuffer::new(scene.width, scene.height);
        renderer.render_pass(&mut split, &settings, scene.samples);
        counted[k] = whole.pixels().iter().zip(split.pixels()).filter(|(a, b)| bits(a) != bits(b)).count();
        let mean = |f: &Framebuffer| f.pixels().iter().map(|p| p.mean()).map(|c| (c.r + c.g + c.b) as f64).sum::<f64>() / (3.0 * f.pixels().len() as f64);
        eprintln!(
            "{name} ({}): the split {} pixels apart from the whole kernel ({} kept), means {:.6} and {:.6}",
            if on_card { "on the card" } else { "every sample" },
            counted[k],
            renderer.kernel.names(),
            mean(&whole),
            mean(&split)
        );
    }
    (counted[0], counted[1])
}

fn headphones() -> tequila_scene::SceneDocument {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tequila-format/tests/data/first_headphones.tequila");
    tequila_format::load(&path).expect("the Headphones sample loads").document
}

/// A bench scene (`tequila_scene::bench`) or the Headphones, as R0.1's bench
/// renders them: 960x540, adaptive sampling off.
fn bench_shot(name: &str) -> (tequila_render_core::scene::SceneSnapshot, FrameSettings) {
    let (width, height) = (960usize, 540usize);
    let (document, generated) = match tequila_scene::bench::BenchScene::from_name(name) {
        Some(scene) => (scene.build(), true),
        None => (headphones(), false),
    };
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut scene, _) = snapshot(&document, environment, &mut tequila_scene::snapshot::MeshCache::new());
    scene.background = environments.background(&document.environment);
    let aspect = width as f32 / height as f32;
    let camera = if generated { tequila_scene::bench::product_camera(&document, aspect) } else { document.cameras.active().camera };
    let mut config = document.lighting.config();
    config.spectral = document.render.spectral;
    config.adaptive_sampling_threshold = 0.0;
    let (reject_fireflies, clamp_indirect, clamp_direct) =
        if generated { (true, None, None) } else { (document.render.reject_fireflies, document.render.clamp_indirect, document.render.clamp_direct) };
    (scene, FrameSettings { camera, config, scene_seed: 2, reject_fireflies, clamp_direct, clamp_indirect })
}

fn median(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// What the split costs to render: the same samples at the bench's size,
/// 960x540, each scene's own variant whole and split, interleaved
/// (`TEQUILA_ROUNDS`, 5), the medians. Run by hand: `cargo test --release
/// --test split -- --ignored --nocapture render`.
#[test]
#[ignore]
fn what_the_split_costs_to_render() {
    let rounds: usize = std::env::var("TEQUILA_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let samples: u32 = std::env::var("TEQUILA_SAMPLES").ok().and_then(|v| v.parse().ok()).unwrap_or(64);
    let names = std::env::var("TEQUILA_SCENES").unwrap_or_else(|_| "simple_product,cad_assembly,lamp_lit,headphones,subsurface_product".to_string());
    let (width, height) = (960usize, 540usize);
    for name in names.split(',').map(str::trim) {
        let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
        let (scene, settings) = bench_shot(name);
        // TEQUILA_SPLIT_WHOLE: the whole kernel, as one and split, in place
        // of the scene's own variant.
        let whole = std::env::var_os("TEQUILA_SPLIT_WHOLE").is_some().then_some(KernelFeatures::ALL);
        let mut renderer = GpuRenderer::with_kernel(gpu, &scene, whole);
        let mut times: [Vec<f64>; 2] = [Vec::new(), Vec::new()];
        renderer.set_split(true);
        let split = renderer.is_split();
        assert!(split);
        for round in 0..rounds {
            let order = if round % 2 == 0 { [0, 1] } else { [1, 0] };
            for which in order {
                if renderer.is_split() != (which == 1) {
                    renderer.set_split(which == 1);
                }
                let mut warm = Framebuffer::new(width, height);
                renderer.render_pass(&mut warm, &settings, 4);
                let mut framebuffer = Framebuffer::new(width, height);
                let started = std::time::Instant::now();
                renderer.render_pass(&mut framebuffer, &settings, samples);
                times[which].push(started.elapsed().as_secs_f64());
            }
        }
        let rate = |t: f64| (width * height) as f64 * samples as f64 / t / 1e6;
        let (whole, split) = (median(&times[0]), median(&times[1]));
        eprintln!(
            "{name} ({}), {samples} samples at {width}x{height}: whole {whole:.3} s ({:.1} M samples/s), split {split:.3} s ({:.1} M samples/s): {:.2} of the whole's time",
            renderer.kernel.names(),
            rate(whole),
            rate(split),
            split / whole
        );
    }
}

/// What the split saves the cold compile: the whole kernel and the scenes'
/// own variants, each as one pipeline and split (its three compiled at
/// once), interleaved, every other round in the opposite order
/// (`TEQUILA_COMPILE_ROUNDS`, 3), the medians; and each of the split's
/// pipelines alone. Run by hand: `cargo test --release --test split --
/// --ignored --nocapture compile`.
#[test]
#[ignore]
fn what_the_split_saves_to_compile() {
    use tequila_render_gpu::transport::{cold_compile_time_of, cold_split_compile_time_of, cold_split_stage_times_of};
    let rounds: u32 = std::env::var("TEQUILA_COMPILE_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(3);
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (grey, _) = bench_shot("simple_product");
    let renderer = GpuRenderer::with_kernel(gpu, &grey, Some(KernelFeatures::ALL));
    let mut kernels = vec![("whole".to_string(), KernelFeatures::ALL)];
    for name in ["simple_product", "lamp_lit", "headphones", "subsurface_product"] {
        let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
        let (scene, _) = bench_shot(name);
        kernels.push((name.to_string(), GpuRenderer::new(gpu, &scene).features));
    }
    let salt = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.subsec_nanos() ^ d.as_secs() as u32);
    let mut n = 0u32;
    let mut next = || {
        n += 1;
        salt.wrapping_add(n * 7919)
    };
    let mut times: Vec<[Vec<f64>; 2]> = vec![[Vec::new(), Vec::new()]; kernels.len()];
    for round in 0..rounds {
        let mut order: Vec<usize> = (0..kernels.len()).collect();
        if round % 2 == 1 {
            order.reverse();
        }
        for k in order {
            let (name, kernel) = &kernels[k];
            let both = if round % 2 == 0 { [0, 1] } else { [1, 0] };
            for which in both {
                let t = if which == 0 { cold_compile_time_of(&renderer, next(), *kernel) } else { cold_split_compile_time_of(&renderer, next(), *kernel) }.as_secs_f64();
                eprintln!("round {round}, {name} {}: {t:.2} s", if which == 0 { "whole" } else { "split" });
                times[k][which].push(t);
            }
        }
    }
    for ((name, kernel), t) in kernels.iter().zip(&times) {
        let stages = cold_split_stage_times_of(&renderer, next(), *kernel);
        let alone: Vec<String> = stages.iter().zip(["trace", "programs", "shade"]).filter_map(|(t, s)| t.map(|t| format!("{s} {:.2} s", t.as_secs_f64()))).collect();
        eprintln!(
            "{name} ({}): one pipeline {:.2} s, split {:.2} s ({:.2} of it); alone, {}",
            kernel.names(),
            median(&t[0]),
            median(&t[1]),
            median(&t[1]) / median(&t[0]),
            alone.join(", ")
        );
    }
}

/// The kernel as one pipeline against the one in `TEQUILA_KERNEL_BEFORE`
/// (main's joined source, say): each bench scene's own variant built from
/// each, the same picture to the bit, and the time each takes to render it,
/// 64 samples at 960x540, interleaved (`TEQUILA_ROUNDS`, 5). What the
/// split's code, which the one pipeline leaves out, costs the variants the
/// renderer renders with. Run by hand: `cargo test --release --test split
/// -- --ignored --nocapture as_before`.
#[test]
#[ignore]
fn the_kernel_as_one_renders_as_before() {
    let Ok(path) = std::env::var("TEQUILA_KERNEL_BEFORE") else { return };
    let before = std::fs::read_to_string(path).expect("the kernel before reads");
    let rounds: usize = std::env::var("TEQUILA_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let samples: u32 = 64;
    let names = std::env::var("TEQUILA_SCENES").unwrap_or_else(|_| "simple_product,lamp_lit,headphones".to_string());
    let (width, height) = (960usize, 540usize);
    for name in names.split(',').map(str::trim) {
        let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
        let (scene, settings) = bench_shot(name);
        let mut renderer = GpuRenderer::new(gpu, &scene);
        let variant = renderer.kernel;
        let mut times: [Vec<f64>; 2] = [Vec::new(), Vec::new()];
        let mut pictures: [Option<Framebuffer>; 2] = [None, None];
        for round in 0..rounds {
            let order = if round % 2 == 0 { [0, 1] } else { [1, 0] };
            for which in order {
                if which == 0 {
                    let source = before.clone();
                    renderer.set_kernel_edited(variant, &move |_| source.clone());
                } else {
                    renderer.set_kernel_edited(variant, &|s| s);
                }
                let mut warm = Framebuffer::new(width, height);
                renderer.render_pass(&mut warm, &settings, 4);
                let mut framebuffer = Framebuffer::new(width, height);
                let started = std::time::Instant::now();
                renderer.render_pass(&mut framebuffer, &settings, samples);
                times[which].push(started.elapsed().as_secs_f64());
                pictures[which] = Some(framebuffer);
            }
        }
        let (a, b) = (pictures[0].as_ref().unwrap(), pictures[1].as_ref().unwrap());
        let apart = a.pixels().iter().zip(b.pixels()).filter(|(p, q)| bits(p) != bits(q)).count();
        let (old, new) = (median(&times[0]), median(&times[1]));
        eprintln!("{name} ({}): before {old:.3} s, now {new:.3} s ({:.3} of before); {apart} pixels apart", variant.names(), new / old);
        assert_eq!(apart, 0, "{name}: the kernel as one pipeline is not the picture it was");
    }
}

macro_rules! same {
    ($($test:ident: $scene:expr),* $(,)?) => {$(
        #[test]
        fn $test() {
            assert_eq!(apart($scene), (0, 0), "{}: the split's picture is not the whole kernel's", $scene);
        }
    )*};
}

same! {
    the_grey_product_split: "grey_product",
    the_textured_product_split: "textured_product",
    the_product_on_its_floor_split: "product_floor",
    a_liquid_in_glass_split: "liquid_in_glass",
    // Cutouts a program drives: a shadow ray of the shade meeting one sends
    // the lane back to set its segment out again, the crossing asked about.
    a_cut_out_grille_split: "cutout_grille",
    both_kinds_of_cutout_split: "mixed_cutouts",
    perforated_sheets_split: "perforated_sheets",
    cut_glass_split: "cut_glass",
    half_there_split: "half_there",
    deep_relief_split: "deep_relief",
    // Cutaways: hits that are a cutter's cap, carried with their cap.
    cutaways_split: "cutaways",
}

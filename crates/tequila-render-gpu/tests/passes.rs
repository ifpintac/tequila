//! A render's passes and light groups on the card (`passes.rs`,
//! `passes.wgsl`) are the processor's: each light path pass, each light
//! group, the shadow, the occlusion, the place and the depth, the parts and
//! the materials met, and the mattes, pixel by pixel over the parity set's
//! scenes, from the same samples in the same order.

use tequila_core::spectrum::Spectrum;
use tequila_render_core::aov::AovSet;
use tequila_render_core::framebuffer::{AovBuffers, Framebuffer};
use tequila_render_core::light::LightSet;
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_cpu::{render_pass_with_aovs, Device, EmbreeIntersector, RenderContext};
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::passes::Asked;
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer, KeptPixels, Window};
use tequila_scene::parity;
use tequila_scene::snapshot::{snapshot, MeshCache};

const WIDTH: usize = 160;
const HEIGHT: usize = 90;
const SAMPLES: u32 = 64;

/// One kernel compiled at a time: a cold one takes gigabytes.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The parity set's `name`, its lamps in the light layers 0, 1 and 2 by
/// turns, and how it is seen.
fn scene(name: &str) -> (SceneSnapshot, FrameSettings) {
    let scene = parity::scene(name).unwrap_or_else(|| panic!("the parity set has {name}"));
    let document = scene.document();
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let mut cache: MeshCache = scene.cache();
    let (mut snap, _) = snapshot(&document, environment, &mut cache);
    snap.background = parity::background(&document);
    let lights: Vec<_> = snap.lights.lights().iter().enumerate().map(|(i, light)| light.clone().with_layer(i as u8 % 3)).collect();
    if !lights.is_empty() {
        snap.lights = std::sync::Arc::new(LightSet::new(lights));
    }
    for instance in &mut snap.instances {
        if let Some(light) = instance.light.filter(|_| instance.light_proxy) {
            instance.light_layer = light as u8 % 3;
        }
    }
    let settings = FrameSettings { camera: scene.camera(&document), config: parity::config(&document), scene_seed: scene.seed, reject_fireflies: false, clamp_direct: None, clamp_indirect: None };
    (snap, settings)
}

/// The picture and its passes by the processor.
fn by_processor(snap: &SceneSnapshot, settings: &FrameSettings, set: &AovSet, samples: u32) -> (Framebuffer, AovBuffers) {
    let intersector = EmbreeIntersector::build(&Device::shared().expect("an Embree device"), snap.clone()).expect("builds");
    let context = RenderContext { camera: settings.camera, config: settings.config.clone(), scene_seed: settings.scene_seed, reject_fireflies: settings.reject_fireflies, ..RenderContext::default() };
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(60_000);
    let (mut frame, mut passes) = (Framebuffer::new(WIDTH, HEIGHT), AovBuffers::new(WIDTH, HEIGHT, set));
    render_pass_with_aovs(&intersector, &mut frame, Some((&mut passes, set)), &context, &schedule, samples);
    (frame, passes)
}

fn asked(snap: &SceneSnapshot, set: &AovSet) -> Asked {
    Asked::of(set, snap, RenderContext::default().ambient_occlusion_radius).expect("the card keeps them")
}

/// The same by the card, `parts` of its samples at a time.
fn by_card(renderer: &GpuRenderer, snap: &SceneSnapshot, settings: &FrameSettings, set: &AovSet, parts: &[u32]) -> (Framebuffer, AovBuffers) {
    let mut kept = KeptPixels::new().with_passes(asked(snap, set));
    let (mut frame, mut passes) = (Framebuffer::new(WIDTH, HEIGHT), AovBuffers::new(WIDTH, HEIGHT, set));
    for (i, &samples) in parts.iter().enumerate() {
        renderer.render_pass_kept(&mut kept, &mut frame, settings, samples, i + 1 == parts.len(), false);
    }
    renderer.bring_passes(&kept, &mut frame, &mut passes);
    (frame, passes)
}

/// Each pass as pictures of its values, with the size of what it measures.
fn pictures(frame: &Framebuffer, passes: &AovBuffers, set: &AovSet) -> Vec<(String, f32, Vec<[f32; 3]>)> {
    let each = |f: &dyn Fn(usize, usize) -> [f32; 3]| (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| (x, y))).map(|(x, y)| f(x, y)).collect::<Vec<_>>();
    let rgb = |c: Spectrum| [c.r, c.g, c.b];
    let mean = |c: Spectrum, x: usize, y: usize| rgb(c * (1.0 / passes.samples[y * WIDTH + x].max(1) as f32));
    let mut out = vec![("the picture".to_string(), 1.0, each(&|x, y| rgb(frame.pixel(x, y).mean())))];
    out.extend(set.light_paths.iter().enumerate().map(|(i, pass)| (pass.name.clone(), 1.0, each(&|x, y| rgb(passes.mean(i, x, y))))));
    let far = |values: &[[f32; 3]]| values.iter().flatten().fold(0.0f32, |a, b| a.max(b.abs())).max(1e-6);
    if set.data.any() {
        out.push(("light with nothing in its way".into(), 1.0, each(&|x, y| mean(passes.direct_unshadowed[y * WIDTH + x], x, y))));
        out.push(("light as it came".into(), 1.0, each(&|x, y| mean(passes.direct_visible[y * WIDTH + x], x, y))));
        let depth = each(&|x, y| [frame.pixel(x, y).mean_depth(); 3]);
        out.push(("Depth".into(), far(&depth), depth));
        let place = each(&|x, y| {
            let p = passes.mean_position(x, y);
            [p.x, p.y, p.z]
        });
        out.push(("Position".into(), far(&place), place));
    }
    if set.data.labels {
        out.push(("Labels".into(), 1.0, each(&|x, y| rgb(passes.mean_labels(x, y).0))));
        out.push(("the labels' coverage".into(), 1.0, each(&|x, y| [passes.mean_labels(x, y).1; 3])));
    }
    if set.data.ambient_occlusion {
        out.push(("AmbientOcclusion".into(), 1.0, each(&|x, y| [passes.mean_occlusion(x, y); 3])));
    }
    out
}

/// How far apart two pictures are: the mean difference, and the share of the
/// pixels more than 0.02 apart, of what the pass measures.
fn apart(a: &[[f32; 3]], b: &[[f32; 3]], scale: f32) -> (f64, f64) {
    let (mut sum, mut far) = (0.0f64, 0usize);
    for (a, b) in a.iter().zip(b) {
        let d = (0..3).map(|c| (a[c] - b[c]).abs() / scale).fold(0.0f32, |x, y| if y.is_nan() { f32::INFINITY } else { x.max(y) });
        sum += d as f64;
        far += (d > 0.02) as usize;
    }
    (sum / a.len() as f64, far as f64 / a.len() as f64)
}

/// The mattes of a pixel, by name: what each covers.
fn mattes_apart(card: &AovBuffers, processor: &AovBuffers) -> f64 {
    let mut worst = 0usize;
    for (a, b) in [(&card.objects, &processor.objects), (&card.materials, &processor.materials)] {
        let (Some(a), Some(b)) = (a, b) else { continue };
        let mut far = 0usize;
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let (a, b) = (a.ranks_at(x, y), b.ranks_at(x, y));
                let of = |ranks: &[(f32, f32)], id: f32| ranks.iter().filter(|(i, _)| *i == id).map(|(_, c)| *c).sum::<f32>();
                let d = a.iter().chain(&b).map(|&(id, _)| (of(&a, id) - of(&b, id)).abs()).fold(0.0f32, f32::max);
                far += (d > 0.02) as usize;
            }
        }
        worst = worst.max(far);
    }
    worst as f64 / (WIDTH * HEIGHT) as f64
}

/// Each of `names`' passes by the card against the processor's.
fn same_passes(names: &[&str]) {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let mut wrong = Vec::new();
    for name in names {
        let (snap, settings) = scene(name);
        let set = AovSet::standard_for(&snap);
        let ((card, mut card_passes), renderer) = {
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let renderer = GpuRenderer::new(gpu.clone(), &snap);
            (by_card(&renderer, &snap, &settings, &set, &[5, SAMPLES - 5]), renderer)
        };
        drop(renderer);
        let (processor, mut processor_passes) = by_processor(&snap, &settings, &set, SAMPLES);
        card_passes.finish();
        processor_passes.finish();
        let mut said = Vec::new();
        for ((pass, scale, a), (_, _, b)) in pictures(&card, &card_passes, &set).into_iter().zip(pictures(&processor, &processor_passes, &set)) {
            let scale = if scale == 1.0 { 1.0 } else { b.iter().flatten().fold(scale, |x, y| x.max(y.abs())) };
            let (mean, share) = apart(&a, &b, scale);
            let light = |p: &[[f32; 3]]| p.iter().flatten().map(|v| *v as f64).sum::<f64>() / (p.len() * 3) as f64;
            let ok = mean < 0.002 && share <= 0.002;
            said.push(format!("{}{pass} {:.4}/{:.4} mean {mean:.5} apart {:.3}%", if ok { "" } else { "!! " }, light(&a), light(&b), 100.0 * share));
            if std::env::var("TEQUILA_PASSES_WHERE").is_ok_and(|p| p == pass) {
                let mut far: Vec<(usize, f32)> = a.iter().zip(&b).map(|(a, b)| a[0] - b[0]).enumerate().filter(|(_, d)| *d != 0.0).collect();
                far.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
                eprintln!("{pass}: {} pixels differ, {} of them brighter on the card", far.len(), far.iter().filter(|(_, d)| *d > 0.0).count());
                for (i, _) in far.iter().take(24) {
                    let (x, y) = (i % WIDTH, i / WIDTH);
                    let (p, n) = (processor_passes.mean_position(x, y), processor.pixel(x, y).mean_normal());
                    eprintln!("  at {x}, {y}: {:.4} against {:.4}; part {} of {}, at {:.3} {:.3} {:.3} facing {:.2} {:.2} {:.2}", a[*i][0], b[*i][0], card_passes.object_id[*i], snap.instances.len(), p.x, p.y, p.z, n.x, n.y, n.z);
                }
            }
            if !ok {
                wrong.push(format!("{name}: {pass}, {:.4} against {:.4}: mean |difference| {mean:.5}, {:.3}% of the pixels apart", light(&a), light(&b), 100.0 * share));
            }
        }
        let ids = card_passes.object_id.iter().zip(&card_passes.material_id).zip(processor_passes.object_id.iter().zip(&processor_passes.material_id)).filter(|(a, b)| a != b).count() as f64 / (WIDTH * HEIGHT) as f64;
        let mattes = mattes_apart(&card_passes, &processor_passes);
        eprintln!("{name}: {}; parts met {:.3}% apart, mattes {:.3}%", said.join("; "), 100.0 * ids, 100.0 * mattes);
        if ids > 0.002 || mattes > 0.002 {
            wrong.push(format!("{name}: the parts met {:.3}% apart, the mattes {:.3}%", 100.0 * ids, 100.0 * mattes));
        }
    }
    assert!(wrong.is_empty(), "passes apart from the processor's:\n{}", wrong.join("\n"));
}

/// Every scene of the parity set, by hand: `TEQUILA_PASSES_SCENES` names
/// others.
#[test]
#[ignore = "by hand: the whole parity set's passes"]
fn every_scenes_passes_are_the_processors() {
    let named = std::env::var("TEQUILA_PASSES_SCENES").unwrap_or_default();
    let all: Vec<&str> = parity::SET.iter().map(|s| s.name).collect();
    let named: Vec<&str> = named.split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
    same_passes(if named.is_empty() { &all } else { &named });
}

/// Lamps of three groups and a floor's shadow of them, a glow through clear
/// glass over a glossy floor, parts with holes past which the camera sees,
/// and labels: what the passes have rules of their own for.
#[test]
fn a_renders_passes_are_the_processors() {
    same_passes(&["studio_lamps", "glow_under_glass", "cutout_grille", "perforated_sheets", "labelled_product", "mixed_product"]);
}

/// A window of a frame, as a region is, has the whole frame's passes to the
/// bit, however its samples are parted into calls. And where pixels settle
/// at different counts, each pixel's passes hold the samples the pixel does:
/// Beauty is the picture, and so is the sum of the light groups.
#[test]
fn a_windows_passes_are_the_whole_frames_and_add_up_where_pixels_settle() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (snap, mut settings) = scene("studio_lamps");
    let set = AovSet::standard_for(&snap);
    let renderer = GpuRenderer::new(gpu, &snap);
    let (window, width, height) = (Window { x: 51, y: 22, width: WIDTH, height: HEIGHT }, 61, 47);
    let (_, whole) = by_card(&renderer, &snap, &settings, &set, &[24]);
    let part = |settings: &FrameSettings, parts: &[u32], settle: bool| {
        let mut kept = KeptPixels::of(window).with_passes(asked(&snap, &set));
        let (mut frame, mut passes) = (Framebuffer::new(width, height), AovBuffers::new(WIDTH, HEIGHT, &set));
        for (i, &samples) in parts.iter().enumerate() {
            renderer.render_pass_kept(&mut kept, &mut frame, settings, samples, i + 1 == parts.len(), settle);
        }
        renderer.bring_passes(&kept, &mut frame, &mut passes);
        (frame, passes)
    };
    let inside = |x: usize, y: usize| (window.x..window.x + width).contains(&x) && (window.y..window.y + height).contains(&y);
    let bits = |c: Spectrum| [c.r, c.g, c.b].map(f32::to_bits);
    let (_, own) = part(&settings, &[7, 1, 16], false);
    for (x, y) in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| (x, y))) {
        let i = y * WIDTH + x;
        assert_eq!(own.samples[i], if inside(x, y) { 24 } else { 0 }, "at {x}, {y}");
        if inside(x, y) {
            for pass in 0..set.light_paths.len() {
                assert_eq!(bits(own.mean(pass, x, y)), bits(whole.mean(pass, x, y)), "{} at {x}, {y}", set.light_paths[pass].name);
            }
            assert_eq!(bits(own.direct_visible[i]), bits(whole.direct_visible[i]), "at {x}, {y}");
            assert_eq!(own.mean_occlusion(x, y).to_bits(), whole.mean_occlusion(x, y).to_bits(), "at {x}, {y}");
            assert_eq!((own.object_id[i], own.material_id[i]), (whole.object_id[i], whole.material_id[i]), "at {x}, {y}");
        }
    }
    settings.config.adaptive_sampling_threshold = 0.05;
    let (frame, passes) = part(&settings, &[40, 56], true);
    let settled = frame.pixels().iter().filter(|p| p.retired && p.samples < 96).count();
    assert!(settled > 0 && settled < width * height, "{settled} pixels settled early");
    let pass = |name: &str| set.light_paths.iter().position(|p| p.name == name).unwrap_or_else(|| panic!("no {name}"));
    let groups: Vec<usize> = (0..set.light_paths.len()).filter(|i| set.light_paths[*i].name.starts_with("LightLayer") || ["Environment", "Emissive"].contains(&set.light_paths[*i].name.as_str())).collect();
    for (x, y) in (0..height).flat_map(|y| (0..width).map(move |x| (x, y))) {
        let (pixel, at) = (frame.pixel(x, y), (window.x + x, window.y + y));
        assert_eq!(passes.samples[at.1 * WIDTH + at.0], pixel.samples);
        let whole = pixel.mean();
        let sum = groups.iter().fold(Spectrum::ZERO, |sum, &i| sum + passes.mean(i, at.0, at.1));
        for (what, light) in [("Beauty", passes.mean(pass("Beauty"), at.0, at.1)), ("the groups' sum", sum)] {
            let d = (light.r - whole.r).abs().max((light.g - whole.g).abs()).max((light.b - whole.b).abs());
            assert!(d <= 1e-4 * whole.r.max(whole.g).max(whole.b).max(1.0), "{what} at {x}, {y}: {light:?}, the picture {whole:?} of {} samples", pixel.samples);
        }
    }
}

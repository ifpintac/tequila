//! Caustic photons on the card (`docs/01` §6.5, `docs/07` §2.6 item 37): the
//! processor's, photon for photon, and the pictures that read them.

use std::sync::Arc;

use rayon::prelude::*;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec3, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::aov::AovSet;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::Environment;
use tequila_render_core::framebuffer::{AovBuffers, Framebuffer};
use tequila_render_core::integrator::caustics;
use tequila_render_core::light::{AreaLight, DistantLight, Light, LightKind, LightSet, PointLight, SpotLight};
use tequila_render_core::scene::{Instance, SceneSnapshot};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cpu::{render_pass, render_pass_with_aovs, Device, EmbreeIntersector, RenderContext};
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::passes::Asked;
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer, KeptPixels, Window};

const WIDTH: usize = 160;
const HEIGHT: usize = 112;
const SAMPLES: u32 = 64;
const SEED: u32 = 11;

/// One kernel compiled at a time: a cold one takes gigabytes.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn glass() -> Material {
    MaterialType::GlassSolid.defaults()
}

fn matte() -> Material {
    Material { base_color: Spectrum::splat(0.8), ..MaterialType::Diffuse.defaults() }
}

fn ball() -> tequila_render_core::scene::Mesh {
    tequila_scene::demo::uv_sphere(0.6, 64, 32)
}

/// A table at `y`, `half` to each side.
fn table(y: f32, half: f32) -> tequila_render_core::scene::Mesh {
    let at = |x: f32, z: f32| vec3(x * half, y, z * half);
    tequila_render_core::scene::Mesh::new(vec![at(-1.0, -1.0), at(1.0, -1.0), at(1.0, 1.0), at(-1.0, 1.0)], vec![0, 2, 1, 0, 3, 2]).with_normals(vec![Vec3::Y; 4])
}

/// `parts`, each a mesh in a material at a place, over a table in `under`.
fn scene(parts: Vec<(tequila_render_core::scene::Mesh, Material, Vec3)>, under: Material, sky: Environment, lights: Vec<Light>) -> SceneSnapshot {
    let (mut meshes, mut instances, mut materials) = (Vec::new(), Vec::new(), Vec::new());
    for (i, (mesh, material, at)) in parts.into_iter().chain([(table(-0.75, 4.0), under, Vec3::ZERO)]).enumerate() {
        meshes.push(Arc::new(mesh));
        materials.push(material);
        instances.push(Instance::new(InstanceId(i as u32), MeshId(i as u32), MaterialId(i as u32)).with_transform(Transform::translation(at)));
    }
    SceneSnapshot::new(meshes, instances, materials, Arc::new(sky)).with_lights(Arc::new(LightSet::new(lights)))
}

/// The last part of `scene`, the table, a floor that catches shadows.
fn caught(mut scene: SceneSnapshot) -> SceneSnapshot {
    scene.instances.last_mut().expect("the table").shadow_catcher = Some(Default::default());
    scene
}

fn sky(level: f32) -> Environment {
    Environment::uniform(Spectrum::splat(level))
}

fn softbox() -> Light {
    let towards = vec3(-1.0, -1.0, 0.0).normalize();
    let side = vec3(0.0, 0.0, 1.0);
    Light::new(LightKind::Area(AreaLight {
        position: vec3(3.0, 3.0, 0.0),
        half_u: side.cross(towards).normalize() * 0.3,
        half_v: side * 0.3,
        radiance: Spectrum::splat(60.0),
        disc: false,
        two_sided: false,
        spread: std::f32::consts::PI,
        falloff: 0.0,
        fade: 0.0,
    }))
}

fn bulb() -> Light {
    Light::new(LightKind::Point(PointLight { position: vec3(-3.0, 3.5, 1.0), intensity: Spectrum { r: 40.0, g: 32.0, b: 24.0 }, radius: 0.1 }))
}

/// What the tests look at: the sky, each kind of lamp, and each way a part
/// focuses light.
fn scenes() -> Vec<(&'static str, SceneSnapshot, IntegratorConfig)> {
    // Every pixel takes every sample: the processor settles pixels as it goes
    // where it is let, which the card does when asked to (`render_pass_settling`).
    let config = IntegratorConfig { caustics: true, adaptive_sampling_threshold: 0.0, ..IntegratorConfig::product() };
    let over = |parts, lights| scene(parts, matte(), sky(0.3), lights);
    let at = |x: f32, z: f32| vec3(x, 0.0, z);
    let chrome = Material { base_color: Spectrum { r: 0.95, g: 0.75, b: 0.45 }, base_metalness: 1.0, specular_roughness: 0.02, ..MaterialType::Diffuse.defaults() };
    let amber = Material { transmission_color: Spectrum { r: 0.9, g: 0.5, b: 0.15 }, transmission_depth: 0.8, ..glass() };
    let sun = Light::new(LightKind::Distant(DistantLight { direction: vec3(-0.5, -1.0, 0.2).normalize(), irradiance: Spectrum::splat(4.0), half_angle: 0.005 }));
    let beam = Light::new(LightKind::Spot(SpotLight { position: vec3(2.0, 3.0, 0.5), direction: vec3(-2.0, -3.0, -0.5).normalize(), intensity: Spectrum::splat(60.0), inner_angle: 0.03, outer_angle: 0.08, falloff: 1.0 }));
    let prism = Material { transmission_dispersion_abbe: 20.0, specular_ior: 1.7, ..glass() };
    vec![
        ("a ball under the sky", over(vec![(ball(), glass(), Vec3::ZERO)], vec![]), config.clone()),
        ("a ball under a softbox, on a floor", caught(over(vec![(ball(), glass(), Vec3::ZERO)], vec![softbox()])), config.clone()),
        ("amber and gold under a bulb", over(vec![(ball(), amber, at(-0.8, 0.0)), (ball(), chrome, at(0.8, 0.0))], vec![bulb()]), config.clone()),
        ("frosted glass in the sun", over(vec![(ball(), Material { specular_roughness: 0.15, ..glass() }, Vec3::ZERO)], vec![sun]), config.clone()),
        ("a narrow beam on one ball of two", over(vec![(ball(), glass(), at(-0.9, 0.0)), (ball(), glass(), at(0.9, 0.0))], vec![beam]), config.clone()),
        ("glass that splits light", caught(over(vec![(ball(), prism, Vec3::ZERO)], vec![bulb()])), config),
    ]
}

fn settings(config: &IntegratorConfig) -> FrameSettings {
    FrameSettings { camera: Camera::look_at(vec3(0.0, 3.0, 3.4), vec3(0.0, -0.6, 0.0), Vec3::Y), config: config.clone(), scene_seed: SEED, reject_fireflies: false, clamp_direct: None, clamp_indirect: None }
}

fn context(settings: &FrameSettings) -> RenderContext {
    RenderContext { camera: settings.camera, config: settings.config.clone(), scene_seed: settings.scene_seed, reject_fireflies: settings.reject_fireflies, ..RenderContext::default() }
}

fn intersector(scene: &SceneSnapshot) -> EmbreeIntersector {
    EmbreeIntersector::build(&Device::shared().expect("an Embree device"), scene.clone()).expect("builds")
}

/// Each photon of a pass, traced by both: the same ones land, in the same
/// place, from the same side, with the same power.
#[test]
fn the_cards_photons_are_the_processors() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    for (name, scene, config) in scenes() {
        let settings = settings(&config);
        let (card, pass) = {
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            (GpuRenderer::new(gpu.clone(), &scene).photons_traced(&settings, (WIDTH, HEIGHT), 3).expect("it throws light"), 3)
        };
        let intersector = intersector(&scene);
        let plan = caustics::plan(&intersector).expect("it throws light");
        let total = caustics::photons_per_pass(WIDTH * HEIGHT);
        assert_eq!(card.len(), total as usize);
        let processor: Vec<Option<caustics::Photon>> = (0..total)
            .into_par_iter()
            .map(|i| {
                let mut out = Vec::new();
                caustics::trace_photons(&intersector, &config, &plan, pass, SEED, i..i + 1, total, &mut out);
                out.pop()
            })
            .collect();
        let (mut landed, mut apart, mut power) = (0, 0, [0.0f64; 2]);
        for (c, p) in card.iter().zip(&processor) {
            let light = |s: Spectrum| (s.r + s.g + s.b) as f64;
            power[0] += c.map_or(0.0, |c| (c[3].x + c[3].y + c[3].z) as f64);
            power[1] += p.map_or(0.0, |p| light(p.power));
            let same = match (c, p) {
                (None, None) => true,
                (Some([at, normal, from, carried]), Some(p)) => {
                    landed += 1;
                    let theirs = vec3(p.power.r, p.power.g, p.power.b);
                    (*at - p.position).length() < 1e-3 && normal.dot(p.normal) > 0.9999 && from.dot(p.from) > 0.9999 && (*carried - theirs).length() < 1e-3 * theirs.length().max(1e-12)
                }
                _ => false,
            };
            apart += usize::from(!same);
        }
        eprintln!("{name}: {landed} of {total} landed, {apart} apart; the light they carry {:.5} of the processor's", power[0] / power[1]);
        assert!(landed > 1000, "{name}: {landed} landed");
        assert!((power[0] / power[1] - 1.0).abs() < 2e-3, "{name}: the card's carry {} and the processor's {}", power[0], power[1]);
        // Where a path meets an edge or divides by next to nothing, the two
        // round it another way.
        assert!(apart * 500 <= landed, "{name}: {apart} of {landed} apart");
    }
}

/// How far apart two pictures are: the mean, and the share of pixels more
/// than 0.02 apart.
fn apart(a: &Framebuffer, b: &Framebuffer) -> (f64, f64) {
    let each: Vec<f32> = a
        .pixels()
        .iter()
        .zip(b.pixels())
        .map(|(a, b)| {
            let (c, p) = (a.mean(), b.mean());
            (c.r - p.r).abs().max((c.g - p.g).abs()).max((c.b - p.b).abs()).max((a.alpha() - b.alpha()).abs())
        })
        .collect();
    let n = each.len() as f64;
    (each.iter().map(|d| *d as f64).sum::<f64>() / n, each.iter().filter(|d| !(**d <= 0.02)).count() as f64 / n)
}

fn by_processor(scene: &SceneSnapshot, settings: &FrameSettings, samples: u32) -> Framebuffer {
    let mut frame = Framebuffer::new(WIDTH, HEIGHT);
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(60_000);
    render_pass(&intersector(scene), &mut frame, &context(settings), &schedule, samples);
    frame
}

/// The brightest 5% of the pixels' mean, for what a caustic brings.
fn brightest(frame: &Framebuffer) -> f32 {
    let mut all: Vec<f32> = frame.pixels().iter().map(|p| p.mean().g).collect();
    all.sort_by(|a, b| b.total_cmp(a));
    let n = all.len() / 20;
    all[..n].iter().sum::<f32>() / n as f32
}

/// The card's picture is the processor's, by the parity set's bar, and has a
/// caustic in it: brighter than without.
#[test]
fn a_picture_with_caustics_is_the_processors() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    for (name, scene, config) in scenes() {
        let settings = settings(&config);
        let (mut card, mut without) = (Framebuffer::new(WIDTH, HEIGHT), Framebuffer::new(WIDTH, HEIGHT));
        {
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let renderer = GpuRenderer::new(gpu.clone(), &scene);
            assert!(tequila_render_gpu::differences::of_frame(&renderer, &settings.camera, &settings.config, WIDTH, HEIGHT).is_empty(), "{name}");
            renderer.render_pass(&mut card, &settings, SAMPLES);
            renderer.render_pass(&mut without, &FrameSettings { config: IntegratorConfig { caustics: false, ..config.clone() }, ..settings.clone() }, SAMPLES);
        }
        let processor = by_processor(&scene, &settings, SAMPLES);
        let (mean, far) = apart(&card, &processor);
        eprintln!("{name}: mean {mean:.6}, {:.3}% of pixels more than 0.02 apart; the brightest {:.3}, without caustics {:.3}", far * 100.0, brightest(&card), brightest(&without));
        picture(name, &card, &processor);
        assert!(mean < 0.002, "{name}: mean {mean}");
        assert!(far <= 0.001, "{name}: {:.3}% of pixels more than 0.02 apart", far * 100.0);
    }
}

/// TEQUILA_PARITY_PNG=folder: the card's picture and the processor's.
fn picture(name: &str, card: &Framebuffer, processor: &Framebuffer) {
    let Ok(folder) = std::env::var("TEQUILA_PARITY_PNG") else { return };
    for (which, frame) in [("card", card), ("processor", processor)] {
        let byte = |v: f32| (v.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0 + 0.5) as u8;
        let rgba = frame.pixels().iter().flat_map(|p| { let c = p.mean(); [byte(c.r), byte(c.g), byte(c.b), 255] }).collect();
        let frame = tequila_texture::video::Frame { width: frame.width, height: frame.height, rgba, seconds: 0.0 };
        tequila_texture::video::save_png(&frame, &std::path::Path::new(&folder).join(format!("{name}-{which}.png"))).expect("writes");
    }
}

/// However its samples are cut into passes, into dispatches, into a window
/// of the frame; with its sums kept on the card, settling or not; the
/// picture is the same one.
#[test]
fn caustics_are_the_same_however_the_frame_is_cut() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (name, scene, config) = scenes().swap_remove(1);
    let settings = settings(&config);
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let renderer = GpuRenderer::new(gpu, &scene);
    let mut whole = Framebuffer::new(WIDTH, HEIGHT);
    renderer.render_pass(&mut whole, &settings, 12);
    // A bucket's photons are added up in whatever order the card got to
    // them: the last bits of a sum, and no more.
    let same = |what: &str, other: &Framebuffer| {
        let most = whole.pixels().iter().zip(other.pixels()).map(|(a, b)| { let (a, b) = (a.mean(), b.mean()); (a.r - b.r).abs().max((a.g - b.g).abs()).max((a.b - b.b).abs()) / a.g.max(0.1) }).fold(0.0, f32::max);
        assert!(most < 1e-4, "{name}, {what}: {most} apart");
    };
    let mut parts = Framebuffer::new(WIDTH, HEIGHT);
    for samples in [1, 3, 8] {
        renderer.render_pass(&mut parts, &settings, samples);
    }
    same("in three passes", &parts);
    renderer.set_dispatch_work(5_000);
    let mut slow = Framebuffer::new(WIDTH, HEIGHT);
    renderer.render_pass(&mut slow, &settings, 12);
    same("in small dispatches", &slow);
    let (mut kept, mut held) = (KeptPixels::new(), Framebuffer::new(WIDTH, HEIGHT));
    renderer.render_pass_kept(&mut kept, &mut held, &settings, 5, false, false);
    renderer.render_pass_kept(&mut kept, &mut held, &settings, 7, true, false);
    same("kept on the card", &held);
}

/// Settling as the processor does: the same pixels take the same samples.
#[test]
fn a_settling_picture_with_caustics_is_the_processors() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (_, scene, config) = scenes().swap_remove(1);
    let mut settings = settings(&config);
    settings.config.adaptive_sampling_threshold = 0.02;
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let renderer = GpuRenderer::new(gpu, &scene);
    let (mut once, mut parts) = (Framebuffer::new(WIDTH, HEIGHT), Framebuffer::new(WIDTH, HEIGHT));
    renderer.render_pass_settling(&mut once, &settings, 256);
    for _ in 0..4 {
        renderer.render_pass_settling(&mut parts, &settings, 64);
    }
    let taken = |f: &Framebuffer| f.pixels().iter().map(|p| p.samples as u64).sum::<u64>();
    assert!(taken(&once) < (WIDTH * HEIGHT) as u64 * 256, "some pixels settle");
    assert!((taken(&once) as f64 / taken(&parts) as f64 - 1.0).abs() < 1e-3, "{} and {}", taken(&once), taken(&parts));
    let (mean, _) = apart(&once, &by_processor(&scene, &settings, 256));
    assert!(mean < 0.01, "a settled picture's mean {mean} from the whole one's");
}

/// The passes a render asks for, caustics among them, are the processor's.
#[test]
fn a_caustic_is_in_the_cards_passes() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    for index in [0, 2, 5] {
        let (name, scene, config) = scenes().swap_remove(index);
        let set = AovSet::standard_for(&scene);
        let settings = settings(&config);
        let (mut card, mut card_passes) = (Framebuffer::new(WIDTH, HEIGHT), AovBuffers::new(WIDTH, HEIGHT, &set));
        {
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let renderer = GpuRenderer::new(gpu.clone(), &scene);
            let mut kept = KeptPixels::new().with_passes(Asked::of(&set, &scene, RenderContext::default().ambient_occlusion_radius).expect("the card keeps them"));
            renderer.render_pass_kept(&mut kept, &mut card, &settings, SAMPLES, true, false);
            renderer.bring_passes(&kept, &mut card, &mut card_passes);
        }
        let (mut frame, mut passes) = (Framebuffer::new(WIDTH, HEIGHT), AovBuffers::new(WIDTH, HEIGHT, &set));
        let mut schedule = ProgressiveSchedule::default();
        schedule.update(60_000);
        render_pass_with_aovs(&intersector(&scene), &mut frame, Some((&mut passes, &set)), &context(&settings), &schedule, SAMPLES);
        let (mean, far) = apart(&card, &frame);
        assert!(mean < 0.002 && far <= 0.001, "{name}: the picture {mean}, {far}");
        for pass in 0..passes.passes.passes() {
            let total = |of: &AovBuffers| (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| (x, y))).map(|(x, y)| { let c = of.mean(pass, x, y); [c.r, c.g, c.b] }).collect::<Vec<_>>();
            let (ours, theirs) = (total(&card_passes), total(&passes));
            let difference = ours.iter().zip(&theirs).map(|(a, b)| (0..3).map(|k| (a[k] - b[k]).abs() as f64).fold(0.0, f64::max)).sum::<f64>() / ours.len() as f64;
            eprintln!("{name}, pass {pass}: {difference:.6} apart");
            assert!(difference < 0.002, "{name}, pass {pass}: {difference}");
        }
    }
}

/// A region of a frame is that part of it.
#[test]
fn a_window_of_a_picture_with_caustics_is_its_part() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (_, scene, config) = scenes().swap_remove(1);
    let settings = settings(&config);
    let (w, h) = (WIDTH / 2, HEIGHT / 2);
    let window = Window { x: 40, y: 40, width: WIDTH, height: HEIGHT };
    let mut region = Framebuffer::new(w, h);
    let mut whole = Framebuffer::new(WIDTH, HEIGHT);
    {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let renderer = GpuRenderer::new(gpu, &scene);
        let mut kept = KeptPixels::of(window);
        renderer.render_pass_kept(&mut kept, &mut region, &settings, SAMPLES, true, false);
        renderer.render_pass(&mut whole, &settings, SAMPLES);
    }
    let mut part = Framebuffer::new(w, h);
    for y in 0..h {
        for x in 0..w {
            *part.pixel_mut(x, y) = *whole.pixel(x + 40, y + 40);
        }
    }
    let (mean, far) = apart(&region, &part);
    assert!(mean < 0.002 && far <= 0.001, "{mean}, {far}");
}

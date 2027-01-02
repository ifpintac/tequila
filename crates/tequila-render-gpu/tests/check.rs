//! The small picture a card of a kind Tequila has not been tried on draws
//! before anything else (`src/check.rs`, `docs/07` R5.3): it tells a kernel
//! built rightly from one that was not, and what came of it is remembered.

use tequila_render_core::aov::AovSet;
use tequila_render_core::camera::Camera;
use tequila_render_core::framebuffer::{AovBuffers, Framebuffer};
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_cpu::{render_pass_with_aovs, Device, EmbreeIntersector, RenderContext};
use tequila_render_gpu::check::{self, Known};
use tequila_render_gpu::device::{self, Needs, Rays};
use tequila_render_gpu::passes::Asked;
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_render_gpu::variants::{KernelCache, WITH_PASSES};
use tequila_render_gpu::GpuDevice;
use tequila_scene::parity;
use tequila_scene::snapshot::{snapshot, MeshCache};

fn shot(name: &str) -> (SceneSnapshot, FrameSettings) {
    let scene = parity::scene(name).unwrap_or_else(|| panic!("the parity set has {name}"));
    let document = scene.document();
    let camera = scene.camera(&document);
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut snap, _) = snapshot(&document, environment, &mut MeshCache::new());
    snap.background = parity::background(&document);
    let settings = FrameSettings { camera, config: parity::config(&document), scene_seed: scene.seed, reject_fireflies: true, clamp_direct: None, clamp_indirect: None };
    (snap, settings)
}

fn by_processor(scene: &SceneSnapshot, settings: &FrameSettings, framebuffer: &mut Framebuffer, samples: u32) {
    by_processor_with(scene, settings, framebuffer, None, samples);
}

fn by_processor_with(scene: &SceneSnapshot, settings: &FrameSettings, framebuffer: &mut Framebuffer, passes: Option<(&mut AovBuffers, &AovSet)>, samples: u32) {
    let intersector = EmbreeIntersector::build(&Device::shared().expect("an Embree device"), scene.clone()).expect("builds");
    let context = RenderContext { camera: settings.camera, config: settings.config.clone(), scene_seed: settings.scene_seed, ..Default::default() };
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(60_000);
    render_pass_with_aovs(&intersector, framebuffer, passes, &context, &schedule, samples);
}

/// How much of the small picture of `name` is apart on `gpu`, and how
/// much brighter or darker.
fn apart(gpu: &GpuDevice, name: &str) -> (f64, f64) {
    let (scene, settings) = shot(name);
    let renderer = GpuRenderer::new(gpu.clone(), &scene);
    let (mut card, mut processor) = (Framebuffer::new(check::WIDTH, check::HEIGHT), Framebuffer::new(check::WIDTH, check::HEIGHT));
    renderer.render_pass(&mut card, &settings, check::SAMPLES);
    by_processor(&scene, &settings, &mut processor, check::SAMPLES);
    (check::apart(&card, &processor), check::brighter(&card, &processor))
}

/// A card that walks a tree, as an untried one would be checked.
fn walking() -> Option<GpuDevice> {
    device::for_test(Needs::RayQueries)?;
    let named = std::env::var("TEQUILA_TEST_CARD").ok();
    Some(GpuDevice::tracing(Needs::RayQueries, named.as_deref().map(|n| (n, 0)), Some(Rays::Tree)).expect("the card walks a tree too"))
}

/// Every scene of the parity set, or those `TEQUILA_SCENES` names, by hand:
/// where [`check::MOST_APART`] comes from.
#[test]
#[ignore]
fn how_far_apart_every_scene_is() {
    let Some(gpu) = walking() else { return };
    let wanted = std::env::var("TEQUILA_SCENES").ok();
    let mut found: Vec<(f64, String)> = Vec::new();
    for scene in parity::SET.iter().filter(|s| wanted.as_ref().is_none_or(|w| w.split(',').any(|n| n == s.name))) {
        let (far, brighter) = apart(&gpu, scene.name);
        eprintln!("  {}: {:.2}% of it apart, {:.3}% brighter or darker", scene.name, 100.0 * far, 100.0 * brighter);
        found.push((far, scene.name.to_string()));
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    eprintln!("the furthest: {:?}", &found[..found.len().min(5)]);
}

/// Scenes of glass, skin, volumes and patterns, whose paths part soonest,
/// stay well within what a check lets by.
#[test]
fn the_small_picture_tells_a_right_kernel() {
    let Some(gpu) = walking() else { return };
    for name in ["glass_ball_floor", "cut_glass", "subsurface_product"] {
        let (far, brighter) = apart(&gpu, name);
        eprintln!("{name}: {:.2}% apart, {:.3}% brighter or darker", 100.0 * far, 100.0 * brighter);
        assert!(far < check::MOST_APART / 2.0 && brighter < check::MOST_BRIGHTER / 2.0, "{name}: {far}, {brighter}");
    }
}

/// A kernel whose rays meet the wrong things is found out, once, and known
/// for it after; one that is right is known for that; and one that never
/// came back is not tried for ever.
#[test]
fn a_wrong_kernel_is_found_and_remembered() {
    let Some(gpu) = walking() else { return };
    assert!(!check::tried(&gpu), "a card that walks a tree is one to check");
    let (scene, settings) = shot("grey_product");
    let folder = std::env::temp_dir().join(format!("tequila-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let cache = |name: &str| KernelCache::for_card(folder.join(name), "a card");
    let drawn = std::sync::atomic::AtomicU32::new(0);
    let draw = |camera: &Camera, framebuffer: &mut Framebuffer, samples: u32| {
        drawn.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        by_processor(&scene, &FrameSettings { camera: *camera, ..settings.clone() }, framebuffer, samples);
    };

    // One whose rays go another way than they were sent.
    let mut wrong = GpuRenderer::new(gpu.clone(), &scene);
    let kernel = wrong.kernel_now();
    let edit = |source: String| {
        let site = "let direction = w.direction;";
        assert!(source.contains(site), "the kernel has {site}");
        source.replace(site, "let direction = w.direction.yxz;")
    };
    wrong.set_kernel_edited(kernel, &edit);
    let said = check::agrees(&wrong, &cache("wrong"), &settings, &draw).expect_err("a wrong kernel is found out");
    assert!(said.contains("draws this scene wrongly"), "{said}");
    assert_eq!(cache("wrong").known(kernel), Known::Wrong);
    // Five pictures where its light is near enough the processor's to ask
    // what the scene does by itself, and one where it is not.
    let looked = drawn.load(std::sync::atomic::Ordering::Relaxed);
    assert!(looked == 1 || looked == 5, "{looked}");
    assert_eq!(check::agrees(&wrong, &cache("wrong"), &settings, &draw), Err(said));
    assert_eq!(drawn.load(std::sync::atomic::Ordering::Relaxed), looked, "looked at once");

    // Two tries that never came back: not a third.
    let lost = cache("lost");
    lost.keep_known(kernel, Known::Untold(check::TRIES));
    let said = check::agrees(&wrong, &lost, &settings, &draw).expect_err("not tried again");
    assert!(said.contains("failed on this scene before"), "{said}");

    // The right one: looked at once, and never after, by any renderer.
    let right = GpuRenderer::new(gpu, &scene);
    assert!(check::wanted(&right, &cache("right"), &settings));
    assert_eq!(check::agrees(&right, &cache("right"), &settings, &draw), Ok(()));
    assert_eq!(cache("right").known(kernel), Known::Right);
    assert!(!check::wanted(&right, &cache("right"), &settings));
    assert_eq!(drawn.load(std::sync::atomic::Ordering::Relaxed), looked + 1);
    let _ = std::fs::remove_dir_all(&folder);
}

/// The kernel that keeps passes is another, looked at for itself: one whose
/// picture is right and whose passes are not is found out, and the kernel
/// without passes stays as it was.
#[test]
fn a_kernel_with_wrong_passes_is_found_out() {
    let Some(gpu) = walking() else { return };
    let (scene, settings) = shot("grey_product");
    let set = AovSet::standard_for(&scene);
    let asked = Asked::of(&set, &scene, RenderContext::default().ambient_occlusion_radius).expect("the card keeps them");
    let folder = std::env::temp_dir().join(format!("tequila-check-passes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let cache = |name: &str| KernelCache::for_card(folder.join(name), "a card");
    let empty = |width: usize, height: usize| AovBuffers::new(width, height, &set);
    let draw = |camera: &Camera, framebuffer: &mut Framebuffer, passes: &mut AovBuffers, samples: u32| {
        by_processor_with(&scene, &FrameSettings { camera: *camera, ..settings.clone() }, framebuffer, Some((passes, &set)), samples)
    };
    // The processor's passes for its own, of light half as bright.
    let dim = |camera: &Camera, framebuffer: &mut Framebuffer, passes: &mut AovBuffers, samples: u32| {
        draw(camera, framebuffer, passes, samples);
        for light in passes.direct_visible.iter_mut() {
            *light = *light * 0.5;
        }
    };
    let renderer = GpuRenderer::new(gpu, &scene);
    let kernel = renderer.passes_kernel(renderer.frame_features(&settings, check::WIDTH, check::HEIGHT));
    let wrong = cache("wrong");
    let said = check::agrees_with_passes(&renderer, &wrong, &settings, &asked, &empty, &dim).expect_err("wrong passes are found out");
    assert!(said.contains("draws this scene wrongly"), "{said}");
    assert_eq!(wrong.known_of(kernel, WITH_PASSES), Known::Wrong);
    assert_eq!(wrong.known(kernel), Known::Untold(0), "the kernel without passes was not looked at");
    let right = cache("right");
    assert!(check::wanted_with_passes(&renderer, &right, &settings));
    assert_eq!(check::agrees_with_passes(&renderer, &right, &settings, &asked, &empty, &draw), Ok(()));
    assert!(!check::wanted_with_passes(&renderer, &right, &settings));
    assert!(check::wanted(&renderer, &right, &settings), "without passes it is another kernel");
    let _ = std::fs::remove_dir_all(&folder);
}

/// A render kept for relighting asks for its light groups and nothing else:
/// those are held to the processor's, and not what the processor adds up
/// whoever asks (the direct light, the occlusion), which the card leaves
/// out. It was turned away for that, every pixel apart.
#[test]
fn a_render_kept_for_relighting_is_held_to_its_light_groups_alone() {
    let Some(gpu) = walking() else { return };
    let (scene, settings) = shot("lamp_lit");
    let set = AovSet::light_groups_for(&scene);
    assert!(!set.light_paths.is_empty());
    let asked = Asked::of(&set, &scene, RenderContext::default().ambient_occlusion_radius).expect("the card keeps them");
    let folder = std::env::temp_dir().join(format!("tequila-check-relight-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let cache = |name: &str| KernelCache::for_card(folder.join(name), "a card");
    let empty = |width: usize, height: usize| AovBuffers::new(width, height, &set);
    let draw = |camera: &Camera, framebuffer: &mut Framebuffer, passes: &mut AovBuffers, samples: u32| {
        by_processor_with(&scene, &FrameSettings { camera: *camera, ..settings.clone() }, framebuffer, Some((passes, &set)), samples)
    };
    let renderer = GpuRenderer::new(gpu, &scene);
    // A light group that is wrong is found out.
    let twice = |camera: &Camera, framebuffer: &mut Framebuffer, passes: &mut AovBuffers, samples: u32| {
        draw(camera, framebuffer, passes, samples);
        let once = passes.passes.clone();
        passes.passes.merge(&once);
    };
    let said = check::agrees_with_passes(&renderer, &cache("wrong"), &settings, &asked, &empty, &twice).expect_err("wrong light groups are found out");
    assert!(said.contains("draws this scene wrongly"), "{said}");
    assert_eq!(check::agrees_with_passes(&renderer, &cache("right"), &settings, &asked, &empty, &draw), Ok(()));
    let _ = std::fs::remove_dir_all(&folder);
}

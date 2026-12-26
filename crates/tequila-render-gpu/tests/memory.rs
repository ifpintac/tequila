//! The card's memory (`docs/07` R4.5): what a scene is said to need of it
//! is what it takes, and one that would not fit is not put there. No test
//! fills a card: one told it has little free is as good.

use std::sync::atomic::Ordering;
use std::sync::Mutex;

use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scene::SceneSnapshot;
use tequila_render_gpu::device::{self, Needs};
use tequila_render_gpu::memory::{self, BUILT_AT_ONCE, LEFT_FREE, PRETENDED_FREE};
use tequila_render_gpu::transport::{FrameSettings, GpuRenderer};
use tequila_scene::parity;
use tequila_scene::snapshot::{snapshot, MeshCache};

/// One at a time: they say what every card has free.
static TURN: Mutex<()> = Mutex::new(());

fn parity_scene(name: &str) -> (SceneSnapshot, FrameSettings, u32) {
    let set = parity::scene(name).expect("the parity set has it");
    let document = set.document();
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut scene, _) = snapshot(&document, environment, &mut set.cache());
    scene.background = parity::background(&document);
    let settings = FrameSettings {
        camera: set.camera(&document),
        config: parity::config(&document),
        scene_seed: set.seed,
        reject_fireflies: true,
        clamp_direct: None,
        clamp_indirect: None,
    };
    (scene, settings, set.samples)
}

/// A sample, a bench scene, or a .tequila file by its path without the
/// ending.
fn named_scene(name: &str) -> SceneSnapshot {
    let document = match tequila_scene::bench::BenchScene::from_name(name) {
        Some(scene) => scene.build(),
        None => {
            let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/samples").join(format!("{name}.tequila"));
            tequila_format::load(&sample).expect("the scene loads").document
        }
    };
    let mut environments = tequila_scene::environment::EnvironmentCache::new();
    let environment = environments.environment(&document.environment);
    let (mut scene, _) = snapshot(&document, environment, &mut MeshCache::new());
    scene.background = environments.background(&document.environment);
    scene
}

/// What a scene is said to hold before it goes up is what its renderer then
/// holds: every parity scene of another kind - pictures, a backplate, the
/// per-vertex measures, a part of no triangles - and the Headphones, to a
/// few words for what a buffer may not be without.
#[test]
fn what_a_scene_is_said_to_need_is_what_it_takes() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let mut scenes: Vec<(&str, SceneSnapshot)> = ["grey_product", "textured_product", "bumped_product", "backplate", "bevelled_product", "all_round"].map(|name| (name, parity_scene(name).0)).into();
    scenes.push(("Headphones", named_scene("Headphones")));
    for (name, scene) in scenes {
        let need = memory::need(&gpu, &scene, 1920, 1080);
        let held = GpuRenderer::new(gpu.clone(), &scene).held();
        eprintln!("{name}: {need:?}, held {held}");
        // The structure over the instances is the renderer's own, not its
        // shapes'.
        let (_, over) = memory::structures(&gpu.device, &[], scene.instances.len() as u32);
        assert!(need.held().abs_diff(held + over.structure) <= 256, "{name}: said {} and took {}", need.held(), held + over.structure);
        assert!(need.frame > 1920 * 1080 * 80 && need.most() > need.held());
    }
}

/// A scene is refused where what is free is less than it needs and what is
/// left to others, with both in the reason, and taken where it is not.
#[test]
fn a_scene_that_would_not_fit_is_said_to() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, _, _) = parity_scene("textured_product");
    let need = memory::need(&gpu, &scene, 1920, 1080).most() + LEFT_FREE;
    let with = |there: u64| memory::no_room(&gpu, &scene, 1920, 1080, 0, there);
    assert_eq!(with(need), None);
    let short = with(need / 4).expect("a card with a quarter of it free");
    assert_eq!(short.needs, need);
    let why = short.why;
    assert!(why.contains("of the graphics card's memory, and 0.") && why.ends_with("GB is free"), "{why}");
    assert!(with(need - 1).is_some());
    // Its passes are room it needs too.
    let asked = |bytes: u64, there: u64| memory::no_room(&gpu, &scene, 1920, 1080, bytes, there).is_some();
    assert!(asked(1 << 30, need + (1 << 29)) && !asked(1 << 20, need + (1 << 29)));
    let real = memory::free(&gpu);
    eprintln!("the card: {:?}, {} MB free; {why}", memory::budget(&gpu), real.unwrap_or(0) >> 20);
    if let (Some(real), Some(budget)) = (real, memory::budget(&gpu)) {
        assert!(real > 0 && real <= budget.budget);
    }
}

/// The structures built one at a time, as a big scene's are so that their
/// building never takes much of the card, draw the picture of those built
/// all at once, to the bit; and so does a frame through the split's fewest
/// lanes, on a card with next to nothing left.
#[test]
fn a_scene_built_in_turns_is_the_same_picture() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let (scene, settings, samples) = parity_scene("shadowless_parts");
    let picture = |split: bool| {
        let mut renderer = GpuRenderer::new(gpu.clone(), &scene);
        if split {
            renderer.set_split(true);
        }
        let mut framebuffer = Framebuffer::new(320, 200);
        renderer.render_pass(&mut framebuffer, &settings, samples.min(8));
        framebuffer.pixels().iter().map(|p| [p.sum.r.to_bits(), p.sum.g.to_bits(), p.sum.b.to_bits(), p.samples]).collect::<Vec<_>>()
    };
    let at_once = picture(false);
    let whole = BUILT_AT_ONCE.swap(1, Ordering::AcqRel);
    let in_turns = picture(false);
    BUILT_AT_ONCE.store(whole, Ordering::Release);
    assert!(at_once == in_turns, "built in turns, another picture");
    if tequila_render_gpu::transport::split_fits(&gpu) {
        PRETENDED_FREE.store(1 << 20, Ordering::Release);
        let few_lanes = picture(true);
        PRETENDED_FREE.store(u64::MAX, Ordering::Release);
        assert!(at_once == few_lanes, "through few lanes, another picture");
    }
}

/// What a scene takes by the driver's own count, part by part, for a person
/// to read: `TEQUILA_SCENE` a sample, a bench scene or a .tequila file.
#[test]
#[ignore = "measures what a scene takes on the card, for a person to read"]
fn what_a_scene_takes() {
    let Some(gpu) = device::for_test(Needs::RayQueries) else { return };
    let used = || {
        gpu.wait();
        memory::budget(&gpu).expect("the driver counts its memory").used
    };
    let name = std::env::var("TEQUILA_SCENE").unwrap_or_else(|_| "Headphones".to_string());
    let scene = named_scene(&name);
    let triangles: usize = scene.meshes.iter().map(|m| m.indices.len() / 3).sum();
    let begun = std::time::Instant::now();
    let need = memory::need(&gpu, &scene, 1920, 1080);
    let asked = begun.elapsed().as_secs_f64() * 1000.0;
    let begun = std::time::Instant::now();
    let free = memory::free(&gpu).unwrap_or(0);
    println!("{} MB free, asked in {:.1} ms; Vulkan's own {:?}", free >> 20, begun.elapsed().as_secs_f64() * 1000.0, memory::budget(&gpu));
    let mb = |bytes: u64| bytes as f64 / 1e6;
    println!(
        "{name}: {} meshes, {} parts, {triangles} triangles; said in {asked:.1} ms: shapes {:.1} MB, structures {:.1} ({:.0} bytes a triangle, {:.1} beside while built), sky {:.1}, pictures {:.1}, frame {:.1}",
        scene.meshes.len(),
        scene.instances.len(),
        mb(need.shapes),
        mb(need.structures),
        need.structures as f64 / triangles.max(1) as f64,
        mb(need.building),
        mb(need.sky),
        mb(need.pictures),
        mb(need.frame)
    );
    let before = used();
    let renderer = GpuRenderer::new(gpu.clone(), &scene);
    println!("  the driver counts {:.1} MB more with it there, {:.1} held", mb(used() - before), mb(renderer.held()));
}

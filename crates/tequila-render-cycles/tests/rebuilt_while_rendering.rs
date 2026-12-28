//! A scene cleared and built again inside a session that is rendering, over
//! and over and at any moment, with parts that come and go: what an import or
//! a delete in the Rendered view asks of Cycles where the session is kept.
//!
//! It ended two ways, every time and within seconds (2026-12-23, a Core i9
//! and an RTX 4070 Laptop GPU). On the processor Cycles traces the points of a
//! mesh where the mesh keeps them, and they were freed with the mesh while it
//! was at a picture of them: an access violation. On OptiX, clear parts with a
//! depth make Cycles load other render kernels as they come and go, and it
//! lets go of the scene while it does: a change that ended just then went on in
//! an update made for the scene before it, to an illegal address on the card
//! or an access violation.
//!
//! Skipped where Cycles is not installed (`TEQUILA_CYCLES`). On the processor
//! unless `TEQUILA_TEST_CYCLES_GPU` names a kind of card ("CUDA", "OPTIX") or
//! says there is one. `TEQUILA_REBUILDS` is how many times (40).

use std::sync::Arc;
use std::time::{Duration, Instant};
use tequila_core::math::{vec3, Transform, Vec3};
use tequila_core::rng::Pcg32;
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_cycles::{translate, FrameBuffers, Session};
use tequila_scene::command::Command;
use tequila_scene::demo::{document_of, studio_environment, uv_sphere};
use tequila_scene::material::MaterialDefinition;
use tequila_scene::snapshot::{snapshot, MeshCache};
use tequila_scene::tree::NodeId;
use tequila_scene::CommandBus;

const WIDTH: usize = 960;
const HEIGHT: usize = 540;

fn device() -> String {
    match std::env::var("TEQUILA_TEST_CYCLES_GPU") {
        Ok(kind) if ["CUDA", "OPTIX", "HIP", "METAL"].contains(&kind.as_str()) => kind,
        Ok(_) => tequila_render_cycles::best_gpu().expect("a graphics card").to_string(),
        Err(_) => "CPU".to_string(),
    }
}

#[test]
fn a_scene_rebuilt_in_a_session_that_is_rendering_goes_on_rendering() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let rebuilds: usize = std::env::var("TEQUILA_REBUILDS").ok().and_then(|n| n.parse().ok()).unwrap_or(40);
    let named = |name: &str, kind, material| MaterialDefinition::new(name, kind, material);
    let glass = Material { transmission_weight: 1.0, transmission_color: Spectrum { r: 0.2, g: 0.7, b: 0.4 }, transmission_depth: 0.3, ..Material::plastic(Spectrum::ONE, 0.0) };
    let skin = Material { subsurface_weight: 1.0, subsurface_color: Spectrum { r: 0.9, g: 0.5, b: 0.3 }, ..Material::plastic(Spectrum::ONE, 0.4) };
    let materials = vec![
        named("Red plastic", MaterialType::Plastic, Material::plastic(Spectrum { r: 0.7, g: 0.08, b: 0.05 }, 0.3)),
        named("Gold", MaterialType::Metal, Material::metal(tequila_materials::fresnel::metals::GOLD, 0.05)),
        named("Glow", MaterialType::Emissive, Material::emissive(Spectrum { r: 0.4, g: 0.6, b: 1.0 }, 12.0)),
        named("Green glass", MaterialType::Glass, glass),
        named("Wax", MaterialType::Plastic, skin),
    ];
    // Balls of every size of mesh, so that what comes and goes changes how
    // much memory the scene takes on the card.
    let balls: Vec<_> = (0..60)
        .map(|k| {
            let (x, z) = ((k % 10) as f32 * 0.3 - 1.4, (k / 10) as f32 * 0.35 - 0.9);
            (uv_sphere(0.13, 16 + (k * 37) % 240, 8 + (k * 13) % 120), Transform::translation(vec3(x, 0.13, z)), k % 5)
        })
        .collect();
    let mut document = document_of(materials, &balls);
    let mut bus = CommandBus::new();
    let mut cache = MeshCache::new();
    let environment = Arc::new(studio_environment());
    let parts: Vec<NodeId> = document.tree.iter().filter(|n| n.mesh().is_some()).map(|n| n.id).collect();
    let view = translate::View {
        camera: Camera::look_at(vec3(0.6, 1.8, 3.2), vec3(0.0, 0.1, 0.0), Vec3::Y),
        width: WIDTH,
        height: HEIGHT,
        transparent: false,
        ground_illumination: false,
        light_materials: true,
        light_groups: false,
        shadow_glass: tequila_render_core::settings::IntegratorConfig::product().shadow_glass(),
        manifold_caustics: false,
        bounces: Default::default(),
    };
    let lighting = tequila_render_core::settings::IntegratorConfig::product();
    let mut session = Session::live(&device(), 0, None).expect("a live session");
    let mut images = translate::Images::default();
    let mut rng = Pcg32::new(265, 1);
    let mut random = move |below: u32| rng.next_u32() % below;
    let (mut frame, mut seen, mut pictures) = (FrameBuffers::default(), 0u64, 0usize);
    let started = Instant::now();
    for k in 0..rebuilds {
        // A handful of parts, or most of them.
        let few = random(3) == 0;
        let shown: Vec<bool> = parts.iter().map(|_| if few { random(8) == 0 } else { random(8) != 0 }).collect();
        for on in [true, false] {
            let these = parts.iter().zip(&shown).filter(|&(_, &s)| s == on).map(|(&p, _)| p);
            bus.apply(&mut document, Command::set_visibility_of(these, on)).expect("parts shown and hidden");
        }
        cache.refit();
        let scene = snapshot(&document, environment.clone(), &mut cache).0;
        session.begin_edit();
        session.clear_scene();
        translate::build_with(&mut session, &scene, &view, &mut images).expect("the scene translates");
        translate::keep_raytrace_kernels(&mut session).expect("the kernels are kept");
        translate::configure(&mut session, &translate::Quality::with_lighting(true, false, None, &lighting)).expect("the settings take");
        session.end_edit(WIDTH, HEIGHT, 1024);
        // Straight on to the next as often as not, or partway into a
        // picture; now and then the picture is waited for.
        if random(4) == 0 {
            let deadline = Instant::now() + Duration::from_secs(900);
            while session.latest_frame(&mut frame, (WIDTH, HEIGHT), &mut seen).is_none() {
                session.status().unwrap_or_else(|error| panic!("rebuild {k}: Cycles stopped: {error}"));
                assert!(Instant::now() < deadline, "rebuild {k}: no picture");
                std::thread::sleep(Duration::from_millis(1));
            }
            pictures += 1;
        } else {
            std::thread::sleep(Duration::from_millis(u64::from(random(120))));
        }
        session.status().unwrap_or_else(|error| panic!("rebuild {k}: Cycles stopped: {error}"));
    }
    eprintln!("on {}: {rebuilds} rebuilds and {pictures} pictures waited for in {:.1} s", device(), started.elapsed().as_secs_f64());
    assert!(pictures > 0, "no picture was ever waited for");
}

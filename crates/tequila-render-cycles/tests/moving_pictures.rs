//! The pictures of a view being turned, as Cycles hands them over: each of
//! them once, without the guides a moving picture has no use for, and the
//! finished one of the view held still again with them.
//!
//! Cycles hands its last sample over twice, as the finished tile and as the
//! display's picture, and a moving picture has one sample. Taken both times,
//! each cost 10 ms of the 38 there were from one to the next on an RTX 4070,
//! and the next camera waited for the second.
//!
//! Skipped where Cycles is not installed (`TEQUILA_CYCLES`). On the processor
//! unless `TEQUILA_TEST_CYCLES_GPU` names a kind of card ("CUDA", "OPTIX") or
//! says there is one.

use std::sync::Arc;
use std::time::{Duration, Instant};
use tequila_core::math::{vec3, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_cycles::{translate, Frame, FrameBuffers, Session};
use tequila_scene::demo::{document_of, studio_environment, uv_sphere};
use tequila_scene::material::MaterialDefinition;
use tequila_scene::snapshot::{snapshot, MeshCache};

const SIZE: (usize, usize) = (480, 270);

fn device() -> String {
    match std::env::var("TEQUILA_TEST_CYCLES_GPU") {
        Ok(kind) if ["CUDA", "OPTIX", "HIP", "METAL"].contains(&kind.as_str()) => kind,
        Ok(_) => tequila_render_cycles::best_gpu().expect("a graphics card").to_string(),
        Err(_) => "CPU".to_string(),
    }
}

/// How many pictures Cycles hands over until it has been done for a while,
/// and the last of them.
fn handed_over(session: &mut Session, frame: &mut FrameBuffers, seen: &mut u64) -> (u64, Frame) {
    let before = *seen;
    // Long enough for a card's kernels, built the first time it is used.
    let deadline = Instant::now() + Duration::from_secs(900);
    let (mut last, mut quiet_since) = (None, Instant::now());
    loop {
        let done = session.status().expect("Cycles renders").starts_with("Rendering Done");
        if let Some(newest) = session.latest_frame(frame, SIZE, seen) {
            last = Some(newest);
        }
        match last {
            Some(newest) if done => {
                if quiet_since.elapsed() > Duration::from_millis(150) {
                    return (*seen - before, newest);
                }
            }
            _ => quiet_since = Instant::now(),
        }
        assert!(Instant::now() < deadline, "Cycles never finished the picture");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_moving_picture_is_handed_over_once() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let red = MaterialDefinition::new("Red plastic", MaterialType::Plastic, Material::plastic(Spectrum { r: 0.7, g: 0.08, b: 0.05 }, 0.3));
    let document = document_of(vec![red], &[(uv_sphere(0.5, 64, 32), Transform::translation(vec3(0.0, 0.5, 0.0)), 0)]);
    let scene = snapshot(&document, Arc::new(studio_environment()), &mut MeshCache::new()).0;
    let lighting = tequila_render_core::settings::IntegratorConfig::product();
    let view = |turn: f32| translate::View {
        camera: Camera::look_at(vec3(2.4 * turn.sin(), 1.0, 2.4 * turn.cos()), vec3(0.0, 0.5, 0.0), Vec3::Y),
        width: SIZE.0,
        height: SIZE.1,
        transparent: false,
        ground_illumination: false,
        light_materials: true,
        light_groups: false,
        shadow_glass: lighting.shadow_glass(),
        manifold_caustics: false,
        bounces: Default::default(),
    };
    let mut session = Session::live(&device(), 0, None).expect("a live session");
    let (mut frame, mut seen) = (FrameBuffers::default(), 0);
    session.begin_edit();
    translate::build_with(&mut session, &scene, &view(0.0), &mut translate::Images::default()).expect("the scene translates");
    translate::configure(&mut session, &translate::Quality::with_lighting(true, false, None, &lighting)).expect("the settings take");
    session.set_moving(true);
    session.end_edit(SIZE.0, SIZE.1, 1);
    handed_over(&mut session, &mut frame, &mut seen);

    for step in 1..=12 {
        let view = view(step as f32 * 0.1);
        session.begin_edit();
        translate::set_camera(&mut session, &scene, &view).expect("the camera moves");
        session.set_moving(true);
        session.end_edit(SIZE.0, SIZE.1, 1);
        let (times, picture) = handed_over(&mut session, &mut frame, &mut seen);
        assert_eq!(times, 1, "step {step}: one picture, handed over {times} times");
        assert_eq!((picture.width, picture.height), SIZE, "step {step}");
        assert!(frame.rgba.iter().any(|&v| v > 0.0) && frame.object.iter().any(|&id| id > 0.0), "step {step}: the ball is not in the picture");
        assert!(frame.albedo.iter().chain(&frame.normal).all(|&v| v == 0.0), "step {step}: a moving picture's guides are read back for nothing");
    }

    // Held still, the pictures come with their guides, up to the finished
    // one: its last sample's is not lost with the second copy.
    session.begin_edit();
    session.set_moving(false);
    session.end_edit(SIZE.0, SIZE.1, 64);
    let (_, picture) = handed_over(&mut session, &mut frame, &mut seen);
    let reds = frame.albedo.chunks_exact(3).filter(|a| a[0] > 0.3 && a[0] > a[1] * 3.0).count();
    assert!(reds > 1000, "the still picture came without its colour guide");
    assert!(frame.normal.iter().any(|&v| v != 0.0), "the still picture came without its normals");
    assert!(picture.samples > 32, "the last picture kept is of {} samples of 64", picture.samples);

    // And moving again, without them.
    session.begin_edit();
    session.set_moving(true);
    session.end_edit(SIZE.0, SIZE.1, 1);
    let (times, _) = handed_over(&mut session, &mut frame, &mut seen);
    assert_eq!(times, 1, "moving again, one picture");
    assert!(frame.albedo.iter().all(|&v| v == 0.0), "the still picture's guides are left in a moving one");
}

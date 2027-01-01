//! Clear parts that touch another part give the picture of the same parts
//! drawn a hair apart (`tequila_scene`'s `touching`).
//!
//! CAD has one wall where the other is, and a ray that met one of the two was
//! past the other: the drink was pale and streaked, the white filling dark,
//! and the table under a block of glass never seen from above.

use tequila_core::math::{vec3, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_render_core::camera::Camera;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};

const WIDTH: usize = 160;
const HEIGHT: usize = 112;
/// The side of the squares pictures are compared by, in pixels.
const SQUARE: usize = 8;

/// The picture of a document's parts as its renderers have them, square by
/// square.
fn squares(document: &tequila_scene::SceneDocument) -> Vec<Spectrum> {
    let (scene, _) = tequila_scene::snapshot::snapshot(document, std::sync::Arc::new(tequila_scene::demo::studio_environment()), &mut Default::default());
    let intersector = EmbreeIntersector::build(&Device::shared().expect("Embree"), scene).expect("BVH");
    let mut camera = Camera::look_at(vec3(0.0, 0.22, 0.42), vec3(0.0, 0.025, 0.0), Vec3::Y);
    camera.set_vertical_fov(0.42, WIDTH as f32 / HEIGHT as f32);
    let context = RenderContext { camera, ..Default::default() };
    let mut picture = Framebuffer::new(WIDTH, HEIGHT);
    let mut schedule = ProgressiveSchedule::default();
    schedule.update(10_000);
    for _ in 0..24 {
        render_pass(&intersector, &mut picture, &context, &schedule, 8);
    }
    let mut squares = Vec::new();
    for top in (0..HEIGHT).step_by(SQUARE) {
        for left in (0..WIDTH).step_by(SQUARE) {
            let pixels = (0..SQUARE * SQUARE).map(|i| picture.pixel(left + i % SQUARE, top + i / SQUARE).mean().sanitized());
            squares.push(pixels.fold(Spectrum::ZERO, |sum, pixel| sum + pixel) * (1.0 / (SQUARE * SQUARE) as f32));
        }
    }
    squares
}

#[test]
fn parts_that_touch_look_as_they_do_a_hair_apart() {
    let (touching, apart) = (squares(&tequila_scene::demo::touching_parts(0.0)), squares(&tequila_scene::demo::touching_parts(0.00005)));
    let off = |a: &Spectrum, b: &Spectrum| (a.r - b.r).abs().max((a.g - b.g).abs()).max((a.b - b.b).abs()) / b.luminance().max(0.05);
    let worst = touching.iter().zip(&apart).map(|(a, b)| off(a, b)).fold(0.0f32, f32::max);
    let mean = touching.iter().zip(&apart).map(|(a, b)| off(a, b)).sum::<f32>() / touching.len() as f32;
    println!("off by {:.1}% of a square at most, {:.2}% on the mean", 100.0 * worst, 100.0 * mean);
    assert!(mean < 0.01, "the picture is {:.2}% off on the mean", 100.0 * mean);
    assert!(worst < 0.08, "a square of the picture is {:.1}% off", 100.0 * worst);
}

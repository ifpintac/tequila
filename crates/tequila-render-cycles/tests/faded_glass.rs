//! Glass faded out all the way is gone in Cycles too.
//!
//! Cycles is in a part's volume behind a transparent surface as behind a
//! glass one, and the volume was translated whole whatever the opacity: a
//! ball of orange glass at opacity 0 was still an orange ball.
//!
//! Skipped where Cycles is not installed.

mod device;

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec3, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::Environment;
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
use tequila_render_cycles::{translate, Session};

const SIZE: usize = 32;

/// A box two across and one deep, its faces' normals facing out.
fn slab() -> Mesh {
    let p = |i: usize| vec3(if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -0.5 } else { 0.5 });
    let faces = [[4, 5, 7, 6], [1, 0, 2, 3], [5, 1, 3, 7], [0, 4, 6, 2], [6, 7, 3, 2], [0, 1, 5, 4]];
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    for face in faces {
        let first = positions.len() as u32;
        positions.extend(face.map(p));
        indices.extend_from_slice(&[first, first + 1, first + 2, first, first + 2, first + 3]);
    }
    Mesh::new(positions, indices)
}

/// The colour in the middle of the slab in a white world, seen square on:
/// what is left of the world's white behind it.
fn through(opacity: f32) -> [f64; 3] {
    let glass = Material {
        transmission_weight: 1.0,
        transmission_color: Spectrum { r: 0.8, g: 0.4, b: 0.1 },
        transmission_depth: 1.0,
        specular_ior: 1.5,
        specular_roughness: 0.0,
        geometry_opacity: opacity,
        ..MaterialType::GlassSolid.defaults()
    };
    let scene = SceneSnapshot::new(
        vec![Arc::new(slab())],
        vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))],
        vec![glass],
        Arc::new(Environment::uniform(Spectrum::ONE)),
    );
    let lighting = tequila_render_core::settings::IntegratorConfig::product();
    let view = translate::View {
        camera: Camera::look_at(vec3(0.0, 0.0, 6.0), Vec3::ZERO, Vec3::Y),
        width: SIZE,
        height: SIZE,
        transparent: false,
        ground_illumination: false,
        light_materials: true,
        light_groups: false,
        shadow_glass: lighting.shadow_glass(),
        manifold_caustics: false,
        bounces: Default::default(),
    };
    let mut session = Session::new(&device::device(), 0, None).expect("a Cycles session");
    translate::build(&mut session, &scene, &view).expect("the scene translates");
    translate::configure(&mut session, &translate::Quality::with_lighting(false, false, None, &lighting)).expect("the settings take");
    let rgba = session.render(SIZE, SIZE, 256, |_, _| {}).expect("Cycles renders");
    let mut sum = [0.0f64; 3];
    let mut count = 0.0;
    for y in SIZE * 7 / 16..SIZE * 9 / 16 {
        for x in SIZE * 7 / 16..SIZE * 9 / 16 {
            for (c, sum) in sum.iter_mut().enumerate() {
                *sum += rgba[(y * SIZE + x) * 4 + c] as f64;
            }
            count += 1.0;
        }
    }
    sum.map(|s| s / count)
}

#[test]
fn glass_faded_out_is_gone_in_cycles() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let (whole, half, gone) = (through(1.0), through(0.5), through(0.0));
    println!("whole {whole:?}\nhalf {half:?}\ngone {gone:?}");
    assert!(whole[2] < 0.2, "the whole slab does not tint what is behind it: {whole:?}");
    for c in 0..3 {
        assert!((gone[c] - 1.0).abs() < 0.01, "glass that is not there shows {gone:?} of a white world");
        assert!(half[c] > whole[c] && half[c] < 1.0, "half there {half:?}, whole {whole:?}");
    }
}

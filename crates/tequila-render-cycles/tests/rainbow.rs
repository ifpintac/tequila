//! Glass that disperses spreads light into the whole rainbow in Cycles, each
//! colour where Snell's law has it, and is the glass it is in Tequila's own
//! renderer.
//!
//! Skipped where Cycles is not installed, or is a build from before it could
//! have an object move (`translate::rainbow`).

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec2, vec3, Mat4, Transform, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::material_type::MaterialType;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::Environment;

use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_cycles::{translate, Session};

fn device() -> String {
    std::env::var("TEQUILA_TEST_CYCLES_DEVICE").unwrap_or_else(|_| "CPU".to_string())
}

fn view(camera: Camera, size: usize, lighting: &IntegratorConfig) -> translate::View {
    translate::View {
        camera,
        width: size,
        height: size,
        transparent: false,
        ground_illumination: false,
        light_materials: true,
        light_groups: false,
        shadow_glass: lighting.shadow_glass(),
        manifold_caustics: false,
        bounces: Default::default(),
    }
}

/// Cycles' picture of `scene`, unclamped, in the rendering space.
fn cycles(scene: &SceneSnapshot, camera: Camera, size: usize, samples: u32) -> Vec<[f32; 3]> {
    let lighting = IntegratorConfig { max_bounces: 64, max_transmission_bounces: 64, ..IntegratorConfig::product() };
    let mut session = Session::new(&device(), 0, None).expect("a Cycles session");
    let translation = translate::build(&mut session, scene, &view(camera, size, &lighting)).expect("the scene translates");
    for warning in &translation.warnings {
        eprintln!("translation: {warning}");
    }
    let quality = translate::Quality { reject_fireflies: false, ..translate::Quality::with_lighting(false, false, None, &lighting) };
    translate::configure(&mut session, &quality).expect("the settings take");
    let rgba = session.render(size, size, samples, |_, _| {}).expect("Cycles renders");
    rgba.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect()
}

fn ready() -> bool {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return false;
    }
    if !tequila_render_cycles::has_object_motion() {
        eprintln!("skipped: this Cycles library has no moving objects");
        return false;
    }
    true
}

const INDEX: f32 = 1.6;
/// Stronger than any real glass, for a rainbow wide enough to measure.
const ABBE: f32 = 12.0;
/// The angle between the prism's two faces.
const APEX: f32 = 40.0;
/// How much the camera sees, and from how far away.
const FIELD: f32 = 9.0;
const AWAY: f32 = 10.0;
const SIZE: usize = 96;

/// A prism standing up, its edge at the right and its thick side at the left:
/// the camera looks in at one face, and out at the other.
fn prism() -> Mesh {
    let half = 2.0 * (0.5 * APEX).to_radians().tan();
    let (front, back, edge) = (vec2(-1.0, half), vec2(-1.0, -half), vec2(1.0, 0.0));
    let (mut positions, mut normals, mut indices) = (Vec::new(), Vec::new(), Vec::new());
    let mut face = |corners: &[Vec3], normal: Vec3| {
        let base = positions.len() as u32;
        positions.extend_from_slice(corners);
        normals.extend(corners.iter().map(|_| normal));
        for i in 2..corners.len() as u32 {
            indices.extend_from_slice(&[base, base + i - 1, base + i]);
        }
    };
    let at = |p: tequila_core::math::Vec2, y: f32| vec3(p.x, y, p.y);
    for (a, b) in [(front, edge), (edge, back), (back, front)] {
        let along = b - a;
        let normal = vec3(-along.y, 0.0, along.x).normalize();
        face(&[at(a, -2.0), at(b, -2.0), at(b, 2.0), at(a, 2.0)], normal);
    }
    face(&[at(front, 2.0), at(edge, 2.0), at(back, 2.0)], Vec3::Y);
    face(&[at(front, -2.0), at(back, -2.0), at(edge, -2.0)], -Vec3::Y);
    Mesh::new(positions, indices).with_normals(normals)
}

/// Snell's law: `d` through a face whose normal `n` is against it, from a
/// medium of index `from` into one of index `to`, and how much goes through.
fn refract(d: Vec3, n: Vec3, from: f32, to: f32) -> Option<(Vec3, f32)> {
    let ratio = from / to;
    let cos_in = -d.dot(n);
    let k = 1.0 - ratio * ratio * (1.0 - cos_in * cos_in);
    if k <= 0.0 {
        return None;
    }
    let cos_out = k.sqrt();
    let s = (from * cos_in - to * cos_out) / (from * cos_in + to * cos_out);
    let p = (from * cos_out - to * cos_in) / (from * cos_out + to * cos_in);
    Some((d * ratio + n * (ratio * cos_in - cos_out), 1.0 - 0.5 * (s * s + p * p)))
}

/// A path straight through the prism in light of `wavelength`: where it goes,
/// and how much of it.
fn through(d: Vec3, wavelength: f32) -> Option<(Vec3, f32)> {
    let index = tequila_materials::dispersion::ior_at(INDEX, ABBE, wavelength);
    let (sin, cos) = (0.5 * APEX).to_radians().sin_cos();
    let (inside, first) = refract(d, vec3(sin, 0.0, cos), 1.0, index)?;
    let (out, second) = refract(inside, vec3(-sin, 0.0, cos), index, 1.0)?;
    Some((out, first * second))
}

/// A slit of light behind a prism is a rainbow, with every colour where
/// Snell's law has it: column by column what a small tracer of this file's
/// own makes of it, wavelength by wavelength. Of three glasses, one for each
/// of red, green and blue, it was three slits.
#[test]
fn a_prism_makes_a_rainbow_of_a_slit_of_light() {
    if !ready() {
        return;
    }
    use tequila_texture::image::{ColorSpace, Image};
    let straight = through(-Vec3::Z, 587.6).expect("light goes through").0;
    // The slit: half a degree wide, where the middle of the picture looks.
    let slit = |d: Vec3| {
        let across = (d.x.atan2(-d.z) - straight.x.atan2(-straight.z)).to_degrees();
        if across.abs() < 0.25 { 1.0 } else { 0.0 }
    };
    let (w, h) = (4096usize, 64usize);
    let mut data = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            // A dot at its edge as lit as the slit covers it.
            let covered = (0..32).map(|i| {
                let across = x as f32 + (i as f32 + 0.5) / 32.0;
                slit(tequila_core::sampling::equirect_to_direction(vec2(across / w as f32, (y as f32 + 0.5) / h as f32)))
            });
            data.extend_from_slice(&[covered.sum::<f32>() / 32.0; 3]);
        }
    }
    let sky = Environment::new(Arc::new(Image { width: w, height: h, channels: 3, color_space: ColorSpace::LinearSrgb, data }), 1.0);
    let glass = Material {
        specular_ior: INDEX,
        specular_roughness: 0.0,
        transmission_color: Spectrum::ONE,
        transmission_dispersion_abbe: ABBE,
        ..MaterialType::GlassSolid.defaults()
    };
    // Off the middle of the scene and turned, as a part is.
    let placed = Transform::from_matrix(Mat4::translation(vec3(0.3, 0.0, 0.0))).expect("a place");
    let scene = SceneSnapshot::new(
        vec![Arc::new(prism())],
        vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0)).with_transform(placed)],
        vec![glass],
        Arc::new(sky),
    );
    let mut camera = Camera::look_at(vec3(0.0, 0.0, AWAY), Vec3::ZERO, Vec3::Y);
    camera.set_vertical_fov(FIELD.to_radians(), 1.0);
    let picture = cycles(&scene, camera, SIZE, 1024);

    // Each column, Cycles' and what it should be.
    const WAVES: usize = 2000;
    let waves: Vec<(f32, [f32; 3])> = (0..WAVES)
        .map(|i| {
            let (wavelength, colour) = tequila_render_core::spectral::alone((i as f32 + 0.5) / WAVES as f32);
            (wavelength, colour.to_array().map(|c| c.max(0.0)))
        })
        .collect();
    let white: [f32; 3] = std::array::from_fn(|c| waves.iter().map(|(_, colour)| colour[c]).sum::<f32>());
    let (mut seen, mut due) = (Vec::new(), Vec::new());
    for x in 0..SIZE {
        let rows = SIZE / 4..3 * SIZE / 4;
        seen.push([0, 1, 2].map(|c| rows.clone().map(|y| picture[y * SIZE + x][c]).sum::<f32>() / rows.len() as f32));
        let mut sum = [0.0f32; 3];
        for part in 0..16 {
            let across = ((x as f32 + (part as f32 + 0.5) / 16.0) / SIZE as f32 * 2.0 - 1.0) * (0.5 * FIELD).to_radians().tan();
            let d = vec3(across, 0.0, -1.0).normalize();
            for (wavelength, colour) in &waves {
                if let Some((out, share)) = through(d, *wavelength) {
                    let lit = slit(out) * share / 16.0;
                    (0..3).for_each(|c| sum[c] += colour[c] / white[c] * lit);
                }
            }
        }
        due.push(sum);
    }
    if let Ok(folder) = std::env::var("TEQUILA_TEST_PICTURES") {
        let line: Vec<String> = seen.iter().zip(&due).map(|(a, b)| format!("{:?} {:?}", a, b)).collect();
        std::fs::write(std::path::Path::new(&folder).join("rainbow.txt"), line.join("\n")).expect("written");
    }

    for c in 0..3 {
        let (a, b): (f32, f32) = (seen.iter().map(|v| v[c]).sum(), due.iter().map(|v| v[c]).sum());
        let centre = |columns: &[[f32; 3]]| columns.iter().enumerate().map(|(x, v)| x as f32 * v[c]).sum::<f32>() / columns.iter().map(|v| v[c]).sum::<f32>();
        let apart: f32 = seen.iter().zip(&due).map(|(a, b)| (a[c] - b[c]).abs()).sum::<f32>() / b;
        println!("{}: {a:.3} of light where {b:.3} is due, centred on column {:.2} where {:.2} is, {:.1}% out of place", ["red", "green", "blue"][c], centre(&seen), centre(&due), 100.0 * apart);
        assert!((a - b).abs() < 0.03 * b, "{a} of light where {b} is due");
        assert!((centre(&seen) - centre(&due)).abs() < 0.3, "the colour is at another place");
        assert!(apart < 0.08, "{:.1}% of the light is out of place", 100.0 * apart);

    }

}

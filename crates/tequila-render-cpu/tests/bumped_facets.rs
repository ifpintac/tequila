//! Deep relief on a curve does not show the triangles the curve is made of.
//!
//! A bumped normal that leans so far that the surface would reflect the view
//! into itself is turned back until it does not (`valid_for_reflection`).
//! It was turned back to the triangle it is on, and light from under that
//! triangle refused, not to the curve the triangles stand for: in relief as
//! steep as a fleece's, where that is most of its normals, every triangle
//! along a rounded edge was a band of one brightness with a hard line either
//! side (integrator.rs's `LitSide`).

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec3, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value};
use tequila_materials::material_type::{MaterialType, Param};
use tequila_materials::nodes::ShaderNode;
use tequila_materials::openpbr::Material;
use tequila_render_core::camera::Camera;
use tequila_render_core::framebuffer::Framebuffer;
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
use tequila_render_core::scheduler::ProgressiveSchedule;
use tequila_render_cpu::{render_pass, Device, EmbreeIntersector, RenderContext};
use tequila_texture::cycles::noise::FractalKind;

const SIZE: usize = 128;

/// A bar lying along X, five centimetres in radius, of `sides` flat sides
/// with a round bar's normals.
fn bar(sides: u32) -> Mesh {
    let (mut positions, mut normals, mut indices) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..=sides {
        // A side's middle faces the camera, not a corner.
        let turn = std::f32::consts::TAU * (i as f32 + 0.5) / sides as f32;
        let out = vec3(0.0, turn.sin(), turn.cos());
        for x in [-0.1, 0.1] {
            positions.push(out * 0.05 + vec3(x, 0.0, 0.0));
            normals.push(out);
        }
    }
    for i in 0..sides {
        let a = 2 * i;
        indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
    }
    Mesh::new(positions, indices).with_normals(normals)
}

/// `material` in a fine random relief, most of it steeper than 45 degrees.
fn in_relief(material: Material) -> (Material, tequila_materials::graph::CompiledGraph) {
    let mut graph = MaterialGraph::from_material(material);
    let noise = ShaderNode::Noise { dims: 3, fractal: FractalKind::Fbm, normalize: true };
    let height = graph.add_node(
        Node::new(NodeKind::Node(noise))
            .with_literal(Socket::Input(2), Value::Float(6000.0))
            .with_literal(Socket::Input(3), Value::Float(2.0)),
    );
    let bump = graph.add_node(Node::new(NodeKind::Bump { depth: 6e-4 }));
    graph.connect(height, bump, Socket::Input(0));
    let output = graph.output();
    graph.connect(bump, output, Socket::Param(Param::Bump));
    let program = graph.compile().expect("compiles");
    (graph.material().clone(), program)
}

/// The bar's brightness from its bottom edge to its top, a value a row.
fn down_the_bar(sides: u32, material: Material) -> Vec<f32> {
    let (material, program) = in_relief(material);
    let scene = SceneSnapshot::new(
        vec![Arc::new(bar(sides))],
        vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))],
        vec![material],
        Arc::new(tequila_scene::demo::studio_environment()),
    )
    .with_programs(vec![Some(Arc::new(program))], Arc::new(tequila_render_core::shade::TextureTable::new()));
    let device = Device::shared().expect("an Embree device");
    let intersector = EmbreeIntersector::build(&device, scene).expect("builds");
    let mut framebuffer = Framebuffer::new(SIZE, SIZE);
    let mut camera = Camera::look_at(vec3(0.0, 0.0, 0.5), Vec3::ZERO, Vec3::Y);
    camera.set_vertical_fov(0.2, 1.0);
    let context = RenderContext {
        camera,
        reject_fireflies: false,
        ..RenderContext::default()
    };
    render_pass(&intersector, &mut framebuffer, &context, &ProgressiveSchedule::default(), 256);
    (0..SIZE)
        .map(|y| (0..SIZE).map(|x| framebuffer.pixel(x, y).mean().luminance()).sum::<f32>() / SIZE as f32)
        .collect()
}

/// Sixteen flat sides against 256: how far apart a row is on the whole, and
/// from one row to the next.
fn apart(material: Material) -> (f32, f32) {
    let (coarse, fine) = (down_the_bar(16, material.clone()), down_the_bar(256, material));
    // Clear of the outline, where the sixteen sides' corners do show.
    let apart: Vec<f32> = (SIZE / 6..SIZE * 5 / 6).map(|y| coarse[y] / fine[y] - 1.0).collect();
    let rms = (apart.iter().map(|d| d * d).sum::<f32>() / apart.len() as f32).sqrt();
    let step = apart.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    (rms, step)
}

#[test]
fn deep_relief_on_a_coarse_curve_is_shaded_as_on_a_fine_one() {
    let cloth = Material { base_color: Spectrum::splat(0.5), specular_weight: 0.0, ..MaterialType::Diffuse.defaults() };
    // Sixteen sides are a thinner bar for light to walk through.
    let wax = Material { subsurface_weight: 0.5, subsurface_color: Spectrum::splat(0.5), subsurface_radius: Spectrum::splat(1e-3), ..cloth.clone() };
    let plastic = Material { base_color: Spectrum::splat(0.1), specular_roughness: 0.3, ..MaterialType::Plastic.defaults() };
    let metal = Material { base_color: Spectrum::splat(0.9), base_metalness: 1.0, specular_roughness: 0.3, ..MaterialType::Metal.defaults() };
    // Held to the triangle, the four were 0.038, 0.061, 0.074 and 0.072
    // apart, their steps 0.12, 0.18, 0.27 and 0.22.
    for (name, material, most, highest) in [("cloth", cloth, 0.015, 0.05), ("wax", wax, 0.035, 0.1), ("plastic", plastic, 0.025, 0.08), ("metal", metal, 0.035, 0.12)] {
        let (rms, step) = apart(material);
        println!("{name}: {rms:.4} apart on the whole, a step of {step:.4}");
        assert!(rms < most && step < highest, "{name}: {rms:.4} apart on the whole, not under {most}, or a step of {step:.4}, not under {highest}");
    }
}

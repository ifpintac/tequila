//! A material's placement (`tequila_materials::placement`) reaches Cycles:
//! a moved, turned and sized material comes out of Cycles on the same pixels
//! as out of Tequila's own shading.
//!
//! A flat tile seen from above, unlit, glowing as bright as a pattern is,
//! rendered by Cycles and compared pixel by pixel with Tequila's `shade` run
//! at the same points of the tile - so the placement is checked through the
//! translation, with none of the rest of either renderer in the way. One
//! pattern is a Blender noise reading the part's own space through its
//! unwired vector, the other one of Tequila's own patterns. Skipped where
//! Cycles is not installed.

mod device;

use std::sync::Arc;
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_core::math::{vec2, vec3, Vec3};
use tequila_core::spectrum::Spectrum;
use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket, Value};
use tequila_materials::material_type::{MaterialType, Param};
use tequila_materials::nodes::ShaderNode;
use tequila_materials::placement::Placement;
use tequila_render_core::camera::Camera;
use tequila_render_core::environment::Environment;
use tequila_render_core::material::Material;
use tequila_render_core::scene::{Instance, Mesh, SceneSnapshot};
use tequila_render_core::settings::IntegratorConfig;
use tequila_render_core::shade::{shade, Registers, TextureTable};
use tequila_render_cycles::{translate, Session};
use tequila_texture::gradient::Gradient;
use tequila_texture::procedural::Procedural;
use tequila_texture::projection::SurfacePoint;
use tequila_texture::wear::Fingerprints;

const TILE: f32 = 0.2;
const SIZE: usize = 96;
const HEIGHT: f32 = 0.2;

fn tile() -> Mesh {
    let h = TILE * 0.5;
    let positions = vec![vec3(-h, 0.0, -h), vec3(h, 0.0, -h), vec3(h, 0.0, h), vec3(-h, 0.0, h)];
    Mesh::new(positions, vec![0, 2, 1, 0, 3, 2])
        .with_normals(vec![Vec3::Y; 4])
        .with_uvs(vec![vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0)])
}

fn camera() -> Camera {
    Camera::look_at(vec3(0.0, HEIGHT, 0.0), Vec3::ZERO, vec3(0.0, 0.0, -1.0))
}

/// The tile glowing as bright as a pattern is: a Blender noise, or one of
/// Tequila's own patterns through a black-to-white ramp.
fn graph(tequilas: bool, placement: Placement) -> MaterialGraph {
    let mut graph = MaterialGraph::from_material(MaterialType::Flat.defaults());
    let output = graph.output();
    if tequilas {
        let prints = Procedural::Fingerprints(Fingerprints { frequency: 12.0, prints: 0.9, ..Fingerprints::default() });
        let pattern = graph.add_node(Node::new(NodeKind::Procedural { procedural: Box::new(prints), seed: 3 }));
        let ramp = graph.add_node(Node::new(NodeKind::Gradient { gradient: Box::new(Gradient::two(Spectrum::ZERO, Spectrum::ONE)) }));
        graph.connect(pattern, ramp, Socket::Input(0));
        graph.connect(ramp, output, Socket::Param(Param::EmissionColor));
    } else {
        let noise = graph.add_node(
            Node::new(NodeKind::Node(ShaderNode::noise()))
                .with_literal(Socket::Input(2), Value::Float(40.0))
                .with_literal(Socket::Input(3), Value::Float(1.0)),
        );
        graph.connect_output(noise, 0, output, Socket::Param(Param::EmissionColor));
    }
    graph.placement = placement;
    graph
}

fn scene(graph: &MaterialGraph) -> SceneSnapshot {
    let program = graph.compile().expect("compiles");
    SceneSnapshot::new(
        vec![Arc::new(tile())],
        vec![Instance::new(InstanceId(0), MeshId(0), MaterialId(0))],
        vec![graph.material().clone()],
        Arc::new(Environment::uniform(Spectrum::ZERO)),
    )
    .with_programs(vec![Some(Arc::new(program))], Arc::new(TextureTable::new()))
}

/// Cycles' picture of the tile, a brightness a pixel.
fn cycles(graph: &MaterialGraph) -> Vec<f64> {
    let lighting = IntegratorConfig::product();
    let view = translate::View {
        camera: camera(),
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
    let translation = translate::build(&mut session, &scene(graph), &view).expect("translates");
    assert!(!translation.warnings.iter().any(|w| w.contains("not translated") || w.contains("procedural")), "{:?}", translation.warnings);
    translate::configure(&mut session, &translate::Quality::with_lighting(false, false, None, &lighting)).expect("configures");
    let rgba = session.render(SIZE, SIZE, 32, |_, _| {}).expect("renders");
    rgba.chunks_exact(4).map(|p| (p[0] + p[1] + p[2]) as f64 / 3.0).collect()
}

/// Tequila's shading of the tile, averaged over each pixel at the points of
/// the tile it sees.
fn tequila(graph: &MaterialGraph) -> Vec<f64> {
    let program = graph.compile().expect("compiles");
    let textures = TextureTable::new();
    let (mut registers, mut scratch) = (Registers::new(), Material::default());
    let camera = camera();
    let spread = camera.vertical_fov(1.0) / SIZE as f32;
    let steps = 3;
    let mut out = Vec::with_capacity(SIZE * SIZE);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut sum = 0.0f64;
            for s in 0..steps * steps {
                let film = vec2(
                    (x as f32 + ((s % steps) as f32 + 0.5) / steps as f32) / SIZE as f32,
                    (y as f32 + ((s / steps) as f32 + 0.5) / steps as f32) / SIZE as f32,
                );
                let ray = camera.pick_ray(film, 1.0);
                let direction = ray.direction.normalize();
                let t = -ray.origin.y / direction.y;
                let position = ray.origin + direction * t;
                let point = SurfacePoint {
                    position,
                    normal: Vec3::Y,
                    uv: vec2(position.x / TILE + 0.5, position.z / TILE + 0.5),
                    footprint: t * spread,
                    scale: 1.0,
                    uv_footprint: None,
                    curvature: 0.0,
                    occlusion: 0.0,
                    vertex_color: Spectrum::ONE,
                    world: Default::default(),
                };
                let c = shade(&program, &textures, &point, &mut registers, &mut scratch).emission_color;
                sum += (c.r + c.g + c.b) as f64 / 3.0;
            }
            out.push(sum / (steps * steps) as f64);
        }
    }
    out
}

fn correlation(a: &[f64], b: &[f64]) -> f64 {
    let (ma, mb) = (a.iter().sum::<f64>() / a.len() as f64, b.iter().sum::<f64>() / b.len() as f64);
    let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        cov += (x - ma) * (y - mb);
        va += (x - ma) * (x - ma);
        vb += (y - mb) * (y - mb);
    }
    cov / (va.sqrt() * vb.sqrt()).max(1e-12)
}

#[test]
fn a_placed_material_lands_where_tequila_puts_it() {
    if let Err(why) = tequila_render_cycles::available() {
        eprintln!("skipped: {why}");
        return;
    }
    let placement = Placement { offset: vec3(0.013, 0.004, -0.021), turn: vec3(20.0, 35.0, -10.0), scale: 1.6 };
    for tequilas in [false, true] {
        let what = if tequilas { "Tequila's fingerprints" } else { "a Blender noise" };
        let placed = graph(tequilas, placement);
        let ours = tequila(&placed);
        let theirs = cycles(&placed);
        let agree = correlation(&ours, &theirs);
        // Against the same pattern unplaced, so a placement Cycles ignored
        // could not pass by the pattern looking alike everywhere.
        let unplaced = tequila(&graph(tequilas, Placement::IDENTITY));
        let moved = correlation(&ours, &unplaced);
        eprintln!("{what}: Cycles and Tequila {agree:.3}; placed and unplaced {moved:.3}");
        assert!(moved < 0.6, "{what}: the placement hardly moved the pattern ({moved:.3})");
        assert!(agree > 0.9, "{what}: Cycles put the placed pattern elsewhere ({agree:.3})");
    }
}

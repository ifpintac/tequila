//! A scene on the card (`docs/07` R2.1): its triangles in one buffer of each
//! kind, one bottom-level acceleration structure per mesh, one top level for
//! the instances, and the records a kernel reads to get from a hit back to
//! its mesh, its instance and its material.
//!
//! Every record that crosses to the card is `#[repr(C)]`, and `scene.wgsl`
//! declares its twin; a test reads the WGSL through naga and holds the two
//! layouts to each other member by member (R2.2).

use std::sync::{Arc, Weak};

use bytemuck::{Pod, Zeroable};
use tequila_render_core::scene::{Mesh, SceneSnapshot};
use wgpu::util::DeviceExt;

use crate::device::Rays;
use crate::tree;

/// Where one mesh lives in the shared buffers.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable, PartialEq)]
pub struct GpuMesh {
    /// The mesh's first index in the index buffer.
    pub first_index: u32,
    /// The mesh's first vertex in the position (and normal) buffers; its
    /// indices count from here.
    pub base_vertex: u32,
    /// 1 if the mesh has vertex normals, which are then at `base_vertex` in
    /// the normal buffer; 0 for faceted geometry.
    pub has_normals: u32,
    pub vertex_count: u32,
    /// The mesh's first UV in the UV buffer, [`NO_DATA`] for a mesh with
    /// none: a hit's UV is then its barycentrics, as Embree's resolve has it.
    pub uv_base: u32,
    /// Its first tangent in the tangent buffer, [`NO_DATA`] for none.
    pub tangent_base: u32,
    /// Its first vertex in the attribute buffer, two vec4s a vertex - its
    /// curvature, occlusion and closeness, then its colour - [`NO_DATA`]
    /// for a mesh with none or a scene no program of which reads them.
    pub attribute_base: u32,
    /// Which it has: [`HAS_CURVATURE`], [`HAS_OCCLUSION`],
    /// [`HAS_CLOSENESS`], [`HAS_COLORS`].
    pub attribute_flags: u32,
    /// Its bounds in its own space (`Mesh::bounds`), which the Generated
    /// texture coordinate is normalized to.
    pub bounds_min: [f32; 4],
    pub bounds_max: [f32; 4],
}

/// [`GpuMesh::uv_base`] or [`GpuMesh::tangent_base`] of a mesh without.
pub const NO_DATA: u32 = u32::MAX;
/// [`GpuMesh::attribute_flags`]: what of `Mesh`'s per-vertex measures it
/// has, each a list as long as its vertices (one that is not is none).
pub const HAS_CURVATURE: u32 = 1;
pub const HAS_OCCLUSION: u32 = 2;
pub const HAS_CLOSENESS: u32 = 4;
pub const HAS_COLORS: u32 = 8;

/// One placed instance, at its slot in the top-level structure (the slot is
/// the instance's custom data, which a hit hands back).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable, PartialEq)]
pub struct GpuInstance {
    /// Row-major 3 x 4: the part's place, as `Transform::matrix`.
    pub object_to_world: [[f32; 4]; 3],
    /// And its inverse, as `Transform::inverse`, for normals.
    pub world_to_object: [[f32; 4]; 3],
    pub mesh: u32,
    pub material: u32,
    /// The instance's index in the snapshot.
    pub instance: u32,
    /// Its shadow catcher's record in the catcher buffer, [`NO_CATCHER`]
    /// for an ordinary surface.
    pub catcher: u32,
    /// The lamp it stands in for (`Instance::light`), by its place among
    /// the scene's lamps; [`NO_LIGHT`] for any other instance.
    pub light: u32,
    /// [`INSTANCE_STAND_IN`] for a lamp's stand-in (`Instance::light_proxy`),
    /// [`INSTANCE_CASTS_SHADOWS`] for a part that casts shadows.
    pub flags: u32,
    /// The solid a medium is keyed by: what a path is inside of, what the
    /// probe counts crossings of, what a shadow ray's walk pairs its way
    /// into a volume with (`SceneSnapshot::solid`): the instance itself, or
    /// where one solid is modelled as several parts that close each other's
    /// open edges - a clear shell split by material - the first of them. A
    /// walk under a surface is keyed by the instance, as the processor keys
    /// it.
    pub solid: u32,
    /// Where its triangles start among the glowing triangles' leaves
    /// (`crate::emitters`), [`crate::emitters::EMITTER_NONE`] for a part that
    /// is not one of those lights.
    pub emitter: u32,
    /// What Object Info reads: the colour set on the part (the fourth float
    /// unused).
    pub object_color: [f32; 4],
    /// `Transform::inv_length_scale`, and the scene units per unit of the
    /// part's own space (its inverse, as the shading point holds it).
    pub inv_length_scale: f32,
    pub scale: f32,
    /// `SceneSnapshot::object_random` of the instance, and its number.
    pub object_random: f32,
    pub object_number: f32,
}

/// [`GpuInstance::catcher`] of an instance that is no shadow catcher.
pub const NO_CATCHER: u32 = u32::MAX;
/// [`GpuInstance::light`] of an instance that stands in for no lamp.
pub const NO_LIGHT: u32 = u32::MAX;
/// [`GpuInstance::flags`]: a lamp's visible stand-in.
pub const INSTANCE_STAND_IN: u32 = 1;
/// [`GpuInstance::flags`]: the part casts shadows (`Instance::casts_shadows`):
/// a shadow ray's walk through glass passes one that does not.
pub const INSTANCE_CASTS_SHADOWS: u32 = 2;
/// [`GpuInstance::flags`]: the camera does not see the part
/// (`!Instance::visible_to_camera`): its ray, and its coverage's walk, go
/// straight through.
pub const INSTANCE_NO_CAMERA: u32 = 4;
/// Diffuse bounces do not see it (`!Instance::seen_by_diffuse`).
pub const INSTANCE_NO_DIFFUSE: u32 = 8;
/// Glossy bounces, the reflection split off glass and the floor's mirror do
/// not see it (`!Instance::seen_by_glossy`).
pub const INSTANCE_NO_GLOSSY: u32 = 16;
/// Paths through glass do not see it (`!Instance::seen_by_transmission`).
pub const INSTANCE_NO_TRANSMISSION: u32 = 32;
/// Held out (`Instance::holdout`): where the camera sees it, a hole in the
/// picture, nothing and no alpha.
pub const INSTANCE_HOLDOUT: u32 = 64;
/// Any of those: a part some ray passes, or held out.
pub const INSTANCE_UNSEEN: u32 = INSTANCE_NO_CAMERA | INSTANCE_NO_DIFFUSE | INSTANCE_NO_GLOSSY | INSTANCE_NO_TRANSMISSION | INSTANCE_HOLDOUT;
/// A shadow-catching floor the bounces pass (`SceneSnapshot::floor_passes`):
/// the sky's shadow ray passes it too where it sees past such floors
/// (`lights::LAMPS_SKY_PAST_FLOORS`).
pub const INSTANCE_FLOOR_PASSES: u32 = 128;
/// A solid wound inside out (`SceneSnapshot::inside_out`).
pub const INSTANCE_INSIDE_OUT: u32 = 256;

/// The top-level structure's instance masks, as Embree's geometry masks are
/// (`tequila-render-cpu`'s `embree.rs`): every instance a surface, and the
/// ones that cast shadows also in the mask shadow rays look for. A lamp's
/// stand-in and a part that casts no shadow are passed by every shadow ray.
/// A floor the bounces pass that casts shadows answers [`MASK_FLOOR`] in
/// place of [`MASK_SHADOW`], which every shadow ray but the sky's past such
/// floors also looks for.
pub const MASK_SURFACE: u8 = 1;
pub const MASK_SHADOW: u8 = 2;
pub const MASK_FLOOR: u8 = 4;
/// Such a floor whether or not it casts a shadow itself: for the query that
/// looks for it alone (`Intersector::floor_along`).
pub const MASK_PASSED: u8 = 8;

/// A shadow catcher (`tequila_render_core::scene::ShadowCatcher`) as the card
/// reads it: the floor the environment's ground puts in, or a part made one.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable, PartialEq)]
pub struct GpuCatcher {
    /// The shadow's tint; the fourth float unused.
    pub shadow_color: [f32; 4],
    /// The glow the product sees of the floor (`ShadowCatcher::bounce`), and
    /// in the fourth float 1 when there is one.
    pub bounce: [f32; 4],
    pub reflections: f32,
    pub reflection_roughness: f32,
    /// The height, or with [`FADE_BY_DISTANCE`] the distance, the reflection
    /// fades out by; read only with a fade.
    pub reflection_fade: f32,
    /// [`FADE_NONE`], [`FADE_BY_HEIGHT`] or [`FADE_BY_DISTANCE`].
    pub fade: u32,
    pub reflection_fresnel: u32,
    pub occlusion_only: u32,
    pub occlusion_radius: f32,
    pub shadows: u32,
    pub bounce_falloff: f32,
    /// 1 where the floor shows the light the product sends onto it
    /// (`ShadowCatcher::product_light`).
    pub product_light: u32,
    /// 1 for a part made a catcher (`ShadowCatcher::part`).
    pub part: u32,
    pub _pad: u32,
}

/// [`GpuCatcher::fade`]: a reflection that never fades.
pub const FADE_NONE: u32 = 0;
/// [`GpuCatcher::fade`]: fading with the height of what it shows.
pub const FADE_BY_HEIGHT: u32 = 1;
/// [`GpuCatcher::fade`]: fading with how near the product is to the floor point.
pub const FADE_BY_DISTANCE: u32 = 2;

impl GpuCatcher {
    pub fn from_catcher(c: &tequila_render_core::scene::ShadowCatcher) -> GpuCatcher {
        let s = c.shadow_color;
        let (fade, reflection_fade) = match c.reflection_fade {
            None => (FADE_NONE, 0.0),
            Some(fade) if c.reflection_fade_by_distance => (FADE_BY_DISTANCE, fade),
            Some(fade) => (FADE_BY_HEIGHT, fade),
        };
        GpuCatcher {
            shadow_color: [s.r, s.g, s.b, 0.0],
            bounce: match c.bounce {
                Some(glow) => [glow.r, glow.g, glow.b, 1.0],
                None => [0.0; 4],
            },
            reflections: c.reflections,
            reflection_roughness: c.reflection_roughness,
            reflection_fade,
            fade,
            reflection_fresnel: c.reflection_fresnel as u32,
            occlusion_only: c.occlusion_only as u32,
            occlusion_radius: c.occlusion_radius,
            shadows: c.shadows as u32,
            bounce_falloff: c.bounce_falloff,
            product_light: c.product_light as u32,
            part: c.part as u32,
            _pad: 0,
        }
    }
}

/// The scene's meshes on the card: their triangles and what each vertex
/// carries, and the structure rays find each mesh's triangles by. They cost
/// the most of a scene's set-up and an edit seldom changes them, so an
/// edited scene takes over the ones it shares with the scene before it
/// ([`Shapes::upload`]).
pub struct Shapes {
    pub positions: wgpu::Buffer,
    pub normals: wgpu::Buffer,
    pub indices: wgpu::Buffer,
    pub meshes: wgpu::Buffer,
    /// Every mesh's UVs, two floats a vertex, from its `uv_base`.
    pub uvs: wgpu::Buffer,
    /// Every mesh's tangents, four floats a vertex (the handedness in the
    /// fourth), from its `tangent_base`.
    pub tangents: wgpu::Buffer,
    /// Every mesh's per-vertex measures, two vec4s a vertex, from its
    /// `attribute_base`.
    pub attributes: wgpu::Buffer,
    /// The driver's structure of each mesh, none for one without triangles
    /// or on a card that walks a tree.
    pub blases: Vec<Option<wgpu::Blas>>,
    /// The trees such a card walks instead (`crate::tree`).
    trees: Option<Trees>,
    /// What the meshes' records say, kept for tests and for the next upload.
    pub mesh_records: Vec<GpuMesh>,
    /// The meshes these are, by the scene's order, and whether the
    /// per-vertex measures are here. Held weakly: a mesh the scene has let
    /// go of keeps its place, so no other can be taken for it, and none of
    /// its vertices.
    made_of: Vec<Weak<Mesh>>,
    measures: bool,
    /// What their structures take on the card.
    structure_bytes: u64,
}

/// The trees of a scene's meshes in one buffer, after room for the tree of
/// its instances, which goes in when they are placed.
struct Trees {
    buffer: wgpu::Buffer,
    /// The vec4s before the meshes' trees.
    room: usize,
    /// Each mesh's, by its first vec4 after them; none for one without
    /// triangles.
    planted: Vec<Option<tree::Planted>>,
}

/// The meshes whose structures are made and still to be built, by index, and
/// their sizes and what building each takes beside it: built with the
/// instances ([`GpuScene::place`]). On a card that walks a tree, the trees
/// to be copied out of the buffer of the scene before: from where, to where
/// and how much, in bytes.
#[derive(Default)]
pub struct Unbuilt {
    structures: Vec<(usize, wgpu::BlasTriangleGeometrySizeDescriptor, u64)>,
    moved: Option<(wgpu::Buffer, Vec<(u64, u64, u64)>)>,
}

/// A snapshot uploaded.
pub struct GpuScene {
    pub shapes: Shapes,
    pub instances: wgpu::Buffer,
    /// The shadow catchers' records, by [`GpuInstance::catcher`].
    pub catchers: wgpu::Buffer,
    /// The driver's structure of the instances; none on a card that walks a
    /// tree, which is with the meshes'.
    tlas: Option<wgpu::Tlas>,
    /// What the records say, kept for tests and for the next upload.
    pub instance_records: Vec<GpuInstance>,
    pub catcher_records: Vec<GpuCatcher>,
}

/// The instances a scene's rays meet, as the card reads them: worked out
/// before anything is uploaded.
pub struct Placed {
    /// The scene's instances whose meshes have triangles, by index: the
    /// top-level structure's slots.
    traced: Vec<usize>,
    pub instance_records: Vec<GpuInstance>,
    pub catcher_records: Vec<GpuCatcher>,
}

fn rows(m: &tequila_core::math::Mat4) -> [[f32; 4]; 3] {
    [m.m[0], m.m[1], m.m[2]]
}

/// Whether some program of `scene` reads the per-vertex measures.
fn reads_measures(scene: &SceneSnapshot) -> bool {
    scene.programs.iter().flatten().any(|p| crate::program::reads_attributes(p))
}

/// The bytes [`Shapes::upload`] makes of `scene`'s meshes, their structures
/// aside.
pub fn shape_bytes(scene: &SceneSnapshot) -> u64 {
    let measures = reads_measures(scene);
    let whole = |len: usize, positions: usize| if len == positions { len } else { 0 };
    scene
        .meshes
        .iter()
        .map(|m| {
            let vertices = m.positions.len();
            let measured = measures && [m.curvature.len(), m.occlusion.len(), m.closeness.len(), m.colors.len()].iter().any(|&len| len == vertices);
            let floats = 6 * vertices + 2 * whole(m.uvs.len(), vertices) + 4 * whole(m.tangents.len(), vertices) + if measured { 8 * vertices } else { 0 };
            ((floats + m.indices.len()) * 4 + std::mem::size_of::<GpuMesh>()) as u64
        })
        .sum()
}

impl Shapes {
    /// The bytes they take on the card, their structures' with them.
    pub fn bytes(&self) -> u64 {
        let buffers = [&self.positions, &self.normals, &self.indices, &self.meshes, &self.uvs, &self.tangents, &self.attributes];
        buffers.iter().map(|b| b.size()).sum::<u64>() + self.structure_bytes
    }

    /// Whether these are `scene`'s meshes, every one, with all its programs
    /// read of them.
    pub fn hold(&self, scene: &SceneSnapshot) -> bool {
        self.measures == reads_measures(scene)
            && self.made_of.len() == scene.meshes.len()
            && self.made_of.iter().zip(&scene.meshes).all(|(made_of, mesh)| std::ptr::eq(made_of.as_ptr(), Arc::as_ptr(mesh)))
    }

    /// `scene`'s triangle meshes on the card, and the structures still to be
    /// built ([`GpuScene::place`]). A mesh of fibres has no triangles and is
    /// not uploaded (fibres are R3, tier C).
    ///
    /// Where `before` holds the scene's meshes ([`Shapes::hold`]) they are
    /// taken as they are. Where only some of them changed, the structures of
    /// the rest are; the vertices, which every mesh shares buffers for, go
    /// up again, the old ones gone first.
    pub fn upload(device: &wgpu::Device, scene: &SceneSnapshot, before: Option<Shapes>) -> (Shapes, Unbuilt) {
        let before = match before {
            Some(shapes) if shapes.hold(scene) => return (shapes, Unbuilt::default()),
            before => before,
        };
        // A structure is built from the positions and the triangles alone,
        // and is its mesh's whatever the scene around it.
        let mut built: std::collections::HashMap<*const Mesh, (Weak<Mesh>, wgpu::Blas)> = std::collections::HashMap::new();
        let mut standing = None;
        if let Some(Shapes { made_of, blases, trees, .. }) = before {
            standing = trees.map(|trees| (made_of.clone(), trees));
            for (mesh, blas) in made_of.into_iter().zip(blases) {
                if let Some(blas) = blas {
                    built.insert(mesh.as_ptr(), (mesh, blas));
                }
            }
        }
        // The per-vertex measures only where a program reads them.
        let measures = reads_measures(scene);
        let mut positions: Vec<f32> = Vec::new();
        let mut normals: Vec<f32> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let mut uvs: Vec<f32> = Vec::new();
        let mut tangents: Vec<f32> = Vec::new();
        let mut attributes: Vec<f32> = Vec::new();
        let mut mesh_records = Vec::with_capacity(scene.meshes.len());
        for mesh in &scene.meshes {
            let has_normals = mesh.normals.len() == mesh.positions.len() && !mesh.normals.is_empty();
            // As `uv_derivatives` and Embree's resolve read them: a UV, or a
            // tangent, for every vertex or none at all.
            let has_uvs = !mesh.uvs.is_empty() && mesh.uvs.len() == mesh.positions.len();
            let has_tangents = !mesh.tangents.is_empty() && mesh.tangents.len() == mesh.positions.len();
            let bounds = mesh.bounds();
            let has = |len: usize, flag: u32| if measures && len == mesh.positions.len() && len > 0 { flag } else { 0 };
            let attribute_flags = has(mesh.curvature.len(), HAS_CURVATURE)
                | has(mesh.occlusion.len(), HAS_OCCLUSION)
                | has(mesh.closeness.len(), HAS_CLOSENESS)
                | has(mesh.colors.len(), HAS_COLORS);
            mesh_records.push(GpuMesh {
                first_index: indices.len() as u32,
                base_vertex: (positions.len() / 3) as u32,
                has_normals: has_normals as u32,
                vertex_count: mesh.positions.len() as u32,
                uv_base: if has_uvs { (uvs.len() / 2) as u32 } else { NO_DATA },
                tangent_base: if has_tangents { (tangents.len() / 4) as u32 } else { NO_DATA },
                attribute_base: if attribute_flags != 0 { (attributes.len() / 8) as u32 } else { NO_DATA },
                attribute_flags,
                bounds_min: [bounds.min.x, bounds.min.y, bounds.min.z, 0.0],
                bounds_max: [bounds.max.x, bounds.max.y, bounds.max.z, 0.0],
            });
            if has_uvs {
                for t in &mesh.uvs {
                    uvs.extend_from_slice(&[t.x, t.y]);
                }
            }
            if has_tangents {
                for t in &mesh.tangents {
                    tangents.extend_from_slice(&[t.x, t.y, t.z, t.w]);
                }
            }
            if attribute_flags != 0 {
                let at = |values: &Vec<f32>, flag: u32, i: usize| if attribute_flags & flag != 0 { values[i] } else { 0.0 };
                for i in 0..mesh.positions.len() {
                    let c = if attribute_flags & HAS_COLORS != 0 { mesh.colors[i] } else { tequila_core::math::Vec4 { x: 1.0, y: 1.0, z: 1.0, w: 1.0 } };
                    attributes.extend_from_slice(&[
                        at(&mesh.curvature, HAS_CURVATURE, i),
                        at(&mesh.occlusion, HAS_OCCLUSION, i),
                        at(&mesh.closeness, HAS_CLOSENESS, i),
                        0.0,
                        c.x,
                        c.y,
                        c.z,
                        c.w,
                    ]);
                }
            }
            for p in &mesh.positions {
                positions.extend_from_slice(&[p.x, p.y, p.z]);
            }
            if has_normals {
                for n in &mesh.normals {
                    normals.extend_from_slice(&[n.x, n.y, n.z]);
                }
            } else {
                // Kept aligned with the positions, so one base serves both.
                normals.resize(positions.len(), 0.0);
            }
            indices.extend_from_slice(&mesh.indices);
        }
        // A buffer may not be empty, nor shorter than one of what the kernel
        // reads it as: the tangents are `vec4`s, and a scene none of whose
        // meshes has any (none with UVs: the demo scene, a model imported
        // without them) bound 12 bytes where the card reads 16, which wgpu
        // refuses at the first dispatch.
        for buffer in [&mut positions, &mut normals, &mut uvs] {
            if buffer.is_empty() {
                buffer.extend_from_slice(&[0.0; 3]);
            }
        }
        if tangents.is_empty() {
            tangents.extend_from_slice(&[0.0; 4]);
        }
        if attributes.is_empty() {
            attributes.extend_from_slice(&[0.0; 8]);
        }
        if indices.is_empty() {
            indices.extend_from_slice(&[0; 3]);
        }

        let queries = Rays::of(device) == Rays::Queries;
        let input = if queries { wgpu::BufferUsages::BLAS_INPUT | wgpu::BufferUsages::STORAGE } else { wgpu::BufferUsages::STORAGE };
        let init = |label: &str, contents: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage })
        };
        let sizes: Vec<wgpu::BlasTriangleGeometrySizeDescriptor> = scene
            .meshes
            .iter()
            .map(|mesh| wgpu::BlasTriangleGeometrySizeDescriptor {
                vertex_format: wgpu::VertexFormat::Float32x3,
                vertex_count: mesh.positions.len() as u32,
                index_format: Some(wgpu::IndexFormat::Uint32),
                index_count: Some(mesh.indices.len() as u32),
                flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
            })
            .collect();
        let counts: Vec<(u32, u32)> = scene.meshes.iter().map(|m| (m.positions.len() as u32, m.indices.len() as u32)).collect();
        let (structures, _) = crate::memory::structures(device, &counts, 0);
        let mut unbuilt = Unbuilt::default();
        let trees = (!queries).then(|| {
            let (trees, moved) = Trees::planted(device, scene, standing);
            unbuilt.moved = moved;
            trees
        });
        let blases: Vec<Option<wgpu::Blas>> = scene
            .meshes
            .iter()
            .zip(&sizes)
            .enumerate()
            .map(|(i, (mesh, size))| {
                (queries && !mesh.indices.is_empty()).then(|| {
                    if let Some((_, blas)) = built.get(&Arc::as_ptr(mesh)) {
                        return blas.clone();
                    }
                    unbuilt.structures.push((i, size.clone(), structures[i].beside));
                    device.create_blas(
                        &wgpu::CreateBlasDescriptor {
                            label: None,
                            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
                            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                        },
                        wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors: vec![size.clone()] },
                    )
                })
            })
            .collect();
        let shapes = Shapes {
            positions: init("positions", bytemuck::cast_slice(&positions), input),
            normals: init("normals", bytemuck::cast_slice(&normals), wgpu::BufferUsages::STORAGE),
            indices: init("indices", bytemuck::cast_slice(&indices), input),
            meshes: init("meshes", bytemuck::cast_slice(&mesh_records), wgpu::BufferUsages::STORAGE),
            uvs: init("uvs", bytemuck::cast_slice(&uvs), wgpu::BufferUsages::STORAGE),
            tangents: init("tangents", bytemuck::cast_slice(&tangents), wgpu::BufferUsages::STORAGE),
            attributes: init("attributes", bytemuck::cast_slice(&attributes), wgpu::BufferUsages::STORAGE),
            blases,
            structure_bytes: match &trees {
                Some(trees) => trees.buffer.size(),
                None => structures.iter().map(|s| s.structure).sum(),
            },
            trees,
            mesh_records,
            made_of: scene.meshes.iter().map(Arc::downgrade).collect(),
            measures,
        };
        (shapes, unbuilt)
    }
}

impl Trees {
    /// The trees of `scene`'s meshes in a buffer, those of `before`'s meshes
    /// still in it to be copied out of `before`'s, by the ranges handed back
    /// with it, and the rest made.
    #[allow(clippy::type_complexity)]
    fn planted(device: &wgpu::Device, scene: &SceneSnapshot, before: Option<(Vec<Weak<Mesh>>, Trees)>) -> (Trees, Option<(wgpu::Buffer, Vec<(u64, u64, u64)>)>) {
        use rayon::prelude::*;
        let kept: std::collections::HashMap<*const Mesh, tree::Planted> = before
            .iter()
            .flat_map(|(made_of, trees)| made_of.iter().zip(&trees.planted))
            .filter_map(|(mesh, planted)| Some((mesh.as_ptr(), (*planted)?)))
            .collect();
        let new: Vec<Option<&Mesh>> = scene.meshes.iter().map(|m| (!m.indices.is_empty() && !kept.contains_key(&Arc::as_ptr(m))).then_some(&**m)).collect();
        let made: Vec<Option<tree::MeshTree>> = new.par_iter().map(|mesh| mesh.map(|m| tree::MeshTree::of(&m.positions, &m.indices))).collect();
        let room = tree::room_for(scene.instances.len());
        let mut after = 0;
        let mut moves = Vec::new();
        let planted: Vec<Option<tree::Planted>> = scene
            .meshes
            .iter()
            .zip(&made)
            .map(|(mesh, made)| {
                let there = match (made, kept.get(&Arc::as_ptr(mesh))) {
                    (Some(tree), _) => tree::Planted { first: after, words: tree.words.len(), nodes: tree.nodes, depth: tree.depth, bounds: tree.bounds },
                    (None, Some(old)) => {
                        let from = before.as_ref().map_or(0, |(_, trees)| trees.room) + old.first;
                        moves.push((from as u64 * 16, (room + after) as u64 * 16, old.words as u64 * 16));
                        tree::Planted { first: after, ..*old }
                    }
                    (None, None) => return None,
                };
                after += there.words;
                Some(there)
            })
            .collect();
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("trees"),
            size: (room + after) as u64 * 16,
            usage: TREE_USAGES,
            mapped_at_creation: true,
        });
        {
            let mut view = buffer.slice(..).get_mapped_range_mut().expect("mapped as it was made");
            for (tree, there) in made.iter().zip(&planted) {
                if let (Some(tree), Some(there)) = (tree, there) {
                    let at = (room + there.first) * 16;
                    view.slice(at..at + tree.words.len() * 16).copy_from_slice(bytemuck::cast_slice(&tree.words));
                }
            }
        }
        buffer.unmap();
        let moved = before.filter(|_| !moves.is_empty()).map(|(_, trees)| (trees.buffer, moves));
        (Trees { buffer, room, planted }, moved)
    }

    /// The tree of the instances in front of the meshes', in the room kept
    /// for it, or where there are more than that holds, in a larger buffer.
    fn place(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, standing: &[tree::Standing]) {
        let mut words = tree::over_instances(standing, self.room);
        if words.len() > self.room {
            let room = tree::room_for(standing.len());
            let meshes = self.buffer.size() - self.room as u64 * 16;
            let larger = device.create_buffer(&wgpu::BufferDescriptor { label: Some("trees"), size: room as u64 * 16 + meshes, usage: TREE_USAGES, mapped_at_creation: false });
            if meshes > 0 {
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("trees moved") });
                encoder.copy_buffer_to_buffer(&self.buffer, self.room as u64 * 16, &larger, room as u64 * 16, meshes);
                queue.submit(Some(encoder.finish()));
            }
            (self.buffer, self.room) = (larger, room);
            words = tree::over_instances(standing, room);
        }
        queue.write_buffer(&self.buffer, 0, bytemuck::cast_slice(&words));
    }
}

const TREE_USAGES: wgpu::BufferUsages = wgpu::BufferUsages::STORAGE.union(wgpu::BufferUsages::COPY_SRC).union(wgpu::BufferUsages::COPY_DST);

/// The rays' masks an instance answers.
fn mask_of(instance: &tequila_render_core::scene::Instance) -> u8 {
    let floor = instance.shadow_catcher.as_ref().is_some_and(|c| c.bounce.is_none());
    let shadow = match (instance.casts_shadows, floor) {
        (false, _) => 0,
        (true, false) => MASK_SHADOW,
        (true, true) => MASK_FLOOR,
    };
    MASK_SURFACE | shadow | if floor { MASK_PASSED } else { 0 }
}

impl Placed {
    /// The instances of `scene`'s triangle meshes, and its shadow catchers.
    pub fn of(scene: &SceneSnapshot) -> Placed {
        let traced: Vec<usize> = scene
            .instances
            .iter()
            .enumerate()
            .filter(|(_, i)| !scene.meshes[i.mesh.index()].indices.is_empty())
            .map(|(n, _)| n)
            .collect();
        // Where each glowing part's triangles start among the leaves of the
        // tree of them (`crate::emitters`).
        let emitter_first = scene.emitters().first_leaves();
        let mut catcher_records: Vec<GpuCatcher> = Vec::new();
        let mut instance_records: Vec<GpuInstance> = traced
            .iter()
            .map(|&n| {
                let inst = &scene.instances[n];
                let catcher = match &inst.shadow_catcher {
                    Some(c) => {
                        catcher_records.push(GpuCatcher::from_catcher(c));
                        catcher_records.len() as u32 - 1
                    }
                    None => NO_CATCHER,
                };
                GpuInstance {
                    object_to_world: rows(&inst.transform.matrix),
                    world_to_object: rows(&inst.transform.inverse),
                    mesh: inst.mesh.index() as u32,
                    material: inst.material.index() as u32,
                    instance: n as u32,
                    catcher,
                    light: inst.light.unwrap_or(NO_LIGHT),
                    flags: [
                        (inst.light_proxy, INSTANCE_STAND_IN),
                        (inst.casts_shadows, INSTANCE_CASTS_SHADOWS),
                        (!inst.visible_to_camera, INSTANCE_NO_CAMERA),
                        (!inst.seen_by_diffuse, INSTANCE_NO_DIFFUSE),
                        (!inst.seen_by_glossy, INSTANCE_NO_GLOSSY),
                        (!inst.seen_by_transmission, INSTANCE_NO_TRANSMISSION),
                        (inst.holdout, INSTANCE_HOLDOUT),
                        (inst.shadow_catcher.as_ref().is_some_and(|c| c.bounce.is_none()), INSTANCE_FLOOR_PASSES),
                        (scene.inside_out(tequila_core::ids::InstanceId(n as u32)), INSTANCE_INSIDE_OUT),
                    ]
                    .into_iter()
                    .filter(|(on, _)| *on)
                    .fold(0, |flags, (_, flag)| flags | flag),
                    solid: scene.solid(tequila_core::ids::InstanceId(n as u32)).0,
                    emitter: emitter_first.get(n).copied().unwrap_or(crate::emitters::EMITTER_NONE),
                    object_color: [inst.colour.r, inst.colour.g, inst.colour.b, 0.0],
                    inv_length_scale: inst.transform.inv_length_scale(),
                    scale: 1.0 / inst.transform.inv_length_scale(),
                    object_random: SceneSnapshot::object_random(n),
                    object_number: inst.number,
                }
            })
            .collect();
        if instance_records.is_empty() {
            instance_records.push(GpuInstance { catcher: NO_CATCHER, light: NO_LIGHT, emitter: crate::emitters::EMITTER_NONE, ..GpuInstance::default() });
        }
        Placed { traced, instance_records, catcher_records }
    }
}

impl GpuScene {
    /// Upload `scene`'s triangle meshes and the instances of them.
    pub fn upload(device: &wgpu::Device, queue: &wgpu::Queue, scene: &SceneSnapshot) -> GpuScene {
        let (shapes, unbuilt) = Shapes::upload(device, scene, None);
        GpuScene::place(device, queue, scene, Placed::of(scene), shapes, unbuilt)
    }

    /// What a kernel's rays are traced through: the driver's structure, or
    /// the trees it walks itself.
    pub fn met_by_rays(&self) -> wgpu::BindingResource<'_> {
        match (&self.tlas, &self.shapes.trees) {
            (Some(tlas), _) => wgpu::BindingResource::AccelerationStructure(tlas),
            (None, Some(trees)) => trees.buffer.as_entire_binding(),
            (None, None) => unreachable!("a scene on the card has one or the other"),
        }
    }

    /// The instances `placed` of `scene` put where they are, over its
    /// shapes, whose structures not built yet are built.
    pub fn place(device: &wgpu::Device, queue: &wgpu::Queue, scene: &SceneSnapshot, placed: Placed, mut shapes: Shapes, unbuilt: Unbuilt) -> GpuScene {
        let Placed { traced, instance_records, catcher_records } = placed;
        let mut catcher_buffer_records = catcher_records.clone();
        if catcher_buffer_records.is_empty() {
            catcher_buffer_records.push(GpuCatcher::default());
        }
        let init = |label: &str, contents: &[u8]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage: wgpu::BufferUsages::STORAGE })
        };
        let instances = init("instances", bytemuck::cast_slice(&instance_records));
        let catchers = init("catchers", bytemuck::cast_slice(&catcher_buffer_records));
        if let Some(trees) = &mut shapes.trees {
            if let Some((from, moves)) = &unbuilt.moved {
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("trees kept") });
                for &(at, to, bytes) in moves {
                    encoder.copy_buffer_to_buffer(from, at, &trees.buffer, to, bytes);
                }
                queue.submit(Some(encoder.finish()));
            }
            let standing: Vec<tree::Standing> = traced
                .iter()
                .zip(&instance_records)
                .map(|(&n, record)| tree::Standing {
                    mesh: trees.planted[record.mesh as usize].expect("a traced instance's mesh has triangles"),
                    mask: mask_of(&scene.instances[n]) as u32,
                    object_to_world: record.object_to_world,
                })
                .collect();
            trees.place(device, queue, &standing);
            shapes.structure_bytes = trees.buffer.size();
            return GpuScene { shapes, instances, catchers, tlas: None, instance_records, catcher_records };
        }
        let mut tlas = device.create_tlas(&wgpu::CreateTlasDescriptor {
            label: Some("scene"),
            max_instances: traced.len().max(1) as u32,
            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
        });
        for (slot, record) in instance_records.iter().enumerate().take(traced.len()) {
            let r = record.object_to_world;
            let transform = [
                r[0][0], r[0][1], r[0][2], r[0][3], r[1][0], r[1][1], r[1][2], r[1][3], r[2][0], r[2][1], r[2][2], r[2][3],
            ];
            let blas = shapes.blases[record.mesh as usize].as_ref().expect("a traced instance's mesh has triangles");
            tlas[slot] = Some(wgpu::TlasInstance::new(blas, transform, slot as u32, mask_of(&scene.instances[traced[slot]])));
        }
        // Built in turns where building them all at once would take much of
        // the card beside them: each turn's memory is given back before the
        // next asks for its own. The scene's over them goes with the last.
        let mut turns: Vec<Vec<wgpu::BlasBuildEntry>> = vec![Vec::new()];
        let mut beside = 0;
        for (i, size, takes) in &unbuilt.structures {
            if beside > 0 && beside + takes > crate::memory::BUILT_AT_ONCE.load(std::sync::atomic::Ordering::Acquire) {
                turns.push(Vec::new());
                beside = 0;
            }
            beside += takes;
            turns.last_mut().expect("one at least").push(wgpu::BlasBuildEntry {
                blas: shapes.blases[*i].as_ref().expect("made above"),
                geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
                    size,
                    vertex_buffer: &shapes.positions,
                    first_vertex: shapes.mesh_records[*i].base_vertex,
                    vertex_stride: 12,
                    index_buffer: Some(&shapes.indices),
                    first_index: Some(shapes.mesh_records[*i].first_index),
                    transform_buffer: None,
                    transform_buffer_offset: None,
                }]),
            });
        }
        let last = turns.len() - 1;
        for (turn, entries) in turns.iter().enumerate() {
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("build") });
            encoder.build_acceleration_structures(entries.iter(), (turn == last).then_some(&tlas));
            queue.submit(Some(encoder.finish()));
            if turn != last {
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
            }
        }
        drop(turns);
        GpuScene { shapes, instances, catchers, tlas: Some(tlas), instance_records, catcher_records }
    }
}

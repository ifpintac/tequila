//! Flattening a [`SceneDocument`] into what the renderer traces.
//!
//! `TEQUILA_SPEC.md` §1.1: the viewport **is** the renderer. There is no
//! preview representation that can drift from the output, so there is exactly
//! one path from the document to an image, and this is its first step.
//!
//! The document is a hierarchy the user edits; a
//! [`SceneSnapshot`](tequila_render_core::scene::SceneSnapshot) is a flat
//! list of instances the BVH can build over. Flattening happens here rather
//! than in the renderer because it needs to know about groups, inherited
//! visibility, and material assignment — none of which the renderer should
//! have an opinion about.
//!
//! # Instancing survives the flattening
//!
//! §2.2's rule — "4,000 identical M3 screws must load as one mesh and 4,000
//! transforms" — would be undone by a flattener that copied a mesh per node.
//! Meshes are uploaded once each and referenced by index, so a document with
//! one mesh and 4,000 parts produces one mesh and 4,000 instances.

use crate::document::SceneDocument;
use crate::tree::{MaterialKey, MeshKey, NodeId, NodeKind};
use tequila_core::ids::{InstanceId, MaterialId, MeshId};
use tequila_render_core::environment::Environment;
use tequila_render_core::light::LightSet;
use tequila_render_core::material::Material;
use tequila_render_core::scene::{Instance, Mesh as RenderMesh, Origin, Origins, SceneSnapshot, ShadowCatcher};
use tequila_materials::graph::{CompiledGraph, TextureId};
use tequila_render_core::shade::TextureTable;
use tequila_texture::texture::Texture;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The correspondence between a snapshot and the document it came from.
///
/// Picking in the viewport gives an [`InstanceId`]; the Scene tab needs the
/// [`NodeId`]. Without this the two panels cannot stay synchronized, which
/// §04 §4.1 requires without exception.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SnapshotMapping {
    /// The node each instance came from, by `InstanceId`: none for a
    /// light's stand-in, which a camera-visible area light puts among the
    /// parts with no part of its own.
    nodes: Vec<Option<NodeId>>,
    instances: BTreeMap<NodeId, InstanceId>,
    /// The part each instance of fibres grew on (§4.4's Fuzz): fibres are
    /// their part's, to pick, to name, to put in a render layer and to
    /// light as it is.
    grown: BTreeMap<InstanceId, NodeId>,
    /// The node each light came from, indexed by `LightId`. Lights are not
    /// instances — they have no geometry to pick — so they need their own
    /// correspondence for a panel to say which row is which light.
    lights: Vec<NodeId>,
}

impl SnapshotMapping {
    /// The node an instance came from.
    pub fn node_of(&self, instance: InstanceId) -> Option<NodeId> {
        self.nodes.get(instance.0 as usize).copied().flatten().or_else(|| self.grown.get(&instance).copied())
    }

    /// Whether an instance is fibres grown on a part rather than the part.
    pub fn is_grown(&self, instance: InstanceId) -> bool {
        self.grown.contains_key(&instance)
    }

    /// The instance a node produced, if it produced one — a hidden part or a
    /// group has none.
    pub fn instance_of(&self, node: NodeId) -> Option<InstanceId> {
        self.instances.get(&node).copied()
    }

    /// The node a light came from.
    pub fn light_node(&self, light: tequila_core::ids::LightId) -> Option<NodeId> {
        self.lights.get(light.0 as usize).copied()
    }

    pub fn light_count(&self) -> usize {
        self.lights.len()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Converted meshes, kept across snapshots so that a scene which only moved
/// hands the renderer the *same* mesh allocations it had before.
///
/// That identity is what lets the CPU backend update instance transforms in
/// place instead of rebuilding every per-mesh BVH: it compares `Arc` pointers
/// to decide whether a mesh is unchanged. Without a cache every snapshot
/// allocates fresh meshes, every comparison fails, and a gizmo drag rebuilds
/// the whole acceleration structure once a frame — the slow path, reached
/// silently, with nothing failing.
///
/// The cache is the caller's. A conversion is kept with the stamp of the
/// mesh it was made from ([`crate::geometry::GeometryStore::stamped`]), so
/// one whose mesh has been replaced since is made again and every other
/// holds, whatever changed the document: an edit, an undo or a redo.
#[derive(Debug, Default)]
pub struct MeshCache {
    converted: BTreeMap<MeshKey, Converted>,
    /// Compiled graphs, with the content hash they were compiled from. A
    /// snapshot is rebuilt on every edit, and recompiling every material each
    /// time would put a compile on the interactive path for materials nobody
    /// touched.
    programs: BTreeMap<MaterialKey, (u64, Arc<CompiledGraph>)>,
    /// Decoded textures, so a file used by twelve materials is read once.
    textures: BTreeMap<TextureId, Option<Arc<Texture>>>,
    /// Volume Maps' density grids, read once each, failures remembered as
    /// textures' are.
    volumes: BTreeMap<TextureId, Option<Arc<tequila_texture::volume::VolumeGrid>>>,
    /// Photometric profiles, by path.
    ///
    /// A failure is remembered as a failure, for the same reason a texture's
    /// is: a missing `.ies` file would otherwise be opened once a frame for as
    /// long as the light exists.
    photometry: BTreeMap<String, Option<Arc<tequila_render_core::ies::IesProfile>>>,
    /// The visible stand-in for each area light, and the corners it was built
    /// from. Cached like every other mesh, so a scene whose lights only moved
    /// hands the backend the same allocations and keeps the in-place path.
    proxies: BTreeMap<NodeId, ([f32; 9], Arc<RenderMesh>)>,
    /// Displaced meshes, by the mesh, the height field, the detail and the
    /// part's scale they were built for. Only what the latest snapshot used
    /// is kept, so a displacement being tuned does not leave every earlier
    /// version of a million-triangle mesh behind it.
    displaced: BTreeMap<(MeshKey, u64), Arc<RenderMesh>>,
    /// Meshes with their occlusion measured, by the mesh they came from and
    /// the radius in its own units. The source is held with the result, so
    /// its address — the key — cannot be reused by another mesh while the
    /// entry lives.
    occluded: BTreeMap<(usize, u32), (Arc<RenderMesh>, Arc<RenderMesh>)>,
    /// Meshes with the closeness of other parts measured, by the mesh they
    /// came from, where it stands, the reach, and where everything else
    /// stands (as one number): measured again only when something moved.
    close: BTreeMap<(usize, u64), (Arc<RenderMesh>, Arc<RenderMesh>)>,
    /// Where each part's bubbles went, by the part's mesh, placement and
    /// request, holding the mesh as `occluded` does.
    bubbles: BTreeMap<u64, (Arc<RenderMesh>, Vec<(tequila_core::math::Vec3, f32)>)>,
    /// The one inside-out sphere every bubble is an instance of. Kept, so
    /// the renderer sees the same mesh from one build to the next and a
    /// move stays a transform update.
    bubble_mesh: Option<Arc<RenderMesh>>,
    /// Each part's fibres, by its mesh, scale and Fuzz request, its share
    /// of the scene's budget and what they take from a sheen that varies,
    /// holding the mesh as `occluded` does: fur is expensive to grow, so a
    /// part that only moved keeps its own.
    fuzz: BTreeMap<u64, (Arc<RenderMesh>, Option<Arc<RenderMesh>>)>,
    /// The area of each mesh fibres grow on, in its own units, holding the
    /// mesh: what a part asks of the scene's budget of fibres, found before
    /// any are grown.
    fuzz_areas: BTreeMap<usize, (Arc<RenderMesh>, f64)>,
    /// What was worked out of the parts that stand in a liquid.
    media: crate::media::MediaCache,
    /// What was worked out of the clear parts that touch another.
    touching: crate::touching::TouchingCache,
    /// The ground quad, with what it was asked for as and the extent it was
    /// built to.
    ///
    /// Cached for the same reason every other mesh is: the backend decides
    /// whether it can update transforms in place by comparing `Arc` pointers,
    /// and a ground plane reallocated on every snapshot would fail that
    /// comparison and rebuild every BVH in the scene once a frame — the slow
    /// path, reached silently, with nothing failing.
    ground: Option<Ground>,
}

#[derive(Debug)]
struct Ground {
    /// The size stated, or [`Ground::FITTED`].
    asked: u32,
    extent: f32,
    mesh: Arc<RenderMesh>,
    /// Whether a fitted one is to be measured again: the model may have
    /// changed size.
    measure_again: bool,
}

impl Ground {
    const FITTED: u32 = u32::MAX;
}

/// A mesh as the renderer takes it.
#[derive(Debug)]
struct Converted {
    /// The stamp of the mesh it was made from. `None` for one handed over
    /// with an import ([`MeshCache::adopt`]) before the document had given
    /// the mesh its stamp: it takes the first it is asked for.
    stamp: Option<u64>,
    mesh: Arc<RenderMesh>,
}

impl MeshCache {
    /// The conversion of `source`, stored under `key` with `stamp`: the one
    /// kept, if it was made from that very mesh.
    fn conversion(&mut self, key: MeshKey, source: &crate::geometry::Mesh, stamp: u64) -> Arc<RenderMesh> {
        if let Some(kept) = self.converted.get_mut(&key).filter(|kept| kept.stamp.is_none_or(|s| s == stamp)) {
            kept.stamp = Some(stamp);
            return kept.mesh.clone();
        }
        let mesh = Arc::new(to_render_mesh(source));
        self.converted.insert(key, Converted { stamp: Some(stamp), mesh: mesh.clone() });
        mesh
    }

    /// Convert every mesh `shown` that has no conversion yet, side by side:
    /// a project just opened has none, and one at a time they held the
    /// window. A part or two is left to [`MeshCache::conversion`], where
    /// sharing them out would cost more than it saves.
    fn convert_ahead(&mut self, document: &SceneDocument, shown: impl Iterator<Item = MeshKey>) {
        use rayon::prelude::*;
        const TRIANGLES: usize = 50_000;
        let missing: BTreeMap<MeshKey, (&crate::geometry::Mesh, u64)> = shown
            .filter_map(|key| Some((key, document.geometry.stamped(key)?)))
            .filter(|(key, (_, stamp))| !self.converted.get(key).is_some_and(|kept| kept.stamp.is_none_or(|s| s == *stamp)))
            .collect();
        if missing.len() < 2 || missing.values().map(|(mesh, _)| mesh.triangle_count()).sum::<usize>() < TRIANGLES {
            return;
        }
        let made: Vec<_> = missing
            .into_par_iter()
            .map(|(key, (mesh, stamp))| (key, Converted { stamp: Some(stamp), mesh: Arc::new(to_render_mesh(mesh)) }))
            .collect();
        self.converted.extend(made);
    }

    pub fn new() -> MeshCache {
        MeshCache::default()
    }

    /// `texture` as what `id` decodes to, for a picture made rather than
    /// read from a file: the parity set's (`crate::parity`), generated so
    /// no image file is shipped.
    pub fn insert_texture(&mut self, id: TextureId, texture: Arc<Texture>) {
        self.textures.insert(id, Some(texture));
    }

    /// `profile` as what the photometric file at `path` reads, for a profile
    /// made rather than read from a file: the parity set's
    /// (`crate::parity::parity_profile`), generated so no file is shipped.
    pub fn insert_photometry(&mut self, path: &str, profile: Arc<tequila_render_core::ies::IesProfile>) {
        self.photometry.insert(path.to_string(), Some(profile));
    }

    /// Decode a texture, or hand back what was decoded before.
    ///
    /// A failure is remembered as a failure, so a missing file is attempted
    /// once rather than on every snapshot — which at sixty snapshots a second
    /// would be sixty failed opens a second while the user drags a slider.
    pub(crate) fn texture(
        &mut self,
        id: TextureId,
        source: &crate::textures::TextureSource,
    ) -> Option<Arc<Texture>> {
        if let Some(cached) = self.textures.get(&id) {
            return cached.clone();
        }
        let loaded = load_texture(source).map(Arc::new);
        self.textures.insert(id, loaded.clone());
        loaded
    }

    /// Keep only the decoded textures and Volume Map grids `used` says the
    /// scene still asks for, whether they were read or failed to be.
    pub(crate) fn keep_textures(&mut self, used: impl Fn(TextureId) -> bool) {
        self.textures.retain(|id, _| used(*id));
        self.volumes.retain(|id, _| used(*id));
    }

    /// Forget what `ids` decoded to, so the next snapshot reads their files
    /// again: for a texture whose file was replaced under it, as a
    /// Substance material's are when its maps are rendered again.
    pub fn forget_textures(&mut self, ids: impl IntoIterator<Item = TextureId>) {
        for id in ids {
            self.textures.remove(&id);
        }
    }

    /// A Volume Map's grid, read once.
    pub(crate) fn volume(
        &mut self,
        id: TextureId,
        source: &crate::textures::TextureSource,
    ) -> Option<Arc<tequila_texture::volume::VolumeGrid>> {
        if let Some(cached) = self.volumes.get(&id) {
            return cached.clone();
        }
        let loaded = std::fs::read(&source.path)
            .ok()
            .and_then(|bytes| tequila_texture::volume::read_vdb(&bytes).ok())
            .map(Arc::new);
        self.volumes.insert(id, loaded.clone());
        loaded
    }

    /// A photometric profile, read once.
    fn photometry(
        &mut self,
        path: &str,
    ) -> Option<Arc<tequila_render_core::ies::IesProfile>> {
        if path.is_empty() {
            return None;
        }
        if let Some(cached) = self.photometry.get(path) {
            return cached.clone();
        }
        let loaded = tequila_render_core::ies::IesProfile::load(path)
            .ok()
            .map(Arc::new);
        self.photometry.insert(path.to_string(), loaded.clone());
        loaded
    }

    /// The ground quad.
    ///
    /// `stated` is the size the user asked for, and zero means "fit the
    /// scene", in which case `measure` supplies one. The two are cached
    /// differently on purpose:
    ///
    /// - A stated size is keyed on its bits, so typing a new one resizes the
    ///   floor at once.
    /// - A fitted size is computed once and then held until
    ///   [`MeshCache::refit`] — which [`Command::scene_change`] arranges for
    ///   exactly the edits that can change the scene's extent. Re-measuring
    ///   on every snapshot would make the floor breathe while a part is
    ///   dragged, and would reallocate the mesh each frame, which costs far
    ///   more than the two triangles suggest: the backend compares `Arc`
    ///   pointers to decide whether it can update transforms in place, and
    ///   one mismatch sends the whole scene down the rebuild path.
    ///
    /// For the same reason a floor measured again and found the size it was
    /// is the same mesh: most edits that ask for the measuring, and most
    /// undos, leave the model the size it is.
    fn ground(&mut self, stated: f32, measure: impl FnOnce() -> f32) -> Option<Arc<RenderMesh>> {
        let asked = if stated > 0.0 { stated.to_bits() } else { Ground::FITTED };
        if let Some(kept) = self.ground.as_ref().filter(|kept| kept.asked == asked && !kept.measure_again) {
            return Some(kept.mesh.clone());
        }
        let extent = if stated > 0.0 { stated * 0.5 } else { measure() };
        if !(extent > 0.0) {
            return None;
        }
        let mesh = match &self.ground {
            Some(kept) if kept.extent.to_bits() == extent.to_bits() => kept.mesh.clone(),
            _ => Arc::new(ground_mesh(extent)),
        };
        self.ground = Some(Ground { asked, extent, mesh: mesh.clone(), measure_again: false });
        Some(mesh)
    }

    /// A quad standing where an area light is.
    fn light_proxy(
        &mut self,
        node: NodeId,
        light: &tequila_render_core::light::AreaLight,
    ) -> Option<Arc<RenderMesh>> {
        let key = [
            light.position.x,
            light.position.y,
            light.position.z,
            light.half_u.x,
            light.half_u.y,
            light.half_u.z,
            light.half_v.x,
            light.half_v.y,
            light.half_v.z,
        ];
        if let Some((cached, mesh)) = self.proxies.get(&node) {
            if *cached == key {
                return Some(mesh.clone());
            }
        }
        let normal = light.normal();
        let corner = |u: f32, v: f32| light.position + light.half_u * u + light.half_v * v;
        let mut mesh = RenderMesh::new(
            vec![
                corner(-1.0, -1.0),
                corner(1.0, -1.0),
                corner(1.0, 1.0),
                corner(-1.0, 1.0),
            ],
            vec![0, 1, 2, 0, 2, 3],
        );
        mesh.normals = vec![normal; 4];
        let mesh = Arc::new(mesh);
        self.proxies.insert(node, (key, mesh.clone()));
        Some(mesh)
    }

    /// A ball standing where a round bulb is, its facets just outside the
    /// bulb's sphere: a ray that meets the sphere meets them first, and the
    /// renderer asks the sphere itself what of it shows.
    fn bulb_proxy(&mut self, node: NodeId, light: &tequila_render_core::light::PointLight) -> Arc<RenderMesh> {
        let p = light.position;
        let key = [p.x, p.y, p.z, light.radius, 0.0, 0.0, 0.0, 0.0, 0.0];
        if let Some((cached, mesh)) = self.proxies.get(&node) {
            if *cached == key {
                return mesh.clone();
            }
        }
        const SIDES: u32 = 48;
        const RINGS: u32 = 24;
        // Out far enough that the middle of a facet, the nearest it comes to
        // the middle of the ball, is still outside the sphere.
        let half = |n: f32| (std::f32::consts::PI / n).cos();
        let radius = light.radius / (half(SIDES as f32) * half(2.0 * RINGS as f32)) * (1.0 + 1e-4);
        let mut out = Vec::new();
        for ring in 0..=RINGS {
            let (sin, cos) = (std::f32::consts::PI * ring as f32 / RINGS as f32).sin_cos();
            for side in 0..SIDES {
                let (s, c) = (std::f32::consts::TAU * side as f32 / SIDES as f32).sin_cos();
                out.push(tequila_core::math::vec3(sin * c, cos, sin * s));
            }
        }
        let mut indices = Vec::new();
        for ring in 0..RINGS {
            for side in 0..SIDES {
                let next = (side + 1) % SIDES;
                let (a, b) = (ring * SIDES + side, ring * SIDES + next);
                let (c, d) = (a + SIDES, b + SIDES);
                if ring > 0 {
                    indices.extend([a, b, c]);
                }
                if ring + 1 < RINGS {
                    indices.extend([b, d, c]);
                }
            }
        }
        let mut mesh = RenderMesh::new(out.iter().map(|n| p + *n * radius).collect(), indices);
        mesh.normals = out;
        let mesh = Arc::new(mesh);
        self.proxies.insert(node, (key, mesh.clone()));
        mesh
    }

    /// Forget everything: for another document.
    pub fn clear(&mut self) {
        self.converted.clear();
        self.proxies.clear();
        self.ground = None;
        self.refit();
    }

    /// Take a mesh converted elsewhere - on an import's own thread - as the
    /// conversion of `key`, so the snapshot does not convert it again on the
    /// window's thread.
    pub fn adopt(&mut self, key: MeshKey, converted: Arc<RenderMesh>) {
        self.converted.insert(key, Converted { stamp: None, mesh: converted });
    }

    /// Let go of conversions handed over for meshes that never came: their
    /// import failed. Kept, they would be taken for the next meshes given
    /// the same keys.
    pub fn forget_unclaimed(&mut self) {
        self.converted.retain(|_, kept| kept.stamp.is_some());
    }

    /// Work out again what follows from the scene as a whole - the ground
    /// fitted to the model, the lights' profiles - and keep the converted
    /// meshes. For an edit that changes what is in the scene or around it: a
    /// light, the ground, a cutaway, a group, a delete, an undo. What comes
    /// out as it was is the same mesh still, so the renderer sees nothing
    /// new where nothing is; a light's stand-in is kept by the shape it has.
    pub fn refit(&mut self) {
        if let Some(ground) = &mut self.ground {
            ground.measure_again = true;
        }
        self.photometry.clear();
    }

    pub fn len(&self) -> usize {
        self.converted.len()
    }

    pub fn is_empty(&self) -> bool {
        self.converted.is_empty()
    }
}

/// Build a snapshot, and the mapping back to the document.
///
/// Hidden parts are omitted rather than marked invisible: a hidden part should
/// cost nothing, and an instance excluded from the BVH costs nothing at all.
/// (`visible_to_camera` exists for the different case of §02's shadow-catcher
/// materials, which are invisible but still light the scene.)
pub fn snapshot(
    document: &SceneDocument,
    environment: Arc<Environment>,
    cache: &mut MeshCache,
) -> (SceneSnapshot, SnapshotMapping) {
    snapshot_with(document, environment, cache, &ViewOverrides::default())
}

/// How the view differs from the document, without the document changing:
/// nothing here is saved or undone.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewOverrides {
    /// The graph editor's solo (`docs/04` §7): one node of one material
    /// shown on every part wearing it, unlit, in place of the material.
    /// A graph node's output shown in place of its material: the
    /// material, the node, and which of its outputs.
    pub solo: Option<(MaterialKey, tequila_materials::graph::NodeId, u8)>,
}

/// [`snapshot`], with the view's overrides applied.
pub fn snapshot_with(
    document: &SceneDocument,
    environment: Arc<Environment>,
    cache: &mut MeshCache,
    view: &ViewOverrides,
) -> (SceneSnapshot, SnapshotMapping) {
    let mut meshes: Vec<Arc<RenderMesh>> = Vec::new();
    let mut mesh_ids: BTreeMap<MeshKey, MeshId> = BTreeMap::new();
    let mut materials: Vec<Material> = Vec::new();
    let mut programs: Vec<Option<Arc<CompiledGraph>>> = Vec::new();
    let mut material_ids: BTreeMap<MaterialKey, MaterialId> = BTreeMap::new();
    let mut liquids: Vec<MaterialId> = Vec::new();
    let mut instances = Vec::new();
    // The document mesh behind each instance, for the displacement pass;
    // `None` for a light's stand-in.
    let mut instance_meshes: Vec<Option<MeshKey>> = Vec::new();
    let mut mapping = SnapshotMapping::default();

    // A part with no material assigned still has to render as something. Slot
    // 0 is a neutral grey — the "unassigned" look every DCC uses, and one a
    // user will recognize as "I have not set this yet" rather than mistake for
    // a material choice.
    materials.push(Material::plastic(
        tequila_core::spectrum::Spectrum::splat(0.5),
        0.3,
    ));
    programs.push(None);

    let mut lights = Vec::new();
    let mut light_nodes = Vec::new();
    let mut cutters = Vec::new();
    let placed = document.placements();
    cache.convert_ahead(document, document.tree.iter().filter(|node| placed.shown(node.id)).filter_map(|node| node.mesh()));

    for node in document.tree.iter() {
        if let NodeKind::Light { settings } = &node.kind {
            // Hiding a light turns it off. That is the one interpretation a
            // user can act on: an eye icon that dimmed the Scene tab row but
            // left the scene lit would read as a bug every time.
            if !placed.shown(node.id) {
                continue;
            }
            let world = placed.world(node.id);
            let profile = settings
                .photometry
                .as_ref()
                .and_then(|photometry| cache.photometry(&photometry.path));
            if let Some(light) = settings.to_render_light_with(&world, profile) {
                // A light the camera can see needs something to see: a panel,
                // or a bulb with a radius. A point has no extent to draw, and
                // a spot's cone is a helper rather than a surface.
                if settings.visibility.camera {
                    use tequila_render_core::light::LightKind;
                    let shown = match &light.kind {
                        LightKind::Area(area) => cache.light_proxy(node.id, area).map(|mesh| (mesh, area.radiance)),
                        LightKind::Point(bulb) if bulb.radius > 0.0 => Some((cache.bulb_proxy(node.id, bulb), bulb.radiance())),
                        _ => None,
                    };
                    {
                        if let Some((mesh, radiance)) = shown {
                            let mesh_id = MeshId(meshes.len() as u32);
                            meshes.push(mesh);
                            let material_id = MaterialId(materials.len() as u32);
                            // Its colour at a luminance of one, times its
                            // luminance: the lamp's radiance. The radiance
                            // itself as the colour glowed at its square.
                            let luminance = radiance.luminance().max(0.0);
                            let colour = if luminance > 0.0 { radiance * (1.0 / luminance) } else { radiance };
                            materials.push(Material::emissive(colour, luminance));
                            programs.push(None);
                            instances.push(
                                Instance::new(
                                    InstanceId(instances.len() as u32),
                                    mesh_id,
                                    material_id,
                                )
                                .as_light_proxy()
                                .with_light_layer(settings.layer)
                                .standing_in_for(lights.len()),
                            );
                            instance_meshes.push(None);
                            // No part: what is picked or put in a layer
                            // after it is still the part it came from.
                            mapping.nodes.push(None);
                        }
                    }
                }
                light_nodes.push(node.id);
                lights.push(light);
            }
            continue;
        }
        if let NodeKind::Cutaway { settings } = &node.kind {
            // Hidden or switched off, a cutter cuts nothing.
            if settings.enabled && placed.shown(node.id) {
                let mut cutter = tequila_render_core::cutaway::Cutter::new(
                    settings.render_shape(),
                    placed.world(node.id),
                );
                if let crate::cutaway::CapStyle::Color(color) = settings.cap {
                    cutter.cap = Some(MaterialId(materials.len() as u32));
                    // Matte, so the section reads as a flat colour from any
                    // angle rather than picking up the studio.
                    materials.push(Material::plastic(color, 0.6));
                    programs.push(None);
                }
                cutters.push(cutter);
            }
            continue;
        }
        let NodeKind::Part { mesh } = node.kind else {
            continue;
        };
        if !placed.shown(node.id) {
            continue;
        }
        let Some((source, stamp)) = document.geometry.stamped(mesh) else {
            // A dangling mesh reference is a broken document, which `validate`
            // catches on load. Skipping keeps a live editing session from
            // panicking on the frame between two commands.
            continue;
        };

        // A part wearing the Cutaway material is not a surface but a cutter
        // of its own shape (`docs/02` §3): it leaves the scene as geometry
        // and joins it as a volume.
        let cuts = node
            .material
            .and_then(|key| document.materials.get(key))
            .is_some_and(|definition| {
                definition.material_type == tequila_materials::material_type::MaterialType::Cutaway
            });
        if cuts {
            let world = placed.world(node.id);
            let triangles: Vec<[tequila_core::math::Vec3; 3]> = source
                .indices
                .chunks_exact(3)
                .filter(|t| t.iter().all(|&i| (i as usize) < source.positions.len()))
                .map(|t| {
                    let at = |k: usize| world.point(source.positions[t[k] as usize]);
                    [at(0), at(1), at(2)]
                })
                .collect();
            let cutter = tequila_render_core::cutaway::CutMesh::new(triangles);
            if !cutter.is_empty() {
                cutters.push(tequila_render_core::cutaway::Cutter::new(
                    tequila_render_core::cutaway::CutterShape::Mesh(Arc::new(cutter)),
                    tequila_core::math::Transform::IDENTITY,
                ));
            }
            continue;
        }

        let mesh_id = *mesh_ids.entry(mesh).or_insert_with(|| {
            let id = MeshId(meshes.len() as u32);
            meshes.push(cache.conversion(mesh, source, stamp));
            id
        });
        let material_id = match node.material {
            Some(key) => *material_ids.entry(key).or_insert_with(|| {
                let id = MaterialId(materials.len() as u32);
                let definition = document.materials.get(key);
                // Soloed: the material as the node alone, shown unlit.
                let soloed = view
                    .solo
                    .filter(|(material, _, _)| *material == key)
                    .and_then(|(_, node, output)| {
                        let original = definition?;
                        let graph = original.graph.soloed_at(node, output)?;
                        Some(crate::material::MaterialDefinition::from_graph(
                            &original.name,
                            original.material_type,
                            graph,
                        ))
                    });
                let definition = soloed.as_ref().or(definition);
                if definition.is_some_and(|d| d.material_type == tequila_materials::material_type::MaterialType::Liquid) {
                    liquids.push(id);
                }
                materials.push(
                    definition
                        .map(|d| d.material().clone())
                        .unwrap_or_default(),
                );
                // Compile only where there is a graph to compile. A material
                // that is just a parameter block gets `None`, and the
                // integrator's fast path then skips the machinery entirely.
                programs.push(definition.and_then(|d| compile_for(cache, key, d)));
                id
            }),
            None => MaterialId(0),
        };

        let instance_id = InstanceId(instances.len() as u32);
        let mut instance = Instance::new(instance_id, mesh_id, material_id).with_transform(placed.world(node.id));
        let rays = document.tree.rays_of(node.id);
        instance.visible_to_camera = rays.camera;
        instance.casts_shadows = rays.shadow;
        instance.seen_by_diffuse = rays.diffuse;
        instance.seen_by_glossy = rays.glossy;
        instance.seen_by_transmission = rays.transmission;
        instance.holdout = rays.holdout;
        instance.colour = node.values.colour;
        instance.number = node.values.number;
        if rays.catcher {
            // As the floor catches them, in the floor's shadow colour: one
            // picture, one colour of shadow.
            instance = instance.with_shadow_catcher(tequila_render_core::scene::ShadowCatcher {
                shadow_color: document.environment.ground.shadow_color,
                part: true,
                ..Default::default()
            });
        }
        instances.push(instance);
        instance_meshes.push(Some(mesh));
        mapping.nodes.push(Some(node.id));
        mapping.instances.insert(node.id, instance_id);
    }

    // Load whatever the compiled programs ask for. Failures are silent here
    // by design: the program carries a fallback for every texture, so a file
    // that is missing or unreadable leaves the material looking as it did
    // rather than turning the part black, and the browser is where a person is
    // told about it.
    let mut textures = TextureTable::new();
    for program in programs.iter().flatten() {
        for id in &program.requirements.textures {
            if textures.get(*id).is_some() {
                continue;
            }
            let Some(source) = document.textures.get(*id) else {
                continue;
            };
            if let Some(loaded) = cache.texture(*id, source) {
                textures.insert(*id, loaded);
            }
        }
    }

    // Volume Maps' grids, into the same table: the renderer fits them to
    // parts, and the Material tab's sphere to itself.
    for program in programs.iter().flatten() {
        for id in &program.requirements.volumes {
            if textures.volume(*id).is_some() {
                continue;
            }
            let Some(source) = document.textures.get(*id) else {
                continue;
            };
            if let Some(grid) = cache.volume(*id, source) {
                textures.insert_volume(*id, grid);
            }
        }
    }

    // Decoded pictures no material asks for any more - a deleted model's, a
    // map taken off - are let go, as meshes are below. Each is kept as
    // floats with its mipmaps, a quarter of a gigabyte for a 4K map, and
    // they were all kept for as long as Tequila ran: a model of 446 parts
    // wearing sixteen 4K maps, deleted, left 5.9 GB behind. Undoing the
    // delete reads them again.
    // A hidden part keeps its own, as it keeps its mesh: showing it again
    // read them from their files, and sent them to the graphics card again.
    let hidden: Vec<&crate::tree::SceneNode> = document.tree.iter().filter(|node| node.mesh().is_some() && !placed.shown(node.id)).collect();
    let kept: Vec<Arc<CompiledGraph>> =
        hidden.iter().filter_map(|node| node.material).collect::<std::collections::BTreeSet<_>>().iter().filter_map(|key| cache.programs.get(key).map(|(_, program)| program.clone())).collect();
    let asked: std::collections::BTreeSet<TextureId> =
        programs.iter().flatten().chain(&kept).flat_map(|p| p.requirements.textures.iter().chain(&p.requirements.volumes).copied()).collect();
    cache.keep_textures(|id| asked.contains(&id));

    let parts = instances.len();
    displace_instances(&mut meshes, &mut instances, &instance_meshes, &programs, &textures, cache);
    let copied = crate::media::displace_liquids(&meshes, &mut instances, &liquids, &mut materials, &mut programs, &mut cache.media);
    occlude_instances(&mut meshes, &mut instances, &programs, cache);
    measure_closeness(&mut meshes, &mut instances, &programs, cache);
    let densities = density_fields(&meshes, &instances, &programs, &textures);
    add_bubbles(&mut meshes, &mut instances, &programs, cache);
    add_fuzz(&mut meshes, &mut instances, &materials, &programs, &textures, &mut mapping, cache);
    crate::touching::part_touching(&mut meshes, &mut instances[..parts], &liquids, &materials, &mut cache.touching);

    // The ground goes in last, so its instance id is past every node's and
    // the mapping from instance to node stays a plain index. It has no node —
    // it is a property of the environment, not a thing in the scene tree —
    // and picking it must therefore select nothing rather than the last part.
    if let Some(mut catcher) = ground_catcher(&document.environment.ground) {
        let ground = &document.environment.ground;
        catcher.reflection_fade = if ground.reflection_fade_distance > 0.0 {
            Some(ground.reflection_fade_distance)
        } else {
            reflection_fade(ground.reflection_length, || visible_bounds(document).max.y)
        };
        if let Some(ground) = cache.ground(document.environment.ground.size, || {
            fitted_ground_extent(document)
        }) {
            let mesh_id = MeshId(meshes.len() as u32);
            meshes.push(ground);
            // What it is to the product where the lighting has the ground
            // light it: a white sweep, as it is in Cycles. It was the grey
            // plastic of a part with no material, half as bright and shiny.
            let sweep = MaterialId(materials.len() as u32);
            let mut white = Material::plastic(tequila_core::spectrum::Spectrum::splat(0.8), 1.0);
            white.specular_weight = 0.0;
            materials.push(white);
            programs.push(None);
            instances.push(
                Instance::new(InstanceId(instances.len() as u32), mesh_id, sweep)
                    .with_shadow_catcher(catcher),
            );
        }
    }

    // Conversions of meshes no part uses any more - a deleted model's - are
    // let go. Hidden parts keep theirs, so showing them again is free.
    if cache.converted.len() > mesh_ids.len() {
        let used: std::collections::BTreeSet<MeshKey> = document.tree.iter().filter_map(|node| node.mesh()).collect();
        cache.converted.retain(|key, _| used.contains(key));
    }
    // And the stand-ins of lights that are gone.
    cache.proxies.retain(|node, _| document.tree.contains(*node));

    // Light and shadow linking: each linked light's parts, as the instances
    // under them.
    for (light, node) in lights.iter_mut().zip(&light_nodes) {
        let Some(settings) = document.tree.get(*node).and_then(|n| n.light()) else { continue };
        if let Some(linking) = &settings.links {
            light.links = linked_instances(document, &mapping, linking);
        }
        if let Some(linking) = &settings.shadow_links {
            light.shadow_links = linked_instances(document, &mapping, linking);
        }
    }

    mapping.lights = light_nodes;
    let origins = {
        let mut keys = vec![None; materials.len()];
        for (key, id) in &material_ids {
            keys[id.index()] = Some(key.0);
        }
        // A copy for the parts that stand in a liquid is its material's, and
        // stays so from one snapshot to the next.
        for copied in &copied {
            keys[copied.copy.index()] = keys[copied.of.index()].map(|key| key | 1 << 63);
        }
        let mut hidden: Vec<u64> = hidden.iter().map(|node| node.id.0).collect();
        hidden.sort_unstable();
        Origins {
            instances: (0..instances.len() as u32)
                .map(|i| mapping.node_of(InstanceId(i)).map(|node| Origin { part: node.0, fibres: mapping.is_grown(InstanceId(i)) }))
                .collect(),
            materials: keys,
            hidden,
        }
    };
    let scene = SceneSnapshot::new(meshes, instances, materials, environment)
        .with_origins(origins)
        .with_programs(programs, Arc::new(textures))
        .with_densities(densities)
        .with_lights(Arc::new(LightSet::new(lights)))
        .with_cutters(cutters);
    (scene, mapping)
}

/// The instances a light's linking names: its parts and the parts under its
/// groups, and the product's with `product`.
fn linked_instances(
    document: &SceneDocument,
    mapping: &SnapshotMapping,
    linking: &crate::lighting::LightLinking,
) -> tequila_render_core::light::LightLinks {
    let mut roots = linking.nodes.clone();
    if linking.product {
        roots.extend(crate::studio::product_roots(document));
    }
    let nodes: std::collections::BTreeSet<NodeId> =
        roots.iter().flat_map(|&root| document.tree.descendants_and_self(root)).collect();
    let mut these: Vec<u32> = nodes.iter().filter_map(|id| mapping.instance_of(*id)).map(|instance| instance.0).collect();
    // A linked part's fibres are lit as the part is.
    these.extend(mapping.grown.iter().filter(|(_, node)| nodes.contains(node)).map(|(instance, _)| instance.0));
    these.sort_unstable();
    these.dedup();
    let these: Arc<[u32]> = these.into();
    if linking.exclude {
        tequila_render_core::light::LightLinks::AllBut(these)
    } else {
        tequila_render_core::light::LightLinks::Only(these)
    }
}

/// §6's Volume Map: for each part whose medium's Density is a Volume Map,
/// the grid fitted to the part's bounding box. After displacement, so the
/// box is the surface that bounds the medium; before bubbles, whose
/// instances are not parts.
fn density_fields(
    meshes: &[Arc<RenderMesh>],
    instances: &[Instance],
    programs: &[Option<Arc<CompiledGraph>>],
    textures: &TextureTable,
) -> Vec<Option<Arc<tequila_render_core::density::DensityField>>> {
    if !programs.iter().flatten().any(|p| !p.requirements.volumes.is_empty()) {
        return Vec::new();
    }
    instances
        .iter()
        .map(|instance| {
            let program = programs.get(instance.material.index())?.as_ref()?;
            let volume = tequila_render_core::density::volume_of(program)?;
            let grid = textures.volume(volume)?.clone();
            let mesh = meshes.get(instance.mesh.index())?;
            let mut low = tequila_core::math::Vec3::splat(f32::INFINITY);
            let mut high = tequila_core::math::Vec3::splat(f32::NEG_INFINITY);
            for p in &mesh.positions {
                low = low.min(*p);
                high = high.max(*p);
            }
            tequila_render_core::density::DensityField::fitted(grid, (low, high), instance.transform).map(Arc::new)
        })
        .collect()
}

/// The snapshot a render layer is rendered from: its own parts seen by the
/// camera, and everything else — the ground and the lights' stand-ins
/// included — hidden from the camera but still in the scene.
pub fn for_layer(
    scene: &SceneSnapshot,
    mapping: &SnapshotMapping,
    tree: &crate::tree::SceneTree,
    layer: &crate::render::RenderLayer,
) -> SceneSnapshot {
    let mut out = scene.clone();
    for (index, instance) in out.instances.iter_mut().enumerate() {
        let member = mapping.node_of(InstanceId(index as u32)).is_some_and(|node| {
            let mut chain = vec![node];
            chain.extend(tree.ancestors(node));
            layer.nodes.iter().any(|n| chain.contains(n))
        });
        if !member {
            instance.visible_to_camera = false;
        }
    }
    out
}

/// §6.2's Occlusion: give each part whose material has an Occlusion node a
/// copy of its mesh with the occlusion measured at the node's radius — in the
/// part's own units, so a part scaled up is measured over the same stretch
/// of scene. After displacement, so a displaced surface is occluded by its
/// own relief.
fn occlude_instances(
    meshes: &mut Vec<Arc<RenderMesh>>,
    instances: &mut [Instance],
    programs: &[Option<Arc<CompiledGraph>>],
    cache: &mut MeshCache,
) {
    let mut kept: BTreeMap<(usize, u32), (Arc<RenderMesh>, Arc<RenderMesh>)> = BTreeMap::new();
    let mut used: BTreeMap<(usize, u32), MeshId> = BTreeMap::new();
    for instance in instances.iter_mut() {
        let Some(program) = programs.get(instance.material.index()).and_then(|p| p.as_ref()) else {
            continue;
        };
        let Some(radius) = program.requirements.occlusion_radius() else {
            continue;
        };
        let local = radius * instance.transform.inv_length_scale();
        let base = meshes[instance.mesh.index()].clone();
        // To three significant figures, as displacement keys its scale.
        let key = (Arc::as_ptr(&base) as usize, format!("{local:.3e}").parse::<f32>().unwrap_or(local).to_bits());
        if let Some(id) = used.get(&key) {
            instance.mesh = *id;
            continue;
        }
        let measured = match cache.occluded.get(&key) {
            Some((source, mesh)) if Arc::ptr_eq(source, &base) => mesh.clone(),
            _ => {
                let mut copy = (*base).clone();
                copy.occlusion = crate::occlusion::vertex_occlusion(&base, local);
                Arc::new(copy)
            }
        };
        let id = MeshId(meshes.len() as u32);
        meshes.push(measured.clone());
        kept.insert(key, (base, measured));
        used.insert(key, id);
        instance.mesh = id;
    }
    cache.occluded = kept;
}

/// The Distance node: give each part whose material has one a copy of its
/// mesh with the closeness of the other parts measured at the node's reach
/// (`crate::proximity`), where they all stand now. After displacement and
/// occlusion, whose meshes these are copies of.
fn measure_closeness(meshes: &mut Vec<Arc<RenderMesh>>, instances: &mut [Instance], programs: &[Option<Arc<CompiledGraph>>], cache: &mut MeshCache) {
    use std::hash::{Hash, Hasher};
    let reach = |instance: &Instance| programs.get(instance.material.index()).and_then(|p| p.as_ref()).and_then(|p| p.requirements.distance_radius());
    if !instances.iter().any(|i| reach(i).is_some()) {
        cache.close.clear();
        return;
    }
    // Where each part stands, as a number that changes when it moves or
    // is another shape: as they are before any is given its measured copy.
    let stands: Vec<u64> = instances
        .iter()
        .map(|instance| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (Arc::as_ptr(&meshes[instance.mesh.index()]) as usize).hash(&mut hasher);
            for corner in [tequila_core::math::Vec3::ZERO, tequila_core::math::Vec3::X, tequila_core::math::Vec3::Y, tequila_core::math::Vec3::Z] {
                let p = instance.transform.point(corner);
                (p.x.to_bits(), p.y.to_bits(), p.z.to_bits()).hash(&mut hasher);
            }
            hasher.finish()
        })
        .collect();
    // Parts that are there to be near: seen, and not a light's stand-in.
    let solid: Vec<usize> = (0..instances.len()).filter(|&i| !instances[i].light_proxy).collect();
    let mut neighbours: BTreeMap<usize, crate::proximity::Neighbour> = BTreeMap::new();
    let mut kept = BTreeMap::new();
    for index in 0..instances.len() {
        let Some(radius) = reach(&instances[index]) else { continue };
        let base = meshes[instances[index].mesh.index()].clone();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        radius.to_bits().hash(&mut hasher);
        stands[index].hash(&mut hasher);
        for &other in solid.iter().filter(|&&other| other != index) {
            stands[other].hash(&mut hasher);
        }
        let key = (Arc::as_ptr(&base) as usize, hasher.finish());
        let measured = match cache.close.get(&key) {
            Some((source, mesh)) if Arc::ptr_eq(source, &base) => mesh.clone(),
            _ => {
                for &other in solid.iter().filter(|&&other| other != index) {
                    neighbours.entry(other).or_insert_with(|| crate::proximity::Neighbour::new(&meshes[instances[other].mesh.index()], &instances[other].transform));
                }
                let others: Vec<&crate::proximity::Neighbour> = solid.iter().filter(|&&other| other != index).filter_map(|other| neighbours.get(other)).collect();
                let mut copy = (*base).clone();
                copy.closeness = crate::proximity::vertex_closeness(&base, &instances[index].transform, &others, radius);
                Arc::new(copy)
            }
        };
        let id = MeshId(meshes.len() as u32);
        meshes.push(measured.clone());
        kept.insert(key, (base, measured));
        instances[index].mesh = id;
    }
    cache.close = kept;
}

/// §4.4's Bubbles: for each part whose material has a Bubbles node, an
/// inside-out sphere instance per bubble, in the part's own material (see
/// [`crate::bubbles`]). Appended after the parts, so they belong to no node:
/// picking one picks nothing, as picking the ground does.
fn add_bubbles(
    meshes: &mut Vec<Arc<RenderMesh>>,
    instances: &mut Vec<Instance>,
    programs: &[Option<Arc<CompiledGraph>>],
    cache: &mut MeshCache,
) {
    use std::hash::{Hash, Hasher};
    let mut kept = BTreeMap::new();
    let mut sphere_id: Option<MeshId> = None;
    let parts = instances.len();
    for index in 0..parts {
        let (mesh_id, material, transform) = {
            let instance = &instances[index];
            (instance.mesh, instance.material, instance.transform)
        };
        let Some(request) = programs
            .get(material.index())
            .and_then(|p| p.as_ref())
            .and_then(|p| p.requirements.bubbles)
        else {
            continue;
        };
        let mesh = meshes[mesh_id.index()].clone();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (Arc::as_ptr(&mesh) as usize).hash(&mut hasher);
        for row in transform.matrix.m {
            for v in row {
                v.to_bits().hash(&mut hasher);
            }
        }
        request.hash(&mut hasher);
        let key = hasher.finish();
        let placed = match cache.bubbles.get(&key) {
            Some((source, placed)) if Arc::ptr_eq(source, &mesh) => placed.clone(),
            _ => {
                let triangles: Vec<[tequila_core::math::Vec3; 3]> = mesh
                    .indices
                    .chunks_exact(3)
                    .filter(|t| t.iter().all(|&i| (i as usize) < mesh.positions.len()))
                    .map(|t| {
                        let at = |k: usize| transform.point(mesh.positions[t[k] as usize]);
                        [at(0), at(1), at(2)]
                    })
                    .collect();
                let bounds = mesh.bounds().transformed(&transform);
                crate::bubbles::place(triangles, bounds, &request)
            }
        };
        if placed.is_empty() {
            kept.insert(key, (mesh, placed));
            continue;
        }
        let sphere = *sphere_id.get_or_insert_with(|| {
            let shared = cache
                .bubble_mesh
                .get_or_insert_with(|| Arc::new(crate::bubbles::bubble_mesh()))
                .clone();
            meshes.push(shared);
            MeshId(meshes.len() as u32 - 1)
        });
        for (centre, radius) in &placed {
            let place = tequila_core::math::Mat4::translation(*centre)
                * tequila_core::math::Mat4::scale(tequila_core::math::Vec3::splat(*radius));
            let Some(place) = tequila_core::math::Transform::from_matrix(place) else { continue };
            instances.push(
                Instance::new(InstanceId(instances.len() as u32), sphere, material).with_transform(place),
            );
        }
        kept.insert(key, (mesh, placed));
    }
    cache.bubbles = kept;
}

/// §4.4's Fuzz: for each part whose material asks for fibres - by its own
/// fibre settings, or a Fuzz node in its graph - its fibres as one more
/// instance, in the part's place and its material (see [`crate::fuzz`]).
/// Appended after the parts, as bubbles are, and mapped to the part's node,
/// so picking a fibre picks the part and a render layer that shows the part
/// shows its fur. They are seen, cast shadows and are held out as the part
/// is.
///
/// Every part's fibres are counted first, so the scene's budget is shared
/// out by what each asks; and where a part's material has a sheen that
/// varies, its fibres take their colour and roughness from the surface
/// where they are rooted, its textures read from `textures`.
fn add_fuzz(
    meshes: &mut Vec<Arc<RenderMesh>>,
    instances: &mut Vec<Instance>,
    materials: &[Material],
    programs: &[Option<Arc<CompiledGraph>>],
    textures: &TextureTable,
    mapping: &mut SnapshotMapping,
    cache: &mut MeshCache,
) {
    use std::hash::{Hash, Hasher};
    // What each part asks: its request, its mesh and scale, and how many
    // fibres that is over its area.
    let mut asking = Vec::new();
    let mut areas = BTreeMap::new();
    for index in 0..instances.len() {
        let part = &instances[index];
        if part.shadow_catcher.is_some() || part.light_proxy {
            continue;
        }
        let program = programs.get(part.material.index()).and_then(|p| p.as_ref());
        // A graph's node first, as it was before the material had settings
        // of its own; then the settings, as the graph leaves them.
        let request = program.and_then(|p| p.requirements.fuzz).or_else(|| {
            let parameters = program.map(|p| &p.constants).or_else(|| materials.get(part.material.index()))?;
            tequila_materials::graph::FuzzRequest::of_material(parameters)
        });
        let Some(request) = request else {
            continue;
        };
        let mesh = meshes[part.mesh.index()].clone();
        let scale = 1.0 / part.transform.inv_length_scale();
        let address = Arc::as_ptr(&mesh) as usize;
        let area = match cache.fuzz_areas.get(&address) {
            Some((source, area)) if Arc::ptr_eq(source, &mesh) => *area,
            _ => crate::fuzz::area(&mesh),
        };
        areas.insert(address, (mesh.clone(), area));
        let wanted = crate::fuzz::wanted(crate::fuzz::scene_area(area, scale), &request);
        asking.push((index, request, mesh, scale, wanted));
    }
    cache.fuzz_areas = areas;
    let shares = crate::fuzz::shares(&asking.iter().map(|(.., wanted)| *wanted).collect::<Vec<_>>());

    let mut kept = BTreeMap::new();
    for ((index, request, mesh, scale, _), count) in asking.into_iter().zip(shares) {
        let part = instances[index].clone();
        let program = programs.get(part.material.index()).and_then(|p| p.as_ref());
        let paint = program.and_then(|p| crate::fuzz::Paint::of(p, textures, part.transform, index));
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (Arc::as_ptr(&mesh) as usize).hash(&mut hasher);
        scale.to_bits().hash(&mut hasher);
        request.hash(&mut hasher);
        count.hash(&mut hasher);
        paint.as_ref().map(|p| p.fingerprint()).hash(&mut hasher);
        let key = hasher.finish();
        // Another part alike may have grown them already in this build.
        let grown = match kept.get(&key).or_else(|| cache.fuzz.get(&key)) {
            Some((source, grown)) if Arc::ptr_eq(source, &mesh) => grown.clone(),
            _ => {
                let growth = crate::fuzz::Growth { count: Some(count), paint: paint.as_ref() };
                crate::fuzz::grow_with(&mesh, scale, &request, growth).map(Arc::new)
            }
        };
        if let Some(fur) = &grown {
            meshes.push(fur.clone());
            let id = InstanceId(instances.len() as u32);
            let mut fibres = Instance::new(id, MeshId(meshes.len() as u32 - 1), part.material).with_transform(part.transform);
            fibres.visible_to_camera = part.visible_to_camera;
            fibres.casts_shadows = part.casts_shadows;
            fibres.seen_by_diffuse = part.seen_by_diffuse;
            fibres.seen_by_glossy = part.seen_by_glossy;
            fibres.seen_by_transmission = part.seen_by_transmission;
            fibres.holdout = part.holdout;
            instances.push(fibres);
            // By the node that produced the part, not by position in the
            // list: a light's stand-in takes an instance with no node.
            if let Some(node) = mapping.instances.iter().find(|(_, i)| **i == part.id).map(|(n, _)| *n) {
                mapping.grown.insert(id, node);
            }
        }
        kept.insert(key, (mesh, grown));
    }
    cache.fuzz = kept;
}

/// §4.4's Displace: give each part whose material drives Displacement a
/// subdivided, displaced copy of its mesh (see [`crate::displacement`]).
///
/// After the textures are loaded, because the height may read them. Keyed by
/// the mesh, the height field's fingerprint, the detail and the part's
/// scale, so two parts sharing all four share one displaced mesh, and an edit
/// that changes none of them reuses it.
fn displace_instances(
    meshes: &mut Vec<Arc<RenderMesh>>,
    instances: &mut [Instance],
    instance_meshes: &[Option<MeshKey>],
    programs: &[Option<Arc<CompiledGraph>>],
    textures: &TextureTable,
    cache: &mut MeshCache,
) {
    use std::hash::{Hash, Hasher};
    let mut used: BTreeMap<(MeshKey, u64), MeshId> = BTreeMap::new();
    let mut kept: BTreeMap<(MeshKey, u64), Arc<RenderMesh>> = BTreeMap::new();
    for (instance, source) in instances.iter_mut().zip(instance_meshes) {
        let Some(mesh_key) = source else { continue };
        let Some(program) = programs.get(instance.material.index()).and_then(|p| p.as_ref()) else {
            continue;
        };
        let detail = program.constants.displacement_detail;
        if detail <= 0.0 {
            // The bump-only approximation: nothing to build.
            continue;
        }
        let Some(displacer) = crate::displacement::Displacer::of(program) else {
            continue;
        };
        let scale = 1.0 / instance.transform.inv_length_scale();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        displacer.fingerprint().hash(&mut hasher);
        detail.to_bits().hash(&mut hasher);
        // To three significant figures: a part nudged in size by a rounding
        // error keeps its mesh.
        format!("{scale:.3e}").hash(&mut hasher);
        let key = (*mesh_key, hasher.finish());

        if let Some(id) = used.get(&key) {
            instance.mesh = *id;
            continue;
        }
        let displaced = match cache.displaced.get(&key) {
            Some(mesh) => mesh.clone(),
            None => {
                let base = &meshes[instance.mesh.index()];
                Arc::new(crate::displacement::displace(base, &displacer, textures, scale, detail))
            }
        };
        let id = MeshId(meshes.len() as u32);
        meshes.push(displaced.clone());
        kept.insert(key, displaced);
        used.insert(key, id);
        instance.mesh = id;
    }
    cache.displaced = kept;
}

/// Compile a material's graph, reusing the last result when its topology and
/// values are unchanged.
///
/// A snapshot is rebuilt on every edit, and recompiling every graph each time
/// would put a compile on the interactive path for materials nobody touched.
fn compile_for(
    cache: &mut MeshCache,
    key: MaterialKey,
    definition: &crate::material::MaterialDefinition,
) -> Option<Arc<CompiledGraph>> {
    // A single-node graph has nothing to run; saying so here is what keeps the
    // integrator's fast path on for the overwhelming majority of materials.
    if definition.graph.len() <= 1 && definition.graph.decals.is_empty() {
        return None;
    }
    let content = definition.graph.content_hash();
    if let Some((cached_hash, program)) = cache.programs.get(&key) {
        if *cached_hash == content {
            return Some(program.clone());
        }
    }
    let compiled = Arc::new(definition.graph.compile().ok()?);
    cache.programs.insert(key, (content, compiled.clone()));
    Some(compiled)
}

/// The document's mesh in the renderer's layout.
///
/// The two types differ deliberately: the document's carries several UV sets,
/// tangents and submeshes because a user edits those, and the renderer's
/// carries the flat arrays its inner loop reads. Only UV set 0 crosses over,
/// which is all the M1 shading model uses.
/// A document mesh in the renderer's form: what a snapshot converts each
/// mesh to, for converting one ahead of it, off the window's thread.
pub fn render_mesh_of(mesh: &crate::geometry::Mesh) -> RenderMesh {
    to_render_mesh(mesh)
}

fn to_render_mesh(mesh: &crate::geometry::Mesh) -> RenderMesh {
    let mut out = RenderMesh::new(mesh.positions.clone(), mesh.indices.clone());
    out.normals = mesh.normals.clone();
    if mesh.colors.len() == mesh.positions.len() {
        out.colors = mesh.colors.clone();
    }
    out.edge_lines = mesh.edge_lines.clone();
    out.curvature = crate::geometry::vertex_curvature(&mesh.positions, &mesh.normals, &mesh.indices);
    if let Some(uvs) = mesh.uv_sets.first() {
        out.uvs = uvs.clone();
        // Regenerated rather than copied from the document: tangents saved
        // by an earlier version used the opposite handedness.
        if let Some(tangents) =
            crate::geometry::tangent_frames(&mesh.positions, &mesh.normals, uvs, &mesh.indices)
        {
            out.tangents = tangents;
        }
    }
    out
}

/// The renderer's form of the ground settings, or `None` when the ground is
/// switched off entirely.
fn ground_catcher(ground: &crate::document::GroundSettings) -> Option<ShadowCatcher> {
    // The master switch, checked first. A floor that is switched off has no
    // instance in the snapshot at all, which is what lets a product be
    // rendered in mid-air with the background showing through underneath it.
    if !ground.enabled {
        return None;
    }
    // A floor kept only for its bounce is still a floor: the product sees it.
    if !ground.shadows && ground.reflections <= 0.0 && !ground.bounce {
        return None;
    }
    Some(ShadowCatcher {
        shadow_color: ground.shadow_color,
        reflections: ground.reflections,
        reflection_roughness: ground.reflection_blur,
        reflection_fade: None,
        reflection_fresnel: ground.reflection_fresnel,
        // Occlusion instead of a cast shadow, not as well as: the two are
        // alternative ways of saying the product sits on the floor, and
        // showing both puts two different shadows under one object. And
        // only while the floor catches shadows, as its greyed-out control
        // says: a floor kept for its reflection darkens by neither.
        occlusion_only: ground.shadows && ground.occlusion_shadows,
        occlusion_radius: 1.0,
        shadows: ground.shadows,
        reflection_luminance_alpha: ground.reflection_alpha == crate::document::ReflectionAlpha::Luminance,
        reflection_fade_by_distance: ground.reflection_fade_by == crate::document::ReflectionFade::Distance,
        bounce: (ground.bounce && ground.bounce_strength > 0.0).then(|| ground.bounce_color * ground.bounce_strength),
        bounce_falloff: ground.bounce_contact_falloff.max(0.0),
        product_light: ground.product_light,
        part: false,
    })
}

/// The height a reflection fades out by, for a length of 0 to 1 of the
/// product's height (`top`, the floor being at zero): `None` at 1, where it
/// does not fade at all. `length / (1 - length)` of the height, so the
/// slider runs smoothly into "all of it" rather than jumping there - half
/// is gone by the top of the product, a quarter by a third of the way up.
pub fn reflection_fade(length: f32, top: impl FnOnce() -> f32) -> Option<f32> {
    if !(length < 1.0) {
        return None;
    }
    let height = top();
    let height = if height.is_finite() && height > 0.0 { height } else { 1.0 };
    let length = length.max(0.0);
    Some((height * length / (1.0 - length)).max(height * 1e-4))
}

/// Half-width of a ground quad that fits the scene.
///
/// Fitting is the default because a fixed size is either smaller than the
/// product or a mirror stretching to the horizon, and neither is ever what was
/// meant. The multiple is generous because a shadow falls *outside* the object
/// that casts it.
fn fitted_ground_extent(document: &SceneDocument) -> f32 {
    let bounds = visible_bounds(document);
    if bounds.is_empty() {
        return 0.0;
    }
    (bounds.diagonal().length() * 3.0).max(1e-3)
}

/// A quad a hair below the ground plane, for a ray to tell it from the
/// underside of what stands there ([`SceneSnapshot::floor_gap`]), wound so its
/// normal points up.
fn ground_mesh(extent: f32) -> RenderMesh {
    let height = -SceneSnapshot::floor_gap_of(extent);
    let mut mesh = RenderMesh::new(
        vec![
            tequila_core::math::vec3(-extent, height, -extent),
            tequila_core::math::vec3(extent, height, -extent),
            tequila_core::math::vec3(extent, height, extent),
            tequila_core::math::vec3(-extent, height, extent),
        ],
        vec![0, 2, 1, 0, 3, 2],
    );
    mesh.normals = vec![tequila_core::math::Vec3::Y; 4];
    mesh
}

/// World-space bounds of everything a snapshot would contain, for framing the
/// camera. Empty when nothing is visible.
pub fn visible_bounds(document: &SceneDocument) -> tequila_core::math::Aabb {
    bounds_where(document, |_| true)
}

/// The bounds of the shown parts at or beneath `roots`.
pub fn visible_bounds_under(document: &SceneDocument, roots: &[NodeId]) -> tequila_core::math::Aabb {
    bounds_where(document, |id| roots.iter().any(|&root| root == id || document.tree.is_descendant_of(id, root)))
}

fn bounds_where(document: &SceneDocument, include: impl Fn(NodeId) -> bool) -> tequila_core::math::Aabb {
    let mut bounds = tequila_core::math::Aabb::EMPTY;
    let placed = document.placements();
    for node in document.tree.iter() {
        let NodeKind::Part { mesh } = node.kind else {
            continue;
        };
        if !placed.shown(node.id) || !include(node.id) {
            continue;
        }
        if let Some(source) = document.geometry.get(mesh) {
            bounds.extend(&source.bounds().transformed(&placed.world(node.id)));
        }
    }
    bounds
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{reserve_keys, Command, ImportPayload};
    use crate::geometry::Mesh;
    use crate::material::MaterialDefinition;
    use crate::tree::SceneNode;
    use crate::CommandBus;

    /// Reflection length as the height it fades out by: never at full
    /// length, the product's height at half, a third of it at a quarter,
    /// and above zero even at nothing - and a sensible height for an empty
    /// scene's infinite bounds.
    #[test]
    fn a_reflection_length_is_a_fade_height() {
        assert_eq!(reflection_fade(1.0, || 2.0), None);
        assert_eq!(reflection_fade(0.5, || 2.0), Some(2.0));
        assert!((reflection_fade(0.25, || 3.0).unwrap() - 1.0).abs() < 1e-6);
        assert!(reflection_fade(0.0, || 2.0).unwrap() > 0.0);
        assert_eq!(reflection_fade(0.5, || f32::NEG_INFINITY), Some(1.0));
    }

    /// The setting reaches the floor the renderer gets: a fade at the height
    /// the length says, and none at full length.
    #[test]
    fn a_short_reflection_reaches_the_floor() {
        let mut document = crate::demo::demo_document(crate::demo::DemoMaterial::Plastic, 0.2);
        document.environment.ground.reflections = 0.6;
        let floor = |document: &SceneDocument| {
            let (scene, _) = snapshot(document, crate::environment::EnvironmentCache::new().environment(&document.environment), &mut MeshCache::new());
            scene.instances.iter().find_map(|i| i.shadow_catcher).expect("a floor")
        };
        assert_eq!(floor(&document).reflection_fade, None);
        document.environment.ground.reflection_length = 0.5;
        let top = visible_bounds(&document).max.y;
        assert_eq!(floor(&document).reflection_fade, Some(top));
    }

    /// The ground is a white matte sweep to what it lights, of its own, and
    /// not the grey plastic of a part that has no material.
    #[test]
    fn the_ground_is_a_white_sweep_of_its_own() {
        let document = crate::demo::demo_document(crate::demo::DemoMaterial::Plastic, 0.2);
        let (scene, _) = snapshot(&document, crate::environment::EnvironmentCache::new().environment(&document.environment), &mut MeshCache::new());
        let ground = &scene.instances[scene.ground().expect("a floor")];
        let sweep = scene.material(ground.material);
        assert_eq!((sweep.base_color, sweep.specular_weight, sweep.base_metalness), (tequila_core::spectrum::Spectrum::splat(0.8), 0.0, 0.0));
        assert!(scene.instances.iter().filter(|i| i.shadow_catcher.is_none()).all(|i| i.material != ground.material), "no part wears it");
        assert!(scene.program(ground.material).is_none());
    }

    /// A fade distance is the same height under a product of any size, where
    /// a reflection length is a share of the product's: the same studio fades
    /// alike under every product it is applied to (V-Ray's Dim distance).
    #[test]
    fn a_fade_distance_is_the_same_under_any_product() {
        let floor = |document: &SceneDocument| {
            let (scene, _) = snapshot(document, crate::environment::EnvironmentCache::new().environment(&document.environment), &mut MeshCache::new());
            scene.instances.iter().find_map(|i| i.shadow_catcher).expect("a floor").reflection_fade
        };
        let small = |scale: f32| {
            let mut document = crate::demo::demo_document(crate::demo::DemoMaterial::Plastic, 0.2);
            document.environment.ground.reflections = 1.0;
            document.environment.ground.reflection_length = 0.25;
            for root in document.tree.roots().to_vec() {
                let node = document.tree.get_mut(root).expect("a root");
                node.transform = Transform::from_matrix(tequila_core::math::Mat4::scale(Vec3::splat(scale)) * node.transform.matrix).expect("invertible");
            }
            document
        };
        let (mut once, mut twice) = (small(1.0), small(2.0));
        assert_ne!(floor(&once), floor(&twice), "a length is a share of the product's height");
        for document in [&mut once, &mut twice] {
            document.environment.ground.reflection_fade_distance = 0.0075;
        }
        assert_eq!(floor(&once), Some(0.0075));
        assert_eq!(floor(&twice), Some(0.0075));
    }

    /// A floor kept only for its bounce is still in the scene, and carries
    /// the bounce's radiance and falloff; without a bounce it carries none.
    #[test]
    fn a_bounce_reaches_the_floor() {
        let mut document = crate::demo::demo_document(crate::demo::DemoMaterial::Plastic, 0.2);
        document.environment.ground.shadows = false;
        document.environment.ground.reflections = 0.0;
        let floor = |document: &SceneDocument| {
            let (scene, _) = snapshot(document, crate::environment::EnvironmentCache::new().environment(&document.environment), &mut MeshCache::new());
            scene.instances.iter().find_map(|i| i.shadow_catcher)
        };
        assert!(floor(&document).is_none(), "no shadow, no reflection, no bounce: no floor");
        document.environment.ground.bounce = true;
        document.environment.ground.bounce_strength = 0.8;
        document.environment.ground.bounce_contact_falloff = 0.0075;
        let catcher = floor(&document).expect("a floor for the bounce");
        assert_eq!(catcher.bounce, Some(tequila_core::spectrum::Spectrum::splat(0.8)));
        assert_eq!(catcher.bounce_falloff, 0.0075);
        assert!(!catcher.reflection_luminance_alpha);
    }
    use tequila_core::math::{vec3, Transform, Vec3};

    fn environment() -> Arc<Environment> {
        Arc::new(crate::demo::studio_environment())
    }

    /// One mesh, `count` parts placed a metre apart, under one group.
    fn assembly(count: usize) -> (SceneDocument, CommandBus, Vec<NodeId>) {
        let mut document = SceneDocument::new();
        // The ground is on by default, and these tests are about parts: an
        // extra instance in every count would obscure what each one is
        // actually asserting. `the_ground_is_one_extra_instance` covers it
        // directly instead.
        document.environment.ground.shadows = false;
        let mut bus = CommandBus::new();
        let mesh = Mesh::new(
            vec![Vec3::ZERO, vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)],
            vec![0, 1, 2],
        );
        let (meshes, materials, ids) = reserve_keys(&document, 1, 1, count + 1);

        let mut root = SceneNode::new(ids[0], "Assembly", NodeKind::Group);
        root.children = ids[1..].to_vec();
        let mut nodes = vec![root];
        for (i, id) in ids[1..].iter().enumerate() {
            let mut node =
                SceneNode::new(*id, format!("Part {i}"), NodeKind::Part { mesh: meshes[0] });
            node.parent = Some(ids[0]);
            node.transform = Transform::translation(vec3(i as f32, 0.0, 0.0));
            node.material = Some(materials[0]);
            nodes.push(node);
        }

        bus.apply(
            &mut document,
            Command::Import {
                payload: Box::new(ImportPayload {
                    meshes: vec![(meshes[0], mesh.into())],
                    textures: Vec::new(),
                    materials: vec![(materials[0], MaterialDefinition::plastic("Shell"))],
                    nodes,
                    roots: vec![ids[0]],
                }),
            },
        )
        .unwrap();
        (document, bus, ids)
    }

    /// §2.2's rule, at the flattening step: many parts, one mesh.
    #[test]
    fn identical_parts_upload_one_mesh_and_many_instances() {
        let (document, _, _) = assembly(400);
        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());

        assert_eq!(scene.meshes.len(), 1, "the mesh was copied per part");
        assert_eq!(scene.instances.len(), 400);
        assert_eq!(mapping.len(), 400);
    }

    #[test]
    fn instances_carry_their_world_transform() {
        let (document, _, ids) = assembly(3);
        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());

        let instance = mapping.instance_of(ids[2]).unwrap();
        let transform = scene.instances[instance.0 as usize].transform;
        assert!(
            (transform.point(Vec3::ZERO) - vec3(1.0, 0.0, 0.0)).length() < 1e-5,
            "at {:?}",
            transform.point(Vec3::ZERO)
        );
    }

    /// A transform on a group must reach its children, or moving an assembly
    /// moves nothing.
    #[test]
    fn a_group_transform_reaches_its_children() {
        let (mut document, mut bus, ids) = assembly(2);
        bus.apply(
            &mut document,
            Command::set_transform(ids[0], Transform::translation(vec3(0.0, 10.0, 0.0))),
        )
        .unwrap();

        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());
        let instance = mapping.instance_of(ids[1]).unwrap();
        let at = scene.instances[instance.0 as usize]
            .transform
            .point(Vec3::ZERO);
        assert!(
            (at.y - 10.0).abs() < 1e-5,
            "the group transform was lost: {at:?}"
        );
    }

    #[test]
    fn hidden_parts_are_left_out_entirely() {
        let (mut document, mut bus, ids) = assembly(3);
        bus.apply(&mut document, Command::set_visibility(ids[1], false))
            .unwrap();

        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());
        assert_eq!(scene.instances.len(), 2);
        assert_eq!(mapping.instance_of(ids[1]), None);
        assert!(mapping.instance_of(ids[2]).is_some());
    }

    /// A snapshot says which part each instance is and which are hidden, by
    /// numbers that hold from one snapshot to the next: it is what tells a
    /// part hidden from one deleted, whose places in the scene both leave
    /// to the parts after them.
    #[test]
    fn a_snapshot_says_what_its_instances_are() {
        let (mut document, mut bus, ids) = assembly(3);
        document.environment.ground.shadows = true;
        let mut cache = MeshCache::new();
        let parts = |scene: &SceneSnapshot| -> Vec<Option<u64>> { scene.origins().expect("made from a document").instances.iter().map(|o| o.map(|o| o.part)).collect() };
        let [a, b, c] = [ids[1].0, ids[2].0, ids[3].0];

        let before = snapshot(&document, environment(), &mut cache).0;
        assert_eq!(parts(&before), [Some(a), Some(b), Some(c), None], "the parts, and the ground");
        assert_eq!(before.origins().unwrap().hidden, []);

        bus.apply(&mut document, Command::set_visibility(ids[1], false)).unwrap();
        let hidden = snapshot(&document, environment(), &mut cache).0;
        assert_eq!(parts(&hidden), [Some(b), Some(c), None]);
        assert_eq!(hidden.origins().unwrap().hidden, [a]);
        let shell = document.tree.get(ids[2]).and_then(|n| n.material).unwrap();
        for scene in [&before, &hidden] {
            assert_eq!(scene.origins().unwrap().materials[scene.instances[0].material.index()], Some(shell.0));
        }

        bus.apply(&mut document, Command::DeleteNodes { nodes: vec![ids[1], ids[2]] }).unwrap();
        let deleted = snapshot(&document, environment(), &mut cache).0;
        assert_eq!(parts(&deleted), [Some(c), None]);
        assert_eq!(deleted.origins().unwrap().hidden, [], "a deleted part is taken for a hidden one");
    }

    /// Hiding a group hides everything under it.
    #[test]
    fn hiding_a_group_hides_its_children() {
        let (mut document, mut bus, ids) = assembly(3);
        bus.apply(&mut document, Command::set_visibility(ids[0], false))
            .unwrap();

        let (scene, _) = snapshot(&document, environment(), &mut MeshCache::new());
        assert!(scene.instances.is_empty());
    }

    /// The mapping is what keeps the viewport and the Scene tab in step
    /// (§04 §4.1), so it must round-trip in both directions.
    #[test]
    fn the_mapping_round_trips_between_nodes_and_instances() {
        let (document, _, ids) = assembly(5);
        let (_, mapping) = snapshot(&document, environment(), &mut MeshCache::new());

        for &id in &ids[1..] {
            let instance = mapping.instance_of(id).expect("every part has an instance");
            assert_eq!(mapping.node_of(instance), Some(id));
        }
        // Groups produce no instance.
        assert_eq!(mapping.instance_of(ids[0]), None);
        assert_eq!(mapping.node_of(InstanceId(999)), None);
    }

    #[test]
    fn parts_with_no_material_get_the_neutral_slot() {
        let (mut document, mut bus, ids) = assembly(2);
        // Clearing an assignment is done by assigning nothing; the command set
        // has no "unassign", so this reaches for the closest equivalent: a
        // fresh group has no material, and adding a part under it exercises
        // the same path.
        bus.apply(
            &mut document,
            Command::AddGroup {
                parent: None,
                name: "Bare".into(),
            },
        )
        .unwrap();

        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());
        // Slot 0 is the neutral material; the assembly's parts use slot 1.
        let instance = mapping.instance_of(ids[1]).unwrap();
        assert_eq!(scene.instances[instance.0 as usize].material, MaterialId(1));
        assert!(scene.materials.len() >= 2);
    }

    /// Two materials must not collapse into one slot, and one material used by
    /// many parts must not be uploaded twice.
    #[test]
    fn materials_are_deduplicated_but_not_merged() {
        let (mut document, mut bus, ids) = assembly(4);
        let existing = document.materials.keys().next().unwrap();
        bus.apply(&mut document, Command::UnlinkMaterial { node: ids[1] })
            .unwrap();
        let unlinked = document.tree.get(ids[1]).unwrap().material.unwrap();
        assert_ne!(unlinked, existing);

        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());
        // Neutral + the original + the unlinked copy.
        assert_eq!(scene.materials.len(), 3);

        let slot =
            |id: NodeId| scene.instances[mapping.instance_of(id).unwrap().0 as usize].material;
        assert_ne!(slot(ids[1]), slot(ids[2]));
        assert_eq!(slot(ids[2]), slot(ids[3]), "one material, one slot");
    }

    /// The reason the cache exists: a scene that only moved must hand the
    /// renderer the same mesh allocations, so the CPU backend can update
    /// instance transforms in place instead of rebuilding every BVH.
    ///
    /// This is asserted by pointer identity because that is exactly what the
    /// backend compares. Without it the slow path is taken silently — nothing
    /// fails, the render is just an order of magnitude more expensive.
    /// A straw and ice in a drink are over it in the renderers' scene, and
    /// the glass round it is not; the document is as it was; and a scene
    /// made again gives a copied material the same key.
    #[test]
    fn what_stands_in_a_liquid_is_over_it_in_the_snapshot() {
        let document = crate::parity::scene("straw_in_a_drink").expect("in the set").document();
        let mut cache = MeshCache::new();
        let (scene, mapping) = snapshot(&document, environment(), &mut cache);
        let priority = |name: &str| {
            let node = document.tree.iter().find(|n| n.name == name).expect(name).id;
            scene.materials[scene.instances[mapping.instance_of(node).unwrap().index()].material.index()].medium_priority
        };
        assert_eq!(["Glass Shell", "Liquid", "Straw", "Ice"].map(priority), [0.0, 1.0, crate::media::IN_A_LIQUID, crate::media::IN_A_LIQUID]);
        assert!(document.materials.iter().all(|(_, d)| d.material().medium_priority.fract() == 0.0), "the document's own were changed");
        let (again, _) = snapshot(&document, environment(), &mut cache);
        assert_eq!(scene.origins().unwrap(), again.origins().unwrap());
    }

    #[test]
    fn a_transform_only_change_reuses_the_converted_meshes() {
        let (mut document, mut bus, ids) = assembly(3);
        let mut cache = MeshCache::new();

        let (first, _) = snapshot(&document, environment(), &mut cache);
        bus.apply(
            &mut document,
            Command::set_transform(ids[1], Transform::translation(vec3(0.0, 5.0, 0.0))),
        )
        .unwrap();
        let (second, _) = snapshot(&document, environment(), &mut cache);

        assert_eq!(first.meshes.len(), 1);
        assert!(
            Arc::ptr_eq(&first.meshes[0], &second.meshes[0]),
            "the mesh was reconverted for a move"
        );
        // And the instance really did move, so this is not reuse by accident.
        assert_ne!(first.instances[0].transform, second.instances[0].transform);
    }

    /// The shadow catcher is one instance with no node behind it: it belongs
    /// to the environment, not to the scene tree, so picking it must select
    /// nothing rather than whichever part happens to share its index.
    /// Switching the ground off leaves no floor in the snapshot at all.
    ///
    /// Not a hidden instance and not a transparent one: nothing. A product
    /// rendered in mid-air needs the background visible underneath it and the
    /// alpha channel empty there, and both follow from the instance simply not
    /// existing.
    #[test]
    fn a_disabled_ground_produces_no_instance() {
        let (mut document, _, _) = assembly(3);
        document.environment.ground.enabled = true;
        document.environment.ground.shadows = true;

        let (with, _) = snapshot(&document, environment(), &mut MeshCache::new());
        assert_eq!(
            with.instances
                .iter()
                .filter(|i| i.shadow_catcher.is_some())
                .count(),
            1,
            "this scene should have a ground to switch off"
        );

        document.environment.ground.enabled = false;
        let (without, _) = snapshot(&document, environment(), &mut MeshCache::new());
        assert!(
            without.instances.iter().all(|i| i.shadow_catcher.is_none()),
            "a disabled ground still put an instance in the scene"
        );
        assert_eq!(
            without.instances.len(),
            with.instances.len() - 1,
            "switching the ground off changed something other than the ground"
        );
    }

    /// And the shadow flag is no longer the master switch. Shadows off with
    /// reflections on still leaves a floor, because a mirror floor with no cast
    /// shadow is a real thing somebody might ask for — and because a control
    /// named for one thing must not silently be the switch for another.
    #[test]
    fn shadows_off_is_not_the_same_as_no_ground() {
        let (mut document, _, _) = assembly(3);
        document.environment.ground.enabled = true;
        document.environment.ground.shadows = false;
        document.environment.ground.reflections = 0.5;
        // Left on from before, greyed out with the shadows.
        document.environment.ground.occlusion_shadows = true;

        let (scene, _) = snapshot(&document, environment(), &mut MeshCache::new());
        assert_eq!(
            scene
                .instances
                .iter()
                .filter(|i| i.shadow_catcher.is_some())
                .count(),
            1,
            "turning shadows off removed the floor"
        );
        // A mirror floor that catches nothing. It was a full catcher, and
        // the shadow switched off showed under the reflection.
        let floor = scene.instances.iter().find_map(|i| i.shadow_catcher).expect("the floor");
        assert!(!floor.shadows, "a floor with its shadows off still catches them");
        assert!(!floor.occlusion_only, "a floor with its shadows off still darkens by occlusion");
    }

    #[test]
    fn the_ground_is_one_extra_instance_that_maps_to_no_node() {
        let (mut document, _, _) = assembly(3);
        document.environment.ground.shadows = true;

        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());
        assert_eq!(scene.instances.len(), 4);
        assert_eq!(mapping.len(), 3);

        let ground = scene.instances.last().expect("the ground");
        assert!(ground.shadow_catcher.is_some());
        assert_eq!(mapping.node_of(ground.id), None);

        // And switching it off takes it away again, rather than leaving an
        // invisible surface the product can still be occluded by.
        document.environment.ground.shadows = false;
        let (without, _) = snapshot(&document, environment(), &mut MeshCache::new());
        assert_eq!(without.instances.len(), 3);
    }

    /// An area light the camera sees stands in the scene as an instance
    /// among the parts, with no part of its own. The parts after it were
    /// each mapped to the node before theirs: a click picked the wrong part,
    /// and a render layer showed the wrong ones.
    #[test]
    fn parts_after_a_seen_light_map_to_their_own_nodes() {
        let mut document = SceneDocument::new();
        document.environment.ground.shadows = false;
        let mut bus = CommandBus::new();
        bus.apply(
            &mut document,
            Command::AddLight {
                parent: None,
                name: "Softbox".into(),
                settings: Box::new(crate::lighting::LightSettings::default()),
            },
        )
        .unwrap();
        let mesh = Mesh::new(vec![Vec3::ZERO, vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)], vec![0, 1, 2]);
        let (meshes, materials, ids) = reserve_keys(&document, 1, 1, 2);
        let mut nodes = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let mut node = SceneNode::new(*id, format!("Part {i}"), NodeKind::Part { mesh: meshes[0] });
            node.transform = Transform::translation(vec3(i as f32, 0.0, 0.0));
            node.material = Some(materials[0]);
            nodes.push(node);
        }
        bus.apply(
            &mut document,
            Command::Import {
                payload: Box::new(ImportPayload {
                    meshes: vec![(meshes[0], mesh.into())],
                    textures: Vec::new(),
                    materials: vec![(materials[0], MaterialDefinition::plastic("Shell"))],
                    nodes,
                    roots: ids.clone(),
                }),
            },
        )
        .unwrap();

        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());
        assert_eq!(scene.instances.len(), 3, "the light's stand-in and two parts");
        assert!(scene.instances[0].light_proxy, "the light comes first");
        // And it glows at the lamp's radiance, not at its square.
        let tequila_render_core::light::LightKind::Area(area) = &scene.lights.lights()[0].kind else { panic!("an area light") };
        let glow = scene.material(scene.instances[0].material).emission();
        let close = |a: f32, b: f32| (a - b).abs() < 1e-4 * b.abs().max(1.0);
        assert!(
            close(glow.r, area.radiance.r) && close(glow.g, area.radiance.g) && close(glow.b, area.radiance.b),
            "the stand-in glows at {glow:?}, the lamp at {:?}",
            area.radiance
        );
        assert_eq!(mapping.node_of(InstanceId(0)), None, "a light's stand-in is no part");
        for (i, id) in ids.iter().enumerate() {
            let instance = mapping.instance_of(*id).expect("each part has an instance");
            assert_eq!(instance, InstanceId(i as u32 + 1));
            assert_eq!(mapping.node_of(instance), Some(*id), "part {i} maps to another node");
        }
    }

    /// Clearing is the caller's job, and it must actually take effect —
    /// otherwise an edited mesh renders as its previous version.
    #[test]
    fn clearing_the_cache_reconverts() {
        let (document, _, _) = assembly(2);
        let mut cache = MeshCache::new();

        let (first, _) = snapshot(&document, environment(), &mut cache);
        assert_eq!(cache.len(), 1);

        cache.clear();
        assert!(cache.is_empty());
        let (second, _) = snapshot(&document, environment(), &mut cache);
        assert!(
            !Arc::ptr_eq(&first.meshes[0], &second.meshes[0]),
            "a cleared cache still returned the old conversion"
        );
    }

    /// A project just opened has its meshes converted side by side, and
    /// each part still gets its own, once. A hidden one waits to be shown.
    #[test]
    fn meshes_converted_side_by_side_are_what_they_are_alone() {
        let (mut document, mut bus, ids) = assembly(6);
        let strip = |n: usize| {
            let positions = (0..n + 2).map(|i| vec3(i as f32, (i % 2) as f32, n as f32)).collect();
            Mesh::new(positions, (0..n as u32).flat_map(|i| [i, i + 1, i + 2]).collect())
        };
        for (i, id) in ids[1..].iter().enumerate() {
            let key = MeshKey(100 + i as u64);
            document.geometry.insert_with_key(key, strip(20_000 + i));
            document.tree.get_mut(*id).unwrap().kind = NodeKind::Part { mesh: key };
        }
        bus.apply(&mut document, Command::set_visibility(ids[3], false)).unwrap();
        let mut cache = MeshCache::new();
        cache.convert_ahead(&document, (100..106).filter(|key| *key != 102).map(MeshKey));
        assert_eq!(cache.len(), 5, "every shown mesh is converted ahead");
        let ahead: Vec<_> = cache.converted.values().map(|c| c.mesh.clone()).collect();
        let (scene, _) = snapshot(&document, environment(), &mut cache);
        assert_eq!(scene.meshes.len(), 5);
        for (mesh, made) in scene.meshes.iter().zip(&ahead) {
            assert!(Arc::ptr_eq(mesh, made), "a mesh was converted twice");
        }
        for (mesh, n) in scene.meshes.iter().zip([20_000, 20_001, 20_003, 20_004, 20_005]) {
            assert_eq!(mesh.triangle_count(), n, "a part has another's mesh");
            let alone = to_render_mesh(&strip(n));
            assert_eq!((&mesh.positions, &mesh.indices, &mesh.normals), (&alone.positions, &alone.indices, &alone.normals));
            assert_eq!(mesh.curvature, alone.curvature);
        }
    }

    /// A floor fitted again to a model of the same size is the same floor to
    /// the renderer, and one the model outgrew is not. Made anew at every
    /// undo, it had Cycles translate the whole scene again for a slider.
    #[test]
    fn a_floor_fitted_again_to_the_same_model_is_the_same_mesh() {
        let (mut document, mut bus, ids) = assembly(2);
        document.environment.ground.enabled = true;
        document.environment.ground.shadows = true;
        document.environment.ground.size = 0.0;
        let mut cache = MeshCache::new();
        let floor = |document: &SceneDocument, cache: &mut MeshCache| snapshot(document, environment(), cache).0.meshes.last().unwrap().clone();
        let first = floor(&document, &mut cache);
        cache.refit();
        assert!(Arc::ptr_eq(&first, &floor(&document, &mut cache)), "the same size, and another mesh");

        bus.apply(&mut document, Command::set_transform(ids[1], Transform::translation(vec3(50.0, 0.0, 0.0)))).unwrap();
        assert!(Arc::ptr_eq(&first, &floor(&document, &mut cache)), "a floor holds still while a part is dragged");
        cache.refit();
        let grown = floor(&document, &mut cache);
        assert!(grown.positions[0].length() > first.positions[0].length(), "the floor did not grow with the model");
        cache.clear();
        assert!(!Arc::ptr_eq(&grown, &floor(&document, &mut cache)), "another document has a floor of its own");
    }

    /// The cache need not be told which mesh changed: one stored again under
    /// its key is converted again, and nothing else is.
    #[test]
    fn a_mesh_stored_again_under_its_key_is_converted_again() {
        let (mut document, _, _) = assembly(2);
        let key = document.geometry.keys().next().expect("a mesh");
        let mut cache = MeshCache::new();
        let (first, _) = snapshot(&document, environment(), &mut cache);
        let (again, _) = snapshot(&document, environment(), &mut cache);
        assert!(Arc::ptr_eq(&first.meshes[0], &again.meshes[0]), "nothing changed");

        let bigger = Mesh::new(vec![Vec3::ZERO, vec3(9.0, 0.0, 0.0), vec3(0.0, 9.0, 0.0)], vec![0, 1, 2]);
        document.geometry.insert_with_key(key, bigger);
        let (second, _) = snapshot(&document, environment(), &mut cache);
        assert_eq!(second.meshes[0].positions[1], vec3(9.0, 0.0, 0.0), "the mesh from before the edit is drawn");
    }

    /// A conversion made on an import's own thread is taken for the mesh
    /// that import brings, and for no other.
    #[test]
    fn an_adopted_conversion_is_for_the_mesh_it_came_with() {
        let (mut document, _, _) = assembly(1);
        let key = document.geometry.keys().next().expect("a mesh");
        let mesh = document.geometry.get(key).unwrap().clone();
        let mut cache = MeshCache::new();
        let made = Arc::new(to_render_mesh(&mesh));
        cache.adopt(key, made.clone());
        let (scene, _) = snapshot(&document, environment(), &mut cache);
        assert!(Arc::ptr_eq(&scene.meshes[0], &made), "it was converted a second time");
        // Once taken it is that mesh's, and goes when the mesh does.
        document.geometry.insert_with_key(key, mesh);
        let (scene, _) = snapshot(&document, environment(), &mut cache);
        assert!(!Arc::ptr_eq(&scene.meshes[0], &made), "another mesh was given it");

        // And an import that failed leaves nothing for the next to find.
        cache.adopt(MeshKey(99), made);
        assert_eq!(cache.len(), 2);
        cache.forget_unclaimed();
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn an_empty_document_makes_an_empty_snapshot() {
        let document = SceneDocument::new();
        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());
        assert!(scene.instances.is_empty());
        assert!(mapping.is_empty());
    }

    /// A part whose material drives Displacement renders a subdivided,
    /// displaced mesh; an edit that does not touch the height reuses it; and
    /// a detail of zero builds no geometry and shades the height as a bump.
    #[test]
    fn displacement_builds_geometry_and_detail_zero_is_bump() {
        use crate::command::{Command, MaterialParameter};
        use tequila_materials::material_type::Param;
        let mut document = crate::demo::demo_document(crate::demo::DemoMaterial::Plastic, 0.2);
        let mut bus = crate::CommandBus::new();
        let (scene, mapping) = snapshot(&document, environment(), &mut MeshCache::new());
        let sphere_node = mapping.node_of(InstanceId(0)).unwrap();
        let material = document.tree.get(sphere_node).unwrap().material.expect("the sphere has a material");
        let plain = scene.meshes[scene.instances[0].mesh.index()].triangle_count();

        let noise = tequila_texture::procedural::Procedural::catalog()[0];
        bus.apply(
            &mut document,
            Command::SetParameterProcedural { material, param: Param::Displacement, procedural: Some(Box::new(noise)), seed: 3 },
        )
        .unwrap();
        bus.apply(
            &mut document,
            Command::SetMaterialParameter { material, parameter: MaterialParameter::scalar(Param::DisplacementDetail, 0.02) },
        )
        .unwrap();
        let mut cache = MeshCache::new();
        let (scene, _) = snapshot(&document, environment(), &mut cache);
        let displaced = &scene.meshes[scene.instances[0].mesh.index()];
        assert!(displaced.triangle_count() > plain * 4, "{} triangles against {plain}", displaced.triangle_count());
        let before = Arc::as_ptr(displaced);

        // A colour change leaves the height field alone, and the mesh with it.
        bus.apply(
            &mut document,
            Command::SetMaterialParameter { material, parameter: MaterialParameter::color(Param::BaseColor, tequila_core::spectrum::Spectrum::splat(0.3)) },
        )
        .unwrap();
        let (scene, _) = snapshot(&document, environment(), &mut cache);
        assert_eq!(Arc::as_ptr(&scene.meshes[scene.instances[0].mesh.index()]), before, "an unrelated edit rebuilt the displacement");

        // Detail zero: the plain mesh, and the height becomes the bump.
        bus.apply(
            &mut document,
            Command::SetMaterialParameter { material, parameter: MaterialParameter::scalar(Param::DisplacementDetail, 0.0) },
        )
        .unwrap();
        let (scene, _) = snapshot(&document, environment(), &mut cache);
        assert_eq!(scene.meshes[scene.instances[0].mesh.index()].triangle_count(), plain);
        assert!(
            matches!(scene.bump(scene.instances[0].material), Some(tequila_render_core::surface_bump::BumpSource::Height { .. })),
            "the bump-only approximation has no bump"
        );
    }

    /// The renderer's meshes carry their curvature: the demo sphere reads
    /// about one over its radius, which is what the Curvature node scales.
    #[test]
    fn render_meshes_carry_their_curvature() {
        let document = crate::demo::demo_document(crate::demo::DemoMaterial::Plastic, 0.2);
        let (scene, _) = snapshot(&document, environment(), &mut MeshCache::new());
        let sphere = &scene.meshes[scene.instances[0].mesh.index()];
        assert_eq!(sphere.curvature.len(), sphere.positions.len());
        let bounds = sphere.bounds();
        let radius = (bounds.max.x - bounds.min.x) * 0.5;
        let mut sorted = sphere.curvature.clone();
        sorted.sort_by(f32::total_cmp);
        let median = sorted[sorted.len() / 2];
        assert!((median * radius - 1.0).abs() < 0.1, "median curvature {median} on a sphere of radius {radius}");
    }

    /// A normal map or a data map in an 8-bit file is read as the numbers
    /// in it. It was read through the sRGB curve and then relabelled Raw, so
    /// a flat normal's 128 came in as 0.22 instead of 0.5 and every normal
    /// map leaned the whole surface one way, and a glTF roughness map read
    /// every roughness far too low.
    #[test]
    fn data_and_normal_maps_keep_their_numbers() {
        use tequila_texture::texture::MapRole;
        let dir = std::env::temp_dir().join(format!("tequila-raw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("flat_normal.png");
        {
            let mut encoder = png::Encoder::new(std::fs::File::create(&path).unwrap(), 2, 2);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[128, 128, 255].repeat(4)).unwrap();
        }
        let texel = |role: MapRole| {
            let texture = load_texture(&crate::textures::TextureSource::new(path.clone(), role)).expect("loads");
            let texel = texture.pyramid().level(0).texel(0, 0);
            (texel.x, texel.z)
        };
        for role in [MapRole::Normal, MapRole::Data, MapRole::Height] {
            let (r, b) = texel(role);
            assert!((r - 128.0 / 255.0).abs() < 1e-4 && (b - 1.0).abs() < 1e-4, "{role:?} read 128 as {r}");
        }
        // Colour still has the curve removed: 128 in sRGB is about 0.216 linear.
        let (r, _) = texel(MapRole::Color);
        assert!((r - 0.2158).abs() < 2e-3, "colour read 128 as {r}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A map read from a file is kept as its bytes: a colour PNG on the
    /// sRGB curve, a grey roughness PNG as one channel, which reads back as
    /// three equal ones - the numbers the file holds, as before.
    #[test]
    fn a_map_from_an_8bit_file_is_kept_as_its_bytes() {
        use tequila_texture::texture::MapRole;
        use tequila_texture::Encoding;
        let dir = std::env::temp_dir().join(format!("tequila-bytes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, colour: png::ColorType, pixels: &[u8]| {
            let path = dir.join(name);
            let mut encoder = png::Encoder::new(std::fs::File::create(&path).unwrap(), 2, 2);
            encoder.set_color(colour);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(pixels).unwrap();
            path
        };
        let rough = write("roughness.png", png::ColorType::Grayscale, &[0, 64, 128, 255]);
        let colour = write("colour.png", png::ColorType::Rgb, &[200, 100, 50].repeat(4));
        let read = |path: &std::path::Path, role| load_texture(&crate::textures::TextureSource::new(path.to_path_buf(), role)).expect("loads");

        let roughness = read(&rough, MapRole::Data);
        let base = roughness.pyramid().base();
        assert_eq!((base.encoding(), base.stored_channels(), base.channels()), (Encoding::Unorm8, 1, 3));
        assert_eq!(base.texel(0, 1), tequila_core::math::Vec3::splat(128.0 / 255.0), "the file's number, in all three");
        assert_eq!(base.bytes(), 4, "a byte a texel");

        let colour = read(&colour, MapRole::Color);
        let base = colour.pyramid().base();
        assert_eq!((base.encoding(), base.stored_channels()), (Encoding::Srgb8, 3));
        assert_eq!(base.texel(1, 1).x, tequila_core::spectrum::srgb_eotf(200.0 / 255.0), "decoded exactly as before");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A decoded picture is kept while a material asks for it, let go once
    /// none does, and read again when an undo brings it back: deleted
    /// models' maps were kept, as floats with their mipmaps, for as long as
    /// Tequila ran.
    #[test]
    fn a_picture_no_material_asks_for_is_let_go() {
        use tequila_texture::texture::MapRole;
        let dir = std::env::temp_dir().join(format!("tequila-let-go-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("map.png");
        {
            let mut encoder = png::Encoder::new(std::fs::File::create(&path).unwrap(), 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&[200, 100, 50, 255].repeat(4)).unwrap();
        }
        let (mut document, mut bus, ids) = assembly(1);
        let material = document.tree.get(ids[1]).and_then(|n| n.material).unwrap();
        let mut cache = MeshCache::new();
        let environment = Arc::new(Environment::uniform(tequila_core::spectrum::Spectrum::ZERO));
        let source = crate::textures::TextureSource::new(path.clone(), MapRole::Color);
        bus.apply(&mut document, Command::SetParameterTexture { material, param: tequila_materials::material_type::Param::BaseColor, source: Some(source) }).unwrap();
        snapshot(&document, environment.clone(), &mut cache);
        assert_eq!(cache.textures.len(), 1, "the map is decoded");
        let kept = cache.textures.values().next().unwrap().clone().expect("read");
        assert_eq!(kept.pyramid().base().channels(), 3, "an opaque map keeps no alpha");

        bus.apply(&mut document, Command::SetParameterTexture { material, param: tequila_materials::material_type::Param::BaseColor, source: None }).unwrap();
        snapshot(&document, environment.clone(), &mut cache);
        assert!(cache.textures.is_empty(), "the map no material uses is still kept");

        bus.undo(&mut document).unwrap();
        snapshot(&document, environment.clone(), &mut cache);
        assert_eq!(cache.textures.len(), 1, "undone, the map is read again");

        // A hidden part's stays, the very picture, for when it is shown.
        let read = cache.textures.values().next().unwrap().clone().expect("read");
        let is_kept = |cache: &MeshCache| cache.textures.values().next().is_some_and(|t| t.as_ref().is_some_and(|t| Arc::ptr_eq(t, &read)));
        bus.apply(&mut document, Command::set_visibility(ids[1], false)).unwrap();
        for _ in 0..2 {
            snapshot(&document, environment.clone(), &mut cache);
            assert!(is_kept(&cache), "the hidden part's map was let go");
        }
        bus.apply(&mut document, Command::set_visibility(ids[1], true)).unwrap();
        snapshot(&document, environment.clone(), &mut cache);
        assert!(is_kept(&cache), "shown again, the part's map was read again");
        bus.apply(&mut document, Command::DeleteNodes { nodes: vec![ids[1]] }).unwrap();
        snapshot(&document, environment, &mut cache);
        assert!(cache.textures.is_empty(), "the deleted part's map is still kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a part says of itself reaches its instance, for its material
    /// to read: its colour and its number, each part its own, undone as
    /// one step; and a number that is not one is refused.
    #[test]
    fn a_parts_colour_and_number_reach_its_instance() {
        use crate::tree::PartValues;
        use tequila_core::spectrum::Spectrum;
        let (mut document, mut bus, ids) = assembly(2);
        let environment = Arc::new(Environment::uniform(Spectrum::ONE));
        let said = |document: &SceneDocument| {
            let (scene, mapping) = snapshot(document, environment.clone(), &mut MeshCache::default());
            let of = |node: NodeId| {
                let instance = &scene.instances[mapping.instance_of(node).unwrap().0 as usize];
                (instance.colour, instance.number)
            };
            (of(ids[1]), of(ids[2]))
        };
        assert_eq!(said(&document), ((Spectrum::ONE, 0.0), (Spectrum::ONE, 0.0)), "white and nought until something is said");
        let red = Spectrum { r: 0.8, g: 0.1, b: 0.05 };
        bus.apply(&mut document, Command::set_values(ids[1], PartValues { colour: red, number: 3.0 })).unwrap();
        assert_eq!(said(&document), ((red, 3.0), (Spectrum::ONE, 0.0)));
        assert!(!document.tree.get(ids[1]).unwrap().values.is_default());
        bus.undo(&mut document).unwrap();
        assert!(document.tree.get(ids[1]).unwrap().values.is_default());
        let nonsense = PartValues { colour: red, number: f32::NAN };
        assert!(bus.apply(&mut document, Command::set_values(ids[1], nonsense)).is_err());
        assert!(bus.apply(&mut document, Command::set_values(NodeId(987_654), PartValues::default())).is_err());
    }

    /// A part made a shadow catcher is one to the renderers, as the floor
    /// is, in the floor's shadow colour, and marked as a part; a group made
    /// one makes every part under it one; and the floor is still the floor.
    #[test]
    fn a_part_made_a_shadow_catcher_is_one_to_the_renderers() {
        use crate::tree::Rays;
        let (mut document, mut bus, ids) = assembly(2);
        document.environment.ground.shadow_color = tequila_core::spectrum::Spectrum { r: 0.1, g: 0.0, b: 0.2 };
        let environment = Arc::new(Environment::uniform(tequila_core::spectrum::Spectrum::ONE));
        let catchers = |document: &SceneDocument| {
            let (scene, mapping) = snapshot(document, environment.clone(), &mut MeshCache::default());
            let of = |node: NodeId| scene.instances[mapping.instance_of(node).unwrap().0 as usize].shadow_catcher.clone();
            (of(ids[1]), of(ids[2]), scene.instances.iter().filter(|i| i.shadow_catcher.as_ref().is_some_and(|c| !c.part)).count())
        };
        let (first, second, floors) = catchers(&document);
        assert!(first.is_none() && second.is_none());

        bus.apply(&mut document, Command::set_rays(ids[1], Rays { catcher: true, ..Rays::default() })).unwrap();
        let (first, second, _) = catchers(&document);
        let first = first.expect("the part is a catcher");
        assert!(first.part && first.shadows && first.reflections == 0.0);
        assert_eq!(first.shadow_color, document.environment.ground.shadow_color);
        assert!(second.is_none(), "its neighbour is not");
        assert_eq!(catchers(&document).2, floors, "and the floor, where there is one, is still the only floor");

        bus.undo(&mut document).unwrap();
        assert!(catchers(&document).0.is_none());
        // On the group above them: every part under it.
        bus.apply(&mut document, Command::set_rays(ids[0], Rays { catcher: true, ..Rays::default() })).unwrap();
        let (first, second, _) = catchers(&document);
        assert!(first.is_some_and(|c| c.part) && second.is_some_and(|c| c.part));
    }

    /// Which rays see a part come from it and every group above it, and
    /// reach its instance; one undo puts them back.
    #[test]
    fn a_parts_rays_reach_its_instance_with_its_groups() {
        use crate::tree::Rays;
        let (mut document, mut bus, ids) = assembly(2);
        bus.apply(&mut document, Command::set_rays(ids[0], Rays { glossy: false, ..Rays::default() })).unwrap();
        bus.apply(&mut document, Command::set_rays(ids[1], Rays { shadow: false, holdout: true, ..Rays::default() })).unwrap();
        assert_eq!(document.tree.rays_of(ids[1]), Rays { glossy: false, shadow: false, holdout: true, ..Rays::default() });
        let (scene, mapping) = snapshot(&document, Arc::new(Environment::uniform(tequila_core::spectrum::Spectrum::ZERO)), &mut MeshCache::new());
        let first = &scene.instances[mapping.instance_of(ids[1]).unwrap().0 as usize];
        assert!(!first.seen_by_glossy && !first.casts_shadows && first.holdout && first.visible_to_camera && first.seen_by_diffuse);
        let second = &scene.instances[mapping.instance_of(ids[2]).unwrap().0 as usize];
        assert!(!second.seen_by_glossy && second.casts_shadows && !second.holdout, "the group's limit reaches every part under it");
        bus.undo(&mut document).unwrap();
        bus.undo(&mut document).unwrap();
        assert!(document.tree.rays_of(ids[1]).is_default());
    }

    /// A light's links become the instances under what they name: the
    /// product's parts, a group's, or every part but some; and a light kept
    /// to the product leaves the floor out, so it shadows nothing there.
    #[test]
    fn a_lights_links_name_the_instances_under_them() {
        use crate::lighting::{LightLinking, LightSettings};
        use tequila_render_core::light::LightLinks;
        let (mut document, mut bus, ids) = assembly(3);
        document.environment.ground.shadows = true;
        let linked = |document: &mut SceneDocument, bus: &mut CommandBus, links: LightLinking| {
            let settings = LightSettings { links: Some(links), ..LightSettings::default() };
            bus.apply(document, Command::AddLight { parent: None, name: "Strip".into(), settings: Box::new(settings) }).unwrap();
            let (scene, mapping) = snapshot(document, Arc::new(Environment::uniform(tequila_core::spectrum::Spectrum::ZERO)), &mut MeshCache::new());
            let parts: Vec<u32> = ids[1..].iter().filter_map(|&id| mapping.instance_of(id)).map(|i| i.0).collect();
            let links = scene.lights.lights().last().unwrap().links.clone();
            bus.undo(document).unwrap();
            (links, parts, scene.instances.len() as u32)
        };
        let (links, parts, count) = linked(&mut document, &mut bus, LightLinking { product: true, ..LightLinking::default() });
        assert_eq!(links, LightLinks::Only(parts.clone().into()));
        assert!(!links.lights(count - 1), "a light kept to the product lights the floor");
        let (links, parts, _) = linked(&mut document, &mut bus, LightLinking { nodes: vec![ids[2]], exclude: true, ..LightLinking::default() });
        assert!(!links.lights(parts[1]) && links.lights(parts[0]) && links.lights(parts[2]), "{links:?}");
        let (links, parts, _) = linked(&mut document, &mut bus, LightLinking { nodes: vec![ids[0]], ..LightLinking::default() });
        assert_eq!(links, LightLinks::Only(parts.into()), "a group stands for its parts");
    }

    /// A light's shadow links name instances the way its links do, and
    /// apart from them: kept to one part's shadow, it still lights them all.
    #[test]
    fn a_lights_shadow_links_name_the_instances_under_them() {
        use crate::lighting::{LightLinking, LightSettings};
        use tequila_render_core::light::LightLinks;
        let (mut document, mut bus, ids) = assembly(3);
        let settings = LightSettings { shadow_links: Some(LightLinking { nodes: vec![ids[2]], ..LightLinking::default() }), ..LightSettings::default() };
        bus.apply(&mut document, Command::AddLight { parent: None, name: "Key".into(), settings: Box::new(settings) }).unwrap();
        let (scene, mapping) = snapshot(&document, Arc::new(Environment::uniform(tequila_core::spectrum::Spectrum::ZERO)), &mut MeshCache::new());
        let light = scene.lights.lights().last().unwrap();
        let second = mapping.instance_of(ids[2]).unwrap().0;
        assert_eq!(light.shadow_links, LightLinks::Only(vec![second].into()));
        assert!(light.links.is_all(), "shadow links kept the light to some parts");
    }

    #[test]
    fn visible_bounds_cover_the_visible_parts_only() {
        let (mut document, mut bus, ids) = assembly(3);
        let full = visible_bounds(&document);
        assert!((full.max.x - 3.0).abs() < 1e-4, "bounds {full:?}");

        bus.apply(&mut document, Command::set_visibility(ids[3], false))
            .unwrap();
        let reduced = visible_bounds(&document);
        assert!(
            reduced.max.x < full.max.x,
            "hiding the far part did not shrink the bounds"
        );
    }
}

/// Read a texture file and build its pyramid, honouring the map role (§5.2).
///
/// Public for the library's thumbnails, which read a preset's pictures
/// without a document to hold them.
pub fn load_texture(source: &crate::textures::TextureSource) -> Option<Texture> {
    use tequila_texture::image::ColorSpace;

    // Numbers are read as numbers. `Image::load` removes the sRGB curve from
    // 8-bit files, and relabelling its result Raw left that decode in place:
    // every normal map leaned and every roughness map read low.
    let image = if source.effective_color_space() == ColorSpace::Raw {
        tequila_texture::image::Image::load_raw(&source.path).ok()?
    } else {
        tequila_texture::image::Image::load(&source.path).ok()?
    };
    // Kept, with their mipmaps, for as long as the document uses them: an
    // alpha that is opaque throughout is a quarter of that for nothing. The
    // pyramid keeps an 8-bit file's values as its bytes and a grey map as
    // one channel (`tequila_texture::level`): a 4K colour map, 268 MB as
    // floats, is 67 MB; a 4K roughness map 28 MB.
    let image = image.without_opaque_alpha();
    Some(Texture::from_linear(
        image,
        source.role,
        tequila_texture::projection::Mapping::default(),
    ))
}

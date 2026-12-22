//! What a live session holds of a scene, and hiding and showing parts in it.
//!
//! A snapshot leaves a hidden part out, so by its lists alone a scene with
//! one part hidden is another scene: every later instance, mesh and material
//! has moved up. It was translated again whole - 0.8 s on 2,000 parts - and
//! on a graphics card with memory of its own a new session was made for it
//! first. [`Held::plan`] reads which part is which
//! ([`SceneSnapshot::origins`]) and says how to get from the one scene to the
//! other with what the session has; [`Held::rearrange`] does it. The picture
//! is the one a translation of the new scene gives, down to its noise.
//!
//! A hidden part's object stays, shrunk to nothing where it stood. That is
//! what takes it out of a Cycles scene: an object with no size is left out
//! of the ray-tracing structure on every device, and lights nothing if it
//! glowed. An object made invisible to every ray is not: OptiX and MetalRT
//! have no empty visibility, and Cycles gives such an object a full one there.
//!
//! Where a hidden part is more than its own object - a floor, a piece of a
//! clear solid modelled as several parts, a liquid in its glass - and where
//! anything else changed with it, there is no plan, and the scene is
//! translated again as before.

use super::*;
use std::sync::Arc;
use tequila_core::ids::InstanceId;
use tequila_render_core::scene::{Instance, Mesh, Origin};
use tequila_render_core::shade::TextureTable;

/// The Cycles objects and shaders of a live session.
#[derive(Default)]
pub struct Held {
    /// By instance of the scene shown.
    pub objects: Vec<Option<Node>>,
    /// By material of the scene shown.
    pub shaders: Vec<Node>,
    /// The parts hidden since the scene was translated.
    hidden: HashMap<Origin, Hidden>,
    /// The shaders only hidden parts wear, by the material's key.
    spare: HashMap<u64, Spare>,
    /// The ground as it was sent. It is fitted to what is shown, and a
    /// ground of another size is this one scaled.
    ground: Option<Arc<Mesh>>,
}

/// A hidden part's object, and what it was made from.
struct Hidden {
    object: Node,
    /// The shader its mesh is bound to.
    shader: Node,
    mesh: Arc<Mesh>,
    instance: Instance,
}

struct Spare {
    shader: Node,
    look: Look<Arc<CompiledGraph>, Arc<BumpSource>, Material, TextureTable>,
}

/// What a material's shader is built from, held or borrowed.
pub(super) struct Look<P, B, M, T> {
    material: M,
    program: Option<P>,
    bump: Option<B>,
    textures: T,
}

pub(super) type LookOf<'a> = Look<&'a Arc<CompiledGraph>, &'a Arc<BumpSource>, &'a Material, &'a TextureTable>;

impl<'a> LookOf<'a> {
    pub(super) fn of(scene: &'a SceneSnapshot, index: usize) -> Option<LookOf<'a>> {
        Some(Look {
            material: scene.materials.get(index)?,
            program: scene.programs.get(index).and_then(|p| p.as_ref()),
            bump: scene.bumps.get(index).and_then(|b| b.as_ref()),
            textures: &scene.textures,
        })
    }

    /// Whether both build the same shader: the same parameters, program,
    /// bump, and pictures read.
    pub(super) fn same(&self, other: &LookOf) -> bool {
        let programs = match (self.program, other.program) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        // Every snapshot works a program's bump out anew, from the program
        // and its pictures: with those the same, so is the bump. By its
        // address alone, a scene with one bumped material in it was never
        // the same twice, and a part dragged in it was a new scene.
        let bumps = match (self.bump, other.bump) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || self.program.is_some(),
            (None, None) => true,
            _ => false,
        };
        self.material == other.material
            && programs
            && bumps
            && (std::ptr::eq(self.textures, other.textures)
                || other.program.is_none_or(|program| program.requirements.textures.iter().all(|id| self.textures.same_entry(other.textures, *id))))
    }

    /// Its own copy, holding only the pictures it reads.
    fn held(&self) -> Look<Arc<CompiledGraph>, Arc<BumpSource>, Material, TextureTable> {
        let mut textures = TextureTable::new();
        for id in self.program.iter().flat_map(|p| &p.requirements.textures) {
            if let Some(texture) = self.textures.get(*id) {
                textures.insert(*id, texture.clone());
            }
        }
        Look { material: self.material.clone(), program: self.program.cloned(), bump: self.bump.cloned(), textures }
    }
}

impl Spare {
    fn look(&self) -> LookOf<'_> {
        Look { material: &self.look.material, program: self.look.program.as_ref(), bump: self.look.bump.as_ref(), textures: &self.look.textures }
    }
}

/// Where what the new scene shows comes from: shown already, at this place
/// in the old scene, or hidden until now.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Source<K> {
    Shown(usize),
    Hidden(K),
}

/// How to get from the scene a session shows to one with parts hidden or
/// shown ([`Held::plan`]).
#[derive(Debug, PartialEq)]
pub struct Plan {
    /// By instance of the new scene.
    parts: Vec<Source<Origin>>,
    /// By material of the new scene.
    materials: Vec<Source<u64>>,
    /// The instances of the old scene the new one hides.
    hide: Vec<usize>,
    /// The materials of the new scene whose shaders are to be built again.
    changed: Vec<usize>,
    /// The ground, by its place in the new scene, and its size as a share
    /// of the one sent.
    ground: Option<(usize, f32)>,
}

impl Plan {
    /// Whether shaders are built again, which needs [`Session::can_reopen`].
    pub fn repaints(&self) -> bool {
        !self.changed.is_empty()
    }
}

impl Held {
    /// What a translation of `scene` made.
    pub fn of(scene: &SceneSnapshot, objects: Vec<Option<Node>>, shaders: Vec<Node>) -> Held {
        let ground = scene.instances.iter().find(|i| is_ground(i)).and_then(|i| scene.meshes.get(i.mesh.index())).cloned();
        Held { objects, shaders, ground, ..Held::default() }
    }

    /// Whether the session holds parts the scene it shows does not have.
    pub fn hides_parts(&self) -> bool {
        !self.hidden.is_empty()
    }

    /// How to show `new` where `old` is shown, when all that sets them apart
    /// is parts hidden, and hidden parts shown again; `None` when anything
    /// else does, or when the session does not have a part that is shown.
    pub fn plan(&self, old: &SceneSnapshot, new: &SceneSnapshot) -> Option<Plan> {
        let (was, is) = (old.origins()?, new.origins()?);
        if self.objects.len() != old.instances.len() || self.shaders.len() != old.materials.len() || !same_surroundings(old, new) {
            return None;
        }
        // Which parts a lamp lights, and casts the shadows of, is told to
        // Cycles by part as the scene is translated (`Builder::link_lights`).
        let lights = new.lights.lights();
        if lights.iter().any(|l| !l.links.is_all() || !l.shadow_links.is_all()) || (!lights.is_empty() && old.has_shadowless_parts() != new.has_shadowless_parts()) {
            return None;
        }

        // The materials, by their keys, and those the snapshot made up in
        // the order it did.
        let keyed: HashMap<u64, usize> = was.materials.iter().enumerate().filter_map(|(i, key)| Some(((*key)?, i))).collect();
        let mut made_up = (0..was.materials.len()).filter(|&i| was.materials[i].is_none());
        let mut material_at: Vec<Option<usize>> = vec![None; old.materials.len()];
        let mut materials = Vec::with_capacity(new.materials.len());
        let mut changed = Vec::new();
        for (index, key) in is.materials.iter().enumerate() {
            let source = match key {
                Some(key) => keyed.get(key).map_or(Source::Hidden(*key), |&i| Source::Shown(i)),
                None => Source::Shown(made_up.next()?),
            };
            let look = LookOf::of(new, index)?;
            let same = match source {
                Source::Shown(i) => {
                    material_at[i] = Some(index);
                    LookOf::of(old, i)?.same(&look)
                }
                Source::Hidden(key) => self.spare.get(&key)?.look().same(&look),
            };
            if !same {
                changed.push(index);
            }
            materials.push(source);
        }
        if made_up.next().is_some() || changed.iter().any(|&material| wears_a_joined_solid(new, material)) {
            return None;
        }
        let shader = |material: usize| match materials.get(material)? {
            Source::Shown(i) => self.shaders.get(*i).copied(),
            Source::Hidden(key) => self.spare.get(key).map(|spare| spare.shader),
        };

        // The parts, by what they are, and what is no part in its order.
        let places: HashMap<Origin, usize> = was.instances.iter().enumerate().filter_map(|(i, origin)| Some(((*origin)?, i))).collect();
        let mut others = (0..was.instances.len()).filter(|&i| was.instances[i].is_none());
        let mut place_of: Vec<Option<usize>> = vec![None; old.instances.len()];
        let mut parts = Vec::with_capacity(new.instances.len());
        let mut show = Vec::new();
        let mut ground = None;
        for (index, (instance, origin)) in new.instances.iter().zip(&is.instances).enumerate() {
            let mesh = new.meshes.get(instance.mesh.index())?;
            let place = match origin {
                Some(origin) => places.get(origin).copied(),
                None => Some(others.next()?),
            };
            if let Some(i) = place {
                let before = &old.instances[i];
                if !same_kind(before, instance)
                    || before.transform != instance.transform
                    || material_at.get(before.material.index()).copied().flatten() != Some(instance.material.index())
                {
                    return None;
                }
                if is_ground(instance) {
                    ground = Some((index, scale_from(self.ground.as_ref()?, mesh)?));
                } else if !same_mesh(old.meshes.get(before.mesh.index())?, mesh) {
                    return None;
                }
                place_of[i] = Some(index);
                parts.push(Source::Shown(i));
            } else {
                let origin = (*origin)?;
                let part = self.hidden.get(&origin)?;
                if !same_kind(&part.instance, instance) || instance.shadow_catcher.is_some() || !same_mesh(&part.mesh, mesh) || shader(instance.material.index()) != Some(part.shader) {
                    return None;
                }
                show.push(index);
                parts.push(Source::Hidden(origin));
            }
        }
        if others.next().is_some() {
            return None;
        }
        let hide: Vec<usize> = (0..place_of.len()).filter(|&i| place_of[i].is_none()).collect();
        for &i in &hide {
            // Hidden, not deleted, whose memory is to be let go; and with an
            // object of its own to hide.
            let hidden = was.instances[i].is_some_and(|origin| is.hidden.binary_search(&origin.part).is_ok());
            if !hidden || old.instances[i].shadow_catcher.is_some() || self.objects[i].is_none() {
                return None;
            }
        }
        if (hide.is_empty() && show.is_empty()) || !stand_alone(old, &hide) || !stand_alone(new, &show) {
            return None;
        }
        // The rest are the solids they were, whatever went or came.
        if old.has_transmissive() || new.has_transmissive() {
            let solid = |scene: &SceneSnapshot, i: usize| scene.solid(InstanceId(i as u32)).index();
            if place_of.iter().enumerate().any(|(i, place)| place.is_some_and(|place| place_of.get(solid(old, i)).copied().flatten() != Some(solid(new, place)))) {
                return None;
            }
        }
        Some(Plan { parts, materials, hide, changed, ground })
    }

    /// Carry out `plan`, made for these two scenes. `Ok(false)` when the
    /// Cycles library cannot, and nothing was changed; after an error the
    /// scene is to be translated again.
    #[allow(clippy::too_many_arguments)]
    pub fn rearrange(
        &mut self,
        session: &mut Session,
        old: &SceneSnapshot,
        new: &SceneSnapshot,
        plan: &Plan,
        images: &mut Images,
        light_materials: bool,
        shadow_glass: tequila_render_core::settings::ShadowGlass,
    ) -> Result<bool, String> {
        let gone = || "a hidden part's object is gone".to_string();
        let after = self.after(old, plan).ok_or_else(gone)?;
        if !plan.changed.is_empty() && !update_materials(session, new, &after.shaders, &plan.changed, images, light_materials, shadow_glass)? {
            return Ok(false);
        }
        for ((instance, source), object) in new.instances.iter().zip(&plan.parts).zip(&after.objects) {
            let Some(object) = *object else { continue };
            let renumbered = match source {
                Source::Shown(i) => old.instances[*i].id != instance.id,
                Source::Hidden(_) => {
                    place(session, object, &(Y_UP_TO_Z_UP * instance.transform.matrix), instance)?;
                    true
                }
            };
            // Its number, which the picture's objects and Object Info's
            // Random go by, is its place among the parts shown.
            if renumbered {
                number(session, object, instance)?;
            }
        }
        if let Some((index, scale)) = plan.ground {
            if let Some(object) = after.objects[index] {
                let instance = &new.instances[index];
                place(session, object, &(Y_UP_TO_Z_UP * instance.transform.matrix * Mat4::scale(Vec3::splat(scale))), instance)?;
            }
        }
        for &i in &plan.hide {
            if let Some(object) = self.objects[i] {
                session.set_transform(object, "tfm", &shrunk(&rows(&(Y_UP_TO_Z_UP * old.instances[i].transform.matrix))))?;
            }
        }
        self.settle(old, plan, after).ok_or_else(gone)?;
        Ok(true)
    }

    /// The objects and shaders of the scene `plan` leads to, of `old`'s and
    /// of what is hidden.
    fn after(&self, old: &SceneSnapshot, plan: &Plan) -> Option<Shown> {
        if self.objects.len() != old.instances.len() || self.shaders.len() != old.materials.len() {
            return None;
        }
        Some(Shown {
            objects: plan
                .parts
                .iter()
                .map(|source| match source {
                    Source::Shown(i) => Some(self.objects[*i]),
                    Source::Hidden(origin) => self.hidden.get(origin).map(|part| Some(part.object)),
                })
                .collect::<Option<_>>()?,
            shaders: plan
                .materials
                .iter()
                .map(|source| match source {
                    Source::Shown(i) => Some(self.shaders[*i]),
                    Source::Hidden(key) => self.spare.get(key).map(|spare| spare.shader),
                })
                .collect::<Option<_>>()?,
        })
    }

    /// Hold what the session holds once `plan` is carried out.
    fn settle(&mut self, old: &SceneSnapshot, plan: &Plan, after: Shown) -> Option<()> {
        let was = old.origins()?;
        for source in &plan.parts {
            if let Source::Hidden(origin) = source {
                self.hidden.remove(origin);
            }
        }
        for &i in &plan.hide {
            let (origin, instance) = (was.instances[i]?, old.instances[i].clone());
            let (mesh, shader) = (old.meshes.get(instance.mesh.index())?.clone(), *self.shaders.get(instance.material.index())?);
            self.hidden.insert(origin, Hidden { object: self.objects[i]?, shader, mesh, instance });
        }
        // The shaders only hidden parts wear now, and those worn again.
        let mut worn = vec![false; self.shaders.len()];
        for source in &plan.materials {
            match source {
                Source::Shown(i) => worn[*i] = true,
                Source::Hidden(key) => {
                    self.spare.remove(key);
                }
            }
        }
        for i in (0..worn.len()).filter(|&i| !worn[i]) {
            let (key, look) = (was.materials[i]?, LookOf::of(old, i)?.held());
            self.spare.insert(key, Spare { shader: self.shaders[i], look });
        }
        self.objects = after.objects;
        self.shaders = after.shaders;
        Some(())
    }
}

/// The objects and shaders of a scene shown, as [`Held`] has them.
struct Shown {
    objects: Vec<Option<Node>>,
    shaders: Vec<Node>,
}

/// The floor under the scene, as against a part made a catcher.
fn is_ground(instance: &Instance) -> bool {
    instance.shadow_catcher.is_some_and(|c| !c.part)
}

/// Whether two instances of one part go to Cycles alike, wherever they are.
fn same_kind(a: &Instance, b: &Instance) -> bool {
    // How a floor's reflection fades follows the height of what is shown,
    // and is the viewport's own to draw: Cycles is told nothing of it.
    let catcher = |i: &Instance| i.shadow_catcher.map(|c| tequila_render_core::scene::ShadowCatcher { reflection_fade: None, ..c });
    a.visible_to_camera == b.visible_to_camera
        && a.casts_shadows == b.casts_shadows
        && a.seen_by_diffuse == b.seen_by_diffuse
        && a.seen_by_glossy == b.seen_by_glossy
        && a.seen_by_transmission == b.seen_by_transmission
        && a.holdout == b.holdout
        && a.light_proxy == b.light_proxy
        && a.colour == b.colour
        && a.number == b.number
        && catcher(a) == catcher(b)
}

/// The same mesh, or one made again alike: a displaced part's, or a part's
/// fur, is let go while it is hidden.
fn same_mesh(a: &Arc<Mesh>, b: &Arc<Mesh>) -> bool {
    Arc::ptr_eq(a, b) || a.same_as(b)
}

/// How many times `sent` the size of `now` is, when that is all that sets
/// the two apart.
fn scale_from(sent: &Arc<Mesh>, now: &Arc<Mesh>) -> Option<f32> {
    if Arc::ptr_eq(sent, now) {
        return Some(1.0);
    }
    let reach = |mesh: &Mesh| mesh.positions.iter().fold(0.0f32, |m, p| m.max(p.x.abs()).max(p.y.abs()).max(p.z.abs()));
    let (from, to) = (reach(sent), reach(now));
    let scale = to / from;
    let close = to * 1e-6;
    (from > 0.0
        && to > 0.0
        && scale.is_finite()
        && sent.indices == now.indices
        && sent.normals == now.normals
        && sent.uvs == now.uvs
        && sent.positions.len() == now.positions.len()
        && sent.positions.iter().zip(&now.positions).all(|(a, b)| {
            let off = *a * scale - *b;
            off.x.abs() <= close && off.y.abs() <= close && off.z.abs() <= close
        }))
    .then_some(scale)
}

/// Whether none of `parts` has a say in how another part goes to Cycles: a
/// piece of a clear solid does (`solids`), and a clear part that meets
/// another (`media`).
fn stand_alone(scene: &SceneSnapshot, parts: &[usize]) -> bool {
    if parts.is_empty() {
        return true;
    }
    let mut pieces: HashMap<InstanceId, usize> = HashMap::new();
    if scene.has_transmissive() {
        for index in 0..scene.instances.len() {
            *pieces.entry(scene.solid(InstanceId(index as u32))).or_default() += 1;
        }
    }
    parts.iter().all(|&i| pieces.get(&scene.solid(InstanceId(i as u32))).is_none_or(|&n| n < 2)) && !crate::media::any_may_meet(scene, parts)
}

/// Put `object`, which is `instance`'s, where `matrix` says, with what else
/// follows from its place.
fn place(session: &mut Session, object: Node, matrix: &Mat4, instance: &Instance) -> Result<(), String> {
    session.set_transform(object, "tfm", &rows(matrix))?;
    session.set_float3(object, "color", object_colour(instance))
}

/// `matrix` with no size: every point of the object where its origin is.
fn shrunk(matrix: &[f32; 12]) -> [f32; 12] {
    std::array::from_fn(|i| if i % 4 == 3 { matrix[i] } else { 0.0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_materials::material_type::{MaterialType, Param};
    use tequila_scene::command::Command;
    use tequila_scene::demo::{document_of, studio_environment, uv_sphere};
    use tequila_scene::lighting::{LightLinking, LightSettings};
    use tequila_scene::material::MaterialDefinition;
    use tequila_scene::snapshot::{snapshot, MeshCache};
    use tequila_scene::tree::NodeId;
    use tequila_scene::{CommandBus, SceneDocument};

    /// The parts of [`Bench::new`], in the order they are in.
    const RED: usize = 0;
    const GOLD: usize = 1;
    const GLASS: usize = 2;
    const FAR: usize = 3;

    /// A document edited step by step and what a session would hold of it,
    /// without a session: its objects and shaders are numbers.
    struct Bench {
        document: SceneDocument,
        bus: CommandBus,
        cache: MeshCache,
        environment: Arc<tequila_render_core::environment::Environment>,
        parts: Vec<NodeId>,
        shown: SceneSnapshot,
        held: Held,
    }

    fn glass() -> Material {
        Material { transmission_weight: 1.0, transmission_depth: 0.2, ..Material::plastic(Spectrum::ONE, 0.0) }
    }

    fn ball(radius: f32, x: f32, material: usize) -> (Mesh, tequila_core::math::Transform, usize) {
        (uv_sphere(radius, 12, 8), tequila_core::math::Transform::translation(vec3(x, radius, 0.0)), material)
    }

    impl Bench {
        /// A red ball, a gold one and a glass one in a row, and another red
        /// one far off, which the floor is fitted around.
        fn new() -> Bench {
            let materials = vec![
                MaterialDefinition::new("Red", MaterialType::Plastic, Material::plastic(Spectrum { r: 0.7, g: 0.1, b: 0.1 }, 0.3)),
                MaterialDefinition::new("Gold", MaterialType::Metal, Material::metal(tequila_materials::fresnel::metals::GOLD, 0.1)),
                MaterialDefinition::new("Glass", MaterialType::Glass, glass()),
            ];
            Bench::of(document_of(materials, &[ball(0.5, 0.0, 0), ball(0.5, 1.5, 1), ball(0.5, 3.0, 2), ball(0.5, 9.0, 0)]))
        }

        fn of(document: SceneDocument) -> Bench {
            let parts = document.tree.iter().filter(|n| n.mesh().is_some()).map(|n| n.id).collect();
            let environment = Arc::new(studio_environment());
            let mut cache = MeshCache::new();
            let shown = snapshot(&document, environment.clone(), &mut cache).0;
            let mut bench = Bench { document, bus: CommandBus::new(), cache, environment, parts, held: Held::default(), shown };
            bench.translated();
            bench
        }

        /// As a whole translation of what is shown leaves it.
        fn translated(&mut self) {
            let node = |n: usize| Node(std::ptr::without_provenance_mut(n));
            let objects = self.shown.instances.iter().enumerate().map(|(i, instance)| (!instance.light_proxy).then(|| node(i + 1))).collect();
            let shaders = (0..self.shown.materials.len()).map(|i| node(1000 + i)).collect();
            self.held = Held::of(&self.shown, objects, shaders);
        }

        fn run(&mut self, command: Command) {
            self.bus.apply(&mut self.document, command).expect("the edit");
        }

        fn see(&mut self, parts: &[usize], shown: bool) {
            self.run(Command::set_visibility_of(parts.iter().map(|&i| self.parts[i]), shown));
        }

        fn scene(&mut self) -> SceneSnapshot {
            self.cache.refit();
            snapshot(&self.document, self.environment.clone(), &mut self.cache).0
        }

        /// The document's scene now, reached in place: `None` when it is not.
        fn reach(&mut self) -> Option<Plan> {
            let new = self.scene();
            let plan = self.held.plan(&self.shown, &new)?;
            let after = self.held.after(&self.shown, &plan).expect("the plan names what is held");
            self.held.settle(&self.shown, &plan, after).expect("the plan is of these scenes");
            self.shown = new;
            Some(plan)
        }

        /// The object of the part `part` of the document, where it is shown.
        fn object(&self, part: usize) -> Option<Node> {
            let origins = self.shown.origins().expect("a document's scene");
            let at = origins.instances.iter().position(|origin| *origin == Some(Origin { part: self.parts[part].0, fibres: false }))?;
            self.held.objects[at]
        }
    }

    /// A part hidden, shown and either undone: each is a plan, the objects of
    /// the others stay theirs whatever place they have in the scene, and the
    /// part comes back as the object it was.
    #[test]
    fn a_part_hidden_and_shown_keeps_every_object() {
        let mut bench = Bench::new();
        let objects: Vec<_> = (0..4).map(|part| bench.object(part)).collect();
        let shaders = bench.held.shaders.clone();
        for hidden in [RED, GOLD, GLASS] {
            bench.see(&[hidden], false);
            let plan = bench.reach().expect("a part hidden translates the scene again");
            assert_eq!(plan.hide.len(), 1);
            assert!(!plan.repaints(), "a part hidden builds shaders again");
            for part in 0..4 {
                assert_eq!(bench.object(part), if part == hidden { None } else { objects[part] }, "part {part} with {hidden} hidden");
            }
            assert!(bench.held.hides_parts());
            assert!(bench.bus.undo(&mut bench.document).expect("undone").is_some());
            bench.reach().expect("undoing it translates the scene again");
            assert!(bench.bus.redo(&mut bench.document).expect("done again").is_some());
            bench.reach().expect("doing it again translates the scene again");
            bench.see(&[hidden], true);
            bench.reach().expect("a part shown again translates the scene again");
            assert_eq!((0..4).map(|part| bench.object(part)).collect::<Vec<_>>(), objects);
            assert_eq!(bench.held.shaders, shaders);
            assert!(!bench.held.hides_parts());
        }
        // Several at once, and one shown as another is hidden.
        bench.see(&[RED, GLASS], false);
        bench.reach().expect("two parts hidden");
        let states = vec![(bench.parts[RED], true), (bench.parts[GOLD], false)];
        bench.run(Command::SetVisibility { states });
        bench.reach().expect("one shown as another is hidden");
        assert_eq!((0..4).map(|part| bench.object(part)).collect::<Vec<_>>(), vec![objects[RED], None, None, objects[FAR]]);
    }

    /// The floor is fitted to what is shown: with the part at the edge
    /// hidden it is a smaller one, which is the one sent, scaled, and at
    /// its own size again once the part is back.
    #[test]
    fn a_floor_fitted_again_is_the_one_sent_scaled() {
        let mut bench = Bench::new();
        let extent = |scene: &SceneSnapshot| scene.meshes[scene.instances.last().expect("the floor").mesh.index()].positions[1].x;
        let sent = extent(&bench.shown);
        bench.see(&[FAR], false);
        let (index, scale) = bench.reach().expect("the part at the edge hidden").ground.expect("a floor");
        assert!(is_ground(&bench.shown.instances[index]));
        assert!(scale < 0.9, "the floor was not fitted again, so this proves nothing");
        assert!((sent * scale - extent(&bench.shown)).abs() < sent * 1e-6);
        // Another change while it is scaled is measured from the one sent.
        bench.see(&[GOLD], false);
        let (_, again) = bench.reach().expect("another part hidden").ground.expect("a floor");
        assert!((sent * again - extent(&bench.shown)).abs() < sent * 1e-6);
        bench.see(&[FAR, GOLD], true);
        assert_eq!(bench.reach().expect("both shown").ground.map(|(_, scale)| scale), Some(1.0));
    }

    /// A material changed while the only part wearing it was hidden is built
    /// again as the part comes back, in the shader its mesh has; one
    /// changed on another part meanwhile is that part's as well.
    #[test]
    fn a_material_changed_while_its_part_was_hidden_is_built_again() {
        let mut bench = Bench::new();
        let gold = bench.document.tree.get(bench.parts[GOLD]).and_then(|n| n.material).expect("a material");
        let shader = bench.held.shaders[bench.shown.instances[GOLD].material.index()];
        bench.see(&[GOLD], false);
        bench.reach().expect("the gold ball hidden");
        assert!(!bench.held.shaders.contains(&shader), "a shader nothing shown wears is among those worn");
        let duller = MaterialDefinition::new("Gold", MaterialType::Metal, Material::metal(tequila_materials::fresnel::metals::GOLD, 0.6));
        bench.run(Command::SetGraph { material: gold, graph: Box::new(duller.graph) });
        // Nothing shown wears it, so nothing shown changed.
        let new = bench.scene();
        assert!(only_moved(&bench.shown, &new));
        bench.shown = new;
        bench.see(&[GOLD], true);
        let plan = bench.reach().expect("the gold ball shown");
        let worn = bench.shown.instances[GOLD].material.index();
        assert_eq!(plan.changed, vec![worn]);
        assert_eq!(bench.held.shaders[worn], shader);
    }

    /// What is more than parts hidden and shown is a new scene, as it was: a
    /// part deleted, whose memory is to be let go; one moved or a lamp
    /// changed in the same step; a part the session never had.
    #[test]
    fn more_than_a_part_hidden_is_a_new_scene() {
        let mut bench = Bench::new();
        bench.run(Command::DeleteNodes { nodes: vec![bench.parts[GOLD]] });
        assert_eq!(bench.reach(), None, "a deleted part was taken for a hidden one");

        let mut bench = Bench::new();
        bench.see(&[RED], false);
        bench.run(Command::set_transform(bench.parts[GOLD], tequila_core::math::Transform::translation(vec3(1.5, 2.0, 0.0))));
        assert_eq!(bench.reach(), None, "a part moved was left where it was");

        let mut bench = Bench::new();
        bench.see(&[RED], false);
        bench.run(Command::AddLight { parent: None, name: "Lamp".into(), settings: Box::default() });
        assert_eq!(bench.reach(), None, "a new lamp was left out");

        // Hidden before the scene was translated: there is no object of it.
        let mut bench = Bench::new();
        bench.see(&[RED], false);
        bench.shown = bench.scene();
        bench.translated();
        bench.see(&[RED], true);
        assert_eq!(bench.reach(), None, "a part the session does not have was shown");

        // A scene made by hand says nothing of what its parts are.
        let scene = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
        let mut fewer = scene.clone();
        fewer.instances.pop();
        let held = Held::of(&scene, vec![None; scene.instances.len()], vec![Node(std::ptr::null_mut()); scene.materials.len()]);
        assert_eq!(held.plan(&scene, &fewer), None);
    }

    /// Lamps that light only some parts name them by their places in the
    /// scene, and Cycles is told of each part's as the scene is translated.
    #[test]
    fn a_lamp_linked_to_parts_is_a_new_scene() {
        for linked in [false, true] {
            let mut bench = Bench::new();
            let links = linked.then(|| LightLinking { nodes: vec![bench.parts[FAR]], ..Default::default() });
            bench.run(Command::AddLight { parent: None, name: "Lamp".into(), settings: Box::new(LightSettings { links, ..Default::default() }) });
            bench.shown = bench.scene();
            bench.translated();
            bench.see(&[GOLD], false);
            assert_eq!(bench.reach().is_some(), !linked, "a lamp, linked: {linked}");
        }
    }

    /// A liquid in its glass goes to Cycles with what it meets there
    /// (`media`), so neither can go without the other being sent again; a
    /// clear part that meets no other can.
    #[test]
    fn a_clear_part_in_another_is_a_new_scene() {
        let clear = |name: &str| MaterialDefinition::new(name, MaterialType::Glass, glass());
        for (inside, x) in [(true, 0.0), (false, 1.5)] {
            let mut bench = Bench::of(document_of(vec![clear("Glass"), clear("Liquid")], &[ball(0.5, 0.0, 0), ball(0.3, x, 1)]));
            bench.see(&[1], false);
            assert_eq!(bench.reach().is_some(), !inside, "a clear part inside another: {inside}");
        }
    }

    /// Every snapshot works a material's bump out anew. That is no change to
    /// the material: with one in the scene, a part hidden built its shader
    /// again, and a part dragged translated the whole scene at each step.
    #[test]
    fn a_bumped_material_is_the_same_one_in_the_next_scene() {
        let mut bench = Bench::new();
        let red = bench.document.tree.get(bench.parts[RED]).and_then(|n| n.material).expect("a material");
        let grain = tequila_texture::procedural::Procedural::Scratches { frequency: 40.0, width: 0.1, density: 0.5, spread: 0.1 };
        bench.run(Command::SetParameterProcedural { material: red, param: Param::Bump, procedural: Some(Box::new(grain)), seed: 1 });
        bench.shown = bench.scene();
        bench.translated();
        assert!(bench.shown.bumps.iter().flatten().next().is_some(), "nothing is bumped, so this proves nothing");
        let again = bench.scene();
        assert!(only_moved(&bench.shown, &again), "the same scene was taken for a new one");
        bench.see(&[GOLD], false);
        assert!(!bench.reach().expect("a part hidden").repaints(), "a bump nobody touched was built again");
    }
}

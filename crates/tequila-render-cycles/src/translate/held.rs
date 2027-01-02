//! What a live session holds of a scene, and changing it in place: parts
//! hidden and shown, deleted and imported, or given another material or
//! another shape; lamps added, moved, dimmed and taken away; and the
//! environment turned, dimmed or changed for another.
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
//! A deleted part is hidden the same way, and comes back at once if the
//! delete is undone. Taken out of Cycles' scene, its mesh would move every
//! later mesh up, and OptiX builds the ray-tracing structure of each mesh
//! that moved again: 0.6 s for 2,000 parts. A new part goes in behind all
//! there is, which moves nothing, and is all that is sent. A part in another
//! material, or whose mesh changed, is a new part in the old one's place, as
//! Cycles binds shaders to meshes.
//!
//! What no longer comes back is still on the device, so there is a limit to
//! it ([`Held::may_leave`]). Past it there is no plan, and translating the
//! scene again lets go of it.
//!
//! The lamps are Cycles lights given other settings ([`lamps`]), and the
//! world is its shader built again. A lamp the camera sees has a stand-in
//! among the instances, which Cycles is never sent: it draws the light.
//!
//! Where a part that comes, goes or moves is more than its own object - a
//! floor, a piece of a clear solid modelled as several parts, a liquid in its
//! glass - and where lamps light or shadow only some of the parts, there is
//! no plan, and the scene is translated again as before.

use super::*;
use std::sync::Arc;
use tequila_core::ids::InstanceId;
use tequila_render_core::integrator::floor_light;
use tequila_render_core::scene::{Instance, Mesh, Origin};
use tequila_render_core::shade::TextureTable;

/// How wide a map Cycles samples a changing environment by: a sun half a
/// degree across still has a point of it to itself.
const QUICK_MAP: i32 = 1024;

/// The Cycles objects and shaders of a live session.
#[derive(Default)]
pub struct Held {
    /// By instance of the scene shown.
    pub objects: Vec<Option<Node>>,
    /// By material of the scene shown.
    pub shaders: Vec<Node>,
    /// By instance of the scene shown: its Cycles mesh, where another part
    /// of the same mesh and material can wear it ([`Translation::meshes`]).
    meshes: Vec<Option<Node>>,
    /// The parts hidden or deleted since the scene was translated.
    hidden: HashMap<Origin, Hidden>,
    /// How much of the session is parts that cannot come back, others being
    /// in their place: what [`weight`] says of each.
    left: usize,
    /// The shaders only hidden parts wear, by the material's key.
    spare: HashMap<u64, Spare>,
    /// The ground as it was sent. It is fitted to what is shown, and a
    /// ground of another size is this one scaled.
    ground: Option<Arc<Mesh>>,
    lamps: lamps::Lamps,
    world: Option<World>,
    /// The ground's shader, which has the light on it ([`floor`]).
    floor: Option<floor::Floor>,
    /// What glass shows behind the scene ([`backdrop`]).
    backdrop: backdrop::Behind,
    /// The height the floor's own rays start below, as the shaders have it,
    /// and the light thrown on the floor ([`thrown`]).
    floor_line: Option<f32>,
    sheet: Option<thrown::Sheet>,
    /// Whether the floor is told of that light at all.
    told: bool,
    /// Whether the environment is sampled by the quick map
    /// ([`Held::sample_environment`]).
    quick: bool,
    /// Whether frames of the scene shown come with the background left out,
    /// for Tequila's to go under them ([`Translation::background_under`]).
    pub background_under: bool,
}

/// A hidden or deleted part's object, and what it was made from.
struct Hidden {
    object: Node,
    cycles_mesh: Option<Node>,
    deleted: bool,
    /// The shader its mesh is bound to.
    shader: Node,
    mesh: Arc<Mesh>,
    instance: Instance,
}

struct Spare {
    shader: Node,
    /// [`Held::floor_line`] as it was built.
    floor_line: Option<f32>,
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
/// in the old scene; hidden until now; or nothing the session has.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Source<K> {
    Shown(usize),
    Hidden(K),
    New,
    /// Nothing of Cycles': a lamp's stand-in, and what it wears.
    StandIn,
}

/// How to get from the scene a session shows to one with other parts
/// ([`Held::plan`]).
#[derive(Debug, PartialEq)]
pub struct Plan {
    /// By instance of the new scene.
    parts: Vec<Source<Origin>>,
    /// By material of the new scene.
    materials: Vec<Source<u64>>,
    /// The instances of the old scene the new one hides.
    hide: Vec<usize>,
    /// Those of parts it does not have.
    delete: Vec<usize>,
    /// Those of parts it has otherwise, each made again as a new one.
    replace: Vec<usize>,
    /// The parts shown before in another place, by instance of the new scene.
    moved: Vec<usize>,
    /// The materials of the new scene whose shaders are to be built again.
    changed: Vec<usize>,
    /// The ground, by its place in the new scene, and its size as a share
    /// of the one sent.
    ground: Option<(usize, f32)>,
    /// The parts hidden or deleted that come back otherwise, and so not as
    /// the objects held of them.
    outdated: Vec<Origin>,
    /// [`Held::left`] afterwards.
    left: usize,
    /// Whether the lamps are others, and whether the world is.
    lamps: bool,
    world: bool,
    /// The ground, by its place in the new scene, where the light on it is
    /// other and reflections see that ([`floor`]).
    relit: Option<usize>,
    /// [`Held::floor_line`] afterwards.
    floor_line: Option<f32>,
}

impl Plan {
    /// Whether anything is sent that the session does not have.
    fn makes(&self) -> bool {
        self.parts.contains(&Source::New) || self.materials.contains(&Source::New)
    }

    /// Whether shaders are built again, which needs [`Session::can_reopen`].
    pub fn repaints(&self) -> bool {
        !self.changed.is_empty() || self.world || self.relit.is_some()
    }

    /// Whether the environment, or what is behind the scene, is another.
    pub fn changes_the_environment(&self) -> bool {
        self.world
    }
}

impl Held {
    /// What a translation of `scene` made.
    pub fn of(scene: &SceneSnapshot, made: &Translation) -> Held {
        Held {
            objects: made.objects.clone(),
            meshes: made.meshes.clone(),
            shaders: made.shaders.clone(),
            ground: scene.instances.iter().find(|i| is_ground(i)).and_then(|i| scene.meshes.get(i.mesh.index())).cloned(),
            lamps: made.lamps.clone(),
            world: made.world,
            floor: made.floor.clone(),
            backdrop: made.backdrop,
            floor_line: made.floor_line,
            told: made.told,
            background_under: made.background_under,
            ..Held::default()
        }
    }

    /// Have the environment sampled by a quick map while it is being
    /// changed, and by Cycles' own again once the view is not `moving`.
    ///
    /// Cycles looks for the environment's bright places in a map of it, made
    /// again at every change: 4096 across, or as wide as the environment's
    /// picture where that is wider, which took 0.12 s of each step of a
    /// slider, and 0.65 s for a picture 8192 across. One 1024 across takes
    /// 0.01 s. It finds the same light, in up to a quarter more grain for a
    /// picture with the sun in it, which a moving picture has more of anyway
    /// and a still one should not.
    pub fn sample_environment(&mut self, session: &mut Session, changed: bool, moving: bool) -> Result<(), String> {
        let quick = moving && (changed || self.quick);
        if let Some(world) = self.world.filter(|_| quick != self.quick) {
            session.set_int(world.light, "map_resolution", if quick { QUICK_MAP } else { 0 })?;
            self.quick = quick;
        }
        Ok(())
    }

    /// Whether the session holds parts the scene it shows does not have.
    pub fn hides_parts(&self) -> bool {
        !self.hidden.is_empty() || self.left > 0
    }

    /// How to show `new` where `old` is shown, when all that sets them apart
    /// is parts - hidden, shown again, deleted, new, moved, or in another
    /// material or shape - and lamps, and the world and the background round
    /// them. A plan of nothing when nothing does, as after a step
    /// undone and done again, which rebuilds the snapshot. `None` when anything
    /// else does, when one of those parts is more than its own object, or when
    /// too much would be left behind.
    pub fn plan(&self, old: &SceneSnapshot, new: &SceneSnapshot) -> Option<Plan> {
        let (was, is) = (old.origins()?, new.origins()?);
        if self.objects.len() != old.instances.len()
            || self.meshes.len() != old.instances.len()
            || self.shaders.len() != old.materials.len()
        {
            return None;
        }
        // With the first glass that spreads light into its colours, or without
        // the last, all clear glass is another (`rainbow`).
        if old.has_dispersion() != new.has_dispersion() {
            return None;
        }
        let (relit, world) = (!same_lamps(old, new), !same_world(old, new));
        if world && self.world.is_none() {
            return None;
        }
        // Which parts a lamp lights, and casts the shadows of, is told to
        // Cycles by part as the scene is translated (`Builder::link_lights`).
        let lights = new.lights.lights();
        let linked = |scene: &SceneSnapshot| scene.lights.lights().iter().any(|l| !l.links.is_all() || !l.shadow_links.is_all());
        if linked(old) || linked(new) || (!lights.is_empty() && (old.has_shadowless_parts() != new.has_shadowless_parts() || relit && new.has_shadowless_parts())) {
            return None;
        }

        // The materials, by their keys, and those the snapshot made up in
        // the order it did, but for the lamps' stand-ins'.
        let stand_ins = |scene: &SceneSnapshot| -> std::collections::HashSet<usize> {
            scene.instances.iter().filter(|i| i.light_proxy).map(|i| i.material.index()).collect()
        };
        let (were_stand_ins, are_stand_ins) = (stand_ins(old), stand_ins(new));
        let keyed: HashMap<u64, usize> = was.materials.iter().enumerate().filter_map(|(i, key)| Some(((*key)?, i))).collect();
        let mut made_up = (0..was.materials.len()).filter(|&i| was.materials[i].is_none() && !were_stand_ins.contains(&i));
        let mut material_at: Vec<Option<usize>> = vec![None; old.materials.len()];
        let mut materials = Vec::with_capacity(new.materials.len());
        let mut changed = Vec::new();
        for (index, key) in is.materials.iter().enumerate() {
            let source = match key {
                None if are_stand_ins.contains(&index) => Source::StandIn,
                Some(key) => match keyed.get(key) {
                    Some(&i) => Source::Shown(i),
                    None if self.spare.contains_key(key) => Source::Hidden(*key),
                    None => Source::New,
                },
                None => made_up.next().map_or(Source::New, Source::Shown),
            };
            let look = LookOf::of(new, index)?;
            let same = match source {
                Source::Shown(i) => {
                    material_at[i] = Some(index);
                    LookOf::of(old, i)?.same(&look)
                }
                Source::Hidden(key) => self.spare.get(&key)?.look().same(&look),
                Source::New | Source::StandIn => true,
            };
            if !same {
                changed.push(index);
            }
            materials.push(source);
        }
        if made_up.next().is_some() {
            return None;
        }
        // Where the floor is, which the shaders that keep light from its own
        // rays go by.
        let floor_line = self.floor_line_in(new);
        for (index, source) in materials.iter().enumerate() {
            let built_for = match source {
                Source::Shown(_) => self.floor_line,
                Source::Hidden(key) => self.spare.get(key)?.floor_line,
                Source::New | Source::StandIn => continue,
            };
            if built_for != floor_line && !changed.contains(&index) && thrown::apart(new, index) {
                changed.push(index);
            }
        }
        if changed.iter().any(|&material| wears_a_joined_solid(new, material)) {
            return None;
        }
        let shader = |material: usize| match materials.get(material)? {
            Source::Shown(i) => self.shaders.get(*i).copied(),
            Source::Hidden(key) => self.spare.get(key).map(|spare| spare.shader),
            Source::New | Source::StandIn => None,
        };

        // The parts, by what they are, and what is no part in its order.
        let places: HashMap<Origin, usize> = was.instances.iter().enumerate().filter_map(|(i, origin)| Some(((*origin)?, i))).collect();
        let mut others = (0..was.instances.len()).filter(|&i| was.instances[i].is_none() && !old.instances[i].light_proxy);
        let mut place_of: Vec<Option<usize>> = vec![None; old.instances.len()];
        let mut parts = Vec::with_capacity(new.instances.len());
        // By instance of the new scene: hidden parts shown, parts made, and
        // parts moved; of the old, the parts made again; and hidden parts
        // that are shown otherwise than they were hidden.
        let (mut show, mut make, mut moved) = (Vec::new(), Vec::new(), Vec::new());
        let (mut replace, mut given_up) = (Vec::new(), Vec::new());
        let (mut ground, mut resized) = (None, false);
        for (index, (instance, origin)) in new.instances.iter().zip(&is.instances).enumerate() {
            if instance.light_proxy {
                parts.push(Source::StandIn);
                continue;
            }
            let mesh = new.meshes.get(instance.mesh.index())?;
            let place = match origin {
                Some(origin) => places.get(origin).copied(),
                None => Some(others.next()?),
            };
            if let Some(i) = place {
                let before = &old.instances[i];
                let still = before.transform == instance.transform;
                let mut alike = same_kind(before, instance) && material_at.get(before.material.index()).copied().flatten() == Some(instance.material.index());
                if is_ground(instance) {
                    ground = Some((index, scale_from(self.ground.as_ref()?, mesh)?));
                    resized = !same_mesh(old.meshes.get(before.mesh.index())?, mesh);
                } else {
                    alike = alike && same_mesh(old.meshes.get(before.mesh.index())?, mesh);
                }
                if !(alike && still) {
                    // A part of the document's, with an object of its own.
                    if origin.is_none() || before.shadow_catcher.is_some() || self.objects[i].is_none() {
                        return None;
                    }
                    if !alike {
                        replace.push(i);
                        make.push(index);
                        parts.push(Source::New);
                        continue;
                    }
                    moved.push(index);
                }
                place_of[i] = Some(index);
                parts.push(Source::Shown(i));
            } else {
                let origin = (*origin)?;
                let as_it_was = |part: &Hidden| {
                    same_kind(&part.instance, instance) && instance.shadow_catcher.is_none() && same_mesh(&part.mesh, mesh) && shader(instance.material.index()) == Some(part.shader)
                };
                match self.hidden.get(&origin) {
                    Some(part) if as_it_was(part) => {
                        show.push(index);
                        parts.push(Source::Hidden(origin));
                    }
                    was => {
                        given_up.extend(was.map(|part| (origin, part)));
                        make.push(index);
                        parts.push(Source::New);
                    }
                }
            }
        }
        // A part that casts no shadow is left out of what blocks each lamp as
        // the lamps are linked (`Builder::link_sets`), which a part made here
        // is not.
        if make.iter().any(|&index| {
            let instance = &new.instances[index];
            instance.shadow_catcher.is_some()
                || instance.material.index() >= new.materials.len()
                || (!lights.is_empty() && !instance.casts_shadows)
        }) {
            return None;
        }
        if others.next().is_some() {
            return None;
        }
        let gone: Vec<usize> = (0..place_of.len()).filter(|&i| place_of[i].is_none() && !old.instances[i].light_proxy).collect();
        // Each with an object of its own to hide.
        if gone.iter().any(|&i| was.instances[i].is_none() || old.instances[i].shadow_catcher.is_some() || self.objects[i].is_none()) {
            return None;
        }
        let (hide, delete): (Vec<usize>, Vec<usize>) =
            gone.iter().copied().filter(|i| !replace.contains(i)).partition(|&i| was.instances[i].is_some_and(|origin| is.hidden.binary_search(&origin.part).is_ok()));
        let moved_from = moved.iter().filter_map(|&index| if let Source::Shown(i) = parts[index] { Some(i) } else { None });
        let before: Vec<usize> = gone.iter().copied().chain(moved_from).collect();
        let after: Vec<usize> = show.iter().chain(&make).chain(&moved).copied().collect();
        if !stand_alone(old, &before) || !stand_alone(new, &after) {
            return None;
        }
        // The rest are the solids they were, whatever went or came.
        if old.has_transmissive() || new.has_transmissive() {
            let solid = |scene: &SceneSnapshot, i: usize| scene.solid(InstanceId(i as u32)).index();
            if place_of.iter().enumerate().any(|(i, place)| place.is_some_and(|place| place_of.get(solid(old, i)).copied().flatten() != Some(solid(new, place)))) {
                return None;
            }
        }
        // What the session holds that is not shown and was not hidden. A mesh
        // still shown, or counted already, is not another.
        let mut counted: std::collections::HashSet<Node> = parts.iter().filter_map(|source| if let Source::Shown(i) = source { self.meshes[*i] } else { None }).collect();
        let mut fresh = |node: Option<Node>, mesh: &Mesh| if node.is_none_or(|node| counted.insert(node)) { weight(mesh) } else { 0 };
        let mut leaves = 0;
        for &i in &replace {
            leaves += fresh(self.meshes[i], old.meshes.get(old.instances[i].mesh.index())?);
        }
        for (_, part) in &given_up {
            leaves += fresh(part.cycles_mesh, &part.mesh);
        }
        let left = self.left + leaves;
        let mut deleted = 0;
        for &i in &delete {
            deleted += fresh(self.meshes[i], old.meshes.get(old.instances[i].mesh.index())?);
        }
        let shown: usize = new.instances.iter().filter_map(|i| new.meshes.get(i.mesh.index())).map(|mesh| weight(mesh)).sum();
        let already: usize = self.hidden.values().filter(|part| part.deleted).map(|part| weight(&part.mesh)).sum();
        if leaves + deleted > 0 && left + already + deleted > Held::may_leave(shown) {
            return None;
        }
        let outdated = given_up.into_iter().map(|(origin, _)| origin).collect();
        // What the ground returns to a reflection is measured by the light
        // it gets in the open: the environment's all over, and the lamps' in
        // a picture as large as it is.
        let lit = self.floor.is_some() && (relit || world || resized && !lights.is_empty());
        Some(Plan { parts, materials, hide, delete, replace, moved, changed, ground, outdated, left, lamps: relit, world, relit: ground.filter(|_| lit).map(|(index, _)| index), floor_line })
    }

    /// How much of what is no longer in the scene ([`weight`]) a session keeps
    /// beside `shown`, before the scene is translated again to let go of it: a
    /// quarter as much, or half a million triangles - some 50 MB of a card's
    /// memory - where that is more.
    fn may_leave(shown: usize) -> usize {
        (shown / 4).max(500_000)
    }

    /// Carry out `plan`, made for these two scenes. `Ok(false)` when the
    /// Cycles library cannot, and nothing was changed; after an error the
    /// scene is to be translated again.
    pub fn rearrange(&mut self, session: &mut Session, old: &SceneSnapshot, new: &SceneSnapshot, plan: &Plan, images: &mut Images, view: &View) -> Result<bool, String> {
        let gone = || "a hidden part's object is gone".to_string();
        if plan.repaints() && !session.can_reopen() {
            return Ok(false);
        }
        let made = if plan.makes() { self.make(session, old, new, plan, images, view)? } else { Made::default() };
        let after = self.after(old, plan, &made).ok_or_else(gone)?;
        if plan.lamps || plan.world || plan.relit.is_some() {
            self.light(session, old, new, plan, images, view)?;
        }
        if !plan.changed.is_empty() && !update_materials(session, new, &after.shaders, &plan.changed, images, view)? {
            return Err("a material could not be built again in place".to_string());
        }
        for ((instance, source), object) in new.instances.iter().zip(&plan.parts).zip(&after.objects) {
            let Some(object) = *object else { continue };
            let renumbered = match source {
                Source::Shown(i) => old.instances[*i].id != instance.id,
                Source::Hidden(_) => {
                    place(session, object, &(Y_UP_TO_Z_UP * instance.transform.matrix), instance)?;
                    true
                }
                // Made where it is, with its number.
                Source::New | Source::StandIn => false,
            };
            // Its number, which the picture's objects and Object Info's
            // Random go by, is its place among the parts shown.
            if renumbered {
                number(session, object, instance)?;
            }
        }
        for &index in &plan.moved {
            if let Some(object) = after.objects[index] {
                let instance = &new.instances[index];
                place(session, object, &(Y_UP_TO_Z_UP * instance.transform.matrix), instance)?;
            }
        }
        if let Some((index, scale)) = plan.ground {
            if let Some(object) = after.objects[index] {
                let instance = &new.instances[index];
                let mesh = new.meshes.get(instance.mesh.index()).ok_or("the ground has no mesh")?;
                place(session, object, &(floor::placed(instance, mesh) * Mat4::scale(Vec3::splat(scale))), instance)?;
            }
        }
        for &i in plan.hide.iter().chain(&plan.delete).chain(&plan.replace) {
            if let Some(object) = self.objects[i] {
                if session.has_object_motion() {
                    session.object_motion(object, &[])?;
                }
                session.set_transform(object, "tfm", &shrunk(&rows(&(Y_UP_TO_Z_UP * old.instances[i].transform.matrix))))?;
            }
        }
        self.settle(old, plan, after).ok_or_else(gone)?;
        follow_glass(session, new, &self.objects)?;
        self.keep_backdrop(session, new, images, view)?;
        if let Some(sheet) = &mut self.sheet {
            sheet.follow(session, new, view)?;
        }
        Ok(true)
    }

    /// Have what glass shows behind the scene follow `scene` and `view`, where
    /// neither the world nor the background is another: the first glass in
    /// it, or none left, a camera with another lens, a part taken far out.
    /// Nothing, for most edits.
    pub fn keep_backdrop(&mut self, session: &mut Session, scene: &SceneSnapshot, images: &mut Images, view: &View) -> Result<(), String> {
        if !self.backdrop.outdated(scene, view) || !session.can_reopen() {
            return Ok(());
        }
        let mut out = Translation::default();
        let mut builder = Builder::changing(session, scene, view, images, &mut out);
        let ground = scene.instances.iter().position(floor::mirrored).filter(|_| self.backdrop.of_another_lens(scene, view));
        if let (Some(ground), Some(floor)) = (ground, self.floor.clone()) {
            builder.floor_shader(ground, view, Some(floor))?;
            self.floor = builder.out.floor.take();
        }
        // What is behind the floor goes by the lens, as what is past glass.
        if self.backdrop.of_another_lens(scene, view) {
            if let Some(sheet) = self.sheet.take() {
                self.sheet = builder.sheet(view, sheet.light.clone(), Some(sheet))?;
            }
        }
        builder.backdrop(view, Some(self.backdrop))?;
        self.backdrop = builder.out.backdrop;
        Ok(())
    }

    /// The height the floor's own rays start below in `scene`: the one the
    /// shaders have, wherever that still does.
    fn floor_line_in(&self, scene: &SceneSnapshot) -> Option<f32> {
        self.told.then(|| floor_light::floor_line(scene, self.floor_line)).flatten().or(self.floor_line)
    }

    /// Whether the shaders built go for `scene` as for the one before as to
    /// where its floor is, when only its parts have moved.
    pub fn keeps_floor_line(&self, scene: &SceneSnapshot) -> bool {
        self.floor_line_in(scene) == self.floor_line || !floor_light::lands_in(scene, floor_light::shows_rough(scene))
    }

    /// Materials have been built again for `scene` ([`update_materials`]):
    /// the first to throw light on the floor may be among them.
    pub fn repainted(&mut self, scene: &SceneSnapshot) {
        self.floor_line = self.floor_line_in(scene);
    }

    /// Lay `light`, thrown on the floor of `scene`, over it, in place of what
    /// is there. `Ok(false)` when the Cycles library cannot.
    pub fn lay_floor_light(&mut self, session: &mut Session, scene: &SceneSnapshot, images: &mut Images, view: &View, light: Arc<Thrown>) -> Result<bool, String> {
        if self.sheet.is_some() && !session.can_reopen() {
            return Ok(false);
        }
        let mut out = Translation::default();
        let mut builder = Builder::changing(session, scene, view, images, &mut out);
        self.sheet = builder.sheet(view, light, self.sheet.take())?;
        Ok(true)
    }

    /// The lamps and the world of `new`, as `plan` finds them to be others,
    /// and the ground by the light they bring onto it.
    fn light(&mut self, session: &mut Session, old: &SceneSnapshot, new: &SceneSnapshot, plan: &Plan, images: &mut Images, view: &View) -> Result<(), String> {
        let mut out = Translation::default();
        let mut builder = Builder::changing(session, new, view, images, &mut out);
        if plan.lamps {
            self.lamps.change(&mut builder)?;
        }
        if plan.world {
            builder.surroundings(view, self.world)?;
            self.background_under = builder.out.background_under;
            builder.backdrop(view, Some(self.backdrop))?;
            self.backdrop = builder.out.backdrop;
            if let Some(sheet) = self.sheet.take() {
                self.sheet = builder.sheet(view, sheet.light.clone(), Some(sheet))?;
            }
        }
        // Before the pictures of an old environment go, for the ground shows
        // reflections the environment too.
        if let Some(ground) = plan.relit {
            builder.floor_shader(ground, view, self.floor.clone())?;
            self.floor = builder.out.floor.take();
        }
        if plan.world {
            // An environment's pictures are its own: each step of its contrast
            // is another, as large as the first.
            let pictures = |scene: &SceneSnapshot| {
                let environment = &scene.environment;
                let plate = if let Background::Backplate { image } = &scene.background { Some(image) } else { None };
                [Some(environment.image()), environment.camera_image(), environment.glass_image(), plate].map(|image| image.map(|image| Arc::as_ptr(image) as usize))
            };
            let still = pictures(new);
            for picture in pictures(old).into_iter().flatten().filter(|&picture| !still.contains(&Some(picture))) {
                images.forget(session, picture);
            }
        }
        for warning in &out.warnings {
            eprintln!("Cycles: {warning}");
        }
        Ok(())
    }

    /// The shaders and objects `plan` needs that the session does not have,
    /// each as a translation of `new` makes it.
    fn make(&self, session: &mut Session, old: &SceneSnapshot, new: &SceneSnapshot, plan: &Plan, images: &mut Images, view: &View) -> Result<Made, String> {
        let mut out = Translation::default();
        let mut builder = Builder::changing(session, new, view, images, &mut out);
        let mut made = Made::default();
        for (index, _) in plan.materials.iter().enumerate().filter(|(_, source)| **source == Source::New) {
            made.shaders.insert(index, builder.material(index, None)?);
        }
        // The meshes there are, for a copy of a part to share.
        let mut meshes: HashMap<(*const Mesh, Node), Node> = HashMap::new();
        for (instance, node) in old.instances.iter().zip(&self.meshes) {
            if let (Some(node), Some(mesh), Some(shader)) = (node, old.meshes.get(instance.mesh.index()), self.shaders.get(instance.material.index())) {
                meshes.insert((Arc::as_ptr(mesh), *shader), *node);
            }
        }
        for (index, _) in plan.parts.iter().enumerate().filter(|(_, source)| **source == Source::New) {
            let instance = &new.instances[index];
            let material = instance.material.index();
            let shader = match plan.materials.get(material) {
                Some(Source::Shown(i)) => self.shaders.get(*i).copied(),
                Some(Source::Hidden(key)) => self.spare.get(key).map(|spare| spare.shader),
                Some(Source::New) => made.shaders.get(&material).copied(),
                Some(Source::StandIn) | None => None,
            }
            .ok_or("a new part wears a material that is not in the scene")?;
            let mesh = new.meshes.get(instance.mesh.index()).ok_or("a new part has no mesh")?;
            if mesh.fibres.is_some() && !builder.session.has_curves() {
                made.parts.insert(index, (None, None));
                continue;
            }
            let key = (Arc::as_ptr(mesh), shader);
            let cycles_mesh = match (meshes.get(&key), &mesh.fibres) {
                (Some(node), _) => *node,
                (None, Some(fibres)) => builder.curves(fibres, shader, material)?,
                (None, None) => builder.mesh(mesh, shader)?,
            };
            meshes.insert(key, cycles_mesh);
            let object = builder.object(instance, mesh, cycles_mesh, view.ground_illumination)?;
            made.parts.insert(index, (Some(object), Some(cycles_mesh)));
        }
        for warning in &out.warnings {
            eprintln!("Cycles: {warning}");
        }
        Ok(made)
    }

    /// The objects and shaders of the scene `plan` leads to, of `old`'s, of
    /// what is hidden and of what was made.
    fn after(&self, old: &SceneSnapshot, plan: &Plan, made: &Made) -> Option<Shown> {
        if self.objects.len() != old.instances.len() || self.meshes.len() != old.instances.len() || self.shaders.len() != old.materials.len() {
            return None;
        }
        let parts = plan.parts.iter().enumerate().map(|(index, source)| match source {
            Source::Shown(i) => Some((self.objects[*i], self.meshes[*i])),
            Source::Hidden(origin) => self.hidden.get(origin).map(|part| (Some(part.object), part.cycles_mesh)),
            Source::New => made.parts.get(&index).copied(),
            Source::StandIn => Some((None, None)),
        });
        let (objects, meshes) = parts.collect::<Option<Vec<_>>>()?.into_iter().unzip();
        Some(Shown {
            objects,
            meshes,
            shaders: plan
                .materials
                .iter()
                .enumerate()
                .map(|(index, source)| match source {
                    Source::Shown(i) => Some(self.shaders[*i]),
                    Source::Hidden(key) => self.spare.get(key).map(|spare| spare.shader),
                    Source::New => made.shaders.get(&index).copied(),
                    // Worn by nothing Cycles has, and asked for by nothing.
                    Source::StandIn => Some(Node(std::ptr::null_mut())),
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
        for origin in &plan.outdated {
            self.hidden.remove(origin);
        }
        for (&i, deleted) in plan.hide.iter().map(|i| (i, false)).chain(plan.delete.iter().map(|i| (i, true))) {
            let (origin, instance) = (was.instances[i]?, old.instances[i].clone());
            let (mesh, shader) = (old.meshes.get(instance.mesh.index())?.clone(), *self.shaders.get(instance.material.index())?);
            self.hidden.insert(origin, Hidden { object: self.objects[i]?, cycles_mesh: self.meshes[i], deleted, shader, mesh, instance });
        }
        // The shaders only hidden parts wear now, and those worn again.
        let mut worn = vec![false; self.shaders.len()];
        for source in &plan.materials {
            match source {
                Source::Shown(i) => worn[*i] = true,
                Source::Hidden(key) => {
                    self.spare.remove(key);
                }
                Source::New | Source::StandIn => {}
            }
        }
        // A stand-in's is a shader Cycles puts on nothing.
        for i in old.instances.iter().filter(|i| i.light_proxy) {
            worn[i.material.index()] = true;
        }
        for i in (0..worn.len()).filter(|&i| !worn[i]) {
            let (key, look) = (was.materials[i]?, LookOf::of(old, i)?.held());
            self.spare.insert(key, Spare { shader: self.shaders[i], floor_line: self.floor_line, look });
        }
        self.objects = after.objects;
        self.meshes = after.meshes;
        self.shaders = after.shaders;
        self.left = plan.left;
        self.floor_line = plan.floor_line;
        Some(())
    }
}

/// The objects and shaders of a scene shown, as [`Held`] has them.
struct Shown {
    objects: Vec<Option<Node>>,
    meshes: Vec<Option<Node>>,
    shaders: Vec<Node>,
}

/// What [`Held::make`] added to the session: by material and by instance of
/// the new scene, the shaders, and the objects with their Cycles meshes.
#[derive(Default)]
struct Made {
    shaders: HashMap<usize, Node>,
    parts: HashMap<usize, (Option<Node>, Option<Node>)>,
}

/// What a mesh takes of a session, in triangles, or in pieces of its fibres.
fn weight(mesh: &Mesh) -> usize {
    mesh.indices.len() / 3 + mesh.fibres.as_ref().map_or(0, |fibres| fibres.points.len())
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
        nodes: usize,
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
            let mut bench = Bench { document, bus: CommandBus::new(), cache, environment, parts, held: Held::default(), shown, nodes: 0 };
            bench.translated();
            bench
        }

        /// As a whole translation of what is shown leaves it.
        fn translated(&mut self) {
            let node = |n: usize| Node(std::ptr::without_provenance_mut(n));
            let objects = self.shown.instances.iter().enumerate().map(|(i, instance)| (!instance.light_proxy).then(|| node(i + 1))).collect();
            let meshes = self.shown.instances.iter().enumerate().map(|(i, instance)| instance.shadow_catcher.is_none().then(|| node(500 + i))).collect();
            let shaders = (0..self.shown.materials.len()).map(|i| node(1000 + i)).collect();
            self.held = Held::of(&self.shown, &Translation { objects, meshes, shaders, world: Some(World { shader: node(900), light: node(901) }), ..Translation::default() });
        }

        /// What `plan` has made, as nodes no other has.
        fn made(&mut self, plan: &Plan) -> Made {
            let mut node = || {
                self.nodes += 1;
                Node(std::ptr::without_provenance_mut(10_000 + self.nodes))
            };
            let mut made = Made::default();
            for (index, _) in plan.materials.iter().enumerate().filter(|(_, source)| **source == Source::New) {
                made.shaders.insert(index, node());
            }
            for (index, _) in plan.parts.iter().enumerate().filter(|(_, source)| **source == Source::New) {
                made.parts.insert(index, (Some(node()), Some(node())));
            }
            made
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
            let made = self.made(&plan);
            let after = self.held.after(&self.shown, &plan, &made).expect("the plan names what is held");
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

    /// A part deleted goes as a hidden one does, and the delete undone, is
    /// the object it was.
    #[test]
    fn a_part_deleted_comes_back_as_the_object_it_was() {
        let mut bench = Bench::new();
        let objects: Vec<_> = (0..4).map(|part| bench.object(part)).collect();
        let shaders = bench.held.shaders.clone();
        bench.run(Command::DeleteNodes { nodes: vec![bench.parts[GOLD], bench.parts[GLASS]] });
        let plan = bench.reach().expect("a part deleted translates the scene again");
        assert_eq!((plan.hide.len(), plan.delete.len(), plan.makes()), (0, 2, false));
        assert_eq!((0..4).map(|part| bench.object(part)).collect::<Vec<_>>(), vec![objects[RED], None, None, objects[FAR]]);
        assert!(bench.held.hides_parts(), "what the session still holds is to be let go when the scene is next translated");
        assert!(bench.bus.undo(&mut bench.document).expect("undone").is_some());
        let plan = bench.reach().expect("undoing it translates the scene again");
        assert!(!plan.makes(), "a part the session still has was sent again");
        assert_eq!((0..4).map(|part| bench.object(part)).collect::<Vec<_>>(), objects);
        assert_eq!(bench.held.shaders, shaders);
        assert!(!bench.held.hides_parts());
    }

    /// A part the session never had - imported, or hidden since before the
    /// scene was translated - is sent, with its material where that is new
    /// too, and nothing else is.
    #[test]
    fn a_new_part_is_all_that_is_sent() {
        let mut bench = Bench::new();
        bench.run(Command::DeleteNodes { nodes: vec![bench.parts[GOLD]] });
        bench.see(&[RED], false);
        bench.shown = bench.scene();
        bench.translated();
        let before: Vec<_> = (0..4).map(|part| bench.object(part)).collect();
        assert_eq!((before[RED], before[GOLD]), (None, None));
        let new = |plan: &Plan| (plan.parts.iter().filter(|s| **s == Source::New).count(), plan.materials.iter().filter(|s| **s == Source::New).count());
        // The red ball, whose plastic the far one wears.
        bench.see(&[RED], true);
        assert_eq!(new(&bench.reach().expect("a part the session does not have translates the scene again")), (1, 0));
        // And the gold one, whose gold nothing does.
        bench.see(&[RED], false);
        bench.reach().expect("hidden");
        for _ in 0..4 {
            assert!(bench.bus.undo(&mut bench.document).expect("undone").is_some());
        }
        let plan = bench.reach().expect("a part with a new material translates the scene again");
        assert_eq!((new(&plan), plan.repaints()), ((1, 1), false));
        for part in [GLASS, FAR] {
            assert_eq!(bench.object(part), before[part], "part {part} is not the object it was");
        }
        assert!(bench.object(RED).is_some() && bench.object(GOLD).is_some());
    }

    /// A part given another material is a new one in the old one's place,
    /// and the others stay. A part moved, or painted, in the same step as
    /// another comes or goes is only moved, or painted.
    #[test]
    fn a_part_in_another_material_is_made_again() {
        let mut bench = Bench::new();
        let gold = bench.document.tree.get(bench.parts[GOLD]).and_then(|n| n.material).expect("a material");
        let before: Vec<_> = (0..4).map(|part| bench.object(part)).collect();
        bench.run(Command::AssignMaterial { nodes: vec![bench.parts[FAR]], material: gold });
        let plan = bench.reach().expect("another material on a part translates the scene again");
        assert_eq!((plan.replace.len(), plan.hide.len(), plan.delete.len()), (1, 0, 0));
        assert!(bench.object(FAR).is_some() && bench.object(FAR) != before[FAR], "its mesh is still in the old material");
        assert_eq!((0..3).map(|part| bench.object(part)).collect::<Vec<_>>(), before[..3]);
        assert!(bench.held.left > 0 && bench.held.hides_parts(), "the old object is not counted as left behind");

        let moved = tequila_core::math::Transform::translation(vec3(1.5, 2.0, 0.0));
        bench.see(&[RED], false);
        bench.run(Command::set_transform(bench.parts[GOLD], moved));
        let plan = bench.reach().expect("a part moved as another is hidden translates the scene again");
        assert_eq!((plan.moved.len(), plan.hide.len(), plan.makes()), (1, 1, false));
        assert_eq!(bench.object(GOLD), before[GOLD]);
    }

    /// What is left on the device of parts that are gone has a limit, past
    /// which the scene is translated again, which lets go of it. A part
    /// hidden is not gone.
    #[test]
    fn too_much_left_behind_is_a_new_scene() {
        for (left, stays) in [(Held::may_leave(0) - 10_000, true), (Held::may_leave(0), false)] {
            let mut bench = Bench::new();
            bench.held.left = left;
            bench.see(&[RED], false);
            assert!(bench.reach().is_some(), "a part hidden translates the scene again, {left} left behind");
            bench.run(Command::DeleteNodes { nodes: vec![bench.parts[GOLD]] });
            assert_eq!(bench.reach().is_some(), stays, "a part deleted, {left} left behind");
        }
        assert_eq!(Held::may_leave(8_000_000), 2_000_000);
    }

    /// Where there are lamps, a part that casts none of their shadows is left
    /// out of what blocks each, which only a translation sees to. With no lamp
    /// there is nothing to leave it out of.
    #[test]
    fn a_new_part_without_a_shadow_is_a_new_scene_where_there_are_lamps() {
        for lamp in [false, true] {
            let mut bench = Bench::new();
            if lamp {
                bench.run(Command::AddLight { parent: None, name: "Lamp".into(), settings: Box::default() });
            }
            let shadowless = tequila_scene::tree::Rays { shadow: false, ..Default::default() };
            bench.run(Command::SetRays { states: vec![(bench.parts[RED], shadowless)] });
            bench.shown = bench.scene();
            bench.translated();
            bench.see(&[FAR], false);
            assert!(bench.reach().is_some(), "a part hidden beside one without a shadow, with a lamp: {lamp}");
            bench.run(Command::SetRays { states: vec![(bench.parts[GOLD], shadowless)] });
            assert_eq!(bench.reach().is_some(), !lamp, "another part without a shadow, with a lamp: {lamp}");
        }
    }

    /// A lamp added, one the camera sees with its stand-in among the
    /// instances, moved and deleted again: every part is the object it was,
    /// whatever else the step did, and the stand-in is nothing Cycles has.
    #[test]
    fn a_lamp_comes_and_goes_and_the_parts_stay() {
        for camera in [false, true] {
            let mut bench = Bench::new();
            let objects: Vec<_> = (0..4).map(|part| bench.object(part)).collect();
            let count = bench.shown.instances.len();
            let mut settings = LightSettings::default();
            settings.visibility.camera = camera;
            bench.run(Command::AddLight { parent: None, name: "Lamp".into(), settings: Box::new(settings) });
            bench.see(&[RED], false);
            let plan = bench.reach().expect("a lamp added as a part is hidden translates the scene again");
            assert!(plan.lamps && !plan.world && !plan.repaints() && !plan.makes(), "{plan:?}");
            assert_eq!(bench.shown.instances.len(), count - 1 + usize::from(camera), "the stand-in, less the hidden part");
            bench.see(&[RED], true);
            bench.reach().expect("shown");
            let lamp = bench.document.tree.iter().find(|n| n.light().is_some()).expect("the lamp").id;
            bench.run(Command::set_transform(lamp, tequila_core::math::Transform::translation(vec3(0.0, 3.0, 0.0))));
            assert!(bench.reach().expect("a lamp moved translates the scene again").lamps);
            assert_eq!((0..4).map(|part| bench.object(part)).collect::<Vec<_>>(), objects, "seen by the camera: {camera}");
            bench.run(Command::DeleteNodes { nodes: vec![lamp] });
            assert!(bench.reach().expect("a lamp deleted translates the scene again").lamps);
            assert_eq!((0..4).map(|part| bench.object(part)).collect::<Vec<_>>(), objects, "seen by the camera: {camera}");
            assert!(!bench.held.hides_parts());
        }
    }

    /// The environment turned is its shader built again, which needs a
    /// library that can, and nothing else.
    #[test]
    fn the_environment_turned_is_only_its_shader() {
        let mut bench = Bench::new();
        let objects: Vec<_> = (0..4).map(|part| bench.object(part)).collect();
        Arc::make_mut(&mut bench.environment).set_rotation_y(1.0);
        let plan = bench.reach().expect("the environment turned translates the scene again");
        assert!(plan.world && plan.repaints() && !plan.lamps && !plan.makes(), "{plan:?}");
        assert_eq!((0..4).map(|part| bench.object(part)).collect::<Vec<_>>(), objects);
    }

    /// A lamp that is told of its blockers, a part being without a shadow, is
    /// told of them as the scene is translated.
    #[test]
    fn a_lamp_changed_beside_a_part_without_a_shadow_is_a_new_scene() {
        let mut bench = Bench::new();
        let shadowless = tequila_scene::tree::Rays { shadow: false, ..Default::default() };
        bench.run(Command::SetRays { states: vec![(bench.parts[RED], shadowless)] });
        bench.reach().expect("without a lamp there is nothing to tell");
        bench.run(Command::AddLight { parent: None, name: "Lamp".into(), settings: Box::default() });
        assert_eq!(bench.reach(), None);
    }

    /// A scene made by hand says nothing of what its parts are.
    #[test]
    fn a_scene_that_does_not_say_what_its_parts_are_is_a_new_scene() {
        let scene = tequila_scene::demo::demo_scene(tequila_scene::demo::DemoMaterial::Plastic, 0.2);
        let mut fewer = scene.clone();
        fewer.instances.pop();
        let none = vec![None; scene.instances.len()];
        let held = Held::of(&scene, &Translation { objects: none.clone(), meshes: none, shaders: vec![Node(std::ptr::null_mut()); scene.materials.len()], ..Translation::default() });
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
            // Nor can the liquid come new, or be made again.
            bench.shown = bench.scene();
            bench.translated();
            bench.see(&[1], true);
            assert_eq!(bench.reach().is_some(), !inside, "a new clear part inside another: {inside}");
            bench.shown = bench.scene();
            bench.translated();
            let glass = bench.document.tree.get(bench.parts[0]).and_then(|n| n.material).expect("a material");
            bench.run(Command::AssignMaterial { nodes: vec![bench.parts[1]], material: glass });
            assert_eq!(bench.reach().is_some(), !inside, "a clear part inside another, in another glass: {inside}");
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

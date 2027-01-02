//! The light a product throws on the floor it stands on: what its glass,
//! liquids and metal focus there, as a picture of the floor from above.
//!
//! [`caustics`] traces photons for each sample of a picture and reads them
//! where a camera path lands, on whatever that is. A renderer that cannot
//! read photons can read a picture: Cycles, whose scene goes to it as shapes,
//! shaders and pictures. Where the light lands on the floor does not depend on
//! where it is seen from, so one picture does for every view of a scene, and
//! in every mirror.
//!
//! The picture says how much light is added to the floor's as a share of what
//! the floor gets in the open, channel by channel, which is what a floor that
//! only catches shadows can use: it has no colour of its own, and shows what
//! is behind it by the share of its light that reaches it. A floor in the
//! open under a warm lamp shows its backdrop as it is, and so does the light
//! of that lamp thrown there by a glass.
//!
//! Whose light is whose: the photons' is all that something turned aside on
//! its way - bent by glass, or thrown back by glass or metal - and no more.
//! A thin wall lets light straight on, and what comes to the floor through
//! nothing but thin walls is the shadow rays', which pass them. So a renderer
//! that adds this light has to stop its floor's own light at whatever turns
//! it ([`Throws`]), or it counts the light through a bottle twice.
//!
//! Two pictures: a fine one of where nearly all the light lands, and a coarse
//! one of the rest, which a chrome ball spreads over the whole floor. Each
//! fades out towards its edges into the next, so that they add up.

use super::caustics::{self, CausticPlan, Floor, Photon};
use super::*;
use crate::scene::SceneSnapshot;
use rayon::prelude::*;
use tequila_core::math::{vec2, vec3, Mat4, Transform};

/// What a material throws on the floor: the part of the light it is met by
/// that is the photons' to bring there, and so no other ray's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Throws {
    /// Nothing that is told to the floor: it spreads light, or stops it, or
    /// gives off its own.
    Nothing,
    /// What it throws back. What it lets by goes straight on, and is the
    /// shadow rays': a thin wall.
    Reflected,
    /// All it does not swallow.
    All,
}

/// What `material` of `scene` throws, by its own numbers: what a graph or a
/// label makes of it here and there is not asked.
///
/// Glass and metal smooth enough to focus light, and, as `rough` asks, those
/// that blur it: a frosted bottle, brushed steel. What they bring to the floor
/// Tequila's renderers find from the floor's side
/// (`integrator::light_from_the_product`), and count for themselves.
pub fn throws(scene: &SceneSnapshot, material: tequila_core::ids::MaterialId, rough: bool) -> Throws {
    let own = scene.material(material);
    let glows = own.is_emissive()
        || scene.program(material).is_some_and(|program| program.driven.iter().any(|(param, _)| *param == tequila_materials::material_type::Param::EmissionLuminance));
    let blurs = || own.specular_roughness > caustics::FOCUSING_ROUGHNESS && (own.transmission_weight > 0.5 || own.base_metalness > 0.5);
    if glows || !(caustics::focuses(scene, material) || rough && blurs()) {
        return Throws::Nothing;
    }
    match scene.pane(material) {
        Some(pane) if pane.passes(crate::settings::ShadowGlass::Unbent) => Throws::Reflected,
        _ => Throws::All,
    }
}

/// How finely the light is traced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detail {
    /// How many dots the fine picture has. The coarse one has a sixteenth.
    pub dots: usize,
    /// How many photons to have on the floor before it is done.
    pub landed: usize,
    /// And the most to send out for them.
    pub sent: usize,
}

impl Detail {
    /// For a live view.
    pub const VIEW: Detail = Detail { dots: 1024 * 1024, landed: 2_000_000, sent: 8 << 20 };
    /// For a finished picture.
    pub const FINAL: Detail = Detail { dots: 2048 * 2048, landed: 6_000_000, sent: 24 << 20 };
}

/// Photons to a round. A round is done in one go, and between two a caller
/// can stop.
const ROUND: u32 = 1 << 20;

/// The most light, as a share of that in the open, the fine picture leaves to
/// the coarse one: less than shows where its edges are.
const FAINT: f32 = 0.03;

/// How far from the middle of what focuses light the coarse picture goes, in
/// that thing's own radii. What a mirror ball throws beyond it is a
/// thousandth of the light in the open.
const REACH: f32 = 8.0;

/// The share of a picture's width over which it fades out, at each side.
const FADE: f32 = 0.08;

/// A picture of the light on part of the floor.
#[derive(Clone, Debug, PartialEq)]
pub struct Patch {
    /// The corners it covers, `x` and `z`.
    pub low: Vec2,
    pub high: Vec2,
    pub width: usize,
    pub height: usize,
    /// Red, green and blue, `width` dots along `x` to a row and the rows
    /// along `z`: how much light is added, over the floor's in the open.
    pub light: Vec<f32>,
}

/// The light a product throws on the floor. Every patch counts.
#[derive(Clone, Debug, PartialEq)]
pub struct FloorLight {
    pub patches: Vec<Patch>,
}

/// One photon on the floor.
#[derive(Clone, Copy, Debug)]
struct Landed {
    at: Vec2,
    power: Vec3,
}

impl Patch {
    /// `dots` of them over `low` to `high`, nothing on any.
    fn new(low: Vec2, high: Vec2, dots: usize) -> Patch {
        let size = high - low;
        let dot = (size.x * size.y / dots as f32).sqrt();
        // Shapes long and thin keep a side worth having.
        let side = |length: f32| ((length / dot).round() as usize).clamp(16, 4096);
        let (width, height) = (side(size.x), side(size.y));
        Patch { low, high, width, height, light: vec![0.0; width * height * 3] }
    }

    /// Where on the picture a place on the floor is, in dots, a dot's middle
    /// at a half.
    fn place(&self, at: Vec2) -> Vec2 {
        let size = self.high - self.low;
        vec2((at.x - self.low.x) / size.x * self.width as f32, (at.y - self.low.y) / size.y * self.height as f32)
    }

    /// Put each photon on the dot it lands in, and on no other: spread over
    /// the nearest few, the grain of one dot was in the next as well, and what
    /// cleans the picture took it for something to keep. The same however many
    /// threads do it: each has rows of its own and takes the photons in their
    /// order.
    fn gather(&mut self, landed: &[Landed]) {
        let (width, height) = (self.width, self.height);
        let rows = height.div_ceil(rayon::current_num_threads().max(1)).max(8);
        let dots: Vec<u32> = landed
            .par_iter()
            .map(|l| {
                let at = self.place(l.at);
                let inside = at.x >= 0.0 && at.y >= 0.0 && at.x < width as f32 && at.y < height as f32;
                if inside { (at.y as usize * width + at.x as usize) as u32 } else { u32::MAX }
            })
            .collect();
        self.light.par_chunks_mut(rows * width * 3).enumerate().for_each(|(band, light)| {
            let first = (band * rows * width) as u32;
            let count = (light.len() / 3) as u32;
            for (&dot, photon) in dots.iter().zip(landed) {
                let own = dot.wrapping_sub(first);
                if dot != u32::MAX && own < count {
                    let dot = &mut light[own as usize * 3..][..3];
                    dot[0] += photon.power.x;
                    dot[1] += photon.power.y;
                    dot[2] += photon.power.z;
                }
            }
        });
    }

    /// From the photons' power on each dot, of `rounds` rounds, to the share
    /// it is of the light in the open.
    fn finish(&mut self, rounds: usize, open: &Open) {
        let size = self.high - self.low;
        let dot = size.x * size.y / (self.width * self.height) as f32;
        let scale = 1.0 / (dot * rounds as f32);
        let (width, height, low) = (self.width, self.height, self.low);
        self.light.par_chunks_mut(width * 3).enumerate().for_each(|(row, light)| {
            for (column, dot) in light.chunks_exact_mut(3).enumerate() {
                let at = vec2((column as f32 + 0.5) / width as f32, (row as f32 + 0.5) / height as f32);
                let open = open.at(vec2(low.x + at.x * size.x, low.y + at.y * size.y));
                for (dot, open) in dot.iter_mut().zip([open.r, open.g, open.b]) {
                    *dot = if open > 0.0 { *dot * scale / open } else { 0.0 };
                }
            }
        });
    }

    /// Fade out towards the edges, and leave room for `within`, which does
    /// the same: what the one is short of there, the other has.
    fn fade(&mut self, within: Option<(Vec2, Vec2)>) {
        let (width, height, low, size) = (self.width, self.height, self.low, self.high - self.low);
        self.light.par_chunks_mut(width * 3).enumerate().for_each(|(row, light)| {
            for (column, dot) in light.chunks_exact_mut(3).enumerate() {
                let at = vec2((column as f32 + 0.5) / width as f32, (row as f32 + 0.5) / height as f32);
                let at = vec2(low.x + at.x * size.x, low.y + at.y * size.y);
                let mut share = there(at, low, low + size);
                if let Some((low, high)) = within {
                    share *= 1.0 - there(at, low, high);
                }
                dot.iter_mut().for_each(|v| *v = v.max(0.0) * share);
            }
        });
    }

    /// The light at a place on the floor, between the dots around it.
    fn at(&self, at: Vec2) -> Spectrum {
        if at.x < self.low.x || at.y < self.low.y || at.x > self.high.x || at.y > self.high.y {
            return Spectrum::ZERO;
        }
        let place = self.place(at) - Vec2::splat(0.5);
        let (x, y) = (place.x.floor(), place.y.floor());
        let (fx, fy) = (place.x - x, place.y - y);
        let dot = |x: f32, y: f32| {
            let column = (x.max(0.0) as usize).min(self.width - 1);
            let row = (y.max(0.0) as usize).min(self.height - 1);
            let dot = &self.light[(row * self.width + column) * 3..][..3];
            Spectrum { r: dot[0], g: dot[1], b: dot[2] }
        };
        let above = dot(x, y).lerp(dot(x + 1.0, y), fx);
        let below = dot(x, y + 1.0).lerp(dot(x + 1.0, y + 1.0), fx);
        above.lerp(below, fy)
    }
}

/// How much of a patch from `low` to `high` counts at `at`: all of it in the
/// middle, and nothing at its edge.
fn there(at: Vec2, low: Vec2, high: Vec2) -> f32 {
    let side = |at: f32, low: f32, high: f32| {
        let fade = (high - low) * FADE;
        let t = ((at - low).min(high - at) / fade).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    side(at.x, low.x, high.x) * side(at.y, low.y, high.y)
}

/// The light on an open floor, all over it.
struct Open {
    low: Vec2,
    high: Vec2,
    light: Vec<Spectrum>,
}

/// Places along each side of [`Open`] it is worked out at.
const OPEN: usize = 65;

impl Open {
    fn over(scene: &SceneSnapshot, ground: usize, height: f32, low: Vec2, high: Vec2) -> Open {
        let light = (0..OPEN * OPEN)
            .into_par_iter()
            .map(|i| {
                let at = vec2((i % OPEN) as f32, (i / OPEN) as f32) * (1.0 / (OPEN - 1) as f32);
                let place = Vec3 { x: low.x + at.x * (high.x - low.x), y: height, z: low.y + at.y * (high.y - low.y) };
                light_in_the_open(scene, ground, place)
            })
            .collect();
        Open { low, high, light }
    }

    fn at(&self, at: Vec2) -> Spectrum {
        let along = |at: f32, low: f32, high: f32| ((at - low) / (high - low) * (OPEN - 1) as f32).clamp(0.0, (OPEN - 1) as f32 - 1e-3);
        let (x, y) = (along(at.x, self.low.x, self.high.x), along(at.y, self.low.y, self.high.y));
        let (i, j) = (x as usize, y as usize);
        let row = |j: usize| self.light[j * OPEN + i].lerp(self.light[j * OPEN + i + 1], x - i as f32);
        row(j).lerp(row(j + 1), y - j as f32)
    }
}

/// The light on a floor facing up at `place` with nothing in the way: the
/// sky's, and that of the lamps which light instance `ground`.
pub fn light_in_the_open(scene: &SceneSnapshot, ground: usize, place: Vec3) -> Spectrum {
    let lamps = scene.lights.lights().iter().filter(|light| light.enabled && light.visibility.diffuse && light.links.lights(ground as u32));
    lamps.fold(scene.environment.light_onto_a_floor(), |sum, lamp| sum + light_of(lamp, place))
}

/// The light `lamp` brings onto a floor facing up at `place`, with nothing in
/// the way.
fn light_of(lamp: &crate::light::Light, place: Vec3) -> Spectrum {
    const SIDE: usize = 4;
    let mut sum = Spectrum::ZERO;
    for i in 0..SIDE * SIDE {
        let u = vec2(((i % SIDE) as f32 + 0.5) / SIDE as f32, ((i / SIDE) as f32 + 0.5) / SIDE as f32);
        let Some(sample) = lamp.sample(place, u) else { continue };
        let density = if sample.is_delta { 1.0 } else { sample.pdf };
        if density > 0.0 {
            sum += sample.radiance * (sample.direction.y.max(0.0) / density);
        }
        if sample.is_delta {
            return sum;
        }
    }
    sum * (1.0 / (SIDE * SIDE) as f32)
}

/// Whether the floor of `scene` is to show what rough glass and metal send
/// onto it, for a renderer that has no other way to: as the scene asks of all
/// the product's light ([`crate::scene::ShadowCatcher::product_light`]).
pub fn shows_rough(scene: &SceneSnapshot) -> bool {
    scene.ground().and_then(|ground| scene.instances[ground].shadow_catcher).is_some_and(|catcher| catcher.product_light)
}

/// Whether `scene` has a floor that shows the light thrown on it, and
/// something that throws light ([`throws`]).
pub fn lands_in(scene: &SceneSnapshot, rough: bool) -> bool {
    floor_of(scene, rough).is_some_and(|floor| {
        scene.instances.iter().any(|i| {
            i.shadow_catcher.is_none() && !i.light_proxy && floor.throws.get(i.material.index()).is_some_and(|&throws| throws != Throws::Nothing)
        })
    })
}

/// The floor of `scene`, if it is one the light on it can be told to: level,
/// and catching the shadows the light falls among.
fn floor_of(scene: &SceneSnapshot, rough: bool) -> Option<Floor> {
    let ground = scene.ground()?;
    let instance = &scene.instances[ground];
    if !instance.shadow_catcher.is_some_and(|c| c.shadows && !c.occlusion_only) {
        return None;
    }
    let mesh = scene.meshes.get(instance.mesh.index())?;
    let corners = || mesh.positions.iter().map(|&p| instance.transform.matrix.transform_point(p));
    let low = corners().reduce(|a, b| a.min(b))?;
    let high = corners().reduce(|a, b| a.max(b))?;
    let level = high.y - low.y <= 1e-4 * (high.x - low.x).max(high.z - low.z);
    let gap = SceneSnapshot::floor_gap(mesh);
    (level && low.x < high.x && low.z < high.z).then(|| Floor {
        ground: InstanceId(ground as u32),
        height: low.y - SceneSnapshot::floor_to_lower(mesh),
        gap,
        low: vec2(low.x, low.z),
        high: vec2(high.x, high.z),
        throws: (0..scene.materials.len()).map(|i| throws(scene, tequila_core::ids::MaterialId(i as u32), rough)).collect(),
    })
}

/// The height, in `scene`, that nothing but the floor is under: a ray from
/// below it is the floor's own. `None` where the floor could be told of no
/// light. `held`, one found before, wherever it still does.
pub fn floor_line(scene: &SceneSnapshot, held: Option<f32>) -> Option<f32> {
    let floor = floor_of(scene, false)?;
    let line = floor.height + 0.5 * floor.gap;
    Some(held.filter(|held| (held - line).abs() < 0.4 * floor.gap).unwrap_or(line))
}

/// `scene` as [`FloorLight::trace`] has rays meet it: the floor out of the way
/// of what stands on it, well below. `None` where there is no light to trace
/// ([`lands_in`]).
pub fn stage(scene: &SceneSnapshot, rough: bool) -> Option<SceneSnapshot> {
    if !lands_in(scene, rough) {
        return None;
    }
    let floor = floor_of(scene, rough)?;
    let mut stage = scene.clone();
    let ground = &mut stage.instances[floor.ground.index()];
    ground.transform = Transform::from_matrix(Mat4::translation(vec3(0.0, -100.0 * floor.gap, 0.0)) * ground.transform.matrix)?;
    Some(stage)
}

/// Clean a picture `width` by `height` dots of the grain the photons leave.
pub type Clean<'a> = &'a (dyn Fn(usize, usize, &[f32]) -> Option<Vec<f32>> + Sync);

impl FloorLight {
    /// Trace the light in `scene`, whose [`stage`] `intersector` has, or
    /// `None` where there is no floor to see it on or nothing to throw it, or
    /// `stop` says so. `rough` as for [`throws`].
    pub fn trace(
        scene: &SceneSnapshot,
        intersector: &dyn Intersector,
        config: &IntegratorConfig,
        rough: bool,
        detail: Detail,
        seed: u32,
        clean: Option<Clean>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Option<FloorLight> {
        if !lands_in(scene, rough) {
            return None;
        }
        let floor = floor_of(scene, rough)?;
        let plan = caustics::plan_onto(scene, &floor, config.light_source_materials)?;
        let round = |pass: u32| landed_in(intersector, config, &plan, &floor, pass, seed);
        // A first round shows where the light goes.
        let first = round(0);
        let middle = vec2(plan.centre.x, plan.centre.z);
        let reach = Vec2::splat(plan.radius * REACH);
        let (low, high) = ((middle - reach).max(floor.low), (middle + reach).min(floor.high));
        if first.is_empty() || low.x >= high.x || low.y >= high.y {
            return Some(FloorLight { patches: Vec::new() });
        }
        let open = Open::over(scene, floor.ground.index(), floor.height, low, high);
        let (near_low, near_high) = bright(&first, low, high, &open);
        let mut near = Patch::new(near_low, near_high, detail.dots);
        let mut far = Patch::new(low, high, detail.dots / 16);
        let (mut rounds, mut landed) = (0, 0);
        let mut next = Some(first);
        while landed < detail.landed && rounds * (ROUND as usize) < detail.sent {
            if stop() {
                return None;
            }
            let photons = next.take().unwrap_or_else(|| round(rounds as u32));
            near.gather(&photons);
            far.gather(&photons);
            landed += photons.len();
            rounds += 1;
        }
        for patch in [&mut near, &mut far] {
            patch.finish(rounds, &open);
            if stop() {
                return None;
            }
            if let Some(cleaned) = clean.and_then(|clean| clean(patch.width, patch.height, &patch.light)).filter(|c| c.len() == patch.light.len()) {
                patch.light = cleaned;
            }
        }
        near.fade(None);
        far.fade(Some((near.low, near.high)));
        Some(FloorLight { patches: vec![near, far] })
    }

    /// How much light is added at a place on the floor, `x` and `z`, over
    /// what the floor has there in the open.
    pub fn at(&self, x: f32, z: f32) -> Spectrum {
        self.patches.iter().fold(Spectrum::ZERO, |sum, patch| sum + patch.at(vec2(x, z)))
    }
}

/// A round's photons on the floor, in the order they were sent.
fn landed_in(intersector: &dyn Intersector, config: &IntegratorConfig, plan: &CausticPlan, floor: &Floor, pass: u32, seed: u32) -> Vec<Landed> {
    const CHUNK: u32 = 4096;
    let chunks: Vec<Vec<Landed>> = (0..ROUND / CHUNK)
        .into_par_iter()
        .map(|chunk| {
            let mut out = Vec::new();
            let range = chunk * CHUNK..(chunk + 1) * CHUNK;
            caustics::trace_photons_onto(intersector, config, plan, Some(floor), pass, seed, range, ROUND, &mut |photon: Photon| {
                let power = photon.power;
                out.push(Landed { at: vec2(photon.position.x, photon.position.z), power: Vec3 { x: power.r, y: power.g, z: power.b } });
            });
            out
        })
        .collect();
    chunks.concat()
}

/// The part of the floor, within `low` to `high`, where a round's photons
/// `landed` bring more than [`FAINT`] of the light in the open, with room round
/// it to fade out in.
fn bright(landed: &[Landed], low: Vec2, high: Vec2, open: &Open) -> (Vec2, Vec2) {
    const SIDE: usize = 96;
    let mut rough = Patch::new(low, high, SIDE * SIDE);
    rough.gather(landed);
    rough.finish(1, open);
    let dot = vec2((high.x - low.x) / rough.width as f32, (high.y - low.y) / rough.height as f32);
    let (mut from, mut to) = (high, low);
    for (index, light) in rough.light.chunks_exact(3).enumerate() {
        if light.iter().fold(0.0f32, |a, &b| a.max(b)) > FAINT {
            let corner = vec2(low.x + (index % rough.width) as f32 * dot.x, low.y + (index / rough.width) as f32 * dot.y);
            from = from.min(corner);
            to = to.max(corner + dot);
        }
    }
    if from.x >= to.x || from.y >= to.y {
        return (low, high);
    }
    let room = (to - from) * (FADE * 1.3);
    ((from - room).max(low), (to + room).min(high))
}

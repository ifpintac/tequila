//! Caustics: the light a glass, a gem or a mirror focuses onto what is
//! around it (`docs/01` §6.5).
//!
//! A path from the camera finds that light only by chance. From a table under
//! a glass, it would have to bounce off the table *into* the glass along one
//! of the few directions that come out at a light, and light sampling cannot
//! help because the shadow ray stops at the glass. So the light is traced the
//! other way, as §6.5 asks: photons leave the lights, pass through the
//! surfaces that focus light (glass, liquids, gems, metal — smooth or nearly
//! so, with nothing matte about them), and are kept where they first land on
//! anything else. A camera path reads them at the first surface it sees that
//! does not focus light.
//!
//! Only those paths — light, one or more focusing events, a surface — are the
//! photons'. Everything else stays the path tracer's, and the path tracer
//! leaves exactly those out: past the surface where it read the photons, a
//! path that reaches the sky through focusing surfaces alone is not counted,
//! and a focusing surface there does not sample the lights
//! (`trace_path_with_caustics`). Shadow rays already stop at glass, so light
//! sampling from the reading surface never counted them.
//!
//! Each progressive pass traces a fresh set of photons and reads them with a
//! radius that shrinks from pass to pass (Knaus and Zwicker's probabilistic
//! progressive photon mapping, the independent-pass form of §6.5's SPPM):
//! each pass's image is a biased estimate whose bias falls as the radius
//! does, and the framebuffer's running mean of them converges.
//!
//! Photons are aimed at the mirror-smooth objects, not spread over the scene.
//! A photon that meets anything else first is not a caustic photon and would
//! be thrown away, so the ones that miss the smooth objects' bounding sphere
//! were never going to count: aiming at it costs no light and wastes none of
//! the budget.

use super::*;
use tequila_core::math::{Aabb, Vec3};

/// Photons traced a pass for a picture of so many pixels: one each, which
/// costs a quarter to a half on top of a pass and did more for a picture than
/// that time on samples; no fewer than §6.5's Caustics Quality of 1, and no
/// more than a pass can hold without a thought for memory.
///
/// The radius shrinks every pass, so more passes are what sharpen a caustic,
/// and a viewport pass is not held up.
pub fn photons_per_pass(pixels: usize) -> u32 {
    pixels.clamp(100_000, 1_500_000) as u32
}

/// Progressive radius reduction, §6.5's α.
const ALPHA: f32 = 0.7;

/// The first pass's radius, as a fraction of the smooth objects' bounding
/// radius. Around thirty photons fall inside it where a caustic is spread
/// evenly over the smooth objects' footprint.
const FIRST_RADIUS: f32 = 0.03;

/// A photon, where it landed.
#[derive(Clone, Copy, Debug)]
pub struct Photon {
    pub position: Vec3,
    /// The surface's normal on the side the photon arrived from.
    pub normal: Vec3,
    /// Towards where it came from.
    pub from: Vec3,
    pub power: Spectrum,
}

/// Where photons come from, and how likely each source is to be chosen.
#[derive(Clone, Debug)]
pub struct CausticPlan {
    /// The bounding sphere of every object that focuses light.
    pub centre: Vec3,
    pub radius: f32,
    /// What photons are aimed at: that sphere, or several smaller ones within
    /// it, one to each group of those objects.
    targets: Vec<Target>,
    /// Each source, and the target it sends these to.
    sources: Vec<(Source, usize)>,
    /// Running sum of the sources' share, ending at 1.
    cdf: Vec<f32>,
    /// How far out an environment photon starts.
    far: f32,
    glow: Glow,
}

/// The glowing triangles a photon can start from, each as its instance and
/// its index in its mesh, with the running sum of their power to choose by.
#[derive(Clone, Debug, Default)]
struct Glow {
    triangles: Vec<(u32, u32, f32)>,
    /// Each triangle's own share of the last sum.
    shares: Vec<f32>,
}

impl Glow {
    fn of(scene: &crate::scene::SceneSnapshot) -> Glow {
        let mut glow = Glow::default();
        let mut running = 0.0f64;
        for node in scene.emitters().nodes() {
            if let Some((instance, primitive, _)) = node.triangle {
                running += f64::from(node.power);
                glow.triangles.push((instance, primitive, running as f32));
                glow.shares.push(node.power);
            }
        }
        for share in &mut glow.shares {
            *share /= running as f32;
        }
        glow
    }

    /// A point of the glow, the way it faces there, what it gives off, and
    /// how likely the point was, over area.
    fn sample(&self, scene: &crate::scene::SceneSnapshot, u: f32, uv: Vec2) -> Option<(Vec3, Vec3, Spectrum, f32)> {
        let total = self.triangles.last()?.2;
        let index = self.triangles.partition_point(|t| t.2 <= u * total).min(self.triangles.len() - 1);
        let (instance, primitive, _) = self.triangles[index];
        let placed = scene.instances.get(instance as usize)?;
        let mesh = scene.meshes.get(placed.mesh.index())?;
        let [a, b, c] = mesh.triangle(primitive as usize).map(|v| placed.transform.point(mesh.positions[v as usize]));
        let at = tequila_core::sampling::sample_uniform_triangle(uv);
        let normal = placed.transform.normal(mesh.geometric_normal_scaled(primitive as usize)).try_normalize()?;
        let area = 0.5 * (b - a).cross(c - a).length();
        let point = a * at.x + b * at.y + c * (1.0 - at.x - at.y);
        (area > 0.0).then(|| (point, normal, scene.emitters().radiance(InstanceId(instance)), self.shares[index] / area))
    }

    /// A photon's start from the glow, its way, and its power were it the only
    /// one: towards the sphere at `centre`, or every way from within it.
    fn send(&self, scene: &crate::scene::SceneSnapshot, centre: Vec3, radius: f32, u: f32, uv: Vec2, way: Vec2) -> Option<(Ray, Spectrum)> {
        let (point, normal, radiance, density) = self.sample(scene, u, uv)?;
        let away = point - centre;
        let distance = away.length();
        let (direction, power) = if distance > radius * 1.001 {
            let axis = away / distance;
            let wide = radius * distance / (distance * distance - radius * radius).sqrt();
            let towards = on_disc(centre, axis, wide, way) - point;
            let direction = towards.normalize();
            let seen = direction.dot(axis).abs() * std::f32::consts::PI * wide * wide / towards.length_squared();
            (direction, radiance * (normal.dot(direction).max(0.0) * seen / density))
        } else {
            let local = tequila_core::sampling::sample_cosine_hemisphere(way);
            (Onb::from_normal(normal).to_world(local), radiance * (std::f32::consts::PI / density))
        };
        Some((Ray::new(tequila_core::math::offset_ray_origin(point, normal), direction), power))
    }
}

#[derive(Clone, Copy, Debug)]
enum Source {
    Environment,
    Light(usize),
    /// The parts that glow, for a floor told of its light.
    Glow,
}

/// The roughest surface that still focuses light, rather than spreading it.
///
/// Not only the mirror-smooth: glass and liquids from a CAD or OBJ export
/// usually carry some roughness — the reference bottle's is 0.24, OBJ's
/// shininess 32 — and a caustic from glass that is not quite smooth is
/// softer, not absent.
pub const FOCUSING_ROUGHNESS: f32 = 0.3;

/// Whether a surface focuses light: every lobe it has is a reflection or a
/// refraction (glass, liquid, gem, metal), smooth or nearly so. What photons
/// pass through, and what camera paths read past.
pub fn caustic_surface(material: &crate::material::Material, bsdf: &impl Bsdf) -> bool {
    let flags = bsdf.flags();
    if flags.is_pure_delta() {
        return true;
    }
    !flags.intersects(BsdfFlags::DIFFUSE | BsdfFlags::SUBSURFACE)
        && material.specular_roughness <= FOCUSING_ROUGHNESS
}

/// Whether `material` focuses light, by its own numbers: what a graph or a
/// label makes of it here and there is not asked.
pub fn focuses(scene: &crate::scene::SceneSnapshot, material: tequila_core::ids::MaterialId) -> bool {
    let material = scene.material(material);
    caustic_surface(material, &material.bsdf(0.0))
}

/// The floor photons are kept on, where that is all they are traced for.
///
/// A hair below what stands on it ([`crate::scene::SceneSnapshot::floor_gap`]):
/// the underside of a glass that stands on it is at the same height, and of
/// two surfaces in one place a ray meets either first. A photon that met the
/// floor before the glass had let it out never crossed the underside, and one
/// that met it after was past the floor already.
#[derive(Clone, Debug)]
pub(super) struct Floor {
    pub ground: InstanceId,
    /// Its height, how far that is below what stands on it, and its corners'
    /// `x` and `z`.
    pub height: f32,
    pub gap: f32,
    pub low: Vec2,
    pub high: Vec2,
    /// What each material throws.
    pub throws: Vec<floor_light::Throws>,
}

impl Floor {
    /// Where a ray on its way down meets it, and how far along.
    fn met_by(&self, ray: &Ray) -> Option<(f32, Vec3)> {
        if ray.direction.y >= -1e-9 {
            return None;
        }
        // One that left the underside a hair under it is on the floor.
        if ray.origin.y < self.height - self.gap {
            return None;
        }
        let t = ((self.height - ray.origin.y) / ray.direction.y).max(0.0);
        let at = ray.origin + ray.direction * t;
        let within = at.x >= self.low.x && at.x <= self.high.x && at.z >= self.low.y && at.z <= self.high.y;
        within.then_some((t, at))
    }

    fn throws(&self, material: tequila_core::ids::MaterialId) -> floor_light::Throws {
        self.throws.get(material.index()).copied().unwrap_or(floor_light::Throws::Nothing)
    }
}

/// Plan a scene's photons: `None` when there is nothing mirror-smooth to make
/// a caustic, or no light to make one with.
pub fn plan(intersector: &dyn Intersector) -> Option<CausticPlan> {
    plan_for(intersector.scene())
}

/// [`plan`] of `scene`, for what traces its photons by other means: the
/// graphics card.
pub fn plan_for(scene: &crate::scene::SceneSnapshot) -> Option<CausticPlan> {
    plan_with(scene, None, false)
}

/// One of the sources a [`CausticPlan`] chooses among, in its order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlannedSource {
    /// The light it is, by its place in the scene's; `None` the environment.
    pub light: Option<usize>,
    /// Which of [`CausticPlan::targets`] it sends photons to.
    pub target: usize,
    /// The share of all photons that are its own or an earlier one's: a draw
    /// under it and under no earlier one's chooses it.
    pub up_to: f32,
    /// Its own share, as a photon's power is divided by.
    pub share: f32,
}

/// [`plan`] for `floor`, which is told of its light: with each photon aimed at
/// one group of the parts that throw any, and with photons from the parts that
/// glow as well if `glowing`, whose light through glass the path tracer finds
/// by its bounces.
///
/// A sphere round several parts apart is mostly air: of the photons aimed at
/// the one round a ball, a cylinder and a block, seven in ten met nothing.
pub(super) fn plan_onto(scene: &crate::scene::SceneSnapshot, floor: &Floor, glowing: bool) -> Option<CausticPlan> {
    plan_with(scene, Some(floor), glowing)
}

fn plan_with(scene: &crate::scene::SceneSnapshot, floor: Option<&Floor>, glowing: bool) -> Option<CausticPlan> {
    let mut parts = Vec::new();
    for instance in &scene.instances {
        if instance.shadow_catcher.is_some() || instance.light_proxy || scene.mesh(instance.mesh).fibres.is_some() {
            continue;
        }
        let sends = match floor {
            Some(floor) => floor.throws(instance.material) != floor_light::Throws::Nothing,
            None => focuses(scene, instance.material),
        };
        if !sends {
            continue;
        }
        let mesh = scene.mesh(instance.mesh);
        let local = mesh.bounds();
        if local.is_empty() {
            continue;
        }
        let bounds = local.transformed(&instance.transform);
        let centre = bounds.center();
        let radius = mesh.positions.iter().map(|&p| (instance.transform.point(p) - centre).length_squared()).fold(0.0, f32::max).sqrt();
        parts.push((bounds, radius));
    }
    let bounds = parts.iter().fold(Aabb::EMPTY, |mut all, (bounds, _)| {
        all.extend(bounds);
        all
    });
    if bounds.is_empty() {
        return None;
    }
    let centre = bounds.center();
    let radius = bounds.bounding_radius().max(1e-4);
    let targets = targets(parts);

    // Each source's share, by the light it sends through the target's cross
    // section: a few fixed samples each, which only have to be about right —
    // the share is divided out of every photon it chooses.
    let mut sources = Vec::new();
    let mut shares = Vec::new();
    let mut add = |source: Source, target: usize, flux: f32| {
        if flux > 0.0 && flux.is_finite() {
            sources.push((source, target));
            shares.push(flux);
        }
    };
    let reads = |light: &crate::light::Light| {
        light.links.is_all()
            || match floor {
                Some(floor) => light.links.lights(floor.ground.0),
                None => (0..).zip(&scene.instances).any(|(i, part)| light.links.lights(i) && !part.light_proxy && !focuses(scene, part.material)),
            }
    };
    const PILOT: u32 = 64;
    let scene_bounds = scene.bounds();
    let far = (scene_bounds.bounding_radius() + (scene_bounds.center() - centre).length() + radius) * 1.5 + 1e-3;
    let pilot = |i: u32| {
        tequila_core::math::vec2(
            (i as f32 + 0.5) / PILOT as f32,
            ((i * 37 + 11) % PILOT) as f32 / PILOT as f32 + 0.5 / PILOT as f32,
        )
    };
    let glow = if glowing { Glow::of(scene) } else { Glow::default() };
    for (index, target) in targets.iter().enumerate() {
        let Target { centre, radius } = *target;
        let area = std::f32::consts::PI * radius * radius;
        let mut environment = 0.0f32;
        for i in 0..PILOT {
            if let Some(sample) = scene.environment.sample_from(centre, pilot(i)) {
                if sample.pdf > 0.0 {
                    environment += sample.radiance.luminance() / sample.pdf;
                }
            }
        }
        add(Source::Environment, index, environment / PILOT as f32 * area);
        for (number, light) in scene.lights.lights().iter().enumerate() {
            // One kept to parts that focus it, or to none in sight of the
            // floor, lights nothing a photon of its lands on.
            if !reads(light) {
                continue;
            }
            // A lamp that casts no shadow lets its light by everything, as its
            // shadow rays pass it all: nothing focuses it (`trace_photon`).
            // One that shows in reflections and lights nothing diffusely
            // lights nothing through glass either.
            if !light.enabled || !light.visibility.diffuse || !light.visibility.shadow {
                continue;
            }
            let flux: f32 = (0..PILOT)
                .filter_map(|i| aimed(light, centre, radius, far, pilot(i), pilot((i * 29 + 7) % PILOT), pilot((i * 13 + 5) % PILOT)))
                .filter(|(ray, _)| target.met_by(ray))
                .map(|(_, power)| power.luminance())
                .sum();
            // A beam that only grazes the sphere, which none of them took.
            let least = match &light.kind {
                crate::light::LightKind::Spot(spot) if flux <= 0.0 && grazes(spot, target) => spot.power() * 0.25,
                _ => 0.0,
            };
            add(Source::Light(number), index, flux.max(least) / PILOT as f32);
        }
        let flux = (0..PILOT)
            .filter_map(|i| {
                let way = pilot((i * 29 + 7) % PILOT);
                glow.send(scene, centre, radius, (i as f32 + 0.5) / PILOT as f32, pilot((i * 13 + 5) % PILOT), way)
            })
            .fold(0.0, |sum, (_, power)| sum + power.luminance());
        add(Source::Glow, index, flux / PILOT as f32);
    }
    let total: f32 = shares.iter().sum();
    if sources.is_empty() || total <= 0.0 {
        return None;
    }
    let mut running = 0.0;
    let cdf = shares
        .iter()
        .map(|share| {
            running += share / total;
            running
        })
        .collect();

    Some(CausticPlan { centre, radius, targets, sources, cdf, far, glow })
}

/// A sphere photons are aimed at.
#[derive(Clone, Copy, Debug)]
struct Target {
    centre: Vec3,
    radius: f32,
}

impl Target {
    /// Whether `ray` meets it, or starts in it.
    fn met_by(&self, ray: &Ray) -> bool {
        let to = self.centre - ray.origin;
        let along = to.dot(ray.direction);
        let squared = self.radius * self.radius;
        to.length_squared() <= squared || (along > 0.0 && to.length_squared() - along * along <= squared)
    }
}

/// The most groups photons are aimed at.
const TARGETS: usize = 12;

/// Spheres round `parts`, each its bounds and its radius about their middle,
/// in as few groups as leave little air in them.
fn targets(parts: Vec<(Aabb, f32)>) -> Vec<Target> {
    let round = |parts: &[(Aabb, f32)]| {
        let bounds = parts.iter().fold(Aabb::EMPTY, |mut all, (bounds, _)| {
            all.extend(bounds);
            all
        });
        let centre = bounds.center();
        let reach = parts.iter().map(|(part, radius)| (part.center() - centre).length() + radius).fold(0.0, f32::max);
        // A little over, for a ray that grazes what touches the sphere.
        Target { centre, radius: (reach.min(bounds.bounding_radius()) * 1.0001).max(1e-4) }
    };
    let area = |target: &Target| target.radius * target.radius;
    let first = round(&parts);
    let mut groups = vec![(parts, first)];
    let mut whole = vec![false];
    while groups.len() < TARGETS {
        // The largest group that has not been found to be better whole.
        let Some(largest) = (0..groups.len()).filter(|&i| !whole[i]).max_by(|&a, &b| area(&groups[a].1).total_cmp(&area(&groups[b].1))) else { break };
        let (parts, target) = &mut groups[largest];
        let middles = parts.iter().fold(Aabb::EMPTY, |mut all, (part, _)| {
            all.extend_point(part.center());
            all
        });
        let spread = middles.diagonal();
        let along = |p: Vec3| if spread.x >= spread.y && spread.x >= spread.z { p.x } else if spread.y >= spread.z { p.y } else { p.z };
        parts.sort_by(|a, b| along(a.0.center()).total_cmp(&along(b.0.center())));
        // Where the two groups it leaves have the least air.
        let step = (parts.len() / 32).max(1);
        let best = (step..parts.len())
            .step_by(step)
            .map(|at| (at, area(&round(&parts[..at])) + area(&round(&parts[at..]))))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, split)| *split < 0.9 * area(target));
        let Some((at, _)) = best else {
            whole[largest] = true;
            continue;
        };
        let rest = parts.split_off(at);
        *target = round(parts);
        let other = round(&rest);
        groups.push((rest, other));
        whole.push(false);
    }
    groups.into_iter().map(|(_, target)| target).collect()
}

impl CausticPlan {
    /// Where its photons come from. The parts that glow are sources of a
    /// floor's photons alone, which no [`plan_for`] has.
    pub fn sources(&self) -> impl Iterator<Item = PlannedSource> + '_ {
        (0..self.sources.len()).map(|index| {
            let (source, target) = self.sources[index];
            let light = match source {
                Source::Light(light) => Some(light),
                Source::Environment | Source::Glow => None,
            };
            PlannedSource { light, target, up_to: self.cdf[index], share: self.share(index) }
        })
    }

    /// The spheres they are aimed at, each its middle and its radius.
    pub fn targets(&self) -> impl Iterator<Item = (Vec3, f32)> + '_ {
        self.targets.iter().map(|target| (target.centre, target.radius))
    }

    /// How far out a photon from the environment starts.
    pub fn far(&self) -> f32 {
        self.far
    }

    /// The radius photons are read within on pass `pass` (from 0).
    pub fn radius(&self, pass: u32) -> f32 {
        let first = self.radius * FIRST_RADIUS;
        first * ((pass + 1) as f32).powf((ALPHA - 1.0) * 0.5)
    }

    fn choose(&self, u: f32) -> ((Source, usize), f32) {
        let index = self.cdf.iter().position(|&c| u < c).unwrap_or(self.cdf.len() - 1);
        (self.sources[index], self.share(index))
    }

    fn share(&self, index: usize) -> f32 {
        let previous = if index == 0 { 0.0 } else { self.cdf[index - 1] };
        (self.cdf[index] - previous).max(1e-9)
    }

    /// Whether a photon on its way along `ray`, aimed at target `target`, is
    /// that target's to send: of all it passes, the first in the list, so that
    /// where they overlap no photon is sent twice.
    fn sends(&self, ray: &Ray, target: usize) -> bool {
        self.targets.iter().position(|t| t.met_by(ray)) == Some(target)
    }
}

/// A point on a disc of radius `radius` about `centre`, facing `normal`.
fn on_disc(centre: Vec3, normal: Vec3, radius: f32, u: tequila_core::math::Vec2) -> Vec3 {
    let frame = Onb::from_normal(normal);
    let d = tequila_core::sampling::sample_uniform_disk_concentric(u);
    centre + frame.t * (d.x * radius) + frame.b * (d.y * radius)
}

/// Whether any of a spotlight's cone meets `target`.
fn grazes(spot: &crate::light::SpotLight, target: &Target) -> bool {
    let to = target.centre - spot.position;
    let d = to.length();
    d <= target.radius || (to / d).dot(spot.direction).clamp(-1.0, 1.0).acos() < spot.outer_angle + (target.radius / d).asin()
}

/// The cone a spotlight shines in: its solid angle.
fn cone_of(spot: &crate::light::SpotLight) -> f32 {
    std::f32::consts::TAU * (1.0 - spot.outer_angle.cos())
}

/// A photon on its way from `light` to the sphere at `centre`, and its power
/// were it the only one; `None` for a draw that carries nothing.
///
/// Aimed at the sphere as the light sees it: a disc through its middle,
/// facing a point on the light, wide enough to catch every line from that
/// point that touches the sphere. Or, from a spotlight whose cone is
/// narrower than that, anywhere in its cone. What the light sends to the
/// sphere's very middle is not asked: a beam onto one end of a row of
/// glasses, or a panel's narrow spread, passes the middle by.
fn aimed(light: &crate::light::Light, centre: Vec3, radius: f32, far: f32, first: Vec2, second: Vec2, third: Vec2) -> Option<(Ray, Spectrum)> {
    use crate::light::LightKind;
    let wide_at = |d: f32| {
        if d.is_finite() && d > radius * 1.001 {
            radius * d / (d * d - radius * radius).sqrt()
        } else if d.is_finite() {
            radius * 4.0
        } else {
            radius
        }
    };
    let area = |r: f32| std::f32::consts::PI * r * r;
    if let LightKind::Spot(spot) = &light.kind {
        let d = (centre - spot.position).length();
        let wide = wide_at(d);
        let cone = cone_of(spot);
        if cone * d * d < area(wide) {
            let cos = 1.0 - second.x * (1.0 - spot.outer_angle.cos());
            let sin = (1.0 - cos * cos).max(0.0).sqrt();
            let (y, x) = (std::f32::consts::TAU * second.y).sin_cos();
            let direction = Onb::from_normal(spot.direction).to_world(Vec3 { x: sin * x, y: sin * y, z: cos });
            let power = spot.intensity * (spot.falloff_at(cos) * cone);
            return (light.enabled && !power.is_black()).then(|| (Ray::new(spot.position, direction), power));
        }
    }
    let (way, d) = match (&light.kind, light.sample(centre, first)) {
        (_, Some(sample)) => (sample.direction, sample.distance),
        (LightKind::Area(crate::light::AreaLight { position, .. }) | LightKind::Spot(crate::light::SpotLight { position, .. }) | LightKind::Ies(crate::light::IesLight { position, .. }), None) => {
            let to = *position - centre;
            (to.try_normalize()?, to.length())
        }
        _ => return None,
    };
    let wide = wide_at(d);
    let at = on_disc(centre, way, wide, second);
    let sample = light.sample(at, third)?;
    let density = if sample.is_delta { 1.0 } else { sample.pdf };
    if density <= 0.0 || sample.radiance.is_black() {
        return None;
    }
    let facing = sample.direction.dot(way).abs();
    let power = sample.radiance * (facing * area(wide) / density);
    let origin = at + sample.direction * if sample.distance.is_finite() { sample.distance * (1.0 - 1e-4) } else { far };
    Some((Ray::new(origin, -sample.direction), power))
}

/// Trace photons `range` of `total` for pass `pass`, adding those that land
/// to `out`. Each photon's random numbers depend only on its index, the pass
/// and the seed, so the photons are the same however the range is split.
pub fn trace_photons(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    plan: &CausticPlan,
    pass: u32,
    seed: u32,
    range: std::ops::Range<u32>,
    total: u32,
    out: &mut Vec<Photon>,
) {
    trace_photons_onto(intersector, config, plan, None, pass, seed, range, total, &mut |photon| out.push(photon));
}

/// [`trace_photons`], or with a `floor` those that land on it alone, by the
/// rules of the light a floor is told of (`super::floor_light`).
#[allow(clippy::too_many_arguments)]
pub(super) fn trace_photons_onto(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    plan: &CausticPlan,
    floor: Option<&Floor>,
    pass: u32,
    seed: u32,
    range: std::ops::Range<u32>,
    total: u32,
    out: &mut impl FnMut(Photon),
) {
    let scene = intersector.scene();
    let area = |r: f32| std::f32::consts::PI * r * r;
    for index in range {
        // A stream of its own, apart from every pixel's: photons are
        // numbered past any image's rows.
        let mut sampler = Sampler::new(index % 4096, 1_000_000 + index / 4096, pass, seed ^ 0x9e37_79b9);
        let ((source, target), share) = plan.choose(sampler.next_unstructured());
        let Target { centre, radius } = plan.targets[target];
        let emitted = total as f32 * share;
        let lamp = match source {
            Source::Environment | Source::Glow => None,
            Source::Light(light) => scene.lights.lights().get(light),
        };
        let (ray, power) = match source {
            Source::Environment => {
                let Some(sample) = scene.environment.sample_from(centre, sampler.next_unstructured2()) else {
                    continue;
                };
                if sample.pdf <= 0.0 || sample.radiance.is_black() {
                    continue;
                }
                let at = on_disc(centre, sample.direction, radius, sampler.next_unstructured2());
                let back = if sample.distance.is_finite() {
                    (sample.distance * 0.999).min(plan.far)
                } else {
                    plan.far
                };
                let power = sample.radiance * (area(radius) / (sample.pdf * emitted));
                (Ray::new(at + sample.direction * back, -sample.direction), power)
            }
            Source::Light(light) => {
                let Some(light) = scene.lights.lights().get(light) else { continue };
                let draws = (sampler.next_unstructured2(), sampler.next_unstructured2(), sampler.next_unstructured2());
                let Some((ray, power)) = aimed(light, centre, radius, plan.far, draws.0, draws.1, draws.2) else { continue };
                (ray, power * (1.0 / emitted))
            }
            Source::Glow => {
                let (u, uv, way) = (sampler.next_unstructured(), sampler.next_unstructured2(), sampler.next_unstructured2());
                let Some((ray, power)) = plan.glow.send(scene, centre, radius, u, uv, way) else { continue };
                (ray, power * (1.0 / emitted))
            }
        };
        if power.is_finite() && !power.is_black() && plan.sends(&ray, target) {
            trace_photon(intersector, config, ray, power, lamp, floor, &mut sampler, out);
        }
    }
}

/// Follow one photon through mirror-smooth surfaces to where it lands.
///
/// From `lamp`, or the environment for `None`. It passes what that light's
/// shadow rays pass - a part that casts no shadow, one the lamp's shadows are
/// linked away from - as the light it is passes it: a glass that casts no
/// shadow focuses none of the light it lets by, which the light samples
/// beyond it already count, so its caustic was that light twice. Bent by
/// another glass first it passes it still: a part inside a glass that casts
/// no shadow cast one in the light the glass focuses. And it lands only on
/// what the lamp lights (light linking), as manifold caustics do.
fn trace_photon(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    mut ray: Ray,
    mut power: Spectrum,
    lamp: Option<&crate::light::Light>,
    floor: Option<&Floor>,
    sampler: &mut Sampler,
    out: &mut impl FnMut(Photon),
) {
    let scene = intersector.scene();
    let mut media = MediumStack::default();
    let mut smooth_events = 0u32;
    let mut crossings = 0u32;
    let mut wavelength: Option<f32> = None;
    let mut registers = shade::Registers::new();
    let mut scratch = crate::material::Material::default();
    let mut bump_registers = shade::Registers::new();
    let mut bump_scratch = crate::material::Material::default();
    let start = power.max_component();
    let limit = config.max_transmission_bounces.max(4) + 4;
    // Whether anything has turned the photon aside, rather than let it
    // straight on as a thin wall does. Asked of a floor's photons alone.
    let mut turned = false;

    while smooth_events <= limit {
        let hit = intersector.intersect(&ray);
        if let Some(floor) = floor {
            let nearest = hit.as_ref().map_or(f32::INFINITY, |hit| hit.t);
            if let Some((t, position)) = floor.met_by(&ray).filter(|&(t, _)| t < nearest) {
                if turned && lamp.is_none_or(|lamp| lamp.links.lights(floor.ground.0)) {
                    if let Some(volume) = media.top(None).and_then(|m| m.volume.as_ref()) {
                        power *= volume.transmittance_over(t);
                    }
                    out(Photon { position, normal: Vec3::Y, from: -ray.direction, power });
                }
                return;
            }
        }
        let Some(hit) = hit else { return };
        let Some(instance) = scene.instances.get(hit.instance.0 as usize) else { return };
        let through = |ray: &Ray, crossings: &mut u32| {
            *crossings += 1;
            let (geometric, _) = hit.facing_forward(ray.direction);
            Ray::new(hit.offset(-geometric), ray.direction)
        };

        // A light's visible stand-in is not there for light, and the photon
        // passes what casts none of its light's shadow.
        let open = !instance.casts_shadows || lamp.is_some_and(|lamp| !lamp.shadow_links.lights(hit.instance.0));
        if instance.light_proxy || open {
            if crossings >= MAX_CUTOUT_CROSSINGS {
                return;
            }
            ray = through(&ray, &mut crossings);
            continue;
        }
        // Past the floor, whose own surface is further down
        // (`floor_light::stage`).
        if floor.is_some_and(|floor| floor.ground == hit.instance) {
            return;
        }
        // Where it lands, if the lamp lights that.
        let lit = lamp.is_none_or(|lamp| lamp.links.lights(hit.instance.0));

        // What absorbs on the way: coloured glass, a liquid.
        if let Some(volume) = media.top(None).and_then(|m| m.volume.as_ref()) {
            power *= volume.transmittance_over(hit.t);
        }
        // A medium that scatters takes the photon out of the smooth chain.
        if media.top(None).is_some_and(|m| m.scattering.is_some()) {
            return;
        }

        let (geometric_normal, shading_normal) = hit.facing_forward(ray.direction);

        // The floor as a shadow catcher: where a caustic on it is read - one
        // that catches shadows; one with its shadows off leaves the picture
        // alone, the light a glass focuses on it too (Cycles does not show
        // such a floor at all). The photon stops there either way.
        if instance.shadow_catcher.is_some() && !config.ground_illumination {
            if floor.is_none() && smooth_events > 0 && lit && instance.shadow_catcher.is_some_and(|c| c.shadows) {
                out(Photon { position: hit.position, normal: geometric_normal, from: -ray.direction, power });
            }
            return;
        }

        // A fibre focuses nothing, whatever it is made of: the photon lands
        // on it, as on any rough surface.
        if scene.fibre_at(&hit, ray.direction).is_some() {
            if floor.is_none() && smooth_events > 0 && lit {
                out(Photon { position: hit.position, normal: geometric_normal, from: -ray.direction, power });
            }
            return;
        }

        let base = scene.material(hit.material);
        let boundary = is_boundary(base);
        // The medium this surface bounds, keyed by solid as the camera's
        // paths key it (`SceneSnapshot::solid`): a photon through a shell
        // split by material leaves its volume where the shell ends.
        let solid = if boundary { scene.solid(hit.instance) } else { hit.instance };
        if boundary
            && crossings < MAX_CUTOUT_CROSSINGS
            && media.beyond(solid, base.medium_priority) == media.top(None).map(|m| m.instance)
        {
            if super::enters_by_hole(scene, &hit, &media, solid, sampler) {
                media.cross_hole(solid);
            } else {
                media.cross_with(solid, base, scene.density(hit.instance));
            }
            ray = through(&ray, &mut crossings);
            continue;
        }

        let shading_normal = if shading_normal.dot(geometric_normal) <= 0.0 {
            geometric_normal
        } else {
            shading_normal
        };
        let point = scene
            .program(hit.material)
            .map(|_| scene.shading_point_along(&hit, shading_normal, config.pixel_spread, ray.direction));
        let material = match (scene.program(hit.material), &point) {
            (Some(program), Some(point)) => shade::shade(program, &scene.textures, point, &mut registers, &mut scratch),
            _ => base,
        };
        let shading_normal = match (scene.bump(hit.material), &point) {
            (Some(bump), Some(point)) => crate::surface_bump::bumped_normal(
                bump,
                scene,
                &hit,
                point,
                shading_normal,
                &registers,
                &mut bump_registers,
                &mut bump_scratch,
            ),
            _ => shading_normal,
        };
        if scene.has_cutouts() && material.geometry_opacity < 0.999 {
            if crossings < MAX_CUTOUT_CROSSINGS && sampler.next_unstructured() >= material.geometry_opacity {
                // Into the part or out of it by a hole, as the camera's
                // paths go.
                if super::has_inside(material, boundary) || media.hollow_in(solid) {
                    media.cross_hole(solid);
                }
                ray = through(&ray, &mut crossings);
                continue;
            }
        }
        // And a skin to what came in by one.
        let hollow = media.hollow_in(solid);
        let boundary = boundary && !hollow;
        let of_skin;
        let material = if hollow {
            of_skin = super::skin(material);
            &of_skin
        } else {
            material
        };

        // Dispersion, as the camera path does it: a photon takes one
        // wavelength at its first dispersive surface and keeps it.
        let dispersed;
        let material = if material.transmission_weight > 0.0 && material.transmission_dispersion_abbe > 0.0 {
            let lambda = match wavelength {
                Some(lambda) => lambda,
                None => {
                    // For a picture of the floor, drawn and coloured as the
                    // glass itself is in Cycles (`spectral`).
                    let u = sampler.next_unstructured();
                    let (lambda, colour) = if floor.is_some() {
                        crate::spectral::alone_within(u)
                    } else {
                        let lambda = tequila_materials::dispersion::sample(u);
                        (lambda, tequila_materials::dispersion::weight(lambda))
                    };
                    power *= colour;
                    wavelength = Some(lambda);
                    lambda
                }
            };
            dispersed = crate::material::Material {
                specular_ior: tequila_materials::dispersion::ior_at(
                    material.specular_ior,
                    material.transmission_dispersion_abbe,
                    lambda,
                ),
                ..material.clone()
            };
            &dispersed
        } else {
            material
        };
        let shaded = material;
        let (from_inside, relative_ior) = if boundary {
            let here = media.top(None).map(|m| m.instance);
            let there = media.beyond(solid, base.medium_priority);
            let n_here = media.ior_of(here, None);
            let n_there = media.ior_of(there, Some(shaded));
            if n_there >= n_here {
                (false, n_there / n_here)
            } else {
                (true, n_here / n_there)
            }
        } else {
            (false, shaded.specular_ior)
        };
        let reindexed;
        let material = if (relative_ior - shaded.specular_ior).abs() > 1e-6 {
            reindexed = crate::material::Material { specular_ior: relative_ior, ..shaded.clone() };
            &reindexed
        } else {
            shaded
        };
        let bsdf = if from_inside { material.bsdf_from_inside(0.0) } else { material.bsdf(0.0) };

        // Anything that does not focus light is where the photon lands — if
        // a focusing surface sent it; light that comes straight from the
        // source is the path tracer's. A floor's photons go on from all of a
        // material that throws light on it, whatever it is made of just
        // here, as the floor's own rays stop at all of it.
        let goes_on = match floor {
            Some(floor) => floor.throws(hit.material) != floor_light::Throws::Nothing,
            None => caustic_surface(material, &bsdf),
        };
        if !goes_on {
            if floor.is_none() && smooth_events > 0 && lit {
                out(Photon { position: hit.position, normal: geometric_normal, from: -ray.direction, power });
            }
            return;
        }

        let onb = Onb::from_normal(shading_normal);
        let wo = onb.to_local(-ray.direction);
        if wo.z <= 0.0 {
            return;
        }
        let Some(sample) = bsdf.sample(wo, sampler.next_unstructured2(), sampler.next_unstructured()) else {
            return;
        };
        if sample.pdf <= 0.0 || sample.f.is_black() {
            return;
        }
        let wi = onb.to_world(sample.wi);
        if !sample.is_transmission && wi.dot(geometric_normal) <= 0.0 {
            return;
        }
        // Flux, not radiance: a refraction concentrates radiance by the
        // square of the relative index, and a photon's power does not
        // change with the solid angle it is squeezed into.
        let mut weight = sample.throughput_weight();
        if sample.is_transmission {
            weight *= sample.eta * sample.eta;
            if sample.flags.contains(BsdfFlags::SUBSURFACE) {
                return;
            }
            if boundary || hollow {
                media.cross_with(solid, shaded, scene.density(hit.instance));
            }
        }
        power *= weight;
        turned |= !sample.is_transmission || floor.is_some_and(|floor| floor.throws(hit.material) == floor_light::Throws::All);
        smooth_events += 1;
        if !power.is_finite() || power.is_black() {
            return;
        }
        // Russian roulette once a photon has lost most of what it carried,
        // kept in proportion and scaled up, so the average is unchanged.
        let carried = power.max_component() / start.max(1e-12);
        if carried < 0.1 {
            if sampler.next_unstructured() >= carried {
                return;
            }
            power *= 1.0 / carried;
        }
        ray = Ray {
            origin: hit.offset(if sample.is_transmission { -geometric_normal } else { geometric_normal }),
            direction: wi,
            t_min: 0.0,
            t_max: f32::INFINITY,
            time: ray.time,
        };
    }
}

/// One pass's photons, indexed by where they are.
#[derive(Clone, Debug)]
pub struct CausticMap {
    photons: Vec<Photon>,
    radius: f32,
    cell: f32,
    /// A hashed grid of cells `cell` wide: `starts[h]..starts[h + 1]` in
    /// `order` are the photons whose cell hashes to `h`.
    starts: Vec<u32>,
    order: Vec<u32>,
    /// A few directions and weights of the environment, for the light a
    /// shadow catcher would receive with nothing in the way.
    sky: Vec<(Vec3, f32)>,
}

/// How finely a reading's width is chosen ([`CausticMap::estimate`]): at its
/// narrowest, an eighth of the pass's radius.
const RINGS: usize = 64;

/// How many photons a reading wants ([`CausticMap::estimate`]): where more lie
/// within the pass's radius, it is as narrow as holds these. Against long
/// references of three pictures of glass, 8 came out nearer than 16, 32 or no
/// limit, in the same time.
const ENOUGH: f32 = 8.0;

fn cell_of(p: Vec3, cell: f32) -> (i32, i32, i32) {
    ((p.x / cell).floor() as i32, (p.y / cell).floor() as i32, (p.z / cell).floor() as i32)
}

fn hash((x, y, z): (i32, i32, i32), buckets: usize) -> usize {
    let h = (x as u32).wrapping_mul(73_856_093) ^ (y as u32).wrapping_mul(19_349_663) ^ (z as u32).wrapping_mul(83_492_791);
    h as usize & (buckets - 1)
}

/// A few directions of `scene`'s environment and what each stands for of its
/// light, for [`CausticMap::open_sky`].
pub fn open_sky_of(scene: &crate::scene::SceneSnapshot) -> Vec<(Vec3, f32)> {
    const SKY: u32 = 256;
    (0..SKY)
        .filter_map(|i| {
            let u = tequila_core::math::vec2((i as f32 + 0.5) / SKY as f32, ((i * 97 + 13) % SKY) as f32 / SKY as f32 + 0.5 / SKY as f32);
            let sample = scene.environment.sample(u)?;
            (sample.pdf > 0.0).then(|| (sample.direction, sample.radiance.luminance() / (sample.pdf * SKY as f32)))
        })
        .collect()
}

impl CausticMap {
    pub fn build(intersector: &dyn Intersector, photons: Vec<Photon>, radius: f32) -> CausticMap {
        let cell = (radius * 2.0).max(1e-6);
        let buckets = (photons.len() * 2).next_power_of_two().max(64);
        let mut counts = vec![0u32; buckets + 1];
        for photon in &photons {
            counts[hash(cell_of(photon.position, cell), buckets) + 1] += 1;
        }
        for i in 1..counts.len() {
            counts[i] += counts[i - 1];
        }
        let starts = counts.clone();
        let mut fill = counts;
        let mut order = vec![0u32; photons.len()];
        for (index, photon) in photons.iter().enumerate() {
            let h = hash(cell_of(photon.position, cell), buckets);
            order[fill[h] as usize] = index as u32;
            fill[h] += 1;
        }
        CausticMap { photons, radius, cell, starts, order, sky: open_sky_of(intersector.scene()) }
    }

    pub fn len(&self) -> usize {
        self.photons.len()
    }

    pub fn is_empty(&self) -> bool {
        self.photons.is_empty()
    }

    /// The light the photons bring to `position`, on the side `normal` faces,
    /// each weighed by `response` (the surface's BSDF towards where it came
    /// from): reflected radiance when `response` is the BSDF, irradiance when
    /// it is 1.
    pub fn estimate(&self, position: Vec3, normal: Vec3, mut response: impl FnMut(Vec3) -> Spectrum) -> Spectrum {
        if self.photons.is_empty() {
            return Spectrum::ZERO;
        }
        let r2 = self.radius * self.radius;
        // How many lie within each of `RINGS` discs about the point, each a
        // ring of the same area wider than the last.
        let mut within = [0u32; RINGS];
        self.near(position, normal, r2, |_, distance| within[((distance / r2 * RINGS as f32) as usize).min(RINGS - 1)] += 1);
        for ring in 1..RINGS {
            within[ring] += within[ring - 1];
        }
        // As wide as it takes to hold `ENOUGH` of them, by how close they lie
        // at each step in: a fixed share of a disc's area at a time, so that
        // how wide it ends depends on how close they lie and not on where
        // the last of them happens to be, which would make it brighter.
        let mut rings = RINGS;
        loop {
            let found = within[rings - 1] as f32;
            let wanted = (rings as f32 * ENOUGH / found.max(1.0)).ceil().max(1.0) as usize;
            if wanted >= rings {
                break;
            }
            rings = wanted;
        }
        let r2 = r2 * rings as f32 / RINGS as f32;
        let mut sum = Spectrum::ZERO;
        self.near(position, normal, r2, |photon, _| sum += response(photon.from) * photon.power);
        sum * (1.0 / (std::f32::consts::PI * r2))
    }

    /// Every photon on the side `normal` faces whose distance from `position`
    /// is within `reach_squared`, and that distance, squared.
    fn near(&self, position: Vec3, normal: Vec3, reach_squared: f32, mut each: impl FnMut(&Photon, f32)) {
        let buckets = self.starts.len() - 1;
        let reach = reach_squared.sqrt();
        let low = cell_of(position - Vec3::splat(reach), self.cell);
        let high = cell_of(position + Vec3::splat(reach), self.cell);
        // At most two cells a side: a cell is a diameter wide.
        let mut seen = [usize::MAX; 8];
        let mut seen_len = 0;
        for x in low.0..=high.0 {
            for y in low.1..=high.1 {
                for z in low.2..=high.2 {
                    let h = hash((x, y, z), buckets);
                    // Two cells can hash alike; a bucket is read once.
                    if seen[..seen_len].contains(&h) {
                        continue;
                    }
                    if seen_len < seen.len() {
                        seen[seen_len] = h;
                        seen_len += 1;
                    }
                    for &i in &self.order[self.starts[h] as usize..self.starts[h + 1] as usize] {
                        let photon = &self.photons[i as usize];
                        let distance = (photon.position - position).length_squared();
                        if distance > reach_squared || photon.normal.dot(normal) < 0.7 {
                            continue;
                        }
                        each(photon, distance);
                    }
                }
            }
        }
    }

    /// The irradiance, as luminance, the environment and the lights would
    /// bring to a point facing `normal` with nothing in the way: what a
    /// shadow catcher's caustic is measured against.
    pub fn open_sky(&self, intersector: &dyn Intersector, position: Vec3, normal: Vec3) -> f32 {
        let mut total: f32 = self.sky.iter().map(|(d, w)| d.dot(normal).max(0.0) * w).sum();
        for light in intersector.scene().lights.lights() {
            if let Some(sample) = light.sample(position, tequila_core::math::vec2(0.5, 0.5)) {
                let density = if sample.is_delta { 1.0 } else { sample.pdf };
                if density > 0.0 {
                    total += sample.radiance.luminance() * sample.direction.dot(normal).max(0.0) / density;
                }
            }
        }
        total
    }
}

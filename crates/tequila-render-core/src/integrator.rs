//! Unidirectional path tracing with next-event estimation and multiple
//! importance sampling — the algorithm of `docs/01-RENDERER-CORE.md` §3.1.
//!
//! This is the workhorse. It handles everything except the caustic paths of
//! §6.5 — light through glass or off a mirror onto a surface — which
//! [`caustics`] traces from the lights when caustics are on.

pub mod caustics;
pub mod floor_light;
pub mod manifold;

use crate::intersect::{Hit, Intersector};
use crate::light::LightLinks;
use crate::material::Scattering;
use crate::scene::ShadowCatcher;
use crate::shade;
use crate::settings::{IntegratorConfig, ShadowGlass};
use tequila_core::exact;
use tequila_core::ids::InstanceId;
use tequila_core::math::{offset_ray_origin_at, Onb, Ray, Vec2, Vec3};
use tequila_core::sampler::Sampler;
use tequila_core::sampling::mis_power;
use tequila_core::spectrum::Spectrum;
use crate::aov::PathPasses;
use crate::lpe::{LpeMatcher, Scatter, Transport};
use crate::spectral::{Carried, PathColour};
use tequila_materials::{Bsdf, BsdfFlags};

/// Radiance plus the auxiliary outputs a single path produces.
///
/// Albedo and normal are the denoiser's guide buffers. `docs/01` §13 is blunt
/// about them: "Denoising the beauty pass alone destroys texture detail; with
/// guides it preserves it." They are taken from the first non-specular vertex,
/// not the first hit, so that a mirror contributes the albedo of what it
/// reflects rather than a featureless white.
#[derive(Clone, Copy, Debug, Default)]
pub struct PathResult {
    pub radiance: Spectrum,
    pub albedo: Spectrum,
    pub normal: Vec3,
    /// Distance to the first hit; `f32::INFINITY` if the ray escaped.
    pub depth: f32,
    /// True when the camera ray hit nothing — the pixel is background, and
    /// alpha is zero there.
    pub escaped: bool,
    /// How much of this pixel is *product* rather than background, 0 to 1.
    ///
    /// Binary for ordinary geometry, which either is there or is not. A shadow
    /// catcher is where it stops being binary: a shadow on an invisible floor
    /// has to come out as partial alpha, or compositing the render over
    /// anything else loses the shadow entirely.
    pub coverage: f32,
    /// Energy discarded by firefly rejection, for the auditing AOV of §3.5.
    pub clamped_energy: f32,
    /// World position of the first hit, for §12's Position pass. Compositors
    /// want it and it costs a copy.
    pub position: Vec3,
    /// How large the numbers `position` was worked out from were (its
    /// [`Hit::magnitude`]), for a ray that starts from it.
    pub magnitude: f32,
    /// The way the first hit's own surface faces, as it is shaded, for the
    /// occlusion pass. Not `normal`, a guide: at clear glass or a mirror
    /// that is the way what shows in it faces.
    pub facing: Vec3,
    /// The instance and material the camera ray landed on, for the ID passes
    /// and for Cryptomatte. `u32::MAX` where the ray hit nothing.
    pub object_id: u32,
    pub material_id: u32,
    /// Direct lighting as it would be with nothing in the way, and as it
    /// actually is. §12's Shadow pass is the ratio, and it is accumulated here
    /// rather than derived because the two differ only inside next-event
    /// estimation, where the shadow ray is traced.
    pub direct_unshadowed: Spectrum,
    pub direct_visible: Spectrum,
    /// Ambient occlusion at the first hit: the fraction of a short hemisphere
    /// of rays that were blocked.
    pub occlusion: f32,
    /// The labels at the first hit, alone, premultiplied (§12's Labels
    /// pass), and how much of the pixel they cover.
    pub labels: Spectrum,
    pub labels_alpha: f32,
    /// The one wavelength the path carried, if it met a dispersive material
    /// (§7.4). Its radiance is then coloured by that wavelength, which firefly
    /// rejection has to see past or it clips some colours more than others.
    pub wavelength: Option<f32>,
    /// On a spectral path (§7.4), how luminous the film finds the light it
    /// carries per unit, for the same reason: the luminance a flat spectrum
    /// gives through its wavelengths, or through its hero alone once a
    /// dispersive surface has dropped the others. `None` on an RGB path.
    pub hue: Option<f32>,
    /// The part of `radiance` that is the background the camera saw where
    /// nothing covered it: all of it for a ray that escaped (through a
    /// cutout's holes included), the backdrop's share on a shadow catcher.
    /// An image with alpha leaves it out, since there the background is
    /// transparent; one without keeps it.
    pub background: Spectrum,
    /// The camera ray met one of §4.4's fibres first: something finer than
    /// a pixel, whose glints are a few of its samples by right rather than
    /// outliers among them (see `Framebuffer`'s firefly rejection).
    pub fine: bool,
}

/// The light-path machinery a path carries while it is traced.
///
/// Passed in rather than returned because it holds buffers: a matcher's state
/// and a path's per-pass sums are both reused across every path a thread
/// traces. An empty one — which is what a viewport render uses — allocates
/// nothing and makes every routing decision a branch on zero.
#[derive(Clone, Debug, Default)]
pub struct PathAovs {
    pub matcher: LpeMatcher,
    pub passes: PathPasses,
}

impl PathAovs {
    pub fn new(expressions: Vec<crate::lpe::Lpe>) -> PathAovs {
        let count = expressions.len();
        PathAovs {
            matcher: LpeMatcher::new(expressions),
            passes: PathPasses::new(count),
        }
    }

    #[inline]
    fn is_off(&self) -> bool {
        self.matcher.is_empty()
    }

    /// Route one contribution to whichever passes accept the path as it
    /// stands, ended at a light of `group` (§5.5's light layers).
    #[inline]
    fn contribute(&mut self, contribution: Spectrum, group: crate::lpe::LightGroup) {
        if self.is_off() || contribution.is_black() {
            return;
        }
        let mask = self.matcher.accepting_at_light(group);
        self.passes.add(mask, contribution);
    }

    /// Route a light sample's light, each part as the path would stand had it
    /// scattered off this vertex that way and then by the `beyond` events on
    /// its way to the light, from the states in `saved`, which are the path
    /// before this vertex. Leaves the matcher moved on; the caller restores
    /// it. `carried` is what the path makes of a part on its way to the film:
    /// the part times its throughput.
    fn contribute_lit(
        &mut self,
        carried: impl Fn(Spectrum) -> Spectrum,
        lit: Lit,
        group: crate::lpe::LightGroup,
        saved: &[u64],
        beyond: &[(Transport, Scatter)],
    ) {
        if self.is_off() {
            return;
        }
        let transport = if lit.through { Transport::Transmit } else { Transport::Reflect };
        for (part, scatter) in [(lit.diffuse, Scatter::Diffuse), (lit.glossy, Scatter::Glossy)] {
            if part.is_black() {
                continue;
            }
            self.matcher.restore(saved);
            self.matcher.scatter(transport, scatter);
            for &(transport, scatter) in beyond {
                self.matcher.scatter(transport, scatter);
            }
            self.contribute(carried(part), group);
        }
    }
}

/// What one light sample brings, split by the part of the surface's response
/// that turned it towards the path.
///
/// The light path expressions tell a diffuse event at this vertex from a
/// glossy one, so the sample's light has to be told apart the same way.
/// Routed whole, before the vertex's own event, it was routed as if the
/// path had never met this surface: light from a lamp on the first surface
/// the camera saw was in no component pass at all, and light taken at the
/// second counted as direct.
#[derive(Clone, Copy, Debug, Default)]
struct Lit {
    diffuse: Spectrum,
    glossy: Spectrum,
    /// Through the surface rather than off it.
    through: bool,
}

impl Lit {
    /// The BSDF `f` and its diffuse lobes alone `f_diffuse`, in one
    /// direction, each times `scale`.
    fn new(f: Spectrum, f_diffuse: Spectrum, scale: Spectrum, through: bool) -> Lit {
        Lit {
            diffuse: f_diffuse * scale,
            glossy: (f - f_diffuse) * scale,
            through,
        }
    }

    /// The same when there are passes to route it to, and otherwise the
    /// whole of it as one part: telling the lobes apart costs the BSDF a
    /// second evaluation, which a render without passes has no use for.
    fn of(f: Spectrum, diffuse: impl FnOnce() -> Spectrum, scale: Spectrum, through: bool, passes: bool) -> Lit {
        Lit::new(f, if passes { diffuse() } else { f }, scale, through)
    }

    fn total(&self) -> Spectrum {
        self.diffuse + self.glossy
    }
}

/// One in how many vertices past the first surface the camera sees take a
/// manifold sample, each counted as many times (`manifold`).
const MANIFOLD_PAST_BOUNCE: f32 = 4.0;

/// How many cutout surfaces one ray may cross before it gives up.
///
/// A bound, not a budget: crossings are free in the sense that matters — they
/// spend no bounce and change no weight — so this exists only to stop a
/// pathological scene from looping for ever. Sixty-four is far past any real
/// stack of foliage or mesh, and a path that reaches it is treated as blocked
/// rather than as unoccluded, which errs towards a shadow rather than towards
/// a light leak.
const MAX_CUTOUT_CROSSINGS: u32 = 64;

/// How many surfaces the seeding probe of [`enclosing_media`] will cross.
///
/// A bound rather than a budget, for the same reason [`MAX_CUTOUT_CROSSINGS`]
/// is one. A probe that runs out has found geometry far too layered for the
/// medium stack to describe anyway, and answering "outside" then is the
/// answer that matches what the camera is nearly always doing.
const MAX_ENCLOSURE_CROSSINGS: u32 = 32;

/// The media a path starts inside, if it starts inside any.
///
/// Decided by counting crossings along a line rather than by reading a
/// normal: an odd number of surfaces of one solid between the origin and
/// infinity means the origin is within it. That is true of any closed mesh
/// however it is wound, which is the whole point — the winding is the thing
/// that cannot be trusted here. A solid modelled as several open parts is
/// counted as the one it is ([`SceneSnapshot::solid`]).
///
/// Only the boundaries of media are counted. An opaque object the camera has
/// been pushed inside of has no interface to get the wrong way round, and
/// counting it would cost every scene the probe for nothing.
///
/// The line runs back from the ray's origin, away from where it looks, not
/// on ahead. Any line out to infinity will do, and the one behind a camera
/// usually meets nothing, where the one ahead crosses everything in view:
/// each part one more step past a surface, and a step past one of two
/// surfaces lying in one plane passes the other unseen. A frosted label laid
/// flat on the palma P8's back shell did that: counted from the front, the
/// shell was crossed once, and the screen in front of the label showed
/// through a dark patch of the shell's volume.
///
/// [`SceneSnapshot::solid`]: crate::scene::SceneSnapshot::solid
fn enclosing_media(intersector: &dyn Intersector, ray: &Ray) -> MediumStack {
    let scene = intersector.scene();
    let mut media = MediumStack::default();
    // Nothing in the scene refracts, so nothing can be the wrong way round.
    if !scene.has_transmissive() {
        return media;
    }

    let mut counts: [(InstanceId, tequila_core::ids::MaterialId, u32); MAX_MEDIA] =
        [(InstanceId(u32::MAX), tequila_core::ids::MaterialId(0), 0); MAX_MEDIA];
    let mut used = 0usize;
    let mut probe = Ray { direction: -ray.direction, ..*ray };
    for _ in 0..MAX_ENCLOSURE_CROSSINGS {
        let Some(hit) = intersector.intersect(&probe) else {
            break;
        };
        // Only what has an inside: a thin-walled shell is a surface with no
        // medium behind it, whatever its mesh encloses.
        if is_boundary(scene.material(hit.material)) {
            let solid = scene.solid(hit.instance);
            match counts[..used].iter_mut().find(|(i, _, _)| *i == solid) {
                Some((_, _, n)) => *n += 1,
                // More than a handful of media along one ray is past what the
                // stack holds; stop counting rather than grow, and let the
                // extra ones read as outside.
                None if used < MAX_MEDIA => {
                    counts[used] = (solid, hit.material, 1);
                    used += 1;
                }
                None => {}
            }
        }
        // Past the surface just crossed, so the next query cannot find it
        // again. `facing_forward` is what turns the normal to point back
        // towards where the probe came from, which the stored one does not do
        // on its own — offsetting along that instead would push the origin
        // back to the side it started on and find the same surface for ever.
        let (facing, _) = hit.facing_forward(probe.direction);
        probe = Ray::new(hit.offset(-facing), probe.direction);
    }

    for (instance, material, n) in &counts[..used] {
        if n % 2 == 1 {
            // One that is all hole has nothing in it.
            media.push(if scene.opacity_of(*material).is_some_and(|opacity| opacity <= 0.0) {
                Medium::hollow(*instance)
            } else {
                Medium::with_field(*instance, scene.material(*material), scene.density(*instance))
            });
        }
    }
    media
}

/// Whether a surface is the boundary of a medium: transmissive, and not a
/// thin shell standing for a pane with nothing behind it.
#[inline]
fn is_boundary(material: &crate::material::Material) -> bool {
    material.is_transmissive() && !material.geometry_thin_walled
}

/// Whether a part has an inside a path can be in by a hole of its surface
/// ([`MediumStack`]): glass, whose surface is a `boundary`, and what light
/// walks under the surface of. Anything else is its surface alone.
#[inline]
fn has_inside(material: &crate::material::Material, boundary: bool) -> bool {
    boundary || (material.subsurface_weight > 1e-4 && !material.geometry_thin_walled)
}

/// What a surface is to a path that went in by a hole of it and meets it
/// from inside: a thin wall of the same, with nothing behind it. The colour
/// glass with a depth takes on in that depth is not its skin's.
fn skin(material: &crate::material::Material) -> crate::material::Material {
    let deep = !material.geometry_thin_walled && material.transmission_depth > 0.0;
    crate::material::Material {
        geometry_thin_walled: true,
        transmission_color: if deep { Spectrum::ONE } else { material.transmission_color },
        ..material.clone()
    }
}

/// Whether a path crossing a surface of `solid` that is no interface, its
/// medium outranked by the one present, goes into it by a hole: by the draw
/// a cutout takes, of the opacity it has all over; one a map drives counts
/// as whole.
fn enters_by_hole(scene: &crate::scene::SceneSnapshot, hit: &Hit, media: &MediumStack, solid: InstanceId, sampler: &mut Sampler) -> bool {
    scene.has_cutouts()
        && media.position(solid).is_none()
        && scene.opacity_of(hit.material).is_some_and(|opacity| opacity < 0.999 && sampler.next_unstructured() >= opacity)
}

/// How many steps a random walk may take before it is taken as absorbed.
///
/// [Chiang et al. 2016] use 256, which suits a part a few mean free paths
/// thick. It does not suit milk: a third of a millimetre between events, a
/// glass-sized volume, and a path that wanders in takes thousands of events
/// to come back — at 256 a non-absorbing milky ball kept 0.83 to 0.86 of a
/// white world's light. The walks that go deep are few (a walk's length
/// has a long, thin tail), so raising the cap costs far less than it
/// sounds: 16384 keeps 0.98 to 1.00 for under three times the time on milk,
/// and nothing on a part that never scatters that deep. Paths that carry
/// little are ended by Russian roulette long before, where they absorb.
const MAX_WALK_STEPS: u32 = 16384;

/// How many null collisions a walk through a Volume Map's medium may make.
/// They are not interactions — the path flies on unchanged — so they do not
/// count against [`MAX_WALK_STEPS`]; this only stops a pathological grid, a
/// single dense voxel in a box of nothing, from walking for ever.
const MAX_NULL_STEPS: u32 = 4096;

/// The surface a random walk leaves by: the subsurface lobe alone, white,
/// with nothing reflecting in front of it.
fn walk_exit() -> crate::material::Material {
    crate::material::Material {
        base_weight: 1.0,
        base_metalness: 0.0,
        specular_weight: 0.0,
        transmission_weight: 0.0,
        subsurface_weight: 1.0,
        subsurface_color: Spectrum::ONE,
        coat_weight: 0.0,
        fuzz_weight: 0.0,
        thin_film_weight: 0.0,
        emission_luminance: 0.0,
        ..crate::material::Material::default()
    }
}

/// How many media deep a path can be. A liquid in a glass in a vitrine is
/// three; past four, the outermost read as air.
const MAX_MEDIA: usize = 4;

/// A medium a path is inside (`docs/01` §6.1).
#[derive(Clone)]
struct Medium {
    instance: InstanceId,
    priority: f32,
    /// The medium's own index, relative to vacuum.
    ior: f32,
    /// The material whose volume absorbs along the path, where there is one:
    /// clear glass with no depth has an index and no volume. Boxed: a
    /// material is large, and every path carries a stack of these, which
    /// was copied whole wherever the stack moved.
    volume: Option<Box<crate::material::Material>>,
    /// A part's subsurface medium, where the path is on a random walk
    /// (§6.4): it scatters as well as absorbs, and the path leaves it through
    /// the part's own surface.
    scattering: Option<tequila_materials::openpbr::SubsurfaceMedium>,
    /// Entered through a subsurface lobe, and so left through one: the
    /// doorway into a random walk rather than a clear part's refracting
    /// surface.
    doorway: bool,
    /// Where a Volume Map varies the medium's density: `scattering` is then
    /// the medium at density 1, and the walk tracks against each majorant
    /// block's bound, keeping a collision with probability `density here /
    /// bound` (null-collision tracking).
    density: Option<std::sync::Arc<crate::density::DensityField>>,
    /// Its surface has the index of what is around it (a Scattering
    /// Medium's, whose surface is only a boundary), so a straight line
    /// leaves through it unbent — which is what lets light be sampled from
    /// inside it.
    index_matched: bool,
    /// What `scattering` was made from, so a spectral path can make it again
    /// per wavelength.
    recipe: Option<MediumRecipe>,
}

/// The colours a walk's medium is made from, per channel: a spectral path
/// reads them as spectra and makes the medium at each wavelength, since
/// neither remap is linear, and the medium made per RGB channel and then
/// upsampled is a different colour from the one asked for — a milky
/// medium came back dE 7 from its RGB render, a translucent one dE 5.6.
#[derive(Clone, Copy, Debug)]
enum MediumRecipe {
    /// A subsurface lobe's: its colour and radius, by
    /// [`tequila_materials::openpbr::walk_coefficients`].
    Subsurface { colour: Spectrum, radius: Spectrum },
    /// A volume's: the transmission colour reached at `depth` and its
    /// scatter, by [`tequila_materials::openpbr::volume_coefficients`].
    Volume { colour: Spectrum, scatter: Spectrum, depth: f32 },
}

impl MediumRecipe {
    fn volume(material: &crate::material::Material) -> MediumRecipe {
        MediumRecipe::Volume {
            colour: material.transmission_color,
            scatter: material.transmission_scatter,
            depth: material.volume_depth(),
        }
    }
}

/// A walk's extinction and albedo as the path carries them: as they are for
/// an RGB path, and for a spectral one made from the recipe's colours at
/// each wavelength.
fn walk_medium<C: PathColour>(
    colour: &C,
    walk: &tequila_materials::openpbr::SubsurfaceMedium,
    recipe: Option<&MediumRecipe>,
) -> (C::Value, C::Value) {
    let per_wavelength = |first: C::Value, second: C::Value, make: &dyn Fn(f32, f32) -> (f32, f32)| {
        let mut made = [(0.0f32, 0.0f32); crate::spectral::WAVELENGTHS];
        for (i, m) in made.iter_mut().enumerate().take(<C::Value as Carried>::CHANNELS) {
            *m = make(first.channel(i), second.channel(i));
        }
        (C::Value::from_channels(|i| made[i].0), C::Value::from_channels(|i| made[i].1))
    };
    match recipe {
        Some(MediumRecipe::Subsurface { colour: albedo, radius }) if C::SPECTRAL => per_wavelength(
            colour.reflectance(*albedo),
            colour.unbounded(*radius),
            &|albedo, radius| tequila_materials::openpbr::walk_coefficients(albedo.clamp(0.0, 1.0), radius, walk.anisotropy),
        ),
        Some(MediumRecipe::Volume { colour: tint, scatter, depth }) if C::SPECTRAL => per_wavelength(
            colour.reflectance(*tint),
            colour.unbounded(*scatter),
            &|tint, scatter| tequila_materials::openpbr::volume_coefficients(tint, scatter, *depth),
        ),
        _ => (colour.unbounded(walk.extinction), colour.reflectance(walk.albedo)),
    }
}

impl Medium {
    fn of(instance: InstanceId, material: &crate::material::Material) -> Medium {
        let scattering = material.volume_scattering();
        Medium {
            instance,
            priority: material.medium_priority,
            ior: material.specular_ior,
            // A volume that scatters absorbs in the walk; one that does not,
            // along the path.
            volume: (material.has_volume() && scattering.is_none()).then(|| Box::new(material.clone())),
            recipe: scattering.map(|_| MediumRecipe::volume(material)),
            scattering,
            doorway: false,
            density: None,
            index_matched: (material.specular_ior - 1.0).abs() < 1e-3,
        }
    }

    /// The medium inside a part whose density a Volume Map varies. Walked
    /// even where it only absorbs, since absorption that varies along the
    /// path has no closed form: the walk's real collisions are then
    /// absorptions, and its null collisions carry the path on.
    fn varying(
        instance: InstanceId,
        material: &crate::material::Material,
        field: std::sync::Arc<crate::density::DensityField>,
    ) -> Medium {
        // The medium as described, at density 1; the grid scales it.
        let unit = crate::material::Material { volume_density: 1.0, ..material.clone() };
        let coefficients = unit.volume_scattering().or_else(|| {
            (unit.has_volume() && unit.transmission_depth > 0.0).then(|| {
                let absorption = |c: f32| -c.clamp(1e-4, 1.0).ln() / unit.transmission_depth;
                let c = unit.transmission_color;
                tequila_materials::openpbr::SubsurfaceMedium {
                    extinction: Spectrum { r: absorption(c.r), g: absorption(c.g), b: absorption(c.b) },
                    albedo: Spectrum::ZERO,
                    anisotropy: 0.0,
                }
            })
        });
        // At density 1: the walk multiplies in each block's bound as it goes.
        let scattering = coefficients.filter(|_| field.max() > 0.0);
        // Absorbing only, the volume's recipe with no scatter.
        let recipe = match unit.volume_scattering() {
            Some(_) => MediumRecipe::volume(&unit),
            None => MediumRecipe::Volume { colour: unit.transmission_color, scatter: Spectrum::ZERO, depth: unit.transmission_depth },
        };
        Medium {
            instance,
            priority: material.medium_priority,
            ior: material.specular_ior,
            volume: None,
            recipe: scattering.map(|_| recipe),
            scattering,
            doorway: false,
            density: Some(field),
            index_matched: (material.specular_ior - 1.0).abs() < 1e-3,
        }
    }

    /// [`Medium::of`], or [`Medium::varying`] where the part has a field.
    fn with_field(
        instance: InstanceId,
        material: &crate::material::Material,
        field: Option<&std::sync::Arc<crate::density::DensityField>>,
    ) -> Medium {
        match field {
            Some(field) => Medium::varying(instance, material, field.clone()),
            None => Medium::of(instance, material),
        }
    }

    /// The inside of a part the path went into by a hole of its surface
    /// (`geometry_opacity`): empty, whatever the part is made of. Known by
    /// its priority, below any medium's.
    fn hollow(instance: InstanceId) -> Medium {
        Medium {
            instance,
            priority: f32::NEG_INFINITY,
            ior: 1.0,
            volume: None,
            scattering: None,
            doorway: false,
            density: None,
            index_matched: false,
            recipe: None,
        }
    }

    fn is_hollow(&self) -> bool {
        self.priority == f32::NEG_INFINITY
    }

    /// The medium under a subsurface material's surface, which a path enters
    /// through its subsurface lobe.
    fn walk(instance: InstanceId, material: &crate::material::Material) -> Option<Medium> {
        Some(Medium {
            instance,
            priority: material.medium_priority,
            ior: material.specular_ior,
            volume: None,
            scattering: Some(material.subsurface_medium()?),
            doorway: true,
            density: None,
            index_matched: false,
            recipe: Some(MediumRecipe::Subsurface { colour: material.subsurface_color, radius: material.subsurface_radius }),
        })
    }
}

/// The shading normal turned towards the geometric one just enough that
/// the mirror reflection of the way the surface is seen stays above the
/// surface - by a hundredth, or by most of how far above it the view is
/// when that is less - as Cycles turns it (Blender's
/// `ensure_valid_specular_reflection`, Apache-2.0). A coarse curved mesh is
/// smoothed by its vertex normals, and at a grazing angle, near the
/// silhouette, the reflection about such a normal points into the triangle:
/// the path that took it ended, black, and a dark line ran along every
/// facet at the rim - the model's triangles showing, on curved glass and
/// velvet, in close-ups and in a mirror floor. Turned, the normal still
/// curves the shading smoothly; one that already reflects above the surface
/// is left exactly as it was.
pub(crate) fn valid_for_reflection(geometric: Vec3, wo: Vec3, shading: Vec3) -> Vec3 {
    let iz = wo.dot(geometric);
    if iz <= 0.0 {
        return shading;
    }
    let mirrored = shading * (2.0 * shading.dot(wo)) - wo;
    let threshold = (0.9 * iz).min(0.01);
    if mirrored.dot(geometric) >= threshold {
        return shading;
    }
    // In a frame with the geometric normal up and the shading normal in the
    // plane of it and X, find the normal whose reflection of `wo` rises by
    // exactly the threshold: a quadratic in its height squared.
    let x = (shading - geometric * shading.dot(geometric)).try_normalize().unwrap_or(shading);
    let ix = wo.dot(x);
    let a = ix * ix + iz * iz;
    let b = 2.0 * (a + iz * threshold);
    let c = (threshold + iz) * (threshold + iz);
    let root = (b * b - 4.0 * a * c).max(0.0).sqrt();
    let nz2 = if ix < 0.0 { 0.25 * (b + root) / a } else { 0.25 * (b - root) / a };
    let nx = (1.0 - nz2).max(0.0).sqrt();
    let nz = nz2.max(0.0).sqrt();
    (x * nx + geometric * nz).try_normalize().unwrap_or(geometric)
}

/// The media a path is inside, in the order it entered them.
///
/// A stack with priorities rather than one medium, because a filled
/// container is two media that overlap: a liquid is modelled a fraction of a
/// millimetre into its glass, so that no air gap can open between them, and
/// in the overlap the liquid is what is there. So the medium *present* is not
/// the last one entered but the highest-priority one the path is in — ties
/// to the last entered, which leaves a lone glass object exactly as it would
/// be with one medium — and a surface that does not change which medium is
/// present is not an interface at all: the glass's inner wall, inside the
/// liquid, is crossed without scattering.
///
/// A path that went into a part by a hole of its surface, rather than
/// through the surface, is in the part and in none of what it is made of:
/// the part is hollow to it ([`Medium::hollow`]). It is in the stack so that
/// its way out is known for one, and is never the medium present. So a part
/// half there is what it is made of to the half of the light that meets it
/// and a skin round nothing to the rest, whose far side is a thin wall of
/// it ([`skin`]); one that is all hole is not there at all, and what lies
/// inside it is as it would be without it.
#[derive(Clone, Default)]
struct MediumStack {
    media: [Option<Medium>; MAX_MEDIA],
    len: usize,
}

impl MediumStack {
    fn position(&self, instance: InstanceId) -> Option<usize> {
        self.media[..self.len]
            .iter()
            .position(|m| m.as_ref().is_some_and(|m| m.instance == instance))
    }

    /// Whether the path is in `instance` by a hole of its surface.
    fn hollow_in(&self, instance: InstanceId) -> bool {
        self.position(instance).is_some_and(|i| self.media[i].as_ref().is_some_and(Medium::is_hollow))
    }

    /// Record crossing a surface of `instance` by a hole of it: out of what
    /// the path was in, or into the part and nothing it is made of.
    fn cross_hole(&mut self, instance: InstanceId) {
        match self.position(instance) {
            Some(i) => self.leave(i),
            None => self.push(Medium::hollow(instance)),
        }
    }

    fn leave(&mut self, at: usize) {
        for j in at..self.len - 1 {
            self.media[j] = self.media[j + 1].take();
        }
        self.len -= 1;
        self.media[self.len] = None;
    }

    /// The medium present, leaving out the entry at `skip`.
    fn top(&self, skip: Option<usize>) -> Option<&Medium> {
        let mut best: Option<&Medium> = None;
        for (i, medium) in self.media[..self.len].iter().enumerate() {
            let Some(medium) = medium else { continue };
            if !medium.is_hollow() && Some(i) != skip && best.map_or(true, |b| medium.priority >= b.priority) {
                best = Some(medium);
            }
        }
        best
    }

    /// The medium present on the far side of a surface of `instance`, whose
    /// priority is `priority`: crossing it enters the instance if the path
    /// is outside it and leaves it if the path is in it. Of a part hollow to
    /// the path, the part: its skin is an interface, unless what the path is
    /// in outranks it.
    fn beyond(&self, instance: InstanceId, priority: f32) -> Option<InstanceId> {
        match self.position(instance).filter(|_| !self.hollow_in(instance)) {
            Some(i) => self.top(Some(i)).map(|m| m.instance),
            None => match self.top(None) {
                Some(top) if top.priority > priority => Some(top.instance),
                _ => Some(instance),
            },
        }
    }

    fn ior_of(&self, instance: Option<InstanceId>, entering: Option<&crate::material::Material>) -> f32 {
        match instance {
            None => 1.0,
            Some(i) => match self.position(i) {
                Some(at) => self.media[at].as_ref().map_or(1.0, |m| m.ior),
                None => entering.map_or(1.0, |m| m.specular_ior),
            },
        }
    }

    /// Record crossing a surface of `instance`, with no Volume Map.
    #[cfg(test)]
    fn cross(&mut self, instance: InstanceId, material: &crate::material::Material) {
        self.cross_with(instance, material, None)
    }

    /// The same, for a part whose medium a Volume Map may vary.
    fn cross_with(
        &mut self,
        instance: InstanceId,
        material: &crate::material::Material,
        field: Option<&std::sync::Arc<crate::density::DensityField>>,
    ) {
        match self.position(instance) {
            Some(i) => self.leave(i),
            None if self.len < MAX_MEDIA => self.push(Medium::with_field(instance, material, field)),
            None => {}
        }
    }

    /// Whether the path is on a random walk inside `instance`.
    fn walking_in(&self, instance: InstanceId) -> bool {
        self.top(None).is_some_and(|m| m.doorway && m.instance == instance)
    }

    /// Start or end a random walk in `instance`, as a path crosses its
    /// surface through the subsurface lobe.
    fn cross_walk(&mut self, instance: InstanceId, material: &crate::material::Material) {
        if let Some(at) = self.position(instance) {
            self.leave(at);
        } else if let Some(medium) = Medium::walk(instance, material) {
            self.push(medium);
        }
    }

    fn push(&mut self, medium: Medium) {
        if self.len < MAX_MEDIA {
            self.media[self.len] = Some(medium);
            self.len += 1;
        }
    }
}

/// Trace one camera ray and return its contribution.
pub fn trace_path(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    ray: Ray,
    film: Vec2,
    sampler: &mut Sampler,
) -> PathResult {
    let mut aovs = PathAovs::default();
    trace_path_with_aovs(intersector, config, ray, film, sampler, &mut aovs)
}

/// The same, routing contributions into render passes as it goes.
///
/// `aovs` is cleared here rather than by the caller: forgetting to clear it
/// between paths would add every path's passes to the last one's, which is a
/// failure that looks like an extremely bright render rather than like a bug in
/// the accounting.
pub fn trace_path_with_aovs(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    ray: Ray,
    film: Vec2,
    sampler: &mut Sampler,
    aovs: &mut PathAovs,
) -> PathResult {
    trace_path_with_caustics(intersector, config, ray, film, sampler, aovs, None)
}

/// The same, reading a pass's caustic photons (§6.5) where there are some.
///
/// Spectral or RGB as `config.spectral` decides for this scene (§7.4): the
/// same path either way, carrying four wavelengths or three channels.
pub fn trace_path_with_caustics(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    ray: Ray,
    film: Vec2,
    sampler: &mut Sampler,
    aovs: &mut PathAovs,
    caustic_map: Option<&caustics::CausticMap>,
) -> PathResult {
    // The floor's reflection alone (`IntegratorConfig::floor_reflection_only`):
    // only a camera ray meeting the floor first has anything to give, and one
    // intersection says whether it does before a path is set up for it - the
    // media the camera is in, the lamps the path could meet, the shading
    // registers. The path's own first intersection is this one, and its
    // check of it below gives the same answer, so a ray on the floor goes on
    // as it always did. With the mirror ray's like check (`floor_reflection`),
    // a fifth of a still view's sample over its whole frame under Cycles on
    // the Headphones: 89 ms to 72 at 1448x814, the same reflection bit for bit.
    if config.floor_reflection_only {
        let scene = intersector.scene();
        let on_floor = intersector
            .intersect(&ray)
            .and_then(|hit| scene.instances.get(hit.instance.0 as usize))
            .is_some_and(|i| i.shadow_catcher.is_some());
        if !on_floor {
            return PathResult { escaped: true, ..unmet() };
        }
    }
    trace_path_from(intersector, config, ray, None, film, sampler, aovs, caustic_map)
}

/// The path along `ray`, whose nearest hit is `first` where it has been found
/// already: a floor asks whether its ray meets anything before a path is set
/// up for it, and the path then sets out from what it met.
#[allow(clippy::too_many_arguments)]
fn trace_path_from(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    ray: Ray,
    first: Option<Hit>,
    film: Vec2,
    sampler: &mut Sampler,
    aovs: &mut PathAovs,
    caustic_map: Option<&caustics::CausticMap>,
) -> PathResult {
    if config.spectral.resolve(intersector.scene()) {
        let wavelengths = crate::spectral::Wavelengths::new(sampler.wavelength());
        trace(intersector, config, ray, first, film, sampler, aovs, caustic_map, &wavelengths)
    } else {
        trace(intersector, config, ray, first, film, sampler, aovs, caustic_map, &crate::spectral::Rgb)
    }
}

/// What a path has met before it meets anything: no depth, no normal, no
/// part and no material.
fn unmet() -> PathResult {
    PathResult {
        depth: f32::INFINITY,
        normal: Vec3::ZERO,
        object_id: u32::MAX,
        material_id: u32::MAX,
        ..Default::default()
    }
}

/// Whether some light passes a part its shadow rays pass where the path
/// stops at that part (`lamps_past`, `light_past`): a part that casts no
/// shadow, a lamp whose shadows leave some parts out, or that casts none.
pub fn passes_parts(scene: &crate::scene::SceneSnapshot, config: &IntegratorConfig) -> bool {
    config.shadows && (scene.has_shadowless_parts() || lamps_pass_parts(scene))
}

fn lamps_pass_parts(scene: &crate::scene::SceneSnapshot) -> bool {
    scene.lights.lights().iter().any(|light| light.can_be_met() && (!light.visibility.shadow || !light.shadow_links.is_all()))
}

/// Whether the sky's light sample sees past the shadow-catching floors the
/// bounces pass ([`SceneSnapshot::floor_passes`](crate::scene::SceneSnapshot::floor_passes)),
/// as those bounces do.
///
/// A bounce that meets such a floor goes straight on through it to the sky
/// below the horizon. Where the light sample's shadow ray stopped at the
/// floor, that light was found by the bounces alone, at full weight: a
/// bright light reaching below the horizon - a tall strip, a softbox low
/// down - was found by the odd bounce, as fireflies, where the light sample
/// would have found it every time. Where this holds, the sky's shadow rays
/// pass those floors, and a bounce that passes one keeps the sky's MIS
/// weight it had: the same light, found both ways. The lamps' and the
/// glowing parts' shadow rays still stop at the floor, and a bounce past it
/// meets them at full weight as before (`docs/07` R3, the Headphones' rim).
///
/// Held to where the sky's weighting past the floor is the plain MIS weight
/// on either side: shadows on (without them nothing stops the light sample
/// at all), the floor not shaded as a surface (ground illumination), no
/// light past parts that cast no shadow ([`passes_parts`], but for a floor
/// that casts none, which is passed as any floor is), no glass a
/// shadow ray lets by (which a bounce past the floor would meet as glass
/// passed), and a sky infinitely far away (a dome of a size weighs a
/// direction by where it is seen from, which the floor moves).
pub fn sky_past_floors(scene: &crate::scene::SceneSnapshot, config: &IntegratorConfig) -> bool {
    let passes_parts = config.shadows && (scene.has_shadowless_parts_beside_floors() || lamps_pass_parts(scene));
    sky_past_floors_of(config, passes_parts, scene.has_panes(), scene.environment.dome().is_infinite())
}

/// [`sky_past_floors`] from what it reads of the scene: whether light passes
/// parts that are no floors, whether there is clear glass a shadow ray can
/// pass, and whether the sky is infinitely far away.
pub fn sky_past_floors_of(config: &IntegratorConfig, passes_parts: bool, panes: bool, infinite_dome: bool) -> bool {
    config.shadows && !config.ground_illumination && !passes_parts && !(config.shadow_glass() != ShadowGlass::Solid && panes) && infinite_dome
}

/// One path, in whatever its colour is carried as.
///
/// Every colour the scene describes enters the path through `colour`: a
/// filter as a [`reflectance`](PathColour::reflectance), light as an
/// [`unbounded`](PathColour::unbounded) value, and what reaches the film or
/// the passes leaves through [`rgb`](PathColour::rgb). For an RGB path each
/// of those is the value itself.
#[allow(clippy::too_many_arguments)]
fn trace<C: PathColour>(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    mut ray: Ray,
    // What `ray` meets first, where that is known (`trace_path_from`).
    mut first: Option<Hit>,
    // Where on the film this path started, in `[0, 1]`. Needed only by a
    // backplate, which is mapped to the frame rather than to a direction.
    film: Vec2,
    sampler: &mut Sampler,
    aovs: &mut PathAovs,
    caustic_map: Option<&caustics::CausticMap>,
    colour: &C,
) -> PathResult {
    aovs.passes.clear();
    aovs.matcher.begin();
    let scene = intersector.scene();
    let began = ray.origin;
    let mut out = unmet();
    // Reused across every vertex of this path, so shading a graph allocates
    // nothing after the first bounce that needs it. The materials are made
    // when a graph is first met: a material is large, and making two for
    // every path, most of which meet no graph, was nearly a hundredth of a
    // lamp-lit render (`docs/07` R1).
    let mut shading_registers = shade::Registers::new();
    let mut shading_scratch: Option<crate::material::Material> = None;
    // For the height either side of a bumped point, kept apart from the
    // material's own so the main evaluation's registers survive it.
    let mut bump_registers = shade::Registers::new();
    let mut bump_scratch: Option<crate::material::Material> = None;

    let mut radiance = C::Value::ZERO;
    let mut throughput = C::Value::ONE;
    // Whether a spectral path carries its hero wavelength alone: from a
    // dispersive refraction on, or from the start when it is measuring what
    // the companions buy.
    let mut alone = false;
    if colour.hero().is_some() && !config.spectral_companions {
        throughput = colour.hero_alone(throughput);
        alone = true;
    }
    let mut bounce = 0u32;
    let mut transmission_bounces = 0u32;
    // Passes through glass, and through fibres, counted against the
    // transmission limit and not against the bounces (`docs/01` §11). Glass
    // needs many crossings and few bounces: a bottle is four crossings
    // straight through and a part seen through a clear case four more, and
    // counted as bounces they ate the Product preset's six, so its eight
    // through glass were never reached and the light past a second wall was
    // cut off. A fibre (§4.4's Fuzz) the light went on through rather than
    // back off is counted so, as Cycles counts its hair's: a felt is many
    // fibres deep, and its colour is the light that wanders through them; at
    // the bounces a surface needs, the pile of a felt ball came out 4% darker
    // and a tenth less red than in Cycles, and with them counted apart the
    // two agree to 2%. Not such passes: the way into a subsurface walk and a
    // thin sheet's diffuse light through it, which scatter as a bounce does
    // and are counted as bounces, as Cycles counts them.
    let mut glass_crossings = 0u32;
    // Crossings of a cutout surface. Not bounces: passing through a hole in a
    // leaf is not a scattering event and must not spend the path's depth
    // budget, or a row of chain-link fences would go black. Counted only so
    // that a scene of a thousand stacked cutouts terminates.
    let mut crossings = 0u32;
    // The pixel sample's coverage, settled at the first cutout the camera ray
    // meets as its expectation ([`camera_coverage`]) rather than by where the
    // path happens to go. `None` until then, and for every ordinary surface.
    let mut settled_coverage: Option<f32> = None;
    // Whether a shadow catcher lies behind those cutouts, whose shadow's
    // coverage is added if the path reaches it.
    let mut catcher_behind = false;
    // Steps of the random walk inside a subsurface medium: a bound, as for
    // cutouts, rather than a budget spent from the bounces — a walk takes
    // tens to hundreds of steps and each is cheap.
    let mut walk_steps = 0u32;
    let mut null_steps = 0u32;
    // The subsurface walk the path is on, guided back towards where it came
    // in (`WalkGuide`).
    let mut guide: Option<WalkGuide> = None;
    // The last walk's medium, its extinction and albedo, and the two as the
    // path carries them.
    let mut walk_spectra: Option<(Spectrum, Spectrum, C::Value, C::Value)> = None;
    // The medium whose last scattering event already sampled the lights
    // directly, and the density with which its phase function then chose the
    // way on: until the path meets anything but that medium's own surface,
    // the sky it escapes to is one of two strategies that could have found
    // it, and is weighted as one.
    let mut lit_from_medium: Option<InstanceId> = None;
    let mut lit_phase_pdf = 0.0f32;
    // The one wavelength an RGB path carries, once it has met a dispersive
    // material (§7.4), in nanometres. `None` is an ordinary RGB path, and
    // always a spectral one, which has its wavelengths from the start.
    let mut wavelength: Option<f32> = None;
    // The media the path is inside (§6.1), which decide which side of an
    // interface it meets, the relative index there, and what absorbs along
    // the way. Empty is the air outside everything.
    //
    // Seeded rather than assumed: a camera can start inside a glass object,
    // and a path that assumes it started in air gets every interface on the
    // way out backwards. `enclosing_media` settles it by counting crossings,
    // which no winding can lie about.
    let mut media = enclosing_media(intersector, &ray);

    // `INFINITY` marks a delta or camera vertex: there is no light-sampling
    // counterpart, so the MIS weight on the next emitter hit is 1.
    let mut prev_pdf_solid_angle = f32::INFINITY;
    // Where the path last sampled the glowing surfaces, if it did where it
    // last scattered: a glow its bounce then hits was one of two ways of
    // finding that light, weighed against the other as seen from there, not
    // from wherever a cutout last let the ray through.
    let mut emitters_from: Option<crate::emitters::Receiver> = None;
    let mut specular_chain = true;
    // What the camera sees along the path, through glass (`Sight`). Light
    // gathered for a floor is on its way to the floor and not to the camera.
    let mut sight = Sight { view: config.view.unwrap_or(ray.direction), clear: !config.gathering_for_floor, through: false };
    // Whether a shadow catcher met next is seen as the camera would see it,
    // its shadow on it: along a path of reflections and of ways through
    // glass, however blurred, and never past a matte bounce.
    let mut catcher_view = !config.in_floor_reflection;
    // Whether the path has been reflected, and sees what the product sees of
    // a floor that glows for it (`ShadowCatcher::bounce`).
    let mut mirrored = config.reflected.is_some();
    // What kind of ray this is, for the parts some rays do not see
    // (`Instance::seen_by_diffuse` and the rest).
    let mut seen_as = if config.in_floor_reflection {
        Seen::FloorMirror
    } else if config.reflected.is_some() {
        Seen::Glossy
    } else {
        Seen::Camera
    };
    // Whether the path has met something matte: a diffuse surface, fuzz, the
    // inside of wax or milk. Since then it is light on its way to that, and no
    // view in a reflection or through glass.
    let mut met_matte = false;
    // What the reflection split off the first glass the camera sees brings,
    // added to the film with the rest (see "Splitting" below).
    let mut split_light = Spectrum::ZERO;
    // Accumulated relative IOR squared. §3.1: omitting this from Russian
    // roulette "makes glass unnecessarily noisy".
    let mut eta_scale = 1.0f32;
    // What Russian roulette has scaled the throughput up by so far: its
    // survivors carry the share of the paths it ended. The clamps judge
    // the light a path finds without it (`light_ceiling`).
    let mut roulette = 1.0f32;
    // The smallest density any bounce so far left by, a diffuse one's or a
    // rough reflection's, for blurring what is sharper past it
    // (`filtered_roughness`).
    let mut least_pdf = f32::INFINITY;
    let mut guides_captured = false;
    // Past the surface where this path read the caustic photons, and through
    // mirror-smooth surfaces only since (`smooth_since` of them): the light
    // such a path reaches is the photons', already counted there.
    let mut read_caustics = false;
    let mut smooth_since = 0u32;
    // Every surface so far focuses light (`caustics::caustic_surface`): the
    // next that does not is where the photons are read.
    let mut focused_chain = true;
    // The clear glass the path passes, as the light sample at the surface
    // it last scattered off did (`IntegratorConfig::light_through_glass`),
    // the path having gone straight on through such glass alone since;
    // `Solid` for none. The light it reaches then is light that sample
    // also looked for, and the two are weighed against each other as seen
    // from there: the glass between is no new vertex to them, and counted
    // as one, as a delta bounce resets the weighting, it doubled what was
    // seen through every pane. A glossy bounce passes only glass that does
    // not bend light, and sees the rest as glass (`seeing_share`).
    let mut through_glass = ShadowGlass::Solid;
    // The density the lobes that pass glass gave the direction the path
    // left that surface by (`seeing_share`): what the light it reaches
    // through glass that bends light is weighed by, against the light
    // sample.
    let mut pass_pdf = f32::INFINITY;
    // The surface a seeing bounce left (`seeing_share`), while the path goes
    // on from it straight, or through mirror-smooth glass, alone
    // (`SeenFrom`).
    let mut seen_from: Option<SeenFrom> = None;
    // The cloudy part the path last scattered in, while it has met nothing
    // since but clear parts, which light that part's light goes through
    // (`SeenFrom::cloud`).
    let mut scattered: Option<InstanceId> = None;
    // Which way the surface the path last sampled the sky from faced, where
    // it drew only what it could see (`Environment::sample_facing`): what a
    // bounce that meets the sky is weighed against. `None` is the whole sky,
    // as a surface lit from both sides draws it.
    let mut sky_facing: Option<Vec3> = None;
    // Whether such bounces see glass that bends light as glass: where
    // shadow rays pass all clear glass, and there is some. With manifold
    // caustics they stop at glass that bends light, and with photons at
    // all of it, and the bounces meet it as they always did.
    let meets_glass = config.shadow_glass() == ShadowGlass::Clear && scene.has_panes();
    // Whether there is a lamp they can meet (`met_by_bounces`), which only
    // light samples found before.
    let meets_lamps = config.direct_lighting
        && config.shadows
        && scene.lights.lights().iter().any(|light| light.can_be_met() && light.visibility.specular);
    // And whether one of them lights nothing diffusely (`SeenFrom::glossy`).
    let lamps_for_reflections = meets_lamps
        && scene.lights.lights().iter().any(|light| light.can_be_met() && light.visibility.specular && !light.visibility.diffuse);
    // Whether there is a lamp to show in a mirror-smooth surface, or to the
    // camera through glass, which the path then meets itself (`SeenFrom`):
    // a lamp's stand-in shows only where the camera sees it straight on.
    // Without the lamps lighting the scene, a stand-in shows as it always
    // did, wherever the camera sees along.
    let lamps_in_mirrors = config.direct_lighting
        && scene.lights.lights().iter().any(|light| light.can_be_met());
    // The reflection split off the first glass the camera sees is a
    // reflection from its start, and shows the lamps as one: those that
    // light the glass. Off a floor it goes on to, all of them.
    if config.reflected.is_some() && lamps_in_mirrors {
        seen_from = Some(SeenFrom {
            position: ray.origin,
            magnitude: ray.origin.abs().max_component(),
            normal: ray.direction,
            takes: crate::light::Takes::ALL,
            direction: ray.direction,
            instance: config.reflected.filter(|_| !config.in_floor_reflection),
            cloud: false,
            camera: false,
            bent: false,
            sees_glass: false,
            density: f32::INFINITY,
            glossy: Spectrum::ONE,
            receiver: None,
            sky_facing: None,
            met: false,
        });
    }
    // Whether some light passes a part its shadow rays pass where the path
    // stops at that part (`lamps_past`, `light_past`): a part that casts no
    // shadow, a lamp whose shadows leave some parts out, or that casts none.
    let passes_parts = passes_parts(scene, config);
    // Whether the sky's light sample sees past the shadow-catching floors
    // the bounces pass (`sky_past_floors`).
    let sky_past_floors = sky_past_floors(scene, config);
    // Whether the surface the path last scattered off took a manifold sample
    // (`manifold`), and the path has gone on through glass that bends light
    // alone since. A lamp's light along the way it is going is that
    // sample's: roughened by the regularization floor, the glass would
    // sample the lamp again through its own far side and count the light
    // twice, as specks where the solved path has it smooth. So such glass
    // samples the environment and glowing parts, as ever, and no lamp.
    let mut after_manifold = false;

    loop {
        // A walk through a uniform medium draws its next flight before the
        // ray is traced, and traces it only as far as the flight goes: most
        // of a walk's flights end inside the part, short of its surface, and
        // a ray that must find the nearest surface however far away it is
        // costs several that need only know whether there is one within a
        // flight's length (`docs/07` R1). The surface it meets is the same
        // one, when it is that close.
        let mut drawn: Option<WalkFlight<C::Value>> = None;
        if ray.t_max == f32::INFINITY && seen_from.is_none() && scene.cutters().is_empty() {
            if let Some((walk, recipe, instance)) =
                media.top(None).filter(|m| m.density.is_none()).and_then(|m| Some((m.scattering?, m.recipe, m.instance)))
            {
                walk_steps += 1;
                if walk_steps > MAX_WALK_STEPS {
                    break;
                }
                let (sigma, albedo) = walk_medium_cached(colour, &walk, recipe.as_ref(), &mut walk_spectra);
                let guiding = guide.as_ref().filter(|g| g.instance == instance);
                let draws = (sampler.next_unstructured(), sampler.next_unstructured());
                let (chance, depth) = walk_flight(throughput, albedo, sigma, guiding.map_or(1.0, WalkGuide::stretch), draws);
                // The walk's first flight looks further, for the surface
                // opposite the one it came in by.
                let reach = match guiding {
                    Some(g) if !g.flown => depth.max(WalkGuide::look(sigma)),
                    _ => depth,
                };
                drawn = Some(WalkFlight { sigma, albedo, chance, depth, reach });
            }
        }
        let flight = drawn.as_ref().map(|d| d.reach);
        let hit = match flight {
            Some(reach) => intersector.intersect(&Ray { t_max: reach, ..ray }),
            None => match first.take() {
                Some(met) => Some(met),
                None => intersector.intersect(&ray),
            },
        };
        first = None;

        // The lamps a seeing bounce meets (`SeenFrom`): no geometry, they are
        // looked for along the ray - straight on from the surface, past
        // glass that lets light by unbent, and past glass that bends it,
        // which such a bounce sees as glass. Weighed against the surface's
        // light sample, which found them alone before: a mirror-like floor
        // showed a softbox in specks where its narrow lobe met the sample's
        // point on it. Off a mirror-smooth lobe, which no light sample stands
        // in for, whole, on every path: in a mirror seen in a mirror, in a
        // mirror a diffuse bounce meets, the sun in a chrome part. On a path
        // the camera sees along, past the first surface, the lamp itself
        // shows, as the camera sees it through glass and as a reflection in
        // a mirror; its stand-in only where the camera sees it straight on.
        // Past what the lamp's shadow rays pass, the lamp is met where the
        // path stops (`lamps_past`).
        if let Some(from) = seen_from {
            // A lamp's stand-in is where the lamp is, and is passed: met at
            // it, the lamp is met.
            let reach = match &hit {
                Some(h) if is_light_proxy(scene, h.instance) => h.t * (1.0 + 1e-3) + 1e-5,
                Some(h) => h.t,
                None => f32::INFINITY,
            };
            // Reached through mirror-smooth surfaces past the photons: theirs.
            let photons = read_caustics && smooth_since > 0;
            for (index, light) in scene.lights.lights().iter().enumerate() {
                if photons || !from.meets(light) {
                    continue;
                }
                let Some((emitted, t)) = light.met_along(ray.origin, ray.direction) else {
                    continue;
                };
                if t >= reach && !(t.is_infinite() && reach.is_infinite()) {
                    continue;
                }
                let weight = from.weight_of_lamp(intersector, index, light);
                let lobes = if light.visibility.diffuse { Spectrum::ONE } else { from.glossy };
                let contribution = clamp_light(
                    colour,
                    throughput * colour.reflectance(lobes) * colour.unbounded(emitted) * weight,
                    light_ceiling(config, specular_chain, bounce.saturating_sub(1), roulette),
                    &mut out.clamped_energy,
                );
                radiance += contribution;
                aovs.contribute(colour.rgb(contribution), light.layer.min(crate::lpe::LAST_LAYER));
            }
        }

        // The floor's reflection alone: only a camera ray meeting the floor
        // has anything to give (`IntegratorConfig::floor_reflection_only`).
        // Its first meeting was looked at before the path was set up
        // (`trace_path_with_caustics`); this is for what it meets past a
        // floor the camera does not see.
        if config.floor_reflection_only && bounce == 0 {
            let on_floor = hit
                .as_ref()
                .and_then(|h| scene.instances.get(h.instance.0 as usize))
                .is_some_and(|i| i.shadow_catcher.is_some());
            if !on_floor {
                out.escaped = true;
                return out;
            }
        }

        // ---- The random walk (§6.4) --------------------------------------
        //
        // Inside a part's subsurface medium the path may scatter before it
        // reaches the next surface. The distance is sampled in one channel,
        // chosen in proportion to the path's throughput, and weighted over
        // all three — §6.2's spectral MIS, which keeps a medium whose
        // channels differ from turning into colour noise. A spectral path
        // does the same over its four wavelengths.
        //
        // How far the surface ahead is: where it is, or, past a flight drawn
        // and traced short (above), further than that flight, which then
        // collides where it ends. A ray traced in full that meets nothing
        // has left the part and goes to the sky; one traced short cannot
        // tell, and collides, as Cycles' walk does. The two differ only for
        // a path that got out of its part some other way - through a part
        // pushed into it, as a lens into a body - which flies on in the
        // medium either way, but no longer goes to the sky where nothing
        // lies ahead of it.
        let field = media.top(None).and_then(|m| m.density.clone());
        let surface_at = match (&hit, flight) {
            (Some(hit), _) => Some(hit.t),
            (None, Some(_)) => Some(f32::INFINITY),
            (None, None) => None,
        };
        if let (Some(walk), Some(surface_at)) = (media.top(None).and_then(|m| m.scattering), surface_at) {
            if drawn.is_none() {
                walk_steps += 1;
                if walk_steps > MAX_WALK_STEPS {
                    break;
                }
            }
            // The medium as the path carries it, read once per medium rather
            // than at each of a walk's thousands of steps.
            let (sigma, albedo) = match &drawn {
                Some(d) => (d.sigma, d.albedo),
                None => walk_medium_cached(colour, &walk, media.top(None).and_then(|m| m.recipe.as_ref()), &mut walk_spectra),
            };
            // Guided, when this is the walk the path came in on (a Volume
            // Map's medium never is: it is entered by refraction).
            let walk_instance = media.top(None).map(|m| m.instance);
            let guiding = guide.as_mut().filter(|g| Some(g.instance) == walk_instance && field.is_none());
            let (stretch, turn) = match guiding {
                Some(g) => {
                    if !g.flown {
                        // The surface opposite, if the first flight saw it
                        // within ten mean free paths: where a thin part's
                        // walk is guided across to.
                        let look = WalkGuide::look(sigma);
                        g.opposite = hit
                            .as_ref()
                            .filter(|h| h.instance == g.instance && h.t <= look)
                            .map(|h| (h.position - g.entry).dot(-g.normal))
                            .filter(|d| *d > 0.0);
                    }
                    (g.stretch(), g.turn)
                }
                None => (1.0, None),
            };
            let channels = <C::Value as Carried>::CHANNELS;
            let survive = |t: f32| C::Value::from_channels(|c| exact::exp(-sigma.channel(c) * t));
            // Flights along this one ray until a real collision or the
            // surface. Null collisions (a Volume Map's medium, tracked at its
            // densest) carry the path on along the same line, so they are
            // taken here rather than by tracing the ray again: the surface
            // ahead is still `hit`, `travelled` short of where it was.
            let mut travelled = 0.0f32;
            let mut collided_at: Option<f32> = None;
            let mut lost = false;
            loop {
                let (chance, depth) = match drawn.take() {
                    Some(d) => (d.chance, d.depth),
                    None => walk_flight(throughput, albedo, sigma, stretch, (sampler.next_unstructured(), sampler.next_unstructured())),
                };
                let (t, bound) = match fly(field.as_deref(), &ray, travelled, surface_at, depth) {
                    Flight::Collided { t, bound } => (t, bound),
                    Flight::Reached { depth } => {
                        let kept = survive(depth);
                        let probability: f32 = match &turn {
                            Some(turn) => turn.density(chance, sigma, depth, false),
                            None => (0..channels).map(|c| chance.channel(c) * kept.channel(c)).sum(),
                        };
                        if probability <= 0.0 {
                            lost = true;
                        } else {
                            throughput *= kept * (1.0 / probability);
                        }
                        break;
                    }
                };
                let kept = survive(depth);
                let density: f32 = match &turn {
                    Some(turn) => turn.density(chance, sigma, depth, true),
                    None => (0..channels).map(|c| chance.channel(c) * sigma.channel(c) * kept.channel(c)).sum(),
                };
                if density <= 0.0 {
                    lost = true;
                    break;
                }
                travelled = t;
                // A varying medium: the flight was against its densest, so
                // the collision is real with probability density-here over
                // densest, the same in every channel. A null one carries the
                // path on unchanged in direction, weighted as the spectral
                // MIS asks — by exactly 1 where the medium is grey.
                if let Some(field) = &field {
                    let at = ray.origin + ray.direction * travelled;
                    let real = field.at(at) / bound.max(1e-12);
                    if sampler.next_unstructured() >= real {
                        null_steps += 1;
                        throughput *= C::Value::from_channels(|c| sigma.channel(c) * kept.channel(c)) * (1.0 / density);
                        if null_steps > MAX_NULL_STEPS || !throughput.is_finite() || throughput.is_black() {
                            lost = true;
                            break;
                        }
                        continue;
                    }
                }
                throughput *= C::Value::from_channels(|c| albedo.channel(c) * sigma.channel(c) * kept.channel(c)) * (1.0 / density);
                // Russian roulette in a long walk: after dozens of events a
                // path's weight is small and its remaining steps cost as much
                // as the first. Kept with the chance of what it carries and
                // scaled up by it, so the average is unchanged.
                let carried = throughput.max_component();
                if carried < 0.1 {
                    if sampler.next_unstructured() >= carried {
                        lost = true;
                        break;
                    }
                    throughput *= 1.0 / carried;
                    roulette /= carried;
                }
                collided_at = Some(travelled);
                break;
            }
            if lost || !throughput.is_finite() || throughput.is_black() {
                break;
            }
            if let Some(distance) = collided_at {
                let at = ray.origin + ray.direction * distance;
                // Light the event directly (§5.3), where a straight line
                // leaves the medium unbent: the sky and the lights, weighted
                // by the phase function and by what of the medium lies
                // between. Without it a small bright light — the sun —
                // reaches smoke only when a scattered path happens to leave
                // straight towards it, which renders as specks.
                lit_from_medium = None;
                let lit = media
                    .top(None)
                    .filter(|m| m.index_matched && !m.doorway && media.len == 1)
                    .map(|m| m.instance);
                if let (Some(instance), true) = (lit, config.direct_lighting) {
                    let (sky, lights, group) = medium_direct_light(
                        intersector,
                        config,
                        at,
                        ray.direction,
                        &walk,
                        field.as_deref(),
                        instance,
                        sampler,
                    );
                    let ceiling = light_ceiling(config, specular_chain, bounce, roulette);
                    let sky = clamp_light(colour, throughput * colour.unbounded(sky), ceiling, &mut out.clamped_energy);
                    let lights = clamp_light(colour, throughput * colour.unbounded(lights), ceiling, &mut out.clamped_energy);
                    radiance += sky + lights;
                    aovs.contribute(colour.rgb(sky), crate::lpe::ENVIRONMENT);
                    aovs.contribute(colour.rgb(lights), group);
                    lit_from_medium = Some(instance);
                    sky_facing = None;
                }
                let next = match guide.as_mut().filter(|g| Some(g.instance) == walk_instance && field.is_none()) {
                    Some(g) => g.turn(at, ray.direction, walk.anisotropy, sampler),
                    None => tequila_core::sampling::sample_henyey_greenstein(ray.direction, walk.anisotropy, sampler.next_unstructured2()),
                };
                // The phase function's value: the density of an unguided
                // turn, and what a guided one is weighed against.
                lit_phase_pdf = henyey_greenstein(ray.direction.dot(next), walk.anisotropy);
                least_pdf = least_pdf.min(lit_phase_pdf);
                met_matte = true;
                scattered = media.top(None).filter(|m| !m.doorway).map(|m| m.instance);
                ray = Ray::new(at, next);
                // The sky this reaches straight out of a lit medium is
                // weighted against the direct sample above; anything else it
                // meets is found by this path alone.
                prev_pdf_solid_angle = f32::INFINITY;
                specular_chain = false;
                sight.clear = false;
                read_caustics = false;
                focused_chain = false;
                through_glass = ShadowGlass::Solid;
                seen_from = None;
                after_manifold = false;
                continue;
            }
        }

        // ---- Escaped: the environment ----------------------------------
        let Some(hit) = hit else {
            // From the ray's origin, not from the world's: with a finite dome
            // the two differ, and using the wrong one would light the scene
            // from a sky that nothing in it can see.
            //
            // A background mode replaces this only on a path the camera can
            // still see along — directly, or through glass. Every other path
            // is carrying light *to* a surface or to a mirror, and a solid
            // colour or a backplate must light nothing (§1.5). Which is which
            // is `past_the_scene`'s, shared with what a shadow catcher shows
            // behind it.
            let emitted = past_the_scene(scene, config, &ray, film, bounce, &sight);
            // Light reached through mirror-smooth surfaces after reading the
            // photons: theirs, not this path's.
            let emitted = if read_caustics && smooth_since > 0 { Spectrum::ZERO } else { emitted };
            if !emitted.is_black() {
                // MIS combines two strategies. If the path arrived here by a
                // delta bounce, or if next-event estimation is switched off
                // entirely, there is no counterpart strategy that could also
                // have found this direction — so BSDF sampling takes the full
                // weight. Applying a MIS weight anyway silently discards the
                // half of the estimator that was never gathered.
                let weight = if lit_from_medium.is_some() {
                    // Straight out of a medium whose last event sampled the
                    // sky too: its phase function and the sky's own
                    // sampling are the two strategies.
                    let pdf_light = scene.environment.pdf_from(ray.origin, ray.direction);
                    mis_power(lit_phase_pdf, pdf_light)
                } else if specular_chain || !config.direct_lighting {
                    1.0
                } else if let Some(from) = seen_from.filter(|from| from.met) {
                    // Past glass a glossy bounce saw: weighed against the sky's
                    // sample there, straight on the way it left (`SeenFrom`).
                    from.weight(intersector, scene.environment.pdf_facing(from.position, from.direction, from.sky_facing), f32::INFINITY)
                } else {
                    let pdf_light = scene.environment.pdf_facing(ray.origin, ray.direction, sky_facing);
                    mis_power(prev_pdf_solid_angle, pdf_light)
                };
                let contribution = clamp_light(
                    colour,
                    throughput * colour.unbounded(emitted) * weight,
                    light_ceiling(config, specular_chain, bounce.saturating_sub(1), roulette),
                    &mut out.clamped_energy,
                );
                radiance += contribution;
                if bounce == 0 {
                    out.background += colour.rgb(contribution);
                }
                // The environment is a light, so the path ends at one — which
                // is what puts a camera ray that sees the sky into the beauty
                // pass and out of every component pass.
                aovs.contribute(colour.rgb(contribution), crate::lpe::ENVIRONMENT);
            }
            if bounce == 0 {
                out.escaped = true;
                out.coverage = settled_coverage.unwrap_or(0.0);
            }
            if !guides_captured {
                // A path that never hit anything: hand the denoiser the
                // environment radiance as albedo and the ray direction as a
                // normal, rather than zeros it would try to sharpen.
                out.albedo = emitted;
                out.normal = -ray.direction;
            }
            break;
        };

        // Whether a light's stand-in shows here: where the camera sees it
        // straight on. Past the first surface the camera sees, through glass
        // and in mirrors, the lamp itself shows (`SeenFrom`), and the
        // stand-in is passed as by every other path, and by the one that
        // looks for light on the camera's floor (`light_from_the_product`).
        let stand_in_shows = specular_chain && !config.gathering_for_floor && (!lamps_in_mirrors || (bounce == 0 && config.reflected.is_none()));
        // The density with which a lit medium's last event sent the path
        // here, if it did: what the sky past a part that casts no shadow is
        // weighed by (`light_past`).
        let from_medium = lit_from_medium.filter(|m| *m != scene.solid(hit.instance)).map(|_| lit_phase_pdf);
        // Anything but the lit medium's own surface is a new event, which
        // the direct sample did not see past. A light's stand-in, passed
        // below, it did see past: it casts no shadow.
        if lit_from_medium.is_some_and(|m| m != scene.solid(hit.instance))
            && (stand_in_shows || !is_light_proxy(scene, hit.instance))
        {
            lit_from_medium = None;
        }

        // Hidden from the camera (a render layer's other parts): the camera
        // ray goes straight through, as through a hole, and every other ray
        // still meets it — so what is hidden goes on casting its shadows,
        // lighting its neighbours and showing in their reflections, and the
        // layer composites back over the rest without a seam. A part some
        // other kind of ray does not see is passed through by it the same
        // way: a card the camera cannot see but reflections can, a part
        // that shows in no glass.
        let unseen = |i: &crate::scene::Instance| match seen_as {
            Seen::Camera => bounce == 0 && !i.visible_to_camera,
            // The floor's own reflection: a reflection, and as the camera
            // sees it, so a render layer's hidden parts stay out of it too.
            Seen::FloorMirror => bounce == 0 && (!i.visible_to_camera || !i.seen_by_glossy),
            Seen::Diffuse => !i.seen_by_diffuse,
            Seen::Glossy => !i.seen_by_glossy,
            Seen::Transmission => !i.seen_by_transmission,
        };
        // So is a lamp's stand-in where the lamp sends no light this way:
        // seen from behind, outside its beam, past a disc's edge.
        let unlit = |i: &crate::scene::Instance| i.light_proxy && stand_in_shows && !(shown_of_lamp(scene, i, &hit, &ray) > 0.0);
        if crossings < MAX_CUTOUT_CROSSINGS && scene.instances.get(hit.instance.0 as usize).is_some_and(|i| unseen(i) || unlit(i)) {
            crossings += 1;
            let (geometric, _) = hit.facing_forward(ray.direction);
            ray = Ray::new(
                hit.offset(-geometric),
                ray.direction,
            );
            continue;
        }

        if bounce == 0 {
            // From the camera, past any hole on the way, whose crossing
            // starts the ray again. A floor's reflection fades by the
            // distance it always had (`floor_reflection`).
            out.depth = if crossings == 0 || config.in_floor_reflection { hit.t } else { (hit.position - began).length() };
            out.coverage = settled_coverage.unwrap_or(1.0);
            out.position = hit.position;
            out.magnitude = hit.magnitude;
            out.facing = hit.facing_forward(ray.direction).1;
            out.object_id = hit.instance.0;
            out.material_id = hit.material.0;
            // Held out: a hole in the picture where the camera sees it,
            // nothing and no alpha, for what is composited in its place.
            if scene.instances.get(hit.instance.0 as usize).is_some_and(|i| i.holdout) {
                out.coverage = 0.0;
                break;
            }
        }

        // ---- Shadow catcher --------------------------------------------
        //
        // Handled before shading, and only on a path the camera can still see
        // along, because a catcher is not a surface: from any other direction
        // it does not exist at all, which is what keeps it from bouncing light
        // back into the product like a real floor would.
        if let Some(catcher) = scene
            .instances
            .get(hit.instance.0 as usize)
            .and_then(|i| i.shadow_catcher)
        {
            // (Out of milk through its clear surface is no view of a floor
            // that lights it; and a floor that glows for the product does so
            // in its reflections, below.)
            let glows = mirrored && catcher.bounce.is_some() && !config.floor_reflection_only;
            if catcher_view && !(met_matte && config.ground_illumination) && !glows {
                // What the catcher stands in front of, which is what the
                // camera would have seen through it: what this path would
                // have met had the floor not been there, by the rule an
                // escaping path follows. It used to be the backdrop the
                // camera sees whatever the path, while a path escaping after
                // a bounce sees the lighting: so through clear glass the
                // floor, below the horizon, showed one sky and the open sky
                // above it another, and a hard band ran through the glass
                // where the refracted view crossed from one to the other.
                let behind = past_the_scene(scene, config, &ray, film, bounce, &sight);
                // What is this path's of the sky behind the floor, as where
                // it escapes: all of it, unless the light sample where the
                // path last scattered sees past the floor too, and has found
                // its share there, less the same shadow (`floor_leaves`).
                let own = if read_caustics && smooth_since > 0 {
                    0.0
                } else if specular_chain || !config.direct_lighting || !sky_past_floors || catcher.bounce.is_some() {
                    1.0
                } else {
                    mis_power(prev_pdf_solid_angle, scene.environment.pdf_facing(ray.origin, ray.direction, sky_facing))
                };
                let caught = catch_shadow(
                    intersector,
                    config,
                    &hit,
                    &catcher,
                    ray.direction,
                    behind,
                    own,
                    bounce,
                    film,
                    sampler,
                );
                // A caustic on the floor: the photons' light against what
                // the floor would receive in the open, brightening what is
                // behind it as that light would a real floor.
                // Not on a floor with its shadows off (`caustics::trace_photon`).
                let caustic = match caustic_map {
                    // A lamp's through glass that bends it, by the same
                    // measure (`manifold::on_catcher`).
                    None if catcher.shadows && config.manifold_caustics() => {
                        let facing = if hit.geometric_normal.dot(-ray.direction) > 0.0 {
                            hit.geometric_normal
                        } else {
                            -hit.geometric_normal
                        };
                        behind * manifold::on_catcher(intersector, config, &hit, facing, &media, bounce - glass_crossings, sampler)
                    }
                    Some(map) if catcher.shadows => {
                        let facing = if hit.geometric_normal.dot(-ray.direction) > 0.0 {
                            hit.geometric_normal
                        } else {
                            -hit.geometric_normal
                        };
                        let open = map.open_sky(intersector, hit.position, facing);
                        if open > 0.0 {
                            behind * map.estimate(hit.position, facing, |_| Spectrum::ONE) * (1.0 / open)
                        } else {
                            Spectrum::ZERO
                        }
                    }
                    _ => Spectrum::ZERO,
                };
                let contribution = throughput * colour.unbounded(caught.radiance + caustic);
                // Held to the ceiling the sky beside the floor is held to.
                let contribution = if bounce == 0 {
                    contribution
                } else {
                    clamp_light(colour, contribution, light_ceiling(config, specular_chain, bounce - 1, roulette), &mut out.clamped_energy)
                };
                radiance += contribution;
                if bounce == 0 {
                    // What shows of the backdrop where the shadow does not.
                    out.background += colour.rgb(throughput * colour.unbounded(behind) * (1.0 - caught.coverage));
                }
                // The backdrop seen through the floor, darkened where
                // shadows fall: the environment's, for the passes. Left out,
                // the Beauty pass had no floor and a relit image lost it.
                aovs.contribute(colour.rgb(contribution), crate::lpe::ENVIRONMENT);
                if bounce == 0 {
                    // Through cutouts, whose own share is settled: the
                    // catcher adds its shadow's, on the paths that reach it,
                    // which over all of them is its share of what gets past.
                    out.coverage = match settled_coverage {
                        Some(settled) if catcher_behind => settled + caught.coverage,
                        _ => caught.coverage,
                    };
                    out.escaped = out.coverage <= 0.0;
                    (out.albedo, out.normal) = caught.guide;
                }
                // The camera's view of the catcher is the whole of what it
                // contributes; there is nothing further along this path.
                break;
            }
            // Reached by a bounce rather than by the camera. The catcher is
            // not a surface, so the path carries straight on through it, to
            // what a product sees below the horizon: the environment's own
            // ground, as §1.5's Flatten Ground projects onto the floor. It
            // used to end the path, which made it a black floor to every
            // reflection — a chrome part's lower half rendered black — and
            // blocked the light below it, so turning shadows on changed how
            // the product was lit.
            //
            // The lamps' and the glowing parts' light samples do not see
            // through it (their shadow rays stop at the floor), so what of
            // them lies beyond is found by this path alone and takes full
            // weight. The sky's does where `sky_past_floors` holds, and the
            // sky beyond keeps the weight the bounce had; elsewhere the sky
            // too is this path's alone.
            //
            // A floor with a bounce glows for everything but the camera -
            // the studio's white sweep the product's reflections see - and
            // ends the path there; darker toward the contact over its
            // falloff, as ambient occlusion. In the floor's own reflection
            // too: it shows the product as it is, lit by the bounce. Left
            // out there, a face the bounce lifted was mirrored as dark as it
            // would be without it.
            if let Some(glow) = catcher.bounce.filter(|_| !config.floor_reflection_only) {
                let facing = if hit.geometric_normal.dot(-ray.direction) > 0.0 { hit.geometric_normal } else { -hit.geometric_normal };
                let open = if catcher.bounce_falloff > 0.0 {
                    1.0 - occlusion_at(intersector, &hit, facing, catcher.bounce_falloff, sampler)
                } else {
                    1.0
                };
                let emitted = throughput * colour.unbounded(glow) * open;
                radiance += emitted;
                aovs.contribute(colour.rgb(emitted), crate::lpe::ENVIRONMENT);
                break;
            }
            // Unless ground illumination is on, in which case the floor is
            // deliberately a real diffuse surface bouncing light back into the
            // product, and shading falls through to it. Not in a reflection
            // or through glass, however blurred: the floor the picture shows
            // is the backdrop, and over a dark one satin metal and frosted
            // glass were as white as the sheet that lights the product
            // (Cycles: `translate::floor`).
            if !config.ground_illumination || !(met_matte || catcher.part) {
                if crossings >= MAX_CUTOUT_CROSSINGS {
                    break;
                }
                crossings += 1;
                let (geometric, _) = hit.facing_forward(ray.direction);
                ray = Ray::new(hit.offset(-geometric), ray.direction);
                if sky_past_floors && catcher.bounce.is_none() {
                    emitters_from = None;
                } else {
                    prev_pdf_solid_angle = f32::INFINITY;
                }
                through_glass = ShadowGlass::Solid;
                seen_from = None;
                after_manifold = false;
                continue;
            }
        }

        // Beer-Lambert across the segment just travelled. Only between two
        // surfaces: a path that escapes while still marked as inside has come
        // out of geometry that does not close, and attenuating it over the
        // distance to the environment would turn every open-sided glass part
        // black rather than admit the mesh is not a solid.
        if let Some((volume, ior)) = media.top(None).and_then(|m| m.volume.as_ref().map(|v| (v, m.ior))) {
            // What the medium itself gives off along the way, a lit light
            // guide's glow, before what it absorbs of the rest. Times the
            // square of its index: refraction here divides light born inside
            // by it on the way out, as light physically is, and Cycles and
            // Blender's refraction do not, so without it a glowing part was
            // twice as dim here as in a render through Cycles.
            let glow = volume.emitted_over(hit.t) * (ior * ior).max(1.0);
            if !glow.is_black() {
                let emitted = clamp_light(
                    colour,
                    throughput * colour.unbounded(glow),
                    light_ceiling(config, specular_chain, bounce.saturating_sub(1), roulette),
                    &mut out.clamped_energy,
                );
                radiance += emitted;
                aovs.contribute(colour.rgb(emitted), crate::lpe::EMISSIVE);
            }
            // A spectral path filters by the spectrum of what RGB lets
            // through over this stretch, not by the colour's spectrum raised
            // to the depths crossed. That would be Beer-Lambert per
            // wavelength, and it narrows a dye's spectrum the deeper it goes,
            // so a coloured liquid came out dE 6 from its RGB render — and
            // an Auto render would recolour the liquid whenever a gem was
            // added to the scene beside it. Over several stretches, a wall of
            // amber glass and the oil behind it, the spectra still multiply,
            // and the deepest ambers come out more golden than in RGB, as a
            // dye with a soft edge does; RGB has them redder, as one with a
            // sharp edge would be (docs/07 §2.6).
            throughput *= colour.reflectance(volume.transmittance_over(hit.t));
            if !throughput.is_finite() || throughput.is_black() {
                break;
            }
        }

        // A light's stand-in is there to be seen, and only where the camera
        // sees it straight on (`stand_in_shows`). Any other path passes it,
        // as photons and shadow rays do: it does not light the scene — the
        // analytic light it stands for already does — and ending the path on
        // it instead blotted out the sky behind it for every bounce, a shadow
        // by another name. Cycles' lights, which it stands in for there,
        // block nothing either. Through glass and in a mirror the lamp is met
        // itself, its shape and its brightness along that way: the stand-in,
        // a square glowing evenly, showed a disc lamp as a square and a
        // softbox behind a grid as bright from the side as head on.
        if !stand_in_shows && is_light_proxy(scene, hit.instance) {
            if crossings >= MAX_CUTOUT_CROSSINGS {
                break;
            }
            crossings += 1;
            ray = carried_past(&hit, &ray);
            continue;
        }

        // A medium's surface inside a medium that outranks it — the glass
        // wall inside the liquid that overlaps it — is not an interface:
        // nothing changes there, so the path carries straight on, as through
        // a cutout, and only the record of what it is inside changes.
        let base = scene.material(hit.material);
        // A fibre (§4.4's Fuzz) wears its part's material, but is no
        // interface of it: it scatters all round itself, and a path that
        // passes through one stays where it was.
        let fibre = scene.fibre_at(&hit, ray.direction);
        if bounce == 0 {
            out.fine = fibre.is_some();
        }
        let boundary = is_boundary(base) && fibre.is_none();
        // The medium this surface bounds, which is the part's own unless
        // the part is one piece of a solid modelled as several.
        let solid = if boundary { scene.solid(hit.instance) } else { hit.instance };
        if boundary
            && crossings < MAX_CUTOUT_CROSSINGS
            && media.beyond(solid, base.medium_priority) == media.top(None).map(|m| m.instance)
        {
            crossings += 1;
            // Into one that is not all there, as at a surface that is an
            // interface: by a hole of it or not.
            if enters_by_hole(scene, &hit, &media, solid, sampler) {
                media.cross_hole(solid);
            } else {
                media.cross_with(solid, base, scene.density(hit.instance));
            }
            let (geometric, _) = hit.facing_forward(ray.direction);
            ray = Ray::new(hit.offset(-geometric), ray.direction);
            continue;
        }

        let wo_world = -ray.direction;
        let (geometric_normal, shading_normal) = hit.facing_forward(ray.direction);
        // `facing_forward` turns both normals by the *geometric* one, so a
        // mesh whose winding contradicts its authored vertex normals arrives
        // here with the shading normal in the opposite hemisphere from the
        // ray. That is not the grazing-angle case the `wo.z` guard below is
        // for — it is a whole surface of contradictory data, and taking the
        // guard at its word terminates every path at its first vertex and
        // renders the object pure black with a pixel-perfect coverage mask.
        //
        // Which of the two is wrong cannot be known here, so the disagreement
        // is resolved towards the geometric normal: ray offsetting and the
        // shading-normal energy-leak guard are both already written against
        // it, and a shading normal that disagrees with those is the one that
        // has nothing consistent to say.
        let shading_normal = if shading_normal.dot(geometric_normal) <= 0.0 {
            geometric_normal
        } else {
            shading_normal
        };
        // And turned just far enough that the surface's mirror reflection
        // stays above it, where a coarse mesh's smoothed normal would send
        // it in.
        let shading_normal = valid_for_reflection(geometric_normal, wo_world, shading_normal);
        // The curve the triangle stands for, before its edges are rounded
        // and it is bumped (`LitSide`).
        let curve_normal = shading_normal;

        // A material with a graph is evaluated here; one without is used as it
        // stands. Most materials in most scenes have no graph — fasteners,
        // brackets, the inside of a housing — and making them pay for the
        // general case is how a feature that helps a few surfaces slows down
        // the whole render.
        // A fibre has no surface for a graph to be read on: it takes the
        // material's own values.
        let point = scene.program(hit.material).filter(|_| fibre.is_none()).map(|_| {
            let mut point = scene.shading_point_along(&hit, shading_normal, config.pixel_spread, ray.direction);
            point.world.ray = seen_as.ray();
            point
        });
        if bounce == 0 {
            if let (Some(program), Some(point)) = (scene.program(hit.material), &point) {
                if !program.decals.is_empty() {
                    let (labels, alpha) = shade::labels_at(program, &scene.textures, point);
                    out.labels = labels;
                    out.labels_alpha = alpha;
                }
            }
        }
        // A material mixed with another: the surface this path sees, and
        // its weight when the two are added (`shade::choose_layer`).
        let program = match (scene.program(hit.material), &point) {
            (Some(program), Some(point)) if program.layer.is_some() => {
                let (chosen, weight) = shade::choose_layer(program, &scene.textures, point, &mut shading_registers, shading_scratch.get_or_insert_with(Default::default), sampler.next_unstructured());
                throughput *= weight;
                Some(chosen)
            }
            (program, _) => program.map(|p| p.as_ref()),
        };
        let material = match (program, &point) {
            (Some(program), Some(point)) => shade::shade(
                program,
                &scene.textures,
                point,
                &mut shading_registers,
                shading_scratch.get_or_insert_with(Default::default),
            ),
            _ => scene.material(hit.material),
        };

        // Metallic paint's flakes (§02 §4.4): which flake this point is on,
        // if any, and how it leans. The shading point is needed for it even
        // where the material has no graph.
        let flaked;
        let material = if material.flake_weight > 1e-4 && fibre.is_none() {
            let at = point.unwrap_or_else(|| scene.shading_point_along(&hit, shading_normal, config.pixel_spread, ray.direction));
            flaked = crate::flakes::apply(material, &at);
            &flaked
        } else {
            material
        };

        // Rounded edges (Cycles' Bevel): near a sharp edge the normal leans
        // toward the next face. On the surface the camera sees, where it
        // shows, and with the material's own count of probes: fewer, and the
        // probes that miss the next face pull the average back toward the
        // sharp edge, a highlight half there. Past that first surface it
        // cost Tequila's renderer 40% on a product all of whose parts are
        // rounded. The bump bends what it leaves, as Bevel feeds Cycles'
        // Bump.
        let shading_normal = if material.edge_radius > 0.0 && bounce == 0 && fibre.is_none() {
            crate::bevel::rounded_normal(intersector, &hit, shading_normal, material.edge_radius, material.edge_samples as u32, sampler)
        } else {
            shading_normal
        };

        // Bump and normal maps (§02 §5.4) bend the normal the BSDF is built
        // around; the geometric one, which offsets rays and guards against
        // leaks, stays as it was.
        // A mixed material's is its own surface's, whichever of them the path
        // sees, as Cycles' translation bumps them all: its height here is
        // read from its own program, not from the one that shaded, whose
        // registers hold other things.
        let shading_normal = match (scene.bump(hit.material), &point) {
            (Some(bump), Some(point)) => {
                let bump_scratch = bump_scratch.get_or_insert_with(Default::default);
                let own = scene.program(hit.material).filter(|own| !program.is_some_and(|shaded| std::ptr::eq(shaded, own.as_ref())));
                let own_registers = own.map(|own| {
                    let mut registers = shade::Registers::new();
                    shade::shade(own, &scene.textures, point, &mut registers, bump_scratch);
                    registers
                });
                crate::surface_bump::bumped_normal(
                    bump,
                    scene,
                    &hit,
                    point,
                    shading_normal,
                    own_registers.as_ref().unwrap_or(&shading_registers),
                    &mut bump_registers,
                    bump_scratch,
                )
            }
            _ => shading_normal,
        };
        // Turned again, now it is bent: Cycles makes its reflection valid on
        // the normal the BSDF is given, which is the bumped one. Turned only
        // before the bump, a steep relief - a 3D print's layer grooves, a
        // hammered finish - sent much of its mirror reflection into the
        // surface, where the leak guard below ends the path: the highlight
        // went and the part darkened, a translucent print by half. One that
        // already reflects above the surface is left exactly as it was.
        //
        // Relief on what light does not go through stands on the curve, not
        // the triangle (`LitSide`): turned to the triangle it showed it.
        let bumps = scene.bump(hit.material).is_some();
        let on_curve = bumps && material.transmission_weight <= 0.0 && !(material.geometry_thin_walled && material.subsurface_weight > 0.0);
        let shading_normal = if bumps || material.edge_radius > 0.0 {
            valid_for_reflection(if on_curve { curve_normal } else { geometric_normal }, wo_world, shading_normal)
        } else {
            shading_normal
        };

        // ---- Cutout ------------------------------------------------------
        //
        // Opacity is a hole, not a filter: the ray either meets the surface or
        // carries straight on undeviated. Deciding stochastically rather than
        // splitting keeps one path one path, and leaves the estimator
        // unbiased with no weight to carry — the probability of continuing is
        // exactly the fraction of light that does.
        //
        // `next_unstructured` rather than a numbered dimension, for the reason
        // its own documentation gives: the number of crossings along a ray is
        // unbounded, so it cannot have a fixed place in the sample sequence.
        //
        // A random walk under the surface meets it from inside whatever its
        // holes, as Cycles' does: let out by one, it would wander on in the
        // air.
        if scene.has_cutouts() && material.geometry_opacity < 0.999 && !media.walking_in(hit.instance) {
            // The pixel's coverage, from the first cutout the camera sees:
            // the light through every surface along the ray, averaged
            // rather than sampled, as a shadow ray's is.
            if bounce == 0 && settled_coverage.is_none() {
                let beyond = hit.offset(-geometric_normal);
                let (coverage, catcher) = camera_coverage(intersector, beyond, ray.direction, material.geometry_opacity);
                settled_coverage = Some(coverage);
                catcher_behind = catcher;
                out.coverage = coverage;
            }
            if crossings < MAX_CUTOUT_CROSSINGS
                && sampler.next_unstructured() >= material.geometry_opacity
            {
                crossings += 1;
                // Out of what the part is made of, or into the part and none
                // of it (`MediumStack`). It went on being in the glass it had
                // left by a hole, tinted all the way to what it met next.
                if fibre.is_none() && (has_inside(material, boundary) || media.hollow_in(solid)) {
                    media.cross_hole(solid);
                }
                // Offset along the ray, past the surface just crossed. The
                // geometric normal points back towards where the ray came
                // from, so the offset is away from it.
                ray = Ray::new(
                    hit.offset(-geometric_normal),
                    ray.direction,
                );
                // Everything else is deliberately untouched: no bounce spent,
                // no throughput scaled, and `specular_chain` intact, so a
                // camera ray that passes cleanly through a hole still sees the
                // backplate behind it rather than the environment.
                continue;
            }
        }

        // What a path that came in by a hole meets from inside: a skin.
        let hollow = media.hollow_in(solid) && fibre.is_none();
        let boundary = boundary && !hollow;
        let of_skin;
        let material = if hollow {
            of_skin = skin(material);
            &of_skin
        } else {
            material
        };

        // ---- Light past a part its shadow rays pass --------------------
        //
        // The path stops here, at a part that lets some light by to a shadow
        // ray: one that casts no shadow, or none of some lamp's. The light
        // samples at the surface the path left counted what lies past it, so
        // the bounce weighed against them has to as well (`lamps_past`,
        // `light_past`). Not where the path goes on past the part itself -
        // through a cutout's hole, above, or straight through glass it
        // passes - when it meets that light further on.
        if passes_parts {
            let passed_pane = scene
                .pane(hit.material)
                .filter(|pane| pane.bare(material.transmission_weight) && !media.walking_in(hit.instance) && fibre.is_none())
                .is_some_and(|pane| pane.passes(through_glass) || (through_glass == ShadowGlass::Unbent && !scene.casts_shadows(hit.instance)));
            if !passed_pane {
                if let Some(from) = &seen_from {
                    let glass = if from.sees_glass { through_glass } else { config.shadow_glass() };
                    if !(read_caustics && smooth_since > 0) {
                        let ceiling = light_ceiling(config, specular_chain, bounce.saturating_sub(1), roulette);
                        lamps_past(intersector, &hit, &ray, from, glass, |lobes, light, layer| {
                            let contribution = clamp_light(
                                colour,
                                throughput * colour.reflectance(lobes) * colour.unbounded(light),
                                ceiling,
                                &mut out.clamped_energy,
                            );
                            radiance += contribution;
                            aovs.contribute(colour.rgb(contribution), layer);
                        });
                    }
                }
                // The sky and the glowing parts, which a bounce weighed against
                // a light sample meets as geometry: past what casts no shadow.
                let pdf = from_medium.or((!specular_chain && prev_pdf_solid_angle.is_finite()).then_some(prev_pdf_solid_angle));
                if let (Some(pdf), false, true) = (pdf, seen_from.is_some_and(|from| from.met), config.direct_lighting) {
                    if !scene.casts_shadows(hit.instance) {
                        let receiver = emitters_from.filter(|_| from_medium.is_none());
                        let facing = if from_medium.is_some() { None } else { sky_facing };
                        let (sky, glow) = light_past(intersector, &hit, &ray, through_glass, (pdf, pass_pdf), receiver, facing, !(read_caustics && smooth_since > 0), sight.past_glass().then_some(sight.onwards(config, film)));
                        let ceiling = light_ceiling(config, specular_chain, bounce.saturating_sub(1), roulette);
                        let sky = clamp_light(colour, throughput * colour.unbounded(sky), ceiling, &mut out.clamped_energy);
                        let glow = clamp_light(colour, throughput * colour.unbounded(glow), ceiling, &mut out.clamped_energy);
                        radiance += sky + glow;
                        aovs.contribute(colour.rgb(sky), crate::lpe::ENVIRONMENT);
                        aovs.contribute(colour.rgb(glow), crate::lpe::EMISSIVE);
                    }
                }
            }
        }

        // ---- Emissive surface ------------------------------------------
        //
        // A light proxy emits only towards the camera, which is the only path
        // that reaches here with one (any other passed it above). The analytic
        // light it stands for is already lighting the scene through next-event
        // estimation, and counting the proxy as well would double it.
        //
        // With Light source materials off, a glowing surface lights nothing
        // round it: met by a diffuse bounce, its light is left out. Seen
        // directly, through glass or in a reflection it still glows.
        // A stand-in glows on both its sides: from behind it is passed above,
        // but for a lamp that lights both ways.
        let glows_this_way = !hit.is_backface(ray.direction) || is_light_proxy(scene, hit.instance);
        if material.is_emissive() && fibre.is_none() && glows_this_way && (config.light_source_materials || seen_as != Seen::Diffuse) {
            // A glow the last vertex also aimed a light sample at
            // (`sample_emissive_surfaces`) is weighed against it. Any other is
            // found by bounces alone: a glow seen straight on, through
            // mirrors, or one that is not among the lights.
            // Past glass a glossy bounce saw, against the sample's straight
            // line (`SeenFrom`).
            let weight = match (emitters_from, seen_from.filter(|from| from.met)) {
                (Some(from), _) if prev_pdf_solid_angle.is_finite() => {
                    let density = scene.emitters().density(&from, hit.instance, hit.primitive);
                    if density > 0.0 {
                        let pdf_light = tequila_core::sampling::area_to_solid_angle_pdf(
                            density,
                            (hit.position - from.position).length_squared(),
                            ray.direction.dot(hit.geometric_normal),
                        );
                        mis_power(prev_pdf_solid_angle, pdf_light)
                    } else {
                        1.0
                    }
                }
                (_, Some(seen)) => seen.weight_of_glow(intersector),
                _ => 1.0,
            };
            // A softbox's stand-in shows its face as the softbox lights,
            // falling off to its edges, and into its beam.
            let face = scene.instances.get(hit.instance.0 as usize).map_or(1.0, |i| shown_of_lamp(scene, i, &hit, &ray));
            let contribution = clamp_light(
                colour,
                throughput * colour.unbounded(material.emission()) * (weight * face),
                light_ceiling(config, specular_chain, bounce.saturating_sub(1), roulette),
                &mut out.clamped_energy,
            );
            radiance += contribution;
            // A light's visible stand-in is that light, and goes in its
            // layer; any other glowing surface is a group of its own.
            let group = match scene.instances.get(hit.instance.0 as usize) {
                Some(instance) if instance.light_proxy => instance.light_layer.min(crate::lpe::LAST_LAYER),
                _ => crate::lpe::EMISSIVE,
            };
            aovs.contribute(colour.rgb(contribution), group);
        }

        if bounce - glass_crossings >= config.max_bounces {
            break;
        }

        let onb = if let Some(fibre) = &fibre {
            // Along the fibre, and facing the viewer square to it: the frame
            // the fibre's BSDF is written in.
            Onb::from_normal_tangent(fibre.facing, fibre.tangent)
        } else if material.specular_roughness_anisotropy > 0.0 {
            // The graph's own direction where it draws one, in the part's
            // space: read from the registers the material was just shaded
            // into, by the program that shaded it - of a mixed material's
            // surfaces, the one the path sees.
            let drawn = match (program, &point) {
                (Some(program), Some(_)) => program
                    .driven
                    .iter()
                    .find(|(param, _)| *param == tequila_materials::material_type::Param::Tangent)
                    .map(|(_, register)| scene.instance(hit.instance).transform.vector(shading_registers.value(*register).as_vector())),
                _ => None,
            };
            anisotropic_frame(scene, &hit, shading_normal, drawn, material.specular_rotation)
        } else {
            Onb::from_normal(shading_normal)
        };
        let wo = onb.to_local(wo_world);
        // A grazing ray can land marginally below the shading hemisphere even
        // though it is above the geometric one; there is nothing to shade.
        if wo.z <= 0.0 {
            break;
        }

        // Which side of the surface the path is on. `facing_forward` above
        // has already turned the shading frame to meet the ray, so the BSDF
        // cannot work this out for itself — and a transmissive one that
        // guesses "outside" every time applies the `1/η²` of entering a
        // denser medium at every crossing and never the `η²` of leaving.
        //
        // Read from where the path has actually been rather than from the
        // geometric normal. The normal answers this question with the
        // triangle winding, and a closed mesh imported inside out — a CAD
        // part, a glTF exported with clockwise faces — reports "inside" at
        // every one of its faces, which inverts the relative IOR at every
        // crossing and renders solid glass as an air bubble. Crossings cannot
        // be inverted that way: the path either went in or it did not.
        //
        // Between two media the interface is between their indices, not the
        // surface's own index and air: water in glass bends light by 1.5 to
        // 1.33, not by 1.33. The BSDF takes one index at least 1 and a side,
        // so going from a denser medium into a lighter one is the same
        // interface seen from inside.
        // Dispersion (§7.4): a path meeting glass with an Abbe number takes a
        // wavelength, is weighted by the colour it stands for, and from here
        // on bends as light of that wavelength does — at this surface and at
        // every dispersive one after it, entering and leaving alike, so the
        // index a medium was entered with is the one it is left by.
        //
        // A spectral path has its wavelengths already, and bends by its
        // hero's; it keeps all four off the surface, where every wavelength
        // reflects the same way, and drops the other three only if it goes
        // through (below).
        let disperses = material.transmission_weight > 0.0 && material.transmission_dispersion_abbe > 0.0 && fibre.is_none();
        let dispersed;
        let material = if disperses {
            let lambda = match (colour.hero(), wavelength) {
                (Some(hero), _) => hero,
                (None, Some(lambda)) => lambda,
                (None, None) => {
                    let lambda = tequila_materials::dispersion::sample(sampler.next_unstructured());
                    throughput *= colour.reflectance(tequila_materials::dispersion::weight(lambda));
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
            reindexed = crate::material::Material {
                specular_ior: relative_ior,
                ..shaded.clone()
            };
            &reindexed
        } else {
            shaded
        };
        // A flake that leans so far that it would mirror the way it is seen
        // into the paint is turned just far enough not to, as a surface's
        // smoothed normal is above and as Cycles turns a flake's: in real
        // paint what one flake throws down the next ones throw back, where
        // here it was lost, and white flakes over white came out grey.
        let turned;
        let material = if material.flake_weight > 1e-4 && material.flake_coverage > 0.0 {
            turned = crate::material::Material {
                flake_normal: valid_for_reflection(Vec3::Z, wo, material.flake_normal),
                ..material.clone()
            };
            &turned
        } else {
            material
        };
        // A walk that reaches its own part's surface from inside leaves
        // through it, spread over the hemisphere outside: the doorway it came
        // in by, turned round. What the part is made of has already been
        // counted, by the walk.
        let exiting_walk = media.walking_in(hit.instance);
        // Clear glass the last light sample was taken through, met on the
        // way on from there by a bounce that passes it. A bounce that sees
        // glass passes what casts no shadow, which the light sample passed
        // as if it were not there. Not where a label's ink lies over it,
        // which stopped the light sample too.
        let pane = scene.pane(hit.material).filter(|pane| pane.bare(shaded.transmission_weight) && !exiting_walk && fibre.is_none());
        let passing = pane.is_some_and(|pane| {
            pane.passes(through_glass) || (through_glass == ShadowGlass::Unbent && !scene.casts_shadows(hit.instance))
        });
        // Glass that bends light the lobes that see it would have met as
        // glass: what is found past it was the others' to find, and is
        // weighed by their density against the light sample's.
        if passing && through_glass == ShadowGlass::Clear && pane.is_some_and(|pane| pane.bends()) {
            prev_pdf_solid_angle = prev_pdf_solid_angle.min(pass_pdf);
        }
        // Glass met as glass by a seeing bounce (`SeenFrom`).
        let seeing = meets_glass && seen_from.is_some_and(|from| from.sees_glass) && pane.is_some() && !passing;
        // Glass that bends light, met on the way on from a manifold sample.
        let bent = after_manifold && pane.is_some_and(|pane| pane.bends());
        // Past the photons, glass stays glass: roughened by the floor it
        // would stop being mirror-smooth, and light through it would be
        // counted here as well as by the photons. So too past a light sample
        // that went through it, and on a glossy bounce that sees it, which
        // is to meet what is past it along the bent path, lamps included:
        // roughened, the glass would sample the lamps itself, and with the
        // bounce meeting them too they were counted twice. Its far side
        // sampling them alone, through a lobe the floor makes 0.09 rough,
        // found them in specks or not at all.
        // ---- Path regularization (§3.5) --------------------------------
        // A bounded, deliberate bias: imposing a roughness floor on deep
        // vertices removes most specular-adjacent fireflies, which persist
        // visually far longer than uniform noise and break denoisers. Not on
        // a chain of mirrors and clear glass from the camera, which is what
        // the picture shows and has no such fireflies.
        // The cloudy part whose light this clear part lets out: the white
        // heart of an ice cube, milk in a glass. The lamps met from here
        // light that part, by its light links, and the bounces here meet
        // them (`SeenFrom::cloud`).
        let clear_part = fibre.is_none() && !exiting_walk && lets_light_through(material);
        if !clear_part {
            scattered = None;
        }
        let cloud = scattered.filter(|_| !(passing || seeing || bent));
        let regularized = (bounce >= config.regularization_start_bounce && !specular_chain) || cloud.is_some();
        let floor = if read_caustics || passing || seeing || !regularized { 0.0 } else { config.regularization_roughness };
        let scattering = |floor: f32| {
            if let Some(fibre) = &fibre {
                Scattering::Fibre(crate::material::fibre_bsdf(material, fibre, floor))
            } else {
                let mut bsdf = if exiting_walk {
                    walk_exit().bsdf_to_aim(floor)
                } else if from_inside {
                    material.bsdf_from_inside_to_aim(floor)
                } else {
                    material.bsdf_to_aim(floor)
                };
                // Its lobes chosen by what each sends back the way it is
                // seen, not face on (`OpenPbrBsdf::aim`).
                bsdf.aim(wo);
                Scattering::Surface(bsdf)
            }
        };
        let bsdf = scattering(floor);
        // And past a diffuse or rough bounce, where lamps are met in mirrors,
        // a mirror-smooth surface is blurred as Cycles' Filter Glossy blurs
        // it (`filtered_roughness`). Only one with a mirror-smooth lobe, so
        // a glossy surface the bounce meets is as it always was.
        // A regularization as §3.5's floor is, off with it.
        let blur = if lamps_in_mirrors && config.regularization_roughness > 0.0 && !(read_caustics || passing || seeing || cloud.is_some()) {
            filtered_roughness(least_pdf)
        } else {
            0.0
        };
        let bsdf = if blur > floor && bsdf.flags().contains(BsdfFlags::DELTA) { scattering(blur) } else { bsdf };
        let smooth_here = caustic_map.is_some() && caustics::caustic_surface(material, &bsdf);

        if bounce == 0 {
            out.facing = shading_normal;
        }
        if !guides_captured && !bsdf.flags().is_pure_delta() {
            out.albedo = bsdf.albedo(wo);
            out.normal = shading_normal;
            guides_captured = true;
        }

        sampler.begin_bounce(bounce);

        // ---- Next-event estimation -------------------------------------
        //
        // The environment and the analytic lights are sampled separately
        // rather than as one set. They have different structures — one is an
        // importance-sampled image, the others a power-weighted set — and
        // folding them together would mean choosing between them before
        // knowing which the surface can even see. Sampling both and letting
        // MIS weight each against BSDF sampling costs one extra shadow ray on
        // a lit surface and removes an entire class of "the HDRI stopped
        // contributing when I added a lamp".
        //
        // Relief is lit from the side its curve faces (`LitSide`), but not
        // where light goes through the surface other than by a walk's
        // doorway.
        let doorway_only = !material.geometry_thin_walled && material.transmission_weight <= 0.0;
        let one_sided = !bsdf.flags().contains(BsdfFlags::TRANSMISSION) || (doorway_only && !exiting_walk);
        let side = if on_curve && fibre.is_none() && one_sided {
            LitSide { face: geometric_normal, curve: curve_normal }
        } else {
            LitSide::of(geometric_normal)
        };
        // Past the photons, a focusing surface's direct light is theirs too.
        // Glass being passed samples none either: the light through it is
        // the last sample's, which keeps its say over the bounce.
        let samples_lights = config.direct_lighting && !bsdf.flags().is_pure_delta() && !(read_caustics && smooth_here) && !passing;
        // Whether light goes through here as it does through glass, clear or
        // frosted, rather than scattered on its way as through paper or wax:
        // the camera sees on through it (`Sight`).
        let glassy = fibre.is_none() && !exiting_walk && material.transmission_weight > 0.0 && material.subsurface_weight <= 0.0;
        if !passing {
            emitters_from = None;
        }
        let passes = !aovs.is_off();
        // The density of the lobes here whose bounces see (`seeing_share`),
        // for a direction: the share of what the light samples below find
        // through glass that bends light, and of the lamps such bounces can
        // meet, that the samples leave to them.
        // All of them where a cloudy part's light comes out.
        let seen_density = |wi: Vec3| if cloud.is_some() { bsdf.pdf(wo, wi) } else { bsdf.pdf_reflection(wo, wi, seeing_share) };
        let seen: Option<&dyn Fn(Vec3) -> f32> = (meets_glass || meets_lamps || cloud.is_some()).then_some(&seen_density);
        // The same of the lobes whose bounces see a floor with the shadow on
        // it (`catcher_view`): every reflection, and every way through glass.
        let floor_density = |wi: Vec3| match wi.z < 0.0 {
            true if glassy => f32::INFINITY,
            true => 0.0,
            false => bsdf.pdf_shown(wo, wi),
        };
        let floored = (catcher_view && sky_past_floors && scene.has_floors()).then_some(Floored { density: &floor_density, bounce });
        if samples_lights {
            // Lit from one side, it draws only the sky it can see: a surface
            // that only reflects; one whose only way through is a walk's
            // doorway, behind which is the part itself; and a walk's way
            // out, whose light comes from outside alone.
            sky_facing = if !sky_facing_on() {
                None
            } else if exiting_walk {
                Some(-geometric_normal)
            } else if !bsdf.flags().contains(BsdfFlags::TRANSMISSION) || doorway_only {
                Some(side.curve)
            } else {
                None
            };
            let environment_direct = sample_environment_light(
                intersector,
                config,
                &hit,
                &bsdf,
                &onb,
                wo,
                side,
                sky_facing,
                sampler,
                &mut out,
                colour.rgb(throughput),
                passes,
                seen,
                sky_past_floors,
                floored,
                (sight.clear && glassy).then_some(sight.onwards(config, film)),
            );
            let (analytic_direct, layer) = if bent {
                (Lit::default(), 0)
            } else {
                sample_analytic_lights(
                    intersector,
                    config,
                    &hit,
                    &bsdf,
                    &onb,
                    wo,
                    side,
                    sampler,
                    &mut out,
                    colour.rgb(throughput),
                    passes,
                    seen,
                    sky_facing,
                    cloud,
                )
            };
            // The glowing surfaces too, unless light source materials are
            // off, when a glow lights nothing round it.
            if config.light_source_materials && !scene.emitters().is_empty() {
                emitters_from = Some(crate::emitters::Receiver {
                    position: hit.position,
                    magnitude: hit.magnitude,
                    normal: side.curve,
                    two_sided: bsdf.flags().contains(BsdfFlags::TRANSMISSION),
                });
            }
            let emissive_direct = match &emitters_from {
                Some(from) => sample_emissive_surfaces(
                    intersector,
                    config,
                    from,
                    &bsdf,
                    &onb,
                    wo,
                    sampler,
                    &mut out,
                    colour.rgb(throughput),
                    passes,
                    seen,
                    sky_facing,
                    side.face,
                ),
                None => Lit::default(),
            };
            // A lamp's light through glass that bends it, which the shadow
            // ray above stopped at: the path through the glass solved for
            // (`manifold`). The same lamp and point on it, the other paths
            // from it. At every surface the camera sees, and past a bounce
            // one time in `MANIFOLD_PAST_BOUNCE`, counted that many times
            // over: a walk costs tens of rays where a shadow ray costs one,
            // and the caustic a bounce carries is dim beside the one the
            // camera sees.
            // Not where a cloudy part's light comes out, which the bounces
            // follow through the next glass themselves.
            let manifold_here = config.manifold_caustics()
                && !bent
                && cloud.is_none()
                && (specular_chain || sampler.next_unstructured() * MANIFOLD_PAST_BOUNCE < 1.0);
            let (manifold_direct, manifold_layer, crossed) = if manifold_here {
                let (lit, layer, crossed) = manifold::sample_caustic(
                    intersector,
                    config,
                    &hit,
                    &bsdf,
                    &onb,
                    wo,
                    geometric_normal,
                    &media,
                    bounce - glass_crossings,
                    transmission_bounces,
                    sampler,
                    passes,
                );
                let scale = if specular_chain { 1.0 } else { MANIFOLD_PAST_BOUNCE };
                (Lit { diffuse: lit.diffuse * scale, glossy: lit.glossy * scale, through: lit.through }, layer, crossed)
            } else {
                (Lit::default(), 0, 0)
            };
            // Light sampled through a rough dispersive surface came through by
            // the hero's index, and is the hero's alone, as a bounce through
            // it would be.
            let through_hero = disperses && !alone && colour.hero().is_some();
            let lit_by = |lit: &Lit| {
                if through_hero && lit.through {
                    colour.hero_alone(throughput)
                } else {
                    throughput
                }
            };
            let contribution = if through_hero {
                lit_by(&environment_direct) * colour.unbounded(environment_direct.total())
                    + lit_by(&analytic_direct) * colour.unbounded(analytic_direct.total())
                    + lit_by(&emissive_direct) * colour.unbounded(emissive_direct.total())
                    + lit_by(&manifold_direct) * colour.unbounded(manifold_direct.total())
            } else {
                throughput
                    * colour.unbounded(
                        environment_direct.total() + analytic_direct.total() + emissive_direct.total() + manifold_direct.total(),
                    )
            };
            // Clamped as one, and its passes with it, so they still add up.
            let kept = clamp_share(colour, contribution, light_ceiling(config, specular_chain, bounce, roulette));
            let contribution = if kept < 1.0 {
                out.clamped_energy += colour.rgb(contribution).luminance() * (1.0 - kept);
                contribution * kept
            } else {
                contribution
            };
            radiance += contribution;
            // Next-event estimation ends the path at a light *and then the path
            // keeps going*, so the matcher is rewound afterwards. Without that,
            // every pass beyond the first bounce is routed as if the path had
            // stopped — which still produces a plausible image and a wrong set
            // of passes.
            // Each is routed apart, so it reaches its own light's layer: the
            // environment's, whichever analytic light was sampled, and the
            // glowing surfaces'.
            let saved = aovs.matcher.save();
            let carried = |lit: &Lit| {
                let by = lit_by(lit);
                move |part: Spectrum| colour.rgb(by * colour.unbounded(part)) * kept
            };
            aovs.contribute_lit(carried(&environment_direct), environment_direct, crate::lpe::ENVIRONMENT, &saved, &[]);
            aovs.contribute_lit(carried(&analytic_direct), analytic_direct, layer, &saved, &[]);
            aovs.contribute_lit(carried(&emissive_direct), emissive_direct, crate::lpe::EMISSIVE, &saved, &[]);
            // Through the glass on its way, a specular transmission at each
            // crossing.
            let crossings = [(Transport::Transmit, Scatter::Specular); manifold::MAX_CROSSINGS];
            aovs.contribute_lit(carried(&manifold_direct), manifold_direct, manifold_layer, &saved, &crossings[..crossed]);
            aovs.matcher.restore(&saved);
        }

        // ---- Caustics (§6.5) ---------------------------------------------
        //
        // At the first surface the camera sees that is not mirror-smooth,
        // the light the photons brought: each photon's power, turned towards
        // the camera by this surface's BSDF, over the pass's disc.
        let reading_here = caustic_map.is_some() && focused_chain && !smooth_here;
        focused_chain = focused_chain && smooth_here;
        if let (true, Some(map)) = (reading_here, caustic_map) {
            let transmissive = bsdf.flags().contains(BsdfFlags::TRANSMISSION);
            let caustic = map.estimate(hit.position, geometric_normal, |from| {
                let wi = onb.to_local(from);
                if wi.z <= 0.0 && !transmissive {
                    Spectrum::ZERO
                } else {
                    bsdf.eval(wo, wi)
                }
            });
            radiance += throughput * colour.unbounded(caustic);
            // In the passes, as light that came by way of a surface that
            // focuses it, off this one diffusely or glossily. Which surface
            // that was, and whether the photons went off it or through it,
            // they do not say, and an expression asks only that there was
            // one. Read with the diffuse lobes alone for the split, which
            // only the passes want.
            if !aovs.is_off() {
                let diffuse = map.estimate(hit.position, geometric_normal, |from| {
                    let wi = onb.to_local(from);
                    if wi.z <= 0.0 && !transmissive {
                        Spectrum::ZERO
                    } else {
                        bsdf.eval_selective(wo, wi, true, false)
                    }
                });
                let lit = Lit { diffuse, glossy: caustic - diffuse, through: false };
                let saved = aovs.matcher.save();
                let carried = |part: Spectrum| colour.rgb(throughput * colour.unbounded(part));
                aovs.contribute_lit(carried, lit, crate::lpe::ENVIRONMENT, &saved, &[(Transport::Transmit, Scatter::Specular)]);
                aovs.matcher.restore(&saved);
            }
        }

        // ---- Splitting at the first glass the camera sees ---------------
        //
        // Plain glass reflects or lets light by, and a path that picks one at
        // random sees, through a dark cover in a bright studio, either the
        // studio or the dark: white specks on black, at any number of samples
        // a preview gets. So at the first glass the camera ray meets both are
        // followed, each weighted by its share - the reflection as a path of
        // its own, the camera's carrying on through - which is how a product
        // renderer shows the glass in front of it. Not while passes are kept,
        // which the reflection's path does not route; nor at a label on the
        // glass, whose ink is what the camera sees there.
        // What the path carries to here, as a filter on the reflection's RGB:
        // the RGB itself, or for wavelengths the one weight they all share,
        // since the reflection's own wavelengths are these and a filter read
        // from them would count their noise twice.
        let carried = if C::SPECTRAL {
            let first = throughput.channel(0);
            (1..<C::Value as Carried>::CHANNELS).all(|c| throughput.channel(c) == first).then(|| Spectrum::splat(first))
        } else {
            Some(colour.rgb(throughput))
        };
        let split = if bounce == 0
            && config.reflected.is_none()
            && !config.in_floor_reflection
            && !config.floor_reflection_only
            && aovs.is_off()
            && !exiting_walk
            && !disperses
            && fibre.is_none()
        {
            let eta = if from_inside { 1.0 / relative_ior } else { relative_ior };
            carried.and_then(|carried| pane.and_then(|pane| pane.split(wo, eta)).map(|split| (carried, split)))
        } else {
            None
        };
        if let Some((carried, (share, _))) = split {
            let mirrored = onb.to_world(Vec3 { x: -wo.x, y: -wo.y, z: wo.z });
            if share > 0.0 && mirrored.dot(geometric_normal) > 0.0 {
                let reflection = IntegratorConfig {
                    reflected: Some(hit.instance),
                    view: Some(sight.view),
                    max_bounces: config.max_bounces.saturating_sub(1),
                    ..config.clone()
                };
                let mirror = Ray::new(hit.offset(geometric_normal), mirrored);
                let seen = trace_path_with_caustics(intersector, &reflection, mirror, film, sampler, &mut PathAovs::default(), caustic_map);
                split_light += carried * seen.radiance * share;
            }
        }

        // ---- BSDF sampling: extend the path ----------------------------
        let sampled = match split {
            Some((_, (_, through))) => Some((through, None)),
            None => bsdf.sample_reflection(wo, sampler.bsdf_direction(), sampler.bsdf_lobe()),
        };
        let Some((sample, reflection)) = sampled else {
            break;
        };
        seen_as = if sample.is_transmission {
            Seen::Transmission
        } else if sample.flags.contains(BsdfFlags::DIFFUSE) {
            Seen::Diffuse
        } else {
            Seen::Glossy
        };
        let matte = sample.flags.intersects(BsdfFlags::DIFFUSE | BsdfFlags::FUZZ);
        met_matte |= matte;
        // Whether it goes on by a lobe that shows what is there, sharply or
        // blurred (`Scattering::pdf_shown`).
        let shows = !matte && !matches!(bsdf, Scattering::Fibre(_));
        // What the photons cover from here on. A mirror-smooth lobe of this
        // surface (a clear coat) was not in their estimate, which reads the
        // BSDF, so a path leaving by one is still this path's to count.
        if reading_here {
            read_caustics = !sample.is_delta;
            smooth_since = 0;
        } else if read_caustics {
            if smooth_here {
                smooth_since += 1;
            } else {
                read_caustics = false;
            }
        }
        if sample.pdf <= 0.0 || sample.f.is_black() {
            break;
        }
        let wi_world = onb.to_world(sample.wi);

        // Guard the shading-normal energy leak (§3.1): a reflection lobe must
        // not accept a direction that is above the shading horizon but below
        // the geometric one, or light leaks through solid geometry. On
        // relief the curve's horizon, and along the triangle where the way
        // goes under it.
        if !sample.is_transmission && wi_world.dot(side.curve) <= 0.0 {
            break;
        }
        let wi_world = if sample.is_transmission { wi_world } else { side.clear(wi_world) };

        let weight = sample.throughput_weight();
        throughput *= match C::SPECTRAL.then(|| glass_pass(material, &sample, weight)).flatten() {
            Some((tint, scale)) => colour.reflectance(tint) * scale,
            None => colour.reflectance(weight),
        };
        // Through a dispersive surface each wavelength leaves by a direction
        // of its own, and this path has only its hero's: the other three end
        // here, and the hero carries on for all four, as Wilkie et al. do at
        // a specular dispersive event.
        if disperses && sample.is_transmission && !alone && colour.hero().is_some() {
            throughput = colour.hero_alone(throughput);
            alone = true;
        }
        // At a fibre, by the lobe the path took - through it, or off it -
        // whichever side of the facing normal that leaves by.
        let through = match &fibre {
            Some(_) => sample.flags.contains(BsdfFlags::TRANSMISSION),
            None => sample.is_transmission,
        };
        if through && (fibre.is_some() || !sample.flags.contains(BsdfFlags::DIFFUSE)) {
            glass_crossings += 1;
        }
        if through {
            transmission_bounces += 1;
            if transmission_bounces > config.max_transmission_bounces {
                break;
            }
        }
        if sample.is_transmission {
            eta_scale *= sample.eta * sample.eta;
            // Crossing the interface enters the instance or leaves it. A
            // thin-walled surface stands for a shell with no inside to be in,
            // so passing through one leaves the path where it was — which is
            // also what keeps a pane held inside a glass block from being
            // mistaken for the way out of the block. The medium recorded is
            // the shaded material, with its own index rather than the
            // relative one this interface was given.
            if sample.flags.contains(BsdfFlags::SUBSURFACE) {
                media.cross_walk(hit.instance, shaded);
                // A walk begins here, guided back towards this point and out
                // through this surface; or the one it was on ends.
                guide = media
                    .top(None)
                    .filter(|m| m.doorway && m.instance == hit.instance)
                    .and_then(|m| WalkGuide::new(hit.instance, hit.position, geometric_normal, &m.scattering?));
            } else if boundary || hollow {
                media.cross_with(solid, shaded, scene.density(hit.instance));
            }
        }
        if !throughput.is_finite() || throughput.is_black() {
            break;
        }

        // Straight on through the glass, the last light sample's weighting
        // carries over; turned back off it, the path goes where no light
        // sample looked.
        let onward = passing && sample.is_transmission && sample.is_delta;
        // Whether this bounce sees (`seeing_share`): off a reflection sharp
        // enough to show what it is turned to, it meets the lamps there, and
        // glass that bends light as glass. The others pass that glass, as
        // the light sample did, and meet no lamp.
        let lit_through = samples_lights && config.shadows && config.light_through_glass();
        let sees = samples_lights
            && config.shadows
            && !onward
            && seen.is_some()
            && match reflection {
                _ if cloud.is_some() => true,
                Some(_) if sample.is_delta => true,
                Some(roughness) => {
                    let share = seeing_share(roughness);
                    share >= 1.0 || (share > 0.0 && sampler.next_unstructured() < share)
                }
                None => false,
            };
        if !onward {
            if !sample.is_delta {
                least_pdf = least_pdf.min(sample.pdf);
            }
            prev_pdf_solid_angle = if sample.is_delta {
                f32::INFINITY
            } else {
                sample.pdf
            };
            pass_pdf = match seen {
                Some(seen) if meets_glass && !sample.is_delta && !sees => (sample.pdf - seen(sample.wi)).max(0.0),
                _ => prev_pdf_solid_angle,
            };
            if passing {
                emitters_from = None;
            }
        }
        seen_from = if sees {
            Some(SeenFrom {
                position: hit.position,
                magnitude: hit.magnitude,
                // The side it left by: for a bounce that sees, the way
                // through too where a cloudy part's light comes out.
                normal: if sample.is_transmission { -side.curve } else { side.curve },
                takes: takes_from(bsdf.flags(), cloud),
                direction: wi_world,
                instance: Some(cloud.unwrap_or(hit.instance)),
                cloud: cloud.is_some(),
                camera: false,
                bent: false,
                sees_glass: true,
                density: if sample.is_delta { f32::INFINITY } else { seen_density(sample.wi) },
                glossy: if lamps_for_reflections && !sample.is_delta {
                    let glossy = bsdf.eval_selective(wo, sample.wi, false, true);
                    let share = |part: f32, all: f32| if all > 0.0 { (part / all).clamp(0.0, 1.0) } else { 0.0 };
                    Spectrum { r: share(glossy.r, sample.f.r), g: share(glossy.g, sample.f.g), b: share(glossy.b, sample.f.b) }
                } else {
                    Spectrum::ONE
                },
                receiver: emitters_from,
                sky_facing,
                met: false,
            })
        } else if sample.is_delta && !samples_lights && (seeing || passing) {
            // On through mirror-smooth glass.
            seen_from.map(|from| SeenFrom { met: from.met || (seeing && pane.is_some_and(|pane| pane.bends())), ..from })
        } else if !(sample.is_delta && lamps_in_mirrors) {
            None
        } else {
            // A mirror's view, which no light sample stands in for, and the
            // camera's through glass: the lamps they meet are theirs whole.
            let refracts = sample.is_transmission && !shaded.geometry_thin_walled && shaded.specular_ior > 1.0 + 1e-3;
            let view = |instance: Option<InstanceId>, camera: bool| SeenFrom {
                position: hit.position,
                magnitude: hit.magnitude,
                normal: geometric_normal,
                takes: crate::light::Takes::ALL,
                direction: wi_world,
                instance,
                cloud: false,
                camera,
                bent: refracts,
                sees_glass: false,
                density: f32::INFINITY,
                glossy: Spectrum::ONE,
                receiver: None,
                sky_facing: None,
                met: false,
            };
            match seen_from {
                // Out of a cloudy part through a mirror-smooth clear one.
                _ if cloud.is_some() => Some(SeenFrom { cloud: true, ..view(cloud, false) }),
                // Off a mirror-smooth reflection - a mirror, chrome, the face
                // of a glass - which shows the lamps this surface's light
                // links let light it.
                _ if !sample.is_transmission => Some(view(Some(hit.instance), false)),
                // On through smooth glass, a mirror's view or the camera's.
                Some(from) if !from.sees_glass => Some(SeenFrom { bent: from.bent || refracts, ..from }),
                // The camera's view through its first glass.
                None if specular_chain => Some(view(None, true)),
                _ => None,
            }
        };
        through_glass = if onward {
            through_glass
        } else if !lit_through {
            ShadowGlass::Solid
        } else if sees {
            ShadowGlass::Unbent
        } else {
            config.shadow_glass()
        };
        after_manifold = bent || (samples_lights && config.manifold_caustics() && cloud.is_none());
        specular_chain = specular_chain && sample.is_delta;
        sight.clear = sight.clear && (sample.is_delta || (sample.is_transmission && glassy));
        sight.through |= sample.is_transmission;
        catcher_view = catcher_view && (sample.is_delta || if sample.is_transmission { glassy } else { shows });
        mirrored |= !sample.is_transmission;

        // The event the path just made, for the light path expressions. Taken
        // from the sample rather than from the material, because what an
        // expression is about is what the *path* did: a rough metal hit at a
        // grazing angle scatters glossily whatever its parameters say.
        aovs.matcher.scatter(
            if sample.is_transmission {
                Transport::Transmit
            } else {
                Transport::Reflect
            },
            if sample.is_delta {
                Scatter::Specular
            } else if sample.flags.contains(BsdfFlags::DIFFUSE) {
                Scatter::Diffuse
            } else {
                Scatter::Glossy
            },
        );

        ray = Ray {
            origin: hit.offset(
                if sample.is_transmission {
                    -geometric_normal
                } else {
                    geometric_normal
                },
            ),
            direction: wi_world,
            t_min: 0.0,
            t_max: f32::INFINITY,
            time: ray.time,
        };
        bounce += 1;

        // ---- Russian roulette (§3.4) -----------------------------------
        if bounce >= config.russian_roulette_start_bounce {
            let survival = (throughput.max_component() * eta_scale).clamp(0.0, 0.95);
            if sampler.russian_roulette() >= survival {
                break;
            }
            throughput /= survival;
            roulette /= survival;
        }
    }

    out.radiance = colour.finish(colour.rgb(radiance) + split_light);
    out.wavelength = wavelength;
    out.hue = colour.hue(alone);
    if out.normal == Vec3::ZERO {
        out.normal = -ray.direction;
    }
    out
}

impl Seen {
    /// The kind of ray, as the Light Path node reads it: the floor's
    /// reflection is a reflection.
    fn ray(self) -> tequila_texture::projection::RayKind {
        use tequila_texture::projection::RayKind;
        match self {
            Seen::Camera => RayKind::Camera,
            Seen::FloorMirror | Seen::Glossy => RayKind::Glossy,
            Seen::Diffuse => RayKind::Diffuse,
            Seen::Transmission => RayKind::Transmission,
        }
    }
}

/// The kind of ray a path is, as a part's visibility names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Camera,
    /// The first ray of the floor's reflection.
    FloorMirror,
    Diffuse,
    Glossy,
    Transmission,
}

/// How much of a bounce off a reflection of `roughness` sees: meets the
/// lamps it is turned to (`met_by_bounces`), which no other bounce can, and
/// clear glass that bends light as glass (`SeenFrom`), rather than passing it
/// straight as the light sample at the surface did. Off a reflection the
/// coat, the dielectric interface or a metal gives
/// (`OpenPbrBsdf::sample_reflection`); no other bounce sees.
///
/// Told from the lobe the bounce took, not from the material, as Cycles
/// tells a glossy ray from a diffuse one by the closure it sampled: off
/// plastic, the diffuse substrate, the fuzz and the walk's doorway scatter
/// what they meet into a blur and pass the glass, its reflection sees it;
/// glass's own transmission lobe, rough deep in a path, passes the glass
/// beyond as ever. And by how rough the reflection is, which the lobe's flags
/// cannot say (`GLOSSY` at 0.05 and at 0.9 alike): up to 0.5, a reflection
/// through a prism, lamp and glowing panel alike, was the light along the
/// bent path, and at 0.45 smoother than the straight shadow ray's specks;
/// by 0.8 a lobe scatters nearly as widely as the diffuse one, its bounces
/// seldom meet a lamp, and the light sample's straight line, smooth under a
/// flat cover, does better (`tequila-render-cpu/tests/glossy_reflection_of_glass.rs`).
/// The light samples there and the bounces that see share the lamps by MIS,
/// so where a bounce meets one seldom, the sample keeps most of it. Faded
/// between, so a roughness map draws no seam.
fn seeing_share(roughness: f32) -> f32 {
    const SEEN_UP_TO: f32 = 0.5;
    const PASSED_FROM: f32 = 0.8;
    let t = ((roughness - SEEN_UP_TO) / (PASSED_FROM - SEEN_UP_TO)).clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

/// The roughness a surface is kept to past a bounce that left by a density
/// of `least_pdf` at most, as Cycles' Filter Glossy of 1 has it: none past
/// a reflection sharp enough to be denser than 1 per steradian, and past a
/// diffuse bounce's at most 1/pi about 0.64 (Cycles' blur, sqrt(1 - pdf) / 2,
/// is an alpha; this is the roughness whose square it is).
///
/// A lamp met in a mirror a diffuse bounce reaches is a caustic, found only
/// where the bounce happens to turn into the mirror towards the lamp: a
/// small softbox, and the sun most of all, made the floor round a chrome
/// part a field of specks. Blurred, the mirror samples the lamps itself and
/// shares them with its bounces, and the light it throws is smooth, as it is
/// in Cycles. Only a surface with a mirror-smooth lobe, and only in a scene
/// with a lamp to meet in mirrors, so every other renders as before; with
/// photons the caustic the camera's first diffuse surface reads is theirs,
/// and stays sharp.
fn filtered_roughness(least_pdf: f32) -> f32 {
    if !(least_pdf < 1.0) {
        return 0.0;
    }
    (0.5 * (1.0 - least_pdf.max(0.0)).sqrt()).sqrt()
}

/// The surface a seeing bounce left (`seeing_share`), while the path goes on
/// from it straight, or through mirror-smooth glass, alone; or a mirror's
/// view, or the camera's through glass, which meet the lamps too.
#[derive(Clone, Copy, Debug)]
struct SeenFrom {
    position: Vec3,
    /// Its hit's [`Hit::magnitude`].
    magnitude: f32,
    /// The normal of the side the bounce left by: its triangle's, or its
    /// curve's where relief stands on that ([`LitSide`]).
    normal: Vec3,
    /// Whether the surface lets light through, so the light sample there
    /// chose lamps on both sides of it, and which of their light it takes
    /// (`LightSet::select_at`).
    takes: crate::light::Takes,
    /// The way the bounce left.
    direction: Vec3,
    /// The surface that reflects what the path meets, whose light links
    /// say which lamps it shows; `None` for the camera's view through
    /// glass, and for the reflection split off the first glass the camera
    /// sees, which starts a path of its own.
    instance: Option<InstanceId>,
    /// Whether `instance` is not a surface but a cloudy part the path last
    /// scattered in, which it left through clear parts alone: what it meets
    /// lights the cloud. So it meets the lamps that light that part, as a
    /// matte surface's light samples take them, at every clear part on the
    /// way, by the bounce as by the light sample there.
    ///
    /// Only the light sample had them, past a surface 0.09 rough (the
    /// regularization), which sends on towards a lamp one path in hundreds
    /// and that one hundreds of times over: specks, cut as fireflies. A
    /// cloudy ball in glass had a thirtieth of the light a glowing panel in
    /// the lamp's place gave it, and the white heart of an ice cube was
    /// black.
    cloud: bool,
    /// Whether the path is the camera's view through glass alone, which
    /// shows a lamp as the camera sees it - only a lamp a stand-in would
    /// show - rather than as a reflection.
    camera: bool,
    /// Whether that view has gone through glass that bends light: what it
    /// shows then is the glass's picture of the studio, a lamp hidden from
    /// the camera too, as a mirror shows one.
    bent: bool,
    /// Whether it sees glass that bends light as glass (`seeing_share`):
    /// a bounce off a surface that sampled the lights, whose light samples
    /// share with it what lies past such glass. A mirror's view, or the
    /// camera's, shares nothing with any light sample, and meets glass as
    /// any path does.
    sees_glass: bool,
    /// The density the lobes that see give `direction`; infinite off a
    /// mirror-smooth lobe, which no light sample stands in for.
    density: f32,
    /// What of the surface's value for `direction` its glossy lobes give,
    /// for a lamp that shows in reflections and lights nothing diffusely:
    /// the light sample takes the glossy lobes alone for it, and the bounce,
    /// carrying the whole value, takes this share of it.
    glossy: Spectrum,
    /// Where the surface sampled the glowing parts from, if it did.
    receiver: Option<crate::emitters::Receiver>,
    /// Which way the light sample there drew the sky (`sky_facing`).
    sky_facing: Option<Vec3>,
    /// Whether the path has met glass that bends light since, as glass.
    met: bool,
}

impl SeenFrom {
    /// The weight of light the bounce meets past glass, where `straight` is
    /// the density the light sample here gave the same light along the way
    /// the bounce left, and `reach` how far along it that light is
    /// (`left_to_bounces`). Weighed against the sample where its straight
    /// line gets there; where something stops it, the sample found nothing
    /// that way, and the bounce takes all of it.
    fn weight(&self, intersector: &dyn Intersector, straight: f32, reach: f32) -> f32 {
        if !(straight > 0.0) || self.density.is_infinite() {
            return 1.0;
        }
        let weight = mis_power(self.density, straight);
        if weight >= 1.0 {
            return 1.0;
        }
        let reach = if reach.is_finite() {
            reach * (1.0 - 1e-3)
        } else {
            intersector.scene().bounds().bounding_radius().max(1.0) * 1e4
        };
        let target = self.position + self.direction * reach;
        let from = offset_ray_origin_at(self.position, self.normal, self.magnitude);
        let open = shadow_transmittance(intersector, ShadowGlass::Clear, from, self.normal, target, -self.direction, &LightLinks::All);
        if open.is_black() {
            1.0
        } else {
            weight
        }
    }

    /// The weight of a glowing part the bounce meets past glass: as
    /// [`SeenFrom::weight`], the light sample's density being that of the
    /// glowing surface its straight line meets first past clear glass, if
    /// it meets one facing it.
    fn weight_of_glow(&self, intersector: &dyn Intersector) -> f32 {
        let Some(receiver) = self.receiver.filter(|_| self.density.is_finite()) else {
            return 1.0;
        };
        let scene = intersector.scene();
        let mut ray = Ray::new(offset_ray_origin_at(self.position, self.normal, self.magnitude), self.direction);
        let mut scratch = None;
        for _ in 0..MAX_CUTOUT_CROSSINGS {
            let Some(hit) = intersector.intersect(&ray) else {
                return 1.0;
            };
            // Past what a shadow ray passes: what casts no shadow, clear
            // glass, a cutout.
            let passed = !scene.casts_shadows(hit.instance)
                || scene.pane(hit.material).is_some_and(|pane| bare_at(scene, pane, &hit, self.direction, &mut scratch))
                || scene.opacity_of(hit.material).is_none_or(|opacity| opacity < 0.999);
            if passed {
                ray = carried_past(&hit, &ray);
                continue;
            }
            let density = scene.emitters().density(&receiver, hit.instance, hit.primitive);
            if density <= 0.0 || hit.is_backface(self.direction) {
                return 1.0;
            }
            let straight = tequila_core::sampling::area_to_solid_angle_pdf(
                density,
                (hit.position - receiver.position).length_squared(),
                self.direction.dot(hit.geometric_normal),
            );
            return mis_power(self.density, straight);
        }
        1.0
    }
}

/// Whether a seeing bounce off `instance` looks for `light`, and the light
/// samples there share it with such bounces (`left_to_bounces`): a light a
/// ray can meet (a panel, a bulb, a sun with a disc), which lights `instance` and
/// shows in reflections. The bounce passes what the light's shadow rays
/// pass (`lamps_past`): a part that casts no shadow, one its shadows are
/// linked away from, everything for a lamp that casts none. A point, a spot
/// and an IES light have nothing to meet, and a point's reflection is a
/// point, which only a light sample can find.
fn met_by_bounces(light: &crate::light::Light, instance: InstanceId) -> bool {
    light.can_be_met() && light.visibility.specular && light.links.lights(instance.0)
}

/// The same of the light a cloudy part's own scattering takes, met through
/// the clear parts round it ([`SeenFrom::cloud`]): what would light it there
/// if nothing stood in the way (`medium_direct_light`).
fn lights_cloud(light: &crate::light::Light, instance: InstanceId) -> bool {
    light.can_be_met() && light.visibility.diffuse && light.links.lights(instance.0)
}

/// Which lamps' light a surface of these lobes takes: where a cloudy part's
/// light comes out through it, what that part takes.
fn takes_from(flags: BsdfFlags, cloud: Option<InstanceId>) -> crate::light::Takes {
    let takes = crate::light::Takes::of(flags);
    match cloud {
        Some(_) => crate::light::Takes { two_sided: takes.two_sided, ..crate::light::Takes::MATTE },
        None => takes,
    }
}

/// Whether a part is clear: all that comes through it goes on as through
/// glass, nearly smooth, and nothing of it is a surface of its own.
fn lets_light_through(material: &crate::material::Material) -> bool {
    material.transmission_weight >= 0.999
        && material.base_metalness <= 0.0
        && material.subsurface_weight <= 0.0
        && material.fuzz_weight <= 0.0
        && material.specular_roughness <= caustics::FOCUSING_ROUGHNESS
}

impl SeenFrom {
    /// Whether this view meets `light`: as the bounce or the mirror it
    /// is ([`met_by_bounces`]), or as the camera sees a lamp through glass
    /// - a panel or a bulb, which is what a stand-in shows; a sun the camera
    /// does not see straight on, and does not through glass. Through a
    /// window one hidden from the camera is hidden still; through glass that
    /// bends light it shows, as it does in the real bottle beside it and in
    /// Cycles: without it the glass had only what its faces reflect, a
    /// twentieth of the studio's light, and the softboxes of the studio kit
    /// are all hidden.
    fn meets(&self, light: &crate::light::Light) -> bool {
        if self.camera {
            return light.can_be_met() && (light.visibility.camera || self.bent) && !matches!(light.kind, crate::light::LightKind::Distant(_));
        }
        match self.instance {
            Some(instance) if self.cloud => lights_cloud(light, instance),
            Some(instance) => met_by_bounces(light, instance),
            None => light.can_be_met() && light.visibility.specular,
        }
    }

    /// The weight of `light`, met along the way: whole off a mirror-smooth
    /// lobe or for the camera, which no light sample stands in for; else
    /// shared with the light sample at the surface the bounce left, as the
    /// sample chose lamps, by power (`left_to_bounces`).
    fn weight_of_lamp(&self, intersector: &dyn Intersector, index: usize, light: &crate::light::Light) -> f32 {
        if self.density.is_infinite() {
            return 1.0;
        }
        // What the light sample had for it along the way the bounce left.
        // Not past glass it saw, the way it left is the way it met the
        // lamp, which nothing on it stopped.
        let scene = intersector.scene();
        let chosen = scene.lights.selection_pdf_at(self.position, self.normal, self.takes, self.instance.map_or(u32::MAX, |i| i.0), tequila_core::ids::LightId(index as u32));
        let straight = light.density_along(self.position, self.direction) * chosen;
        if self.met {
            let along = light.met_along(self.position, self.direction).map_or(f32::INFINITY, |(_, t)| t);
            self.weight(intersector, straight, along)
        } else {
            mis_power(self.density, straight)
        }
    }
}

/// What the camera sees along a path: whether it still does, and through
/// glass or not.
struct Sight {
    /// The way the path set out. Of a reflection split off the first glass,
    /// the camera's own way there ([`IntegratorConfig::view`]).
    view: Vec3,
    /// Whether the path has only gone through glass, clear or frosted, or
    /// off mirrors, so that what it meets is what the camera sees there. Not
    /// off a rough surface: what that shows is what lights it, and the light
    /// samples taken there say the same.
    clear: bool,
    /// Whether it has gone through any glass.
    through: bool,
}

impl Sight {
    /// Whether what the path meets past the scene is seen through glass.
    fn past_glass(&self) -> bool {
        self.clear && self.through
    }

    fn onwards(&self, config: &IntegratorConfig, film: Vec2) -> Onwards {
        Onwards { view: self.view, film, picture: config.picture }
    }
}

/// What it takes to know what a path the camera set out on sees past glass,
/// wherever that is found out.
#[derive(Clone, Copy)]
struct Onwards {
    view: Vec3,
    film: Vec2,
    picture: Option<crate::camera::PictureView>,
}

impl Onwards {
    /// What is seen from `origin` in `direction`.
    fn sees(&self, scene: &crate::scene::SceneSnapshot, origin: Vec3, direction: Vec3) -> Spectrum {
        let film = match (&scene.background, self.picture) {
            (crate::environment::Background::Backplate { .. }, Some(picture)) => picture.past_glass(self.film, self.view, origin, direction),
            _ => self.film,
        };
        scene.background.past_glass(&scene.environment, origin, direction, film, self.view)
    }
}

/// What a path sees past the scene along `ray`: where it escapes, and behind
/// a shadow catcher it meets as the camera would see it. One rule for both,
/// so that a floor seen through glass or in a mirror has the same sky behind
/// it below the horizon as the path sees above it.
///
/// One rule, whatever the backdrop is - pins only the camera sees, a solid
/// colour, a backplate. It stands behind the product: the camera sees it
/// beside the product and through glass ([`Background::past_glass`]). What
/// lights the product stands round it and in front, so that is what every
/// reflection shows. A photographer's studio is arranged so, and a bottle
/// shot against black is black where it is clear and lit along its edges.
///
/// It was two rules. Glass showed the lighting whatever stood behind it, so
/// a clear bottle on a dark backdrop was filled with grey. And a colour or a
/// backplate replaced the view along the whole chain of mirrors too, so a
/// solid backdrop took the softboxes out of chrome and a mirror showed the
/// piece of the photograph it covered, as if it were not there.
///
/// A photograph is seen through glass where the glass bends the view to
/// ([`crate::camera::PictureView`]).
///
/// [`Background::past_glass`]: crate::environment::Background::past_glass
fn past_the_scene(
    scene: &crate::scene::SceneSnapshot,
    config: &IntegratorConfig,
    ray: &Ray,
    film: Vec2,
    bounce: u32,
    sight: &Sight,
) -> Spectrum {
    if sight.past_glass() {
        sight.onwards(config, film).sees(scene, ray.origin, ray.direction)
    } else if bounce == 0 && config.reflected.is_none() {
        scene.background.radiance(&scene.environment, ray.origin, ray.direction, film)
    } else {
        scene.environment.radiance_from(ray.origin, ray.direction)
    }
}

/// A surface whose reflections, or what is seen through it, show a
/// shadow-catching floor with the shadow on it, to the sky's light sample
/// there: that sees past the floor ([`sky_past_floors`]) and has to find it
/// as dark as those bounces do.
///
/// A mirror always showed the shadow. A reflection a little blurred showed
/// it by a draw, fading out by a roughness of 0.15, and past that not at
/// all: satin metal stood in its own shadow and reflected a floor with none
/// (`tests/satin_floor.rs`). And what it showed counted in full beside what
/// the light sample had found behind the floor already: glossy black plastic
/// over a bright band below the horizon was 30% too bright.
#[derive(Clone, Copy)]
struct Floored<'a> {
    /// The density of the lobes whose bounces see it so, for a direction.
    density: &'a dyn Fn(Vec3) -> f32,
    /// The vertex's bounce, whose dimensions the light samples draw from.
    bounce: u32,
}

/// How much of the sky's light along `ray`, which passes the floors the
/// bounces pass, a light sample at a surface keeps, `share` of whose bounces
/// along it see the floor there as the camera would: less what its shadow
/// takes of the sky behind it, and what its reflection does (`catch_shadow`).
/// The other bounces see it as if it were not there.
///
/// Left to the bounces alone, that light had up to twenty times the grain in
/// satin metal over a bright floor, and the firefly rejection took a fifth
/// of it for specks.
///
/// Drawn on the dimensions of the next vertex, this one's having chosen the
/// way here, by a sampler of its own: the path's goes on as if this had not
/// been asked.
fn floor_leaves(intersector: &dyn Intersector, config: &IntegratorConfig, ray: &Ray, share: f32, bounce: u32, sampler: &Sampler) -> f32 {
    let Some(hit) = intersector.floor_along(ray) else {
        return 1.0;
    };
    let Some(catcher) = intersector.scene().instances.get(hit.instance.0 as usize).and_then(|i| i.shadow_catcher) else {
        return 1.0;
    };
    let mut sampler = sampler.clone();
    sampler.begin_bounce(bounce + 1);
    if share < 1.0 && sampler.russian_roulette() >= share {
        return 1.0;
    }
    let normal = hit.facing_forward(ray.direction).0;
    let mut left = 1.0 - floor_coverage(intersector, config, &hit, &catcher, normal, bounce + 1, &mut sampler);
    if catcher.reflections > 0.0 && left > 0.0 {
        let mirrored = floor_mirror(intersector, &hit, &catcher, ray.direction, normal, true, &mut sampler)
            .and_then(|mirror| floor_mirror_share(&catcher, &mirror, mirror.first, ray.direction, normal));
        left *= 1.0 - mirrored.unwrap_or(0.0);
    }
    left
}

/// How much of the light onto a floor at `hit` the scene takes away, by a
/// cast shadow or by occlusion, as the catcher has it.
fn floor_coverage(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    hit: &Hit,
    catcher: &ShadowCatcher,
    normal: Vec3,
    bounce: u32,
    sampler: &mut Sampler,
) -> f32 {
    let coverage = if !catcher.shadows {
        0.0
    } else if catcher.occlusion_only {
        occlusion_at(intersector, hit, normal, catcher.occlusion_radius, sampler)
    } else {
        let coverage = shadow_at(intersector, config, hit, normal, bounce, sampler);
        sampler.begin_bounce(bounce);
        coverage
    };
    coverage.clamp(0.0, 1.0)
}

/// What a shadow catcher contributes at one hit.
struct CaughtShadow {
    radiance: Spectrum,
    /// How much of the backdrop the floor hides: its shadow, and the share
    /// its reflection takes. The pixel's alpha, so that the floor over the
    /// backdrop it was rendered against is the floor in the beauty.
    coverage: f32,
    /// The denoiser's guides here, albedo and normal: where the floor
    /// reflects, the reflected surface's, as Cycles guides through a mirror.
    /// The floor's own radiance as its albedo carried the reflection's noise
    /// into the guide, so the denoiser kept it as detail - a speckled
    /// reflection.
    guide: (Spectrum, Vec3),
}

/// The ground plane, as a compositing operation rather than a surface.
///
/// The estimator is a ratio, not a lighting calculation: a catcher's job is to
/// report *how much light the product took away*, so what it computes is
/// `1 - shadowed / unshadowed`. Shading it as a diffuse floor and subtracting
/// would tie the result to the floor's albedo — which does not exist — and a
/// shadow would change colour whenever the environment did.
fn catch_shadow(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    hit: &Hit,
    catcher: &ShadowCatcher,
    view: Vec3,
    behind: Spectrum,
    // How much of `behind` is the path's to count, and not a light sample's.
    own: f32,
    bounce: u32,
    film: Vec2,
    sampler: &mut Sampler,
) -> CaughtShadow {
    let normal = if hit.geometric_normal.dot(-view) > 0.0 {
        hit.geometric_normal
    } else {
        -hit.geometric_normal
    };

    // A floor there only for its reflection darkens by nothing. Nor is the
    // shadow worked out where only the reflection is wanted - laid over
    // Cycles' picture, whose shadow is its own: traced at every floor pixel
    // and sample, it was thrown away below. The sampler is left where the
    // shadow would have left it, so the reflection is the same.
    let mut coverage = if catcher.shadows && config.floor_reflection_only {
        sampler.begin_bounce(bounce);
        0.0
    } else {
        floor_coverage(intersector, config, hit, catcher, normal, bounce, sampler)
    };

    // The shadow is a *darkening of what is behind the floor*, so it mixes
    // towards the shadow colour rather than replacing the picture with it.
    let mut radiance = (behind * own).lerp(catcher.shadow_color, coverage);
    if config.floor_reflection_only {
        // The shadow is Cycles' own, in the image this goes over.
        radiance = Spectrum::ZERO;
        coverage = 0.0;
    }

    // What the product sends onto the floor, added to what is behind it in
    // the share it adds to the light the floor gets in the open: the other
    // half of the ratio a shadow is, which can only take light away.
    if catcher.product_light && catcher.shadows && !config.floor_reflection_only {
        radiance += behind * light_from_the_product(intersector, config, hit, normal, sampler);
    }

    let mut guide = (radiance, hit.shading_normal);
    if catcher.reflections > 0.0 {
        if let Some((seen, share)) = floor_reflection(intersector, config, hit, catcher, view, normal, film, sampler) {
            let reflected_normal = (hit.shading_normal * (1.0 - share) + seen.normal * share).try_normalize().unwrap_or(hit.shading_normal);
            let reflected_albedo = seen.albedo;
            let seen = seen.radiance;
            if config.floor_reflection_only {
                radiance = seen * share;
                coverage = share;
                guide = (reflected_albedo * share, reflected_normal);
            } else {
                // The reflection takes its share from what the floor shows,
                // as a glossy floor's does. Added on top, a floor seen low
                // showed the backdrop and most of the sky again, brighter
                // than the backdrop around it.
                radiance = radiance.lerp(seen, share);
                coverage += share * (1.0 - coverage);
                guide = (guide.0.lerp(reflected_albedo, share), reflected_normal);
            }
        }
    }

    CaughtShadow { radiance, coverage, guide }
}

/// The light the product sends onto the floor at `hit`, facing `normal`,
/// over the light the floor would receive there with nothing on it: bounced
/// off the product, glowing from it, through its frosted glass or
/// translucent plastic. Per channel, so a red part reddens the floor by it.
///
/// One direction from the floor in proportion to its cosine; where it meets
/// the product, the light coming back along it is a path of its own, traced
/// as the floor's reflection's is. A direction that meets the sky or the
/// floor brings nothing here: that light is the shadow's to account for. So
/// is a lamp's, whose stand-in for the camera is passed, and the sky's
/// through a cutout's holes. Taken for a part that glows, a softbox the
/// camera sees lit the floor a second time, with the hard edges of what
/// stood in the way of these rays.
///
/// Smooth glass is left out: what passes it straight on is already the
/// shadow's transmittance (a pane, `Pane::of`), and what it focuses is the
/// caustics', and counted here as well either would light the floor twice.
fn light_from_the_product(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    hit: &Hit,
    normal: Vec3,
    sampler: &mut Sampler,
) -> Spectrum {
    let scene = intersector.scene();
    let open = open_irradiance(scene, hit.position, normal);
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    if !(open > 0.0) {
        return Spectrum::ZERO;
    }
    let local = tequila_core::sampling::sample_cosine_hemisphere(sampler.next_unstructured2());
    let direction = Onb::from_normal(normal).to_world(local);
    let mut ray = Ray::new(hit.offset(normal), direction);
    let mut passed = 0;
    let seen = loop {
        let Some(seen) = intersector.intersect(&ray) else {
            return Spectrum::ZERO;
        };
        if !is_light_proxy(scene, seen.instance) {
            break seen;
        }
        if passed >= MAX_CUTOUT_CROSSINGS {
            return Spectrum::ZERO;
        }
        passed += 1;
        ray = carried_past(&seen, &ray);
    };
    if scene.instances.get(seen.instance.0 as usize).is_some_and(|i| i.shadow_catcher.is_some()) {
        return Spectrum::ZERO;
    }
    if scene.pane(seen.material).is_some_and(|pane| bare_at(scene, pane, &seen, direction, &mut None)) {
        return Spectrum::ZERO;
    }
    let material = scene.material(seen.material);
    let focuses = material.specular_roughness <= caustics::FOCUSING_ROUGHNESS
        && (material.transmission_weight > 0.5 || material.base_metalness > 0.5);
    if config.caustics && focuses {
        return Spectrum::ZERO;
    }
    let mut child = config.clone();
    child.max_bounces = config.max_bounces.min(4);
    child.in_floor_reflection = true;
    child.floor_reflection_only = false;
    child.gathering_for_floor = true;
    child.view = None;
    // Drawn from a copy: the floor's reflection goes on from here as if this
    // path had not been, so a card may trace it later (`gather.wgsl`).
    let back = trace_path_from(intersector, &child, ray, Some(seen), Vec2::ZERO, &mut sampler.clone(), &mut PathAovs::default(), None);
    // Out through a hole of what it met: the open light again.
    if back.escaped {
        return Spectrum::ZERO;
    }
    // Irradiance from a cosine-weighted draw is pi times the radiance.
    back.radiance * (std::f32::consts::PI / open)
}

/// The light, as luminance, the environment and the lamps bring onto a
/// point facing `normal` with nothing in the way: what the product's light
/// on the floor is measured against. The environment's is exact for a
/// floor facing up (`Environment::irradiance_bound`); each lamp's is its
/// light from its middle.
fn open_irradiance(scene: &crate::scene::SceneSnapshot, position: Vec3, normal: Vec3) -> f32 {
    let mut total = scene.environment.irradiance_bound(position, normal);
    for light in scene.lights.lights() {
        if let Some(sample) = light.sample(position, Vec2::splat(0.5)) {
            let density = if sample.is_delta { 1.0 } else { sample.pdf };
            if density > 0.0 {
                total += sample.radiance.luminance() * sample.direction.dot(normal).max(0.0) / density;
            }
        }
    }
    total
}

/// What the floor reflects along one direction, and how much of it shows:
/// `None` where the reflection meets nothing standing on the floor.
///
/// Only what stands on the floor is reflected - the product, other parts,
/// a light - and never the environment, as a matte floor's reflection is in
/// a studio renderer: where the reflection would show the sky, the floor
/// shows what is behind it instead, so the floor itself never shows, only
/// the product mirrored in it. Reflecting the environment as well, a strong
/// reflection under an HDRI made the floor a mirror of the sky, a visible
/// surface rather than an invisible one.
///
/// The strength is the share at every angle, so 1 is a mirror; with
/// `reflection_fresnel` it is weakened by Schlick's share for a dielectric
/// floor, which is how a real glossy floor's grows toward grazing angles -
/// and which at an ordinary camera height left a tenth of the strength.
/// Blur samples a GGX microfacet normal of the floor's roughness.
fn floor_reflection(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    hit: &Hit,
    catcher: &ShadowCatcher,
    view: Vec3,
    normal: Vec3,
    film: Vec2,
    sampler: &mut Sampler,
) -> Option<(PathResult, f32)> {
    let mirror = floor_mirror(intersector, hit, catcher, view, normal, false, sampler)?;
    // One bounce, not a recursion: a floor reflecting a floor reflecting a
    // floor is a hall of mirrors nobody asked for, and the second bounce is
    // below the noise floor of a render anyone would ship.
    let mut mirror_config = config.clone();
    mirror_config.max_bounces = config.max_bounces.min(3);
    mirror_config.in_floor_reflection = true;
    mirror_config.floor_reflection_only = false;
    mirror_config.view = None;
    // From the floor's own point on the film, whose piece of a backplate is
    // the one the glass in the reflection stands before.
    let ray = Ray::new(hit.offset(normal), mirror.direction);
    let seen = trace_path_from(intersector, &mirror_config, ray, mirror.met, film, sampler, &mut PathAovs::default(), None);
    if seen.escaped {
        return None;
    }
    let share = floor_mirror_share(catcher, &mirror, seen.depth, view, normal)?;
    Some((seen, share))
}

/// Which way a floor's reflection looks at one point, off a facet of it.
struct FloorMirror {
    direction: Vec3,
    /// How much the product closes in on the floor there, where the
    /// reflection fades by that.
    near: f32,
    /// How far off the first thing it meets is, where that was asked; and
    /// that hit, for the reflection's path to set out from.
    first: f32,
    met: Option<Hit>,
}

/// The way a floor's reflection looks from `hit`, or `None` where it meets
/// nothing, as far as that is known before its path is traced; for certain
/// where the way to what it meets is `asked` for.
fn floor_mirror(
    intersector: &dyn Intersector,
    hit: &Hit,
    catcher: &ShadowCatcher,
    view: Vec3,
    normal: Vec3,
    asked: bool,
    sampler: &mut Sampler,
) -> Option<FloorMirror> {
    let roughness = catcher.reflection_roughness.clamp(0.0, 1.0);
    let facet = if roughness > 1e-3 {
        let frame = Onb::from_normal(normal);
        let wo = frame.to_local(-view);
        let ggx = tequila_materials::microfacet::Ggx::from_roughness(roughness, 0.0);
        frame.to_world(ggx.sample_visible_normal(wo, sampler.bsdf_direction()))
    } else {
        normal
    };
    let reflected = (view - facet * (2.0 * view.dot(facet))).try_normalize()?;
    if reflected.dot(normal) <= 0.0 {
        return None;
    }
    let origin = hit.offset(normal);
    // A short reflection is gone above its fade, and most of what a floor
    // mirrors is above it: one intersection says so before a whole path is
    // traced and shaded to be thrown away. The first thing the ray meets is
    // never further than what the path would shade, so this skips only what
    // would have faded anyway.
    // By distance, the floor shows its mirror by how much the product closes
    // in on it within the fade, sampled as ambient occlusion is: most of the
    // floor has nothing near and is done with in one short ray.
    let mut near = 1.0;
    let met = match catcher.reflection_fade {
        Some(fade) if catcher.reflection_fade_by_distance => {
            near = nearness_at(intersector, hit, normal, fade, sampler);
            if near <= 0.0 {
                return None;
            }
            if asked { Some(intersector.intersect(&Ray::new(origin, reflected))?) } else { None }
        }
        Some(fade) => match intersector.intersect(&Ray::new(origin, reflected)) {
            None => return None,
            Some(first) if first.t * reflected.dot(normal) >= fade => return None,
            first => first,
        },
        // A reflection that never fades: the mirror ray still meets nothing
        // over most of the floor, which one intersection says as surely as
        // the path traced to find it - a path that meets nothing has
        // escaped, whatever it is - for less than the path's setup.
        None => Some(intersector.intersect(&Ray::new(origin, reflected))?),
    };
    Some(FloorMirror { direction: reflected, near, first: met.map_or(0.0, |met| met.t), met })
}

/// How much of what the floor shows is its reflection, which met something
/// `depth` along the way it looks: `None` where that has faded out.
fn floor_mirror_share(catcher: &ShadowCatcher, mirror: &FloorMirror, depth: f32, view: Vec3, normal: Vec3) -> Option<f32> {
    let mut share = catcher.reflections.clamp(0.0, 1.0) * mirror.near;
    // A short reflection: fading with how high above the floor what it shows
    // is, as a photographer's faded reflection does, so it meets the product
    // at the floor and is gone further up.
    if let Some(fade) = catcher.reflection_fade.filter(|_| !catcher.reflection_fade_by_distance) {
        let height = depth * mirror.direction.dot(normal);
        let t = (height / fade.max(1e-6)).clamp(0.0, 1.0);
        share *= 1.0 - t * t * (3.0 - 2.0 * t);
        if share <= 0.0 {
            return None;
        }
    }
    if catcher.reflection_fresnel {
        let cos = (-view).dot(normal).abs().clamp(0.0, 1.0);
        share *= 0.04 + 0.96 * (1.0 - cos).powi(5);
    }
    Some(share)
}

/// How many directions [`shadow_at`] draws before it keeps the one it has.
///
/// The draws are rejection sampling, so how many it takes is the sum of the
/// bounds over the light itself. On a floor facing up the sky and a point
/// lamp are drawn for exactly and the first draw is always kept; a softbox,
/// or a surface facing any other way, turns some away. Past this many the
/// last draw is kept whatever it carries, which tilts that rare sample
/// towards the proposal rather than leaving the floor unshadowed.
const MAX_SHADOW_DRAWS: u32 = 32;

/// Fraction of the light at this point that the scene blocks.
///
/// That is a ratio, blocked light over all of it, and an average of
/// per-sample ratios is not one. The catcher used to divide one sky sample
/// and one lamp sample at a time and average the quotients. Every sky sample
/// below the horizon carried nothing, so with a lamp blocked it reported the
/// floor fully shadowed, and under an HDRI alone it reported it unshadowed: a
/// lamp's shadow came out darker than Cycles' and a sun's lighter.
///
/// So this draws one direction in proportion to the light it would bring with
/// nothing in the way — from the sky and every lamp together, kept or not
/// against each one's bound — and says how much of that one direction is
/// blocked. The average of that is exactly the blocked share, and each sample
/// is a fraction from 0 to 1, as a coverage has to be. The shadow ray goes
/// where the light is, so a small bright sun's shadow is as sharp here as it
/// is on the product.
///
/// `bounce` is the vertex's, whose dimensions the first draw uses. Later
/// draws use the dimensions of the bounces after it, so leave the sampler on
/// some other bounce.
fn shadow_at(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    hit: &Hit,
    normal: Vec3,
    bounce: u32,
    sampler: &mut Sampler,
) -> f32 {
    if !config.shadows {
        return 0.0;
    }
    let scene = intersector.scene();
    let lights = scene.lights.lights();
    let sky = scene.environment.irradiance_bound(hit.position, normal);

    // Each lamp's bound, on the stack for the usual handful of lamps. Every
    // lamp, which a ratio has to include or a scene lit by lamps alone would
    // catch no shadow at all.
    let mut stack = [0.0f32; 16];
    let mut heap = Vec::new();
    let bounds: &mut [f32] = if lights.len() <= stack.len() {
        &mut stack[..lights.len()]
    } else {
        heap.resize(lights.len(), 0.0);
        &mut heap
    };
    let mut total = sky;
    for (bound, light) in bounds.iter_mut().zip(lights) {
        // A light kept off the floor neither lights it nor shadows it.
        *bound = if light.links.lights(hit.instance.0) { light.irradiance_bound(hit.position, normal) } else { 0.0 };
        total += *bound;
    }
    // Negated, so that a NaN bound is refused too.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    if !(total > 0.0) {
        return 0.0;
    }

    for draw in 0..MAX_SHADOW_DRAWS {
        // Each draw on dimensions stratified together: the vertex's own for
        // the first, which is the one that usually counts, and for the rest
        // those of the bounces the path would have made past here — it ends
        // at the catcher, so they are free. Past the sequence's last
        // dimension the sampler falls back to its open stream by itself.
        sampler.begin_bounce(bounce + draw);
        let (pick, u, chance) = (sampler.light_select(), sampler.light_sample(), sampler.bsdf_lobe());
        let last = draw + 1 == MAX_SHADOW_DRAWS;

        let mut along = pick * total;
        if along < sky || bounds.is_empty() {
            let Some(sample) = scene.environment.sample_irradiance(hit.position, normal, u) else {
                continue;
            };
            if chance < sample.keep || (last && sample.keep > 0.0) {
                return blocked_towards(intersector, config.shadow_glass(), hit, normal, sample.direction, sample.distance, &LightLinks::All);
            }
            continue;
        }
        along -= sky;
        // The lamp `along` falls in; rounding past the end lands on the last.
        let mut chosen = bounds.len() - 1;
        for (i, bound) in bounds.iter().enumerate() {
            if along < *bound {
                chosen = i;
                break;
            }
            along -= bound;
        }
        let (light, bound) = (&lights[chosen], bounds[chosen]);
        if bound <= 0.0 {
            continue;
        }
        let Some(sample) = light.sample(hit.position, u) else {
            continue;
        };
        let density = if sample.is_delta { 1.0 } else { sample.pdf };
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        if !(density > 0.0) {
            continue;
        }
        let keep = sample.radiance.luminance() * sample.direction.dot(normal).max(0.0) / density / bound;
        if chance < keep || (last && keep > 0.0) {
            return if light.visibility.shadow {
                blocked_towards(intersector, config.shadow_glass(), hit, normal, sample.direction, sample.distance, &light.shadow_links)
            } else {
                0.0
            };
        }
    }
    0.0
}

/// Ambient occlusion at a point: the contact darkening of §1.5's Occlusion
/// The frame an anisotropic lobe is drawn in, whose tangent is the direction
/// the surface is rougher in (§3.2's Anisotropic type).
///
/// The direction belongs to the part, as a brushed finish does: the one the
/// material's graph draws (`drawn`, in world space - a brushing pattern's own
/// direction), else the mesh's own tangents where it has them, interpolated
/// so a curve does not show its facets, else the way its UVs run across the
/// triangle. Rotation turns it about the normal, 0 to 1 over a half turn —
/// after which an anisotropic lobe is the same again. Without any of those
/// there is no direction on the surface to follow, and the frame the normal
/// alone gives is the only one there is.
fn anisotropic_frame(scene: &crate::scene::SceneSnapshot, hit: &Hit, normal: Vec3, drawn: Option<Vec3>, rotation: f32) -> Onb {
    let along = drawn
        .filter(|t| t.length_squared() > 1e-12)
        .or_else(|| scene.tangent_frame(hit).map(|(tangent, _)| tangent))
        .or_else(|| scene.uv_derivatives(hit).map(|(dpdu, _)| dpdu));
    let frame = match along {
        Some(tangent) => Onb::from_normal_tangent(normal, tangent),
        None => Onb::from_normal(normal),
    };
    if rotation == 0.0 {
        return frame;
    }
    let (sin, cos) = (rotation * std::f32::consts::PI).sin_cos();
    Onb::from_normal_tangent(normal, frame.t * cos + frame.b * sin)
}

/// Ground Shadows.
fn occlusion_at(
    intersector: &dyn Intersector,
    hit: &Hit,
    normal: Vec3,
    radius: f32,
    sampler: &mut Sampler,
) -> f32 {
    let onb = Onb::from_normal(normal);
    let local = tequila_core::sampling::sample_cosine_hemisphere(sampler.light_sample());
    let direction = onb.to_world(local);
    // Bounded: occlusion is about what is *near*, and letting it reach the
    // whole scene turns a contact shadow into a second, wrong drop shadow.
    // Glass stays solid here: occlusion is the darkening of what is close,
    // whatever it is made of.
    blocked_towards(intersector, ShadowGlass::Solid, hit, normal, direction, radius.max(1e-3), &LightLinks::All)
}

/// How much the parts standing on a reflecting floor close in on it within
/// `radius` at `hit`, as ambient occlusion measures it: what fades the
/// floor's reflection by distance. A part that casts no shadow stands there
/// as much as one that does, and the floor mirrors it; measured as a shadow,
/// [`occlusion_at`], it was not near at all, and the floor left it out of
/// its reflection. In a scene where every part casts shadows the two are
/// the same.
fn nearness_at(intersector: &dyn Intersector, hit: &Hit, normal: Vec3, radius: f32, sampler: &mut Sampler) -> f32 {
    let scene = intersector.scene();
    if !scene.has_shadowless_parts() {
        return occlusion_at(intersector, hit, normal, radius, sampler);
    }
    let onb = Onb::from_normal(normal);
    let direction = onb.to_world(tequila_core::sampling::sample_cosine_hemisphere(sampler.light_sample()));
    let mut ray = Ray::new(hit.offset(normal), direction);
    ray.t_max = radius.max(1e-3);
    let mut through = 1.0f32;
    for _ in 0..MAX_CUTOUT_CROSSINGS {
        let Some(next) = intersector.intersect(&ray) else {
            break;
        };
        // A light's stand-in and the floor itself are no part on it.
        let passed = scene.instances.get(next.instance.0 as usize).is_some_and(|i| i.light_proxy || i.shadow_catcher.is_some());
        if !passed {
            // A cutout by its opacity; one a graph drives as if solid.
            through *= 1.0 - scene.opacity_of(next.material).unwrap_or(1.0).clamp(0.0, 1.0);
            if through < 1e-3 {
                return 1.0;
            }
        }
        let left = ray.t_max - next.t;
        if left <= 0.0 {
            break;
        }
        ray = Ray::new(next.offset(-next.facing_forward(direction).0), direction);
        ray.t_max = left;
    }
    1.0 - through
}

/// How much of a shadow ray survives the surfaces between its ends.
///
/// 1 is a clear line, 0 is blocked. Without cutouts those are the only two
/// answers and this is [`Intersector::occluded`] with a different return type;
/// the whole point of the early exit is that a scene with nothing transparent
/// in it takes exactly the path it always did, on the query the tracer makes
/// more than any other.
///
/// # Why a product rather than a coin flip
///
/// A cutout is binary per photon, so the obvious implementation is to pass or
/// block at random with probability equal to the opacity. That is unbiased and
/// noisier than it needs to be. The *expected* fraction getting through a
/// sequence of independent holes is the product of their opacities, and here
/// that expectation can be computed outright rather than sampled — every
/// surface on the segment is visited anyway. Same answer, no variance.
///
/// The camera path cannot do this, because a ray has to end up somewhere
/// specific to keep going; only a shadow ray, whose two ends are already
/// known, can take the average instead of a sample.
///
/// `from` is already stepped off the surface it leaves, on the side
/// `from_normal` points to (`Hit::offset`), and is not stepped again
/// ([`crate::intersect::shadow_ray`]).
///
/// `blockers` are the parts that cast this light's shadow (shadow linking);
/// the rest let it by. Every part, for a light without shadow links, takes
/// the one `occluded` as before.
///
/// A pass through clear glass as a spectral path takes it: its weight's
/// tint and the number that scales it, apart, the tint the crossing tint
/// ([`crate::spectral::crossing_tint`]) of the glass's colour. `None` for
/// anything else, which the path reads by its weight as it is.
///
/// The lobe tints a crossing by the square root of the colour, and its
/// weight is that root times its Fresnel share and the odds of choosing it.
/// Read as one, that weight is often over one, a colour no surface reflects,
/// and its spectrum is an unbounded colour's, of another shape than the
/// root's; and the root's own spectrum, crossed twice, is not the colour's.
/// Between them a garnet's middle in a white world read 0.47 red, against
/// the 0.41 a tinted ball passes and the RGB render gives. Its tint read as
/// the crossing tint and its number as a number, two crossings are the
/// colour on either path. A weight that is not the root scaled - glass under
/// a coloured coat - is read as it was.
fn glass_pass(material: &crate::material::Material, sample: &tequila_materials::bsdf::BsdfSample, weight: Spectrum) -> Option<(Spectrum, f32)> {
    if !sample.is_transmission || sample.flags.intersects(BsdfFlags::DIFFUSE | BsdfFlags::SUBSURFACE) {
        return None;
    }
    let has_depth = !material.geometry_thin_walled && material.transmission_depth > 0.0;
    let colour = if has_depth { material.transmission_tint } else { material.transmission_color * material.transmission_tint };
    if colour.r == colour.g && colour.g == colour.b {
        return None;
    }
    let root = colour.to_array().map(|c| c.max(0.0).sqrt());
    let weight = weight.to_array();
    // The number the root is scaled by, the same in every channel the root
    // has, or this is not a pass of this glass alone.
    let channels: Vec<f32> = (0..3).filter(|&c| root[c] > 1e-4).map(|c| weight[c] / root[c]).collect();
    let scale = *channels.first()?;
    if !(scale.is_finite() && scale > 0.0) || channels.iter().any(|&k| (k - scale).abs() > 1e-3 * scale) {
        return None;
    }
    if (0..3).any(|c| root[c] <= 1e-4 && weight[c] > 1e-6) {
        return None;
    }
    Some((crossing_tint(colour), scale))
}

/// [`crate::spectral::crossing_tint`], remembered for the colours this
/// thread has met: a constant glass is one colour, and the tint takes a few
/// integrations of a spectrum to find. A textured colour can be many, so
/// past a few hundred a new one is worked out each time and not kept.
fn crossing_tint(colour: Spectrum) -> Spectrum {
    use std::cell::RefCell;
    use std::collections::HashMap;
    const KEPT: usize = 512;
    thread_local! {
        static TINTS: RefCell<HashMap<[u32; 3], Spectrum>> = RefCell::new(HashMap::new());
    }
    let key = colour.to_array().map(f32::to_bits);
    TINTS.with(|tints| {
        if let Some(tint) = tints.borrow().get(&key) {
            return *tint;
        }
        let tint = crate::spectral::crossing_tint(colour);
        let mut tints = tints.borrow_mut();
        if tints.len() < KEPT {
            tints.insert(key, tint);
        }
        tint
    })
}

/// Clear glass `glass` takes in ([`IntegratorConfig::shadow_glass`]) lets
/// the light by as well, tinted by its colour and less what it reflects
/// ([`crate::scene::Pane`]), which is why the answer is a colour.
fn shadow_transmittance(
    intersector: &dyn Intersector,
    glass: ShadowGlass,
    from: Vec3,
    from_normal: Vec3,
    to: Vec3,
    to_normal: Vec3,
    blockers: &LightLinks,
) -> Spectrum {
    shadow_transmittance_through(intersector, glass, from, from_normal, to, to_normal, blockers, false).0
}

/// [`shadow_transmittance`], and whether the light came through glass that
/// bends light ([`crate::scene::Pane::bends`]) on the way: straight on, as
/// a shadow ray takes it, where the light really took a bent path.
///
/// `past_floors`: the shadow-catching floors the bounces pass are passed too
/// (the sky's light sample where [`sky_past_floors`] holds).
#[allow(clippy::too_many_arguments)]
fn shadow_transmittance_through(
    intersector: &dyn Intersector,
    glass: ShadowGlass,
    from: Vec3,
    from_normal: Vec3,
    to: Vec3,
    to_normal: Vec3,
    blockers: &LightLinks,
    past_floors: bool,
) -> (Spectrum, bool) {
    let scene = intersector.scene();
    let glass = if scene.has_panes() { glass } else { ShadowGlass::Solid };
    if !scene.has_cutouts() && glass == ShadowGlass::Solid && blockers.is_all() {
        let blocked = if past_floors {
            intersector.occluded_past_floors(from, from_normal, to, to_normal)
        } else {
            intersector.occluded(from, from_normal, to, to_normal)
        };
        return if blocked { (Spectrum::ZERO, false) } else { (Spectrum::ONE, false) };
    }
    cutout_transmittance(intersector, glass, from, from_normal, to, to_normal, blockers, past_floors)
}

/// Shading scratch a walk along a shadow ray makes once, where a surface on
/// it needs its program run.
type WalkScratch = Option<(shade::Registers, crate::material::Material)>;

/// Whether the clear glass `pane` a shadow ray going `direction` meets at
/// `hit` is clear there ([`crate::scene::Pane::bare`]): its labels read as
/// the ray's program reads a cutout, and nothing read where it has none.
#[inline]
pub(crate) fn bare_at(scene: &crate::scene::SceneSnapshot, pane: &crate::scene::Pane, hit: &Hit, direction: Vec3, scratch: &mut WalkScratch) -> bool {
    !pane.labelled || pane.bare(shaded_past(scene, hit, direction, scratch).transmission_weight)
}

/// The material a shadow ray going `direction` meets at `hit`, its program
/// run there as that ray sees it.
#[inline(never)]
fn shaded_past<'a>(scene: &'a crate::scene::SceneSnapshot, hit: &Hit, direction: Vec3, scratch: &'a mut WalkScratch) -> &'a crate::material::Material {
    let (registers, material) = scratch.get_or_insert_with(|| (shade::Registers::new(), crate::material::Material::default()));
    let (_, shading_normal) = hit.facing_forward(direction);
    let mut point = scene.shading_point_along(hit, shading_normal, crate::settings::DEFAULT_PIXEL_SPREAD, direction);
    point.world.ray = tequila_texture::projection::RayKind::Shadow;
    let program = scene.program(hit.material).expect("what varies over a surface comes from a program");
    shade::shade(program, &scene.textures, &point, registers, material)
}

/// [`shadow_transmittance`] in a scene with cutouts or glass: every surface
/// on the segment visited, and the light through their holes and panes
/// multiplied up.
///
/// Out of line so the walk's size never decides whether the common case —
/// one `occluded` — is inlined into the callers that make it per pixel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cutout_transmittance(
    intersector: &dyn Intersector,
    glass: ShadowGlass,
    from: Vec3,
    from_normal: Vec3,
    to: Vec3,
    to_normal: Vec3,
    blockers: &LightLinks,
    past_floors: bool,
) -> (Spectrum, bool) {
    let scene = intersector.scene();
    let ray = crate::intersect::shadow_ray(from, from_normal, to, to_normal);
    let mut origin = ray.origin;
    let mut remaining = ray.t_max;
    let mut through = Spectrum::ONE;
    // Whether a pane passed bends light.
    let mut bent = false;
    // How far along the ray this segment starts, and the glass with a
    // volume it is inside and where it went in: the volume absorbs between
    // the way in and the way out. Told apart by count, in then out, rather
    // than by the winding, which an inside-out CAD part has backwards.
    let mut along = 0.0f32;
    let mut inside: Option<(InstanceId, f32)> = None;
    // Shading scratch, made only if some surface on this ray actually needs
    // it. A material whose opacity is a number rather than a map — which is
    // every cutout until someone wires one in the editor — is answered from
    // the parameter block, so the usual walk allocates nothing.
    let mut scratch: WalkScratch = None;

    for _ in 0..MAX_CUTOUT_CROSSINGS {
        let mut segment = Ray::new(origin, ray.direction);
        segment.t_max = remaining;
        let Some(hit) = intersector.intersect(&segment) else {
            return (through, bent);
        };

        // A part that casts no shadow is open to a shadow ray whatever its
        // opacity, as it is to `occluded` on the way in - and so is one
        // this light's shadow links leave out, and a floor the bounces pass
        // where this ray passes them too.
        let open = !scene.casts_shadows(hit.instance) || !blockers.lights(hit.instance.0) || (past_floors && scene.floor_passes(hit.instance));
        let at = along + hit.t;
        if let Some(pane) = scene.pane(hit.material).filter(|pane| pane.passes(glass) && !open && bare_at(scene, pane, &hit, segment.direction, &mut scratch)) {
            through *= pane.crossing(ray.direction.dot(hit.geometric_normal));
            bent |= pane.bends();
            if pane.has_volume() {
                let solid = scene.solid(hit.instance);
                match inside {
                    None => inside = Some((solid, at)),
                    Some((instance, since)) if instance == solid => {
                        through *= pane.inside(at - since);
                        inside = None;
                    }
                    Some(_) => {}
                }
            }
            if through.max_component() < 1e-3 {
                return (Spectrum::ZERO, false);
            }
            let travelled = hit.t.max(1e-6);
            remaining -= travelled;
            if remaining <= 0.0 {
                return (through, bent);
            }
            // Just past the surface, not a tenth of a millimetre on: that
            // stepped over whatever lay closer, and a print on the outside
            // of a lens cast no shadow on the mask under it.
            origin = hit.offset(-hit.facing_forward(ray.direction).0);
            along = at;
            continue;
        }
        let opacity = match scene.opacity_of(hit.material) {
            _ if open => 0.0,
            Some(constant) => constant,
            None => shaded_past(scene, &hit, segment.direction, &mut scratch).geometry_opacity,
        };

        // Transmittance is what is *not* solid. `geometry_opacity` is the
        // other way up — 1 is a wall, 0 is a hole — and the two agree at 0.5,
        // which is exactly where a test that only checks a half-open surface
        // cannot tell them apart.
        through *= 1.0 - opacity.clamp(0.0, 1.0);
        // Nothing past here can lighten it, and a shadow this deep is a
        // shadow.
        if through.max_component() < 1e-3 {
            return (Spectrum::ZERO, false);
        }

        let travelled = hit.t.max(1e-6);
        remaining -= travelled;
        if remaining <= 0.0 {
            return (through, bent);
        }
        origin = hit.offset(-hit.facing_forward(ray.direction).0);
        along = at;
    }
    // Past the bound. Treated as blocked, which errs towards a shadow rather
    // than towards light leaking through a scene nobody meant to build.
    (Spectrum::ZERO, false)
}

/// How much of a camera ray's pixel sample is covered, where the first
/// surface it meets is a cutout of `first` opacity and the ray carries on
/// from `start`: one less the light that gets through every surface along
/// it, parts hidden from the camera skipped.
///
/// The path itself decides at random whether to stop at a cutout or pass
/// it, and has to: it needs one place to carry on from. Its colour is
/// unbiased that way. But taking the pixel's alpha from the same coin flip
/// made it 0 or 1 per sample, and a lightbulb's glass, held a fifth present
/// by its opacity map, cut out as a grainy speckle where Cycles — which
/// averages, as this does — cuts it out smooth.
///
/// A shadow catcher along the ray ends the walk, and says so: its coverage
/// is its shadow's, which only the path can find, so the coverage here is
/// what the cutouts in front of it hold, and the path adds the shadow's
/// share where it reaches the catcher. The floor behind a lightbulb's glass
/// did this, and before it the glass there was grainy again.
#[inline(never)]
fn camera_coverage(intersector: &dyn Intersector, start: Vec3, direction: Vec3, first: f32) -> (f32, bool) {
    let scene = intersector.scene();
    let mut through = 1.0 - first.clamp(0.0, 1.0);
    let mut origin = start;
    let mut scratch: WalkScratch = None;
    for _ in 0..MAX_CUTOUT_CROSSINGS {
        if through < 1e-4 {
            return (1.0, false);
        }
        let Some(hit) = intersector.intersect(&Ray::new(origin, direction)) else {
            return (1.0 - through, false);
        };
        let instance = scene.instances.get(hit.instance.0 as usize);
        if instance.is_some_and(|i| i.shadow_catcher.is_some()) {
            return (1.0 - through, true);
        }
        let (geometric, _) = hit.facing_forward(direction);
        let next = hit.offset(-geometric);
        if instance.is_some_and(|i| !i.visible_to_camera) {
            origin = next;
            continue;
        }
        let opacity = match scene.opacity_of(hit.material) {
            Some(constant) => constant,
            None => shaded_past(scene, &hit, direction, &mut scratch).geometry_opacity,
        };
        through *= 1.0 - opacity.clamp(0.0, 1.0);
        origin = next;
    }
    // Past the bound: covered, as a shadow past it is blocked.
    (1.0, false)
}

/// Whether this instance is a light's visible stand-in.
#[inline]
fn is_light_proxy(scene: &crate::scene::SceneSnapshot, instance: InstanceId) -> bool {
    scene
        .instances
        .get(instance.0 as usize)
        .is_some_and(|i| i.light_proxy)
}

/// How bright the lamp `instance` stands in for shows at `hit`, seen along
/// `ray`, against its radiance ([`crate::light::AreaLight::shown_at`]); a
/// bulb's is its sphere, whole, where the ray meets it and not only the
/// facets that stand round it. One for what is no lamp's stand-in.
fn shown_of_lamp(scene: &crate::scene::SceneSnapshot, instance: &crate::scene::Instance, hit: &Hit, ray: &Ray) -> f32 {
    match instance.light.and_then(|light| scene.lights.lights().get(light as usize)).map(|light| &light.kind) {
        Some(crate::light::LightKind::Area(area)) => area.shown_at(hit.position, ray.direction),
        Some(crate::light::LightKind::Point(bulb)) => f32::from(u8::from(bulb.met_along(ray.origin, ray.direction).is_some())),
        _ => 1.0,
    }
}

/// The same ray carried on past the surface it just met, undeviated.
///
/// Cold: only a scene with a visible light ever takes it, and `trace_path`
/// is the last place to spend code on what most scenes never do.
#[cold]
#[inline(never)]
fn carried_past(hit: &Hit, ray: &Ray) -> Ray {
    let (geometric, _) = hit.facing_forward(ray.direction);
    Ray::new(hit.offset(-geometric), ray.direction)
}

/// How much of the light from `direction` the scene stops before it reaches
/// this point, 0 to 1. Clear glass `glass` takes in stops only what it
/// reflects and absorbs, so a glass on a shadow catcher casts the faint
/// shadow it casts on a floor.
fn blocked_towards(
    intersector: &dyn Intersector,
    glass: ShadowGlass,
    hit: &Hit,
    normal: Vec3,
    direction: Vec3,
    distance: f32,
    blockers: &LightLinks,
) -> f32 {
    let reach = if distance.is_finite() {
        distance * (1.0 - 1e-3)
    } else {
        intersector
            .scene()
            .bounds()
            .bounding_radius()
            .max(1.0)
            * 1e4
    };
    let target = hit.position + direction * reach;
    // A cutout casts a broken shadow onto the catcher too, so the matte asks
    // the same question the lighting does and takes the same answer: the
    // share that gets through. It used to split at half, so a part more than
    // half open left the floor lit and one less than half open, black.
    1.0 - shadow_transmittance(intersector, glass, hit.offset(normal), normal, target, -direction, blockers).luminance().clamp(0.0, 1.0)
}

/// What a shadow ray finds along `direction` past `hit`, which it passes,
/// within `reach` of it: how much light gets by every surface it lets light
/// by - a part that casts none of this light's shadow (`blockers`), clear
/// glass `glass` takes in, a cutout's holes - and the first surface that
/// stops it, if any, or that `target` names, where it stops too. Black
/// where something stops it short of a target. And whether it passed glass
/// that bends light ([`crate::scene::Pane::bends`]).
#[inline(never)]
fn walk_past(
    intersector: &dyn Intersector,
    glass: ShadowGlass,
    hit: &Hit,
    direction: Vec3,
    reach: f32,
    blockers: &LightLinks,
    target: impl Fn(&Hit) -> bool,
) -> (Spectrum, Option<Hit>, bool) {
    let scene = intersector.scene();
    let glass = if scene.has_panes() { glass } else { ShadowGlass::Solid };
    let mut origin = hit.offset(-hit.facing_forward(direction).0);
    let mut remaining = reach;
    let mut through = Spectrum::ONE;
    let mut bent = false;
    // As in `cutout_transmittance`: how far along this segment starts, and
    // the glass with a volume the walk is inside, and where it went in.
    let mut along = 0.0f32;
    let mut inside: Option<(InstanceId, f32)> = None;
    let mut scratch: WalkScratch = None;
    for _ in 0..MAX_CUTOUT_CROSSINGS {
        let mut segment = Ray::new(origin, direction);
        segment.t_max = remaining;
        let Some(next) = intersector.intersect(&segment) else {
            return (through, None, bent);
        };
        if target(&next) {
            return (through, Some(next), bent);
        }
        let open = !scene.casts_shadows(next.instance) || !blockers.lights(next.instance.0);
        let at = along + next.t;
        if let Some(pane) = scene.pane(next.material).filter(|pane| pane.passes(glass) && !open && bare_at(scene, pane, &next, direction, &mut scratch)) {
            through *= pane.crossing(direction.dot(next.geometric_normal));
            bent |= pane.bends();
            if pane.has_volume() {
                match inside {
                    None => inside = Some((next.instance, at)),
                    Some((instance, since)) if instance == next.instance => {
                        through *= pane.inside(at - since);
                        inside = None;
                    }
                    Some(_) => {}
                }
            }
        } else if !open {
            let opacity = match scene.opacity_of(next.material) {
                Some(constant) => constant,
                None => shaded_past(scene, &next, direction, &mut scratch).geometry_opacity,
            };
            if opacity >= 0.999 {
                return (Spectrum::ZERO, Some(next), bent);
            }
            through *= 1.0 - opacity.clamp(0.0, 1.0);
        }
        if through.max_component() < 1e-3 {
            return (Spectrum::ZERO, Some(next), bent);
        }
        remaining -= next.t.max(1e-6);
        if remaining <= 0.0 {
            return (through, None, bent);
        }
        origin = next.offset(-next.facing_forward(direction).0);
        along = at;
    }
    (Spectrum::ZERO, None, bent)
}

/// The lamps `from` meets past `hit`, where the path stops at a part their
/// shadow rays pass - one that casts no shadow, one a lamp's shadows are
/// linked away from, any part for a lamp that casts none - as the light
/// sample at the surface the path left counted them: each lamp's light past
/// the part, through what its shadow rays let by, weighed as a bounce weighs
/// it (`SeenFrom::weight_of_lamp`). `add` takes each one's lobes (as
/// `SeenFrom::glossy`), its light, and its layer.
///
/// Off a glossy reflection this is MIS against that light sample, which a
/// bounce stopped at the part had broken: a glossy floor showed a softbox
/// behind a shadowless part at a tenth of its brightness. Off a mirror, or
/// for the camera through glass, which share nothing with a light sample,
/// it is the same rule: a lamp's light passes what its shadow rays pass, on
/// every path, so a mirror shows what a nearly smooth floor does, and as the
/// photons a lamp sends do (`caustics::trace_photon`).
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn lamps_past(
    intersector: &dyn Intersector,
    hit: &Hit,
    ray: &Ray,
    from: &SeenFrom,
    glass: ShadowGlass,
    mut add: impl FnMut(Spectrum, Spectrum, crate::lpe::LightGroup),
) {
    let scene = intersector.scene();
    let shadowless = !scene.casts_shadows(hit.instance);
    for (index, light) in scene.lights.lights().iter().enumerate() {
        if !from.meets(light) {
            continue;
        }
        if !(shadowless || !light.visibility.shadow || !light.shadow_links.lights(hit.instance.0)) {
            continue;
        }
        let Some((emitted, t)) = light.met_along(ray.origin, ray.direction) else {
            continue;
        };
        // In front of the part, the path met it on its way here.
        if t < hit.t {
            continue;
        }
        let through = if light.visibility.shadow {
            let reach = if t.is_finite() { (t - hit.t) * (1.0 - 1e-3) } else { f32::INFINITY };
            walk_past(intersector, glass, hit, ray.direction, reach, &light.shadow_links, |_| false).0
        } else {
            Spectrum::ONE
        };
        if through.is_black() {
            continue;
        }
        let weight = from.weight_of_lamp(intersector, index, light);
        let lobes = if light.visibility.diffuse { Spectrum::ONE } else { from.glossy };
        add(lobes, emitted * through * weight, light.layer.min(crate::lpe::LAST_LAYER));
    }
}

/// The sky and the glowing parts past `hit`, a part that casts no shadow
/// where the path stops, which the light samples at the surface it left
/// counted, their shadow rays passing the part: what a bounce weighed
/// against those samples would have met there, weighed as it would be, by
/// the density it left by, or past glass that bends light by the density
/// of the lobes that pass such glass (`pdf`, as the path's `pass_pdf`).
/// Before the bounce stopped at the part and
/// the share of the light MIS left it was lost, and a diffuse floor under a
/// part that casts no shadow was nearly as dark as under one that does.
///
/// Returned before the path's throughput: the sky's, and the glowing
/// parts'.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn light_past(
    intersector: &dyn Intersector,
    hit: &Hit,
    ray: &Ray,
    glass: ShadowGlass,
    (pdf, pass_pdf): (f32, f32),
    receiver: Option<crate::emitters::Receiver>,
    sky_facing: Option<Vec3>,
    sky: bool,
    sees_past: Option<Onwards>,
) -> (Spectrum, Spectrum) {
    let scene = intersector.scene();
    let emitters = scene.emitters();
    let glows = |next: &Hit| receiver.is_some() && !emitters.radiance(next.instance).is_black();
    let (through, stop, bent) = walk_past(intersector, glass, hit, ray.direction, f32::INFINITY, &LightLinks::All, glows);
    if through.is_black() {
        return (Spectrum::ZERO, Spectrum::ZERO);
    }
    let pdf = if bent { pdf.min(pass_pdf) } else { pdf };
    match (stop, receiver) {
        (None, _) if sky => {
            let emitted = match sees_past {
                Some(onwards) => onwards.sees(scene, ray.origin, ray.direction),
                None => scene.environment.radiance_from(ray.origin, ray.direction),
            };
            let pdf_light = scene.environment.pdf_facing(ray.origin, ray.direction, sky_facing);
            (emitted * through * mis_power(pdf, pdf_light), Spectrum::ZERO)
        }
        (Some(next), Some(from)) if glows(&next) && !next.is_backface(ray.direction) => {
            let density = emitters.density(&from, next.instance, next.primitive);
            if !(density > 0.0) {
                return (Spectrum::ZERO, Spectrum::ZERO);
            }
            let pdf_light = tequila_core::sampling::area_to_solid_angle_pdf(
                density,
                (next.position - from.position).length_squared(),
                ray.direction.dot(next.geometric_normal),
            );
            (Spectrum::ZERO, emitters.radiance(next.instance) * through * mis_power(pdf, pdf_light))
        }
        _ => (Spectrum::ZERO, Spectrum::ZERO),
    }
}

/// Where a flight through a medium ends.
enum Flight {
    /// A tentative collision at `t` along the ray, in a stretch whose
    /// density is at most `bound` (1 in a uniform medium).
    Collided { t: f32, bound: f32 },
    /// The end of the stretch, having crossed this much optical depth —
    /// density times distance — without colliding.
    Reached { depth: f32 },
}

/// The ceiling on light a path finds (`IntegratorConfig::clamp_indirect`):
/// direct where it is found at the first surface (`found_at` 0: sampled
/// there, or met by the ray leaving it), or past the camera's mirrors and
/// clear glass alone; indirect past that.
///
/// Raised by what Russian roulette has scaled the path up by (`roulette`),
/// so that the light is judged as it would be without the roulette. A path
/// that survives it carries the share of the paths it ended, which is no
/// firefly; judged with that share, every survivor that met a lamp brighter
/// than the ceiling was clamped, however dim the path, and the roulette,
/// which leaves the picture as it is, took light off it. A glass ball's
/// reflection in a glossy floor lost 72% of the softbox seen through the
/// ball: every path to it a survivor carrying the lamp whole, at 36 against
/// a ceiling of 10. Cycles' kept it all.
#[inline]
fn light_ceiling(config: &IntegratorConfig, specular_chain: bool, found_at: u32, roulette: f32) -> Option<f32> {
    let ceiling = if found_at == 0 || specular_chain {
        config.clamp_direct
    } else {
        config.clamp_indirect
    };
    ceiling.map(|c| c * roulette)
}

/// What of `contribution` a ceiling keeps: all of it, or the share that
/// brings its red, green and blue down to the ceiling, as Cycles clamps.
#[inline]
fn clamp_share<C: PathColour>(colour: &C, contribution: C::Value, ceiling: Option<f32>) -> f32 {
    let Some(ceiling) = ceiling.filter(|c| *c > 0.0) else {
        return 1.0;
    };
    let rgb = colour.rgb(contribution);
    let sum = rgb.r.abs() + rgb.g.abs() + rgb.b.abs();
    if sum > ceiling {
        ceiling / sum
    } else {
        1.0
    }
}

/// `contribution` brought down to its `ceiling` ([`clamp_share`]), the
/// luminance taken off counted in `clamped`, for §3.5's audit pass.
#[inline]
fn clamp_light<C: PathColour>(colour: &C, contribution: C::Value, ceiling: Option<f32>, clamped: &mut f32) -> C::Value {
    let kept = clamp_share(colour, contribution, ceiling);
    if kept >= 1.0 {
        return contribution;
    }
    *clamped += colour.rgb(contribution).luminance() * (1.0 - kept);
    contribution * kept
}

#[cfg(test)]
thread_local! {
    /// The sky drawn whole, on this thread, for tests that compare.
    static WHOLE_SKY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether light samples draw only the sky their surface faces
/// (`Environment::sample_facing`).
#[inline]
fn sky_facing_on() -> bool {
    #[cfg(test)]
    if WHOLE_SKY.with(|w| w.get()) {
        return false;
    }
    true
}

/// A walk's medium as the path carries it, `walk_medium`'s, read once per
/// medium rather than at each of a walk's thousands of steps.
fn walk_medium_cached<C: PathColour>(
    colour: &C,
    walk: &tequila_materials::openpbr::SubsurfaceMedium,
    recipe: Option<&MediumRecipe>,
    cache: &mut Option<(Spectrum, Spectrum, C::Value, C::Value)>,
) -> (C::Value, C::Value) {
    match *cache {
        Some((extinction, albedo, sigma, carried)) if extinction == walk.extinction && albedo == walk.albedo => (sigma, carried),
        _ => {
            let read = walk_medium(colour, walk, recipe);
            *cache = Some((walk.extinction, walk.albedo, read.0, read.1));
            read
        }
    }
}

/// A uniform walk's next flight, drawn before its ray is traced: the medium
/// as the path carries it, the chance of each channel, the distance, and how
/// far to trace (further than the flight on a guided walk's first).
struct WalkFlight<V> {
    sigma: V,
    albedo: V,
    chance: V,
    depth: f32,
    reach: f32,
}

#[cfg(test)]
thread_local! {
    /// Walks unguided, on this thread, for tests that compare the two.
    static UNGUIDED_WALKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A subsurface walk guided back towards the surface it came in by, as
/// Cycles' random walk is (Blender's `subsurface_random_walk.h`,
/// Apache-2.0): Dwivedi sampling, after Krivanek and d'Eon 2014, *A
/// Zero-variance-based Sampling Scheme for Monte Carlo Subsurface
/// Scattering*, with Meng, Hanika and Dachsbacher's 2016 improvements.
///
/// In a medium that scatters far more than it absorbs, a walk wanders: the
/// translucent body of `subsurface_product` took seventy flights a walk on
/// average, each a ray. Guided, its walks come out sooner, about 7% less
/// time a sample for the same noise; in a white furnace a dense medium's
/// variance halves (`docs/07` R1). A guided turn favours the way back out,
/// along the entry's normal, and stretches the flight that follows when it
/// heads that way; where the first flight saw the part's far side close by,
/// some turns are guided across to it instead, so a thin part lit from
/// behind is not starved. Half the turns of an isotropic medium are guided
/// and half drawn from the phase function, fewer as it scatters forward,
/// and every flight is weighed by the mixture of all the ways it could
/// have been drawn (one-sample MIS, balance heuristic), so the picture it
/// converges to is the same.
#[derive(Clone, Copy, Debug)]
struct WalkGuide {
    instance: InstanceId,
    /// Where the walk came in, and the surface's normal there, out of the
    /// part.
    entry: Vec3,
    normal: Vec3,
    /// Dwivedi's diffusion length `v`, for the channel that scatters most,
    /// and `ln((v + 1) / (v - 1))`.
    diffusion: f32,
    phase_log: f32,
    /// The share of turns drawn guided.
    share: f32,
    /// How far into the part, along the entry's normal, the surface opposite
    /// lies, where the first flight saw one.
    opposite: Option<f32>,
    /// Whether the walk has turned yet: its first flight goes on the way
    /// the path came in, and looks ahead for the surface opposite.
    flown: bool,
    /// How the turn that set the flight now being flown was drawn.
    turn: Option<GuidedTurn>,
}

/// One turn of a guided walk, as the flight after it needs it.
#[derive(Clone, Copy, Debug)]
struct GuidedTurn {
    guided: bool,
    backward: bool,
    /// [`WalkGuide::share`].
    share: f32,
    /// The chance a guided turn here heads across to the surface opposite.
    backward_fraction: f32,
    /// Dwivedi's density for the direction taken, over the phase
    /// function's: guided out, and guided across.
    forward_factor: f32,
    backward_factor: f32,
    /// What a guided flight's extinction is multiplied by, out and across.
    forward_stretch: f32,
    backward_stretch: f32,
}

impl WalkGuide {
    /// The guide for a walk into `instance` at `entry`, through a surface
    /// whose normal out of the part is `normal`; `None` where guiding would
    /// not help (a medium that hardly scatters, or that scatters strongly
    /// forward) or could not be worked out.
    fn new(instance: InstanceId, entry: Vec3, normal: Vec3, walk: &tequila_materials::openpbr::SubsurfaceMedium) -> Option<WalkGuide> {
        #[cfg(test)]
        if UNGUIDED_WALKS.with(|u| u.get()) {
            return None;
        }
        let alpha = walk.albedo.max_component();
        if !(alpha > 0.0 && alpha < 1.0) {
            return None;
        }
        // Meng et al.'s fit (their equation 67), as Cycles has it.
        // The powers, logarithms, exponentials and sines of a walk are
        // correctly rounded (tequila_core::exact), as the card's are: a turn
        // multiplies an ulp a hundredfold, and Apple's own are an ulp out.
        let diffusion = 1.0 / (1.0 - exact::powf(alpha, 2.44294 - 0.0215813 * alpha + 0.578637 / alpha)).sqrt();
        let phase_log = exact::ln((diffusion + 1.0) / (diffusion - 1.0));
        let share = 1.0 - exact::powf(walk.anisotropy.abs(), 0.125).max(0.5);
        if !(diffusion > 1.0 && diffusion.is_finite() && phase_log > 0.0 && phase_log.is_finite() && share > 0.0) {
            return None;
        }
        Some(WalkGuide { instance, entry, normal, diffusion, phase_log, share, opposite: None, flown: false, turn: None })
    }

    /// How far the first flight looks for the surface opposite: ten mean
    /// free paths in the channel that travels furthest.
    fn look<V: Carried>(sigma: V) -> f32 {
        let thinnest = (0..V::CHANNELS).map(|c| sigma.channel(c)).fold(f32::INFINITY, f32::min);
        10.0 / thinnest.max(1e-9)
    }

    /// What the next flight's extinction is multiplied by, to draw it.
    fn stretch(&self) -> f32 {
        match self.turn {
            Some(turn) if turn.guided && turn.backward => turn.backward_stretch,
            Some(turn) if turn.guided => turn.forward_stretch,
            _ => 1.0,
        }
    }

    /// Turn at `at`, where the walk was heading `forward`: guided, or by
    /// the phase function of anisotropy `g`. The way on.
    fn turn(&mut self, at: Vec3, forward: Vec3, g: f32, sampler: &mut Sampler) -> Vec3 {
        self.flown = true;
        let guided = sampler.next_unstructured() < self.share;
        // Across to the surface opposite the more, the further the walk has
        // gone towards it (Meng et al.).
        let backward_fraction = match self.opposite {
            Some(opposite) => {
                let x = (at - self.entry).dot(-self.normal).clamp(0.0, opposite);
                1.0 / (1.0 + exact::exp((opposite - 2.0 * x) / self.diffusion))
            }
            None => 0.0,
        };
        let backward = self.opposite.is_some() && sampler.next_unstructured() < backward_fraction;
        let u = sampler.next_unstructured2();
        let v = self.diffusion;
        let (next, cos_theta) = if guided {
            // Dwivedi's distribution about the entry's normal, mirrored to
            // head across.
            let mut cos_theta = (v - (v + 1.0) * exact::exp(-u.x * self.phase_log)).clamp(-1.0, 1.0);
            if backward {
                cos_theta = -cos_theta;
            }
            let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
            let phi = std::f32::consts::TAU * u.y;
            let (sin, cos) = exact::sin_cos(phi);
            let next = Onb::from_normal(self.normal).to_world(Vec3 { x: sin_theta * cos, y: sin_theta * sin, z: cos_theta });
            (next, cos_theta)
        } else {
            let next = tequila_core::sampling::sample_henyey_greenstein(forward, g, u);
            (next, next.dot(self.normal))
        };
        let phase = henyey_greenstein(forward.dot(next), g).max(1e-12);
        let dwivedi = |mu: f32| 1.0 / ((v - mu) * self.phase_log) / std::f32::consts::TAU;
        self.turn = Some(GuidedTurn {
            guided,
            backward,
            share: self.share,
            backward_fraction,
            forward_factor: dwivedi(cos_theta) / phase,
            backward_factor: dwivedi(-cos_theta) / phase,
            forward_stretch: 1.0 - cos_theta / v,
            backward_stretch: 1.0 + cos_theta / v,
        });
        next
    }
}

impl GuidedTurn {
    /// The density, over the channels' `chance`s, with which the flight
    /// after this turn ends at `t` - colliding there, or flying past it to
    /// the surface - by any of the ways it could have been drawn: by the
    /// phase function and plain extinction, or guided out or across with
    /// the extinction stretched, in each channel. The phase function's own
    /// density is left out, as it is of the phase function's value that
    /// the throughput is multiplied by (`henyey_greenstein`), which it
    /// cancels.
    fn density<V: Carried>(&self, chance: V, sigma: V, t: f32, collided: bool) -> f32 {
        let flight = |s: f32| {
            let past = exact::exp(-s * t);
            if collided {
                s * past
            } else {
                past
            }
        };
        let mut total = 0.0f32;
        for c in 0..V::CHANNELS {
            let s = sigma.channel(c);
            let mut guided = self.forward_factor * flight(s * self.forward_stretch);
            if self.backward_fraction > 0.0 {
                guided = guided * (1.0 - self.backward_fraction)
                    + self.backward_fraction * self.backward_factor * flight(s * self.backward_stretch);
            }
            total += chance.channel(c) * ((1.0 - self.share) * flight(s) + self.share * guided);
        }
        total
    }
}

/// A walk's next flight from two uniform draws: the chance of each channel
/// it may be sampled in, and the optical depth it flies in the one chosen,
/// in density times distance - plain distance in a uniform medium, and
/// through a Volume Map each majorant block's bound times the length
/// crossed - with the extinction multiplied by `stretch` (1 but on a guided
/// walk, `WalkGuide`).
///
/// Each channel's chance is in proportion to the path's `throughput` in it
/// times the medium's single-scattering `albedo` there, as Cycles' walks
/// choose (after Chiang, Kutz and Burley 2016): a channel the medium mostly
/// absorbs collides soon and carries little past the collision, so flights
/// drawn in it bend paths that the other channels would have carried on.
/// palma P8's lime shell absorbs blue eighty times faster than green, and
/// drawn by throughput alone a third of the flights through it were blue's,
/// nearly all of them stopping inside the shell; its body was 1.4 times as
/// noisy as Cycles' for it. A medium that only absorbs (a Volume Map's, with
/// no albedo) is drawn by throughput as before. Any chances are unbiased,
/// the flight's density being the mixture of every channel's (`density`).
fn walk_flight<V: Carried>(throughput: V, albedo: V, sigma: V, stretch: f32, (pick, along): (f32, f32)) -> (V, f32) {
    let channels = V::CHANNELS;
    let sum = |v: &V| (1..channels).fold(v.channel(0), |total, c| total + v.channel(c));
    let scattered = V::from_channels(|c| (throughput.channel(c) * albedo.channel(c)).max(0.0));
    let carried = V::from_channels(|c| throughput.channel(c).max(0.0));
    let (weights, total) = match (sum(&scattered), sum(&carried)) {
        (total, _) if total > 0.0 => (scattered, total),
        (_, total) => (carried, total),
    };
    let chance = if total > 0.0 {
        V::from_channels(|c| weights.channel(c) / total)
    } else {
        V::from_channels(|_| 1.0 / channels as f32)
    };
    let mut channel = channels - 1;
    let mut below = 0.0f32;
    for c in 0..channels - 1 {
        below += chance.channel(c);
        if pick < below {
            channel = c;
            break;
        }
    }
    let depth = -exact::ln((1.0 - along).max(1e-12)) / (sigma.channel(channel) * stretch).max(1e-9);
    (chance, depth)
}

/// Fly an optical `depth` (density times distance) along `ray` from `from`,
/// stopping at `to`. In a uniform medium depth is distance; through a Volume
/// Map it is each majorant block's bound times the length crossed, so empty
/// blocks are passed for nothing and thin ones cheaply.
fn fly(field: Option<&crate::density::DensityField>, ray: &Ray, from: f32, to: f32, depth: f32) -> Flight {
    let Some(field) = field else {
        return if from + depth < to {
            Flight::Collided { t: from + depth, bound: 1.0 }
        } else {
            Flight::Reached { depth: to - from }
        };
    };
    let mut crossed = 0.0f32;
    let mut out = None;
    field.march(ray.origin, ray.direction, from, to, |start, end, bound| {
        if bound <= 0.0 {
            return true;
        }
        let here = (end - start) * bound;
        if crossed + here > depth {
            out = Some(Flight::Collided { t: start + (depth - crossed) / bound, bound });
            return false;
        }
        crossed += here;
        true
    });
    out.unwrap_or(Flight::Reached { depth: crossed })
}

/// Henyey-Greenstein's phase function, per steradian: `cos_theta` between
/// the direction light was travelling and the one it leaves in.
fn henyey_greenstein(cos_theta: f32, g: f32) -> f32 {
    let g = g.clamp(-0.99, 0.99);
    let d = (1.0 + g * g - 2.0 * g * cos_theta).max(1e-6);
    (1.0 - g * g) / (4.0 * std::f32::consts::PI * d * d.sqrt())
}

/// Direct light at a scattering event inside an index-matched medium: one
/// environment sample and one analytic light, each weighted by the phase
/// function and by the medium's transmittance towards it. Returned before the
/// path's throughput: the sky's share, the lights', and the lights' group.
#[allow(clippy::too_many_arguments)]
fn medium_direct_light(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    at: Vec3,
    forward: Vec3,
    walk: &tequila_materials::openpbr::SubsurfaceMedium,
    field: Option<&crate::density::DensityField>,
    instance: InstanceId,
    sampler: &mut Sampler,
) -> (Spectrum, Spectrum, crate::lpe::LightGroup) {
    let scene = intersector.scene();
    let reach = |distance: f32| {
        if distance.is_finite() {
            distance * (1.0 - 1e-3)
        } else {
            scene.bounds().bounding_radius().max(1.0) * 1e4
        }
    };
    let mut sky = Spectrum::ZERO;
    if let Some(light) = scene.environment.sample_from(at, sampler.light_sample()) {
        if light.pdf > 0.0 && !light.radiance.is_black() {
            let through = if config.shadows {
                medium_transmittance(intersector, at, light.direction, reach(light.distance), instance, walk, field, sampler, &LightLinks::All)
            } else {
                Spectrum::ONE
            };
            let phase = henyey_greenstein(forward.dot(light.direction), walk.anisotropy);
            sky = light.radiance * through * (phase * mis_power(light.pdf, phase) / light.pdf);
        }
    }
    let mut lights = Spectrum::ZERO;
    let mut group = 0;
    if !scene.lights.is_empty() {
        // By power, not by the light tree: a point in a medium has no normal
        // for the tree to cull lights behind.
        let chosen = scene.lights.select(sampler.light_select());
        if let Some((light, p_select)) = chosen.and_then(|(id, p)| Some((scene.lights.get(id)?, p))).filter(|(light, _)| light.links.lights(instance.0)) {
            if let Some(sample) = light.sample(at, sampler.light_sample()) {
                if light.visibility.diffuse && !sample.radiance.is_black() && (sample.is_delta || sample.pdf > 0.0) {
                    let density = if sample.is_delta { p_select } else { sample.pdf * p_select };
                    let through = if config.shadows && light.visibility.shadow {
                        medium_transmittance(intersector, at, sample.direction, reach(sample.distance), instance, walk, field, sampler, &light.shadow_links)
                    } else {
                        Spectrum::ONE
                    };
                    lights = sample.radiance
                        * through
                        * (henyey_greenstein(forward.dot(sample.direction), walk.anisotropy) / density);
                    group = light.layer.min(crate::lpe::LAST_LAYER);
                }
            }
        }
    }
    (sky, lights, group)
}

/// What survives from a point inside `instance`'s medium to `reach` along
/// `direction`: the medium's transmittance over every stretch inside it —
/// exact where it is homogeneous, by ratio tracking where a Volume Map varies
/// it — and nothing at all if anything else is in the way, of the parts
/// `blockers` names. The medium's own surface is index-matched, so crossing
/// it bends nothing.
#[allow(clippy::too_many_arguments)]
fn medium_transmittance(
    intersector: &dyn Intersector,
    from: Vec3,
    direction: Vec3,
    reach: f32,
    instance: InstanceId,
    walk: &tequila_materials::openpbr::SubsurfaceMedium,
    field: Option<&crate::density::DensityField>,
    sampler: &mut Sampler,
    blockers: &LightLinks,
) -> Spectrum {
    let scene = intersector.scene();
    let sigma = walk.extinction;
    let majorant = sigma.r.max(sigma.g).max(sigma.b);
    let mut through = Spectrum::ONE;
    let mut origin = from;
    let mut remaining = reach;
    let mut inside = true;
    for _ in 0..MAX_CUTOUT_CROSSINGS {
        let mut segment = Ray::new(origin, direction);
        segment.t_max = remaining;
        let hit = intersector.intersect(&segment);
        let length = hit.as_ref().map_or(remaining, |h| h.t);
        if inside && majorant > 0.0 {
            match field {
                None => {
                    through = through
                        * Spectrum {
                            r: (-sigma.r * length).exp(),
                            g: (-sigma.g * length).exp(),
                            b: (-sigma.b * length).exp(),
                        };
                }
                Some(field) => {
                    // Ratio tracking through the majorant blocks: each
                    // tentative collision keeps what the medium there would
                    // not have stopped.
                    let segment = Ray::new(origin, direction);
                    let mut t = 0.0f32;
                    for _ in 0..MAX_NULL_STEPS {
                        let depth = -(1.0 - sampler.next_unstructured()).max(1e-12).ln() / majorant;
                        let (at, bound) = match fly(Some(field), &segment, t, length, depth) {
                            Flight::Collided { t, bound } => (t, bound),
                            Flight::Reached { .. } => break,
                        };
                        t = at;
                        let density = field.at(origin + direction * t) / bound.max(1e-12);
                        through = through
                            * Spectrum {
                                r: 1.0 - sigma.r / majorant * density,
                                g: 1.0 - sigma.g / majorant * density,
                                b: 1.0 - sigma.b / majorant * density,
                            };
                        // Russian roulette once little is left: deep in a cloud
                        // most shadow rays carry nothing, and tracking each to
                        // the edge was most of the render. Kept with the
                        // chance of what remains and scaled up by it, so the
                        // average is unchanged.
                        let most = through.r.max(through.g).max(through.b);
                        if most < 0.1 {
                            if sampler.next_unstructured() >= most {
                                return Spectrum::ZERO;
                            }
                            through = through * (1.0 / most);
                        }
                    }
                }
            }
        }
        match hit {
            None => return through,
            // The medium's own surface, and anything that casts no shadow,
            // are passed; anything else is in the way.
            Some(hit) if scene.solid(hit.instance) == instance || !scene.casts_shadows(hit.instance) || !blockers.lights(hit.instance.0) => {
                if scene.solid(hit.instance) == instance {
                    inside = !inside;
                }
                remaining -= hit.t;
                if remaining <= 0.0 {
                    return through;
                }
                origin = hit.offset(-hit.facing_forward(direction).0);
            }
            Some(_) => return Spectrum::ZERO,
        }
    }
    Spectrum::ZERO
}

/// One next-event-estimation sample against the environment light; its
/// shadow ray passes the floors the bounces pass where `past_floors`
/// ([`sky_past_floors`]).
///
/// Returns the contribution *before* the path throughput is applied.
#[allow(clippy::too_many_arguments)]
fn sample_environment_light(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    hit: &Hit,
    bsdf: &impl Bsdf,
    onb: &Onb,
    wo: Vec3,
    side: LitSide,
    facing: Option<Vec3>,
    sampler: &mut Sampler,
    out: &mut PathResult,
    throughput: Spectrum,
    passes: bool,
    seen: Option<&dyn Fn(Vec3) -> f32>,
    past_floors: bool,
    floored: Option<Floored>,
    sees_past: Option<Onwards>,
) -> Lit {
    let scene = intersector.scene();
    // An environment turned down to nothing lights nothing, wherever the
    // sample lands; drawing one, a search of its tables and a texture read,
    // was a tenth of a lamp-lit render's time (`docs/07` R1). Dimensions
    // are positional, so skipping it leaves every other sample as it was.
    if scene.environment.intensity() <= 0.0 {
        return Lit::default();
    }
    let Some(mut light) = scene
        .environment
        .sample_facing(hit.position, facing, sampler.light_sample())
    else {
        return Lit::default();
    };

    // Which side of the surface the light is on. `side` has been turned to
    // face the incoming ray, so "below" means the far side: through the
    // surface rather than in front of it.
    let below = light.direction.dot(side.curve) <= 0.0;
    // Through frosted glass the camera sees, what a path that goes on
    // through it would find there (`past_the_scene`).
    if let Some(onwards) = sees_past.filter(|_| below) {
        light.radiance = onwards.sees(scene, hit.position, light.direction);
    }
    if light.pdf <= 0.0 || light.radiance.is_black() {
        return Lit::default();
    }

    // A surface that only reflects cannot be lit from behind, and refusing
    // those directions here saves the most expensive operation in the loop.
    // A surface that transmits *is* lit from behind, and that is where most
    // of its light comes from, so it is refused only by its own BSDF.
    //
    // Refusing it for everyone is not the conservative choice it looks like.
    // BSDF sampling still finds the far side, and the contribution it finds
    // is still weighted down by the chance that light sampling would have
    // found it too — a chance that never arrives if this returns first. The
    // weight is honest about a strategy that has been silently disabled, and
    // the difference is simply lost: a fifth of the light through a rough
    // glass sphere, a quarter through a rough shell, with nothing in the
    // image to say which part was missing.
    let transmissive = bsdf.flags().contains(BsdfFlags::TRANSMISSION);
    if below && !transmissive {
        return Lit::default();
    }

    let wi = onb.to_local(light.direction);
    if wi.z == 0.0 || (wi.z < 0.0 && !transmissive) {
        return Lit::default();
    }

    let f = bsdf.eval(wo, wi);
    if f.is_black() {
        return Lit::default();
    }

    // MIS against the BSDF-sampling strategy, which could also have found this
    // direction. Both PDFs are in solid-angle measure at the shading point.
    let pdf_bsdf = bsdf.pdf(wo, wi);
    let weight = mis_power(light.pdf, pdf_bsdf);
    let scale = light.radiance * (wi.z.abs() * weight / light.pdf);
    let unshadowed = f * scale;

    // §12's Shadow pass: the ratio of the light that would arrive to the light
    // that does. Accumulated here rather than derived afterwards, because the
    // two quantities differ only across this one shadow ray — anywhere else
    // they are the same number and the ratio is 1.
    out.direct_unshadowed += throughput * unshadowed;

    // How much of the light survives the trip. Without cutouts or glass it
    // is 1 or 0 and the shadow test could return early; with them it is a
    // fraction, a colour through tinted glass, that has to reach every use
    // of the contribution below.
    let mut visibility = Spectrum::ONE;
    if config.shadows {
        // Aim the shadow ray at the dome, or — for a dome that is infinitely
        // far away — far outside the scene. Tracing past a *finite* dome would
        // let geometry behind the sky cast a shadow through it.
        //
        // `occluded` rather than `intersect`: an any-hit query can stop at the
        // first blocker instead of finding the nearest, which is roughly twice
        // as fast on the most frequent query a path tracer makes.
        let far = if light.distance.is_finite() {
            light.distance * (1.0 - 1e-3)
        } else {
            scene.bounds().bounding_radius().max(1.0) * 1e4
        };
        let towards = if below { light.direction } else { side.clear(light.direction) };
        let target = hit.position + towards * far;
        // Offset to the side the ray is leaving from. Pushing a shadow ray
        // out along the normal it is heading *away* from starts it inside
        // the surface, where it hits its own geometry at once and reports
        // every transmitted direction as being in shadow.
        let leaving = if below { -side.face } else { side.face };
        let bent;
        (visibility, bent) = shadow_transmittance_through(
            intersector,
            config.shadow_glass(),
            hit.offset(leaving),
            leaving,
            target,
            -towards,
            &LightLinks::All,
            past_floors,
        );
        if visibility.is_black() {
            return Lit::default();
        }
        // The shadow on a floor it went by, for the bounces that see it.
        if let Some(floored) = floored {
            let share = if pdf_bsdf > 0.0 { ((floored.density)(wi) / pdf_bsdf).min(1.0) } else { 0.0 };
            if share > 0.0 {
                let ray = crate::intersect::shadow_ray(hit.offset(leaving), leaving, target, -towards);
                visibility = visibility * floor_leaves(intersector, config, &ray, share, floored.bounce, sampler);
                if visibility.is_black() {
                    return Lit::default();
                }
            }
        }
        out.direct_visible += throughput * unshadowed * visibility;
        // Through glass that bends light, shared with the bounces that pass
        // it and those that see it (`left_to_bounces`).
        if let Some(seen) = seen.filter(|_| bent) {
            let (passing, pass_pdf, seen_pdf) = left_to_bounces(pdf_bsdf, seen(wi));
            let weight = passing * mis_power(light.pdf, pass_pdf) + (1.0 - passing) * mis_power(light.pdf, seen_pdf);
            let scale = light.radiance * (wi.z.abs() * weight / light.pdf);
            return Lit::of(f, || bsdf.eval_selective(wo, wi, true, false), scale * visibility, wi.z < 0.0, passes);
        }
    } else {
        out.direct_visible += throughput * unshadowed;
    }
    Lit::of(f, || bsdf.eval_selective(wo, wi, true, false), scale * visibility, wi.z < 0.0, passes)
}

/// How the light a light sample finds through glass that bends light is
/// shared out, where `pdf` is the surface's density for its direction and
/// `seen` the part of that from the lobes whose bounces see such glass as
/// glass (`seeing_share`): the share the other lobes' density makes up, that
/// density, and `seen`.
///
/// The bounces that pass the glass are left their share, the light straight
/// through as the shadow ray has it, weighed against the light sample by
/// their density as any bounce is; a lamp, which they cannot meet, is the
/// sample's alone in it. Those that see the glass are left the rest, along
/// the bent path, which they follow through mirror-smooth glass to what is
/// past it: the sky, a glowing part, a lamp (`SeenFrom`). The light
/// sample's straight line stands in for that too, weighed against them by
/// their density as if it were the same light, which through a thin or
/// flat pane it nearly is: there each finds what the other finds badly.
/// Through a bottle it is not, and the sample's straight line is seldom
/// the bounce's; where it is, the sample keeps its weight of the light
/// straight through, as a diffuse lobe sees it, and the bounce its weight
/// of the light along the bent path. So every direction's light is counted
/// once, shared out, where letting every bounce see the glass counted what
/// the shadow ray found through it twice.
fn left_to_bounces(pdf: f32, seen: f32) -> (f32, f32, f32) {
    if !(pdf > 0.0) {
        return (1.0, pdf, 0.0);
    }
    let seen = seen.clamp(0.0, pdf);
    ((pdf - seen) / pdf, pdf - seen, seen)
}

/// The side a surface is lit from: its triangle's, and that of the curve
/// the triangle stands for where relief stands on it.
///
/// What light comes from under a triangle is refused, and on a smooth curve
/// that is next to nothing: it comes at a glance. A bump leans normals into
/// it, and each triangle refused another share of it, so that a rounded edge
/// in deep relief was a band to each triangle, an eighth brighter on one
/// side of the line between two than on the other. Relief is lit from the
/// side its curve faces, its normals held to that side alone, and a ray
/// that would leave under the triangle leaves along it: sixteen flat sides
/// are then within 2% of a round bar where they were 4 to 7% from it
/// (`tests/bumped_facets.rs`; a metal near a mirror 5%, for 7). All three
/// or none: relief turned to the curve and still refused by the triangle,
/// or the other way about, is further from the bar in a polished metal than
/// neither.
#[derive(Clone, Copy)]
struct LitSide {
    face: Vec3,
    curve: Vec3,
}

impl LitSide {
    fn of(face: Vec3) -> LitSide {
        LitSide { face, curve: face }
    }

    /// The way a ray towards `direction`, above the curve, leaves the
    /// triangle.
    #[inline]
    fn clear(&self, direction: Vec3) -> Vec3 {
        let up = direction.dot(self.face);
        if up > 0.0 {
            return direction;
        }
        (direction + self.face * (0.01 - up)).normalize()
    }
}

/// Whether a surface is lit from the side it faces alone, by where it draws
/// the sky from (`sky_facing`): so is one whose only way through is a walk's
/// doorway. What lies behind that lights the walk, not the surface. The
/// part's own far side stood between the two, but not where that has holes,
/// nor before a lamp set in the part: its light came straight through the
/// doorway as well as by the walk.
#[inline]
fn faces_alone(facing: Option<Vec3>, geometric_normal: Vec3) -> bool {
    facing.is_some_and(|facing| facing.dot(geometric_normal) > 0.0)
}

/// One next-event-estimation sample against the scene's glowing surfaces
/// ([`crate::emitters`]) from `from`: a point on one, weighed by MIS against
/// the bounce that could hit the same point, as the environment's sample is.
///
/// Returns the contribution *before* the path throughput is applied.
#[allow(clippy::too_many_arguments)]
fn sample_emissive_surfaces(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    from: &crate::emitters::Receiver,
    bsdf: &impl Bsdf,
    onb: &Onb,
    wo: Vec3,
    sampler: &mut Sampler,
    out: &mut PathResult,
    throughput: Spectrum,
    passes: bool,
    seen: Option<&dyn Fn(Vec3) -> f32>,
    facing: Option<Vec3>,
    face: Vec3,
) -> Lit {
    let scene = intersector.scene();
    let Some(light) = scene.emitters().sample(scene, from, sampler.light_select(), sampler.light_sample()) else {
        return Lit::default();
    };
    let side = LitSide { face, curve: from.normal };
    let to_light = light.position - from.position;
    let distance_squared = to_light.length_squared();
    if !(distance_squared > 0.0 && distance_squared.is_finite()) {
        return Lit::default();
    }
    let direction = to_light / distance_squared.sqrt();
    // A surface glows from the side its winding faces, to a light sample as
    // to a bounce.
    let cos_light = -direction.dot(light.normal);
    if cos_light <= 0.0 {
        return Lit::default();
    }
    let pdf = tequila_core::sampling::area_to_solid_angle_pdf(light.density, distance_squared, cos_light);
    if !(pdf > 0.0 && pdf.is_finite()) {
        return Lit::default();
    }

    // Lit from behind only through a surface that transmits, as in
    // `sample_environment_light`.
    let below = direction.dot(side.curve) <= 0.0;
    let transmissive = bsdf.flags().contains(BsdfFlags::TRANSMISSION) && !faces_alone(facing, side.curve);
    if below && !transmissive {
        return Lit::default();
    }
    let wi = onb.to_local(direction);
    if wi.z == 0.0 || (wi.z < 0.0 && !transmissive) {
        return Lit::default();
    }
    let f = bsdf.eval(wo, wi);
    if f.is_black() {
        return Lit::default();
    }

    // Unlike an analytic light's, this light is geometry a bounce can hit,
    // so both strategies can find it and MIS shares it between them.
    let pdf_bsdf = bsdf.pdf(wo, wi);
    let weight = mis_power(pdf, pdf_bsdf);
    let scale = light.radiance * (wi.z.abs() * weight / pdf);
    let unshadowed = f * scale;
    out.direct_unshadowed += throughput * unshadowed;

    let mut visibility = Spectrum::ONE;
    if config.shadows {
        let leaving = if below { -side.face } else { side.face };
        let target = if below || direction.dot(side.face) > 0.0 {
            light.position
        } else {
            from.position + side.clear(direction) * distance_squared.sqrt()
        };
        // The far end is moved off the glowing surface along its normal,
        // which faces this point, so the ray stops short of the surface it
        // was aimed at rather than meeting it.
        let bent;
        (visibility, bent) = shadow_transmittance_through(
            intersector,
            config.shadow_glass(),
            offset_ray_origin_at(from.position, leaving, from.magnitude),
            leaving,
            target,
            light.normal,
            &LightLinks::All,
            false,
        );
        if visibility.is_black() {
            return Lit::default();
        }
        out.direct_visible += throughput * unshadowed * visibility;
        // Through glass that bends light, shared as the environment's is
        // (`left_to_bounces`).
        if let Some(seen) = seen.filter(|_| bent) {
            let (passing, pass_pdf, seen_pdf) = left_to_bounces(pdf_bsdf, seen(wi));
            let weight = passing * mis_power(pdf, pass_pdf) + (1.0 - passing) * mis_power(pdf, seen_pdf);
            let scale = light.radiance * (wi.z.abs() * weight / pdf);
            return Lit::of(f, || bsdf.eval_selective(wo, wi, true, false), scale * visibility, wi.z < 0.0, passes);
        }
    } else {
        out.direct_visible += throughput * unshadowed;
    }
    Lit::of(f, || bsdf.eval_selective(wo, wi, true, false), scale * visibility, wi.z < 0.0, passes)
}

/// One next-event-estimation sample against the scene's analytic lights.
///
/// Returns the contribution *before* the path throughput is applied.
#[allow(clippy::too_many_arguments)]
fn sample_analytic_lights(
    intersector: &dyn Intersector,
    config: &IntegratorConfig,
    hit: &Hit,
    bsdf: &impl Bsdf,
    onb: &Onb,
    wo: Vec3,
    side: LitSide,
    sampler: &mut Sampler,
    out: &mut PathResult,
    throughput: Spectrum,
    passes: bool,
    seen: Option<&dyn Fn(Vec3) -> f32>,
    facing: Option<Vec3>,
    cloud: Option<InstanceId>,
) -> (Lit, crate::lpe::LightGroup) {
    let scene = intersector.scene();
    // The part whose light this is, for the lamps' links: the cloudy one it
    // comes out of here (`SeenFrom::cloud`), or this.
    let lit = cloud.unwrap_or(hit.instance);
    if scene.lights.is_empty() {
        return (Lit::default(), 0);
    }

    // The selection's own probability divides the estimate. Taking it from the
    // set rather than assuming uniform is what lets the strategy change at
    // eight lights without the integrator knowing (§5.3).
    let Some((id, p_select)) =
        scene
            .lights
            .select_at(hit.position, side.curve, takes_from(bsdf.flags(), cloud), lit.0, sampler.light_select())
    else {
        return (Lit::default(), 0);
    };
    let Some(light) = scene.lights.get(id) else {
        return (Lit::default(), 0);
    };
    // Light linking: a light kept to other parts lights nothing here.
    if !light.links.lights(lit.0) {
        return (Lit::default(), 0);
    }

    // A dimension of its own, not the leftovers of the selection. Trying to
    // recover a variate from the coordinate the alias table consumed piles
    // every sample of a given light into the same corner of it — which reads
    // as the light losing energy as it is split into several, because the
    // estimator is averaging one corner's cosine rather than the light's.
    let Some(sample) = light.sample(hit.position, sampler.light_sample()) else {
        return (Lit::default(), 0);
    };
    if sample.radiance.is_black() {
        return (Lit::default(), 0);
    }
    if !sample.is_delta && sample.pdf <= 0.0 {
        return (Lit::default(), 0);
    }

    // The far side of a transmissive surface is lit, and refusing it here
    // is the same loss described in `sample_environment_light`. The light
    // *tree* already handles this correctly on its own: a light behind the
    // surface scores no importance, but the selection falls back to a coin
    // flip rather than giving up, and the probability it returns is divided
    // out — so such a light is chosen rarely and weighted heavily, which is
    // noisy but not dark.
    let below = sample.direction.dot(side.curve) <= 0.0;
    let transmissive = bsdf.flags().contains(BsdfFlags::TRANSMISSION) && !faces_alone(facing, side.curve);
    if below && !transmissive {
        return (Lit::default(), 0);
    }
    let wi = onb.to_local(sample.direction);
    if wi.z == 0.0 || (wi.z < 0.0 && !transmissive) {
        return (Lit::default(), 0);
    }

    // §5.4's visibility flags, which exist for the studio workflows this
    // application is for: a big soft key that appears in reflections but does
    // not wash the product out diffusely, a fill that casts no shadow. They
    // restrict which *lobes* the light reaches, not whether the light is
    // sampled — refusing the whole light would be a cruder feature.
    // A cloudy part's light, coming out here, is lit as that part is: whole by
    // a lamp that lights diffusely, by no other.
    let (diffuse, specular) = match cloud {
        Some(_) => (light.visibility.diffuse, light.visibility.diffuse),
        None => (light.visibility.diffuse, light.visibility.specular),
    };
    let f = bsdf.eval_selective(wo, wi, diffuse, specular);
    if f.is_black() {
        return (Lit::default(), 0);
    }

    // The unshadowed value first, for §12's Shadow pass. Computed before the
    // shadow ray, because it is the light that *would* arrive.
    let pdf_bsdf = if sample.is_delta { 0.0 } else { bsdf.pdf(wo, wi) };
    let weight_preview = if sample.is_delta {
        1.0
    } else {
        mis_power(sample.pdf * p_select, pdf_bsdf)
    };
    let density_preview = if sample.is_delta {
        p_select
    } else {
        sample.pdf * p_select
    };
    let unshadowed = f * sample.radiance * (wi.z.abs() * weight_preview / density_preview);
    out.direct_unshadowed += throughput * unshadowed;

    let mut visibility = Spectrum::ONE;
    // The share of the light this sample counts. A lamp a ray can meet is
    // shared with the bounces that see (`seeing_share`), which meet it -
    // straight on, past glass that lets light by unbent, and past glass
    // that bends light, which they see as glass; the other bounces cannot
    // meet it, and leave their share to this sample whole
    // (`left_to_bounces`). Weighed as the bounces weigh it, by the lamp's
    // density as chosen from all of them (`SeenFrom`).
    let mut share = 1.0;
    if config.shadows && light.visibility.shadow {
        // Stop just short of the light, or the emitter's own surface blocks
        // the ray it was traced towards.
        // A sun is infinitely far: past everything in the scene will do.
        let reach = if sample.distance.is_finite() {
            sample.distance * (1.0 - 1e-3)
        } else {
            scene.bounds().bounding_radius().max(1.0) * 1e4
        };
        let towards = if below { sample.direction } else { side.clear(sample.direction) };
        let target = hit.position + towards * reach;
        // As above: out of the side the ray actually leaves by.
        let leaving = if below { -side.face } else { side.face };
        visibility = shadow_transmittance(
            intersector,
            config.shadow_glass(),
            hit.offset(leaving),
            leaving,
            target,
            -towards,
            &light.shadow_links,
        );
        if visibility.is_black() {
            return (Lit::default(), 0);
        }
    }
    // Shared whether it casts shadows or not: the bounces meet a lamp past
    // what its shadow rays pass (`lamps_past`), everything for one that
    // casts none.
    if let Some(seen) = seen.filter(|_| config.shadows && !sample.is_delta && if cloud.is_some() { lights_cloud(light, lit) } else { met_by_bounces(light, hit.instance) }) {
        // The sample's own density is the lamp's along that way
        // (`Light::density_along` must agree with `Light::sample`).
        let (passing, _, seen_pdf) = left_to_bounces(pdf_bsdf, seen(wi));
        let density = sample.pdf * p_select;
        share = passing + (1.0 - passing) * mis_power(density, seen_pdf);
    }
    out.direct_visible += throughput * unshadowed * visibility;

    // No MIS weight against the bounces that cannot meet an analytic light.
    //
    // MIS divides a contribution between two strategies in proportion to how
    // likely each was to find it. That is only correct when both strategies
    // *can*. An analytic light has no geometry in the scene, so most BSDF
    // samples can never land on one — weighting against them would hand them a
    // share of the energy that they then never deliver, and the light comes out
    // dark in proportion to how rough the surface is.
    //
    // It showed up as a light losing a quarter of its output when split into
    // four coincident lights: splitting divides the selection probability, which
    // changes the light-side density, which changes the MIS weight — so the
    // amount silently discarded changed with it.
    //
    // The bounces that see are the exception: they look for a panel or a sun
    // along their way (`met_by_bounces`), and `share` above is this sample's
    // part of what both find, the bounce's being the rest by the same densities
    // (`SeenFrom`), light by light, so splitting a light still splits nothing.
    // Emissive *geometry* is the case where MIS applies to every bounce, because
    // any BSDF ray can hit it; that is `sample_emissive_surfaces`, and is
    // weighted there.
    let density = if sample.is_delta {
        p_select
    } else {
        sample.pdf * p_select
    };

    // `visibility`, not a second shadow test: the value returned here is the
    // unweighted one, and it is a *different number* from the `unshadowed`
    // preview above, which carries an MIS weight for the passes. Returning the
    // preview instead is exactly the quarter-of-its-output loss this comment
    // describes, and the test named for it says so within a second.
    let diffuse = || bsdf.eval_selective(wo, wi, light.visibility.diffuse, false);
    (
        Lit::of(f, diffuse, sample.radiance * (wi.z.abs() * share / density) * visibility, wi.z < 0.0, passes),
        light.layer.min(crate::lpe::LAST_LAYER),
    )
}

/// Whether a lobe's flags mark it as one next-event estimation can serve.
#[inline]
pub fn supports_next_event_estimation(flags: BsdfFlags) -> bool {
    !flags.is_pure_delta()
}

/// The random walk's pieces as they stand, for the graphics card's
/// differential tests (`docs/07` R3, `tequila-render-gpu`'s
/// `tests/media.rs`): each the integrator's own function, called as the
/// walk calls it, so the card's ports are held to what the processor does.
/// Nothing here is used by the renderer.
#[doc(hidden)]
pub mod walk_twins {
    use super::*;
    use crate::spectral::Sampled;
    pub use tequila_materials::openpbr::SubsurfaceMedium;

    /// `henyey_greenstein`.
    pub fn henyey_greenstein(cos_theta: f32, g: f32) -> f32 {
        super::henyey_greenstein(cos_theta, g)
    }

    /// `walk_flight` on an RGB path: each channel's chance, and the optical
    /// depth flown.
    pub fn walk_flight(throughput: Spectrum, albedo: Spectrum, sigma: Spectrum, stretch: f32, draws: (f32, f32)) -> (Spectrum, f32) {
        super::walk_flight(throughput, albedo, sigma, stretch, draws)
    }

    /// The same on a path carrying wavelengths, its four in place of the
    /// three.
    pub fn walk_flight_by_wavelength(throughput: Sampled, albedo: Sampled, sigma: Sampled, stretch: f32, draws: (f32, f32)) -> (Sampled, f32) {
        super::walk_flight(throughput, albedo, sigma, stretch, draws)
    }

    /// A walk's guide (`WalkGuide`), held to the card's.
    #[derive(Clone, Copy, Debug)]
    pub struct Guide(WalkGuide);

    impl Guide {
        /// `WalkGuide::new`, the instance by its index.
        pub fn new(instance: u32, entry: Vec3, normal: Vec3, walk: &SubsurfaceMedium) -> Option<Guide> {
            WalkGuide::new(InstanceId(instance), entry, normal, walk).map(Guide)
        }

        /// `WalkGuide::look`.
        pub fn look(sigma: Spectrum) -> f32 {
            WalkGuide::look(sigma)
        }

        /// `WalkGuide::stretch`.
        pub fn stretch(&self) -> f32 {
            self.0.stretch()
        }

        /// Its Dwivedi diffusion length, the logarithm with it, and the
        /// share of turns guided.
        pub fn parts(&self) -> (f32, f32, f32) {
            (self.0.diffusion, self.0.phase_log, self.0.share)
        }

        /// What the first flight saw of the surface opposite, as the walk
        /// sets it.
        pub fn set_opposite(&mut self, opposite: Option<f32>) {
            self.0.opposite = opposite;
        }

        /// `WalkGuide::turn`.
        pub fn turn(&mut self, at: Vec3, forward: Vec3, g: f32, sampler: &mut Sampler) -> Vec3 {
            self.0.turn(at, forward, g, sampler)
        }

        /// `GuidedTurn::density` of the turn last taken; none before one.
        pub fn density(&self, chance: Spectrum, sigma: Spectrum, t: f32, collided: bool) -> Option<f32> {
            self.0.turn.map(|turn| turn.density(chance, sigma, t, collided))
        }

        /// The same over a path's four wavelengths.
        pub fn density_by_wavelength(&self, chance: Sampled, sigma: Sampled, t: f32, collided: bool) -> Option<f32> {
            self.0.turn.map(|turn| turn.density(chance, sigma, t, collided))
        }

        /// The turn last taken: guided, backward, its backward fraction, the
        /// factors and the stretches out and across.
        pub fn last_turn(&self) -> Option<(bool, bool, f32, f32, f32, f32, f32)> {
            self.0.turn.map(|t| (t.guided, t.backward, t.backward_fraction, t.forward_factor, t.backward_factor, t.forward_stretch, t.backward_stretch))
        }
    }

    /// `medium_transmittance` through a uniform medium inside `instance`,
    /// every part a blocker.
    pub fn medium_transmittance(intersector: &dyn Intersector, from: Vec3, direction: Vec3, reach: f32, instance: u32, walk: &SubsurfaceMedium, sampler: &mut Sampler) -> Spectrum {
        super::medium_transmittance(intersector, from, direction, reach, InstanceId(instance), walk, None, sampler, &LightLinks::All)
    }

    /// `medium_direct_light` in a uniform medium inside `instance`: the
    /// sky's share and the lamps', before the path's throughput.
    pub fn medium_direct_light(
        intersector: &dyn Intersector,
        config: &IntegratorConfig,
        at: Vec3,
        forward: Vec3,
        walk: &SubsurfaceMedium,
        instance: u32,
        sampler: &mut Sampler,
    ) -> (Spectrum, Spectrum) {
        let (sky, lights, _) = super::medium_direct_light(intersector, config, at, forward, walk, None, InstanceId(instance), sampler);
        (sky, lights)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_materials::fresnel::{metals, ComplexIor};
    use crate::environment::Environment;
    use crate::material::Material;
    use crate::scene::SceneSnapshot;
    use crate::test_support::{AnalyticIntersector, Plane, Sphere};
    use tequila_core::math::{vec3, Vec2};
    use std::sync::Arc;

    /// Priority decides which medium is present where two overlap (§6.1),
    /// and a surface that does not change that is not an interface.
    #[test]
    fn the_higher_priority_medium_is_the_one_present() {
        let glass = Material {
            transmission_weight: 1.0,
            specular_ior: 1.5,
            ..Material::default()
        };
        let liquid = |priority: f32| Material {
            specular_ior: 1.33,
            medium_priority: priority,
            ..glass.clone()
        };
        let (bottle, fill) = (InstanceId(0), InstanceId(1));

        // In the glass wall, meeting the liquid's surface: a liquid that
        // outranks the glass is entered there...
        let mut media = MediumStack::default();
        media.cross(bottle, &glass);
        assert_eq!(media.beyond(fill, 1.0), Some(fill));
        media.cross(fill, &liquid(1.0));
        assert_eq!(media.top(None).map(|m| m.instance), Some(fill));
        // ...and inside it, the glass's own inner wall changes nothing: the
        // far side of it is still the liquid.
        assert_eq!(media.beyond(bottle, 0.0), Some(fill));

        // One the glass outranks is not: in the overlap it is the glass that
        // is there, so the liquid's surface inside the wall is no interface.
        let mut media = MediumStack::default();
        media.cross(bottle, &Material { medium_priority: 2.0, ..glass.clone() });
        assert_eq!(media.beyond(fill, 1.0), Some(bottle));

        // And the index across the real one is the ratio of the two.
        let mut media = MediumStack::default();
        media.cross(bottle, &glass);
        media.cross(fill, &liquid(1.0));
        let here = media.top(None).map(|m| m.instance);
        let there = media.beyond(fill, 1.0);
        assert_eq!((media.ior_of(here, None), media.ior_of(there, None)), (1.33, 1.5));
    }

    fn white_furnace_scene(material: Material) -> AnalyticIntersector {
        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![material],
            Arc::new(Environment::uniform(Spectrum::ONE)),
        );
        AnalyticIntersector::new(scene).with_sphere(Sphere::new(
            Vec3::ZERO,
            1.0,
            tequila_core::ids::MaterialId(0),
        ))
    }

    /// The path tracer applies a material's bump. For most of this crate's
    /// life it did not: the bump module had its math and its tests, nothing
    /// called it, and every normal map and bump pattern rendered flat. The
    /// first-hit normal is what the BSDF was built around, so it shows
    /// whether the bump reached shading.
    #[test]
    fn a_bump_bends_the_normal_the_path_is_shaded_with() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket};
        use tequila_materials::material_type::{MaterialType, Param};
        use tequila_texture::procedural::{Axis, Procedural};

        let normal_at = |bumped: bool, x: f32| {
            let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
            // Soft contour lines across x: a height that rises and falls.
            let lines = graph.add_node(Node::new(NodeKind::Procedural {
                procedural: Box::new(Procedural::Contour {
                    axis: Axis::X,
                    frequency: 10.0,
                    width: 0.4,
                    softness: 1.0,
                    distortion: 0.0,
                }),
                seed: 0,
            }));
            let output = graph.output();
            if bumped {
                let bump = graph.add_node(Node::new(NodeKind::Bump { depth: 0.01 }));
                graph.connect(lines, bump, Socket::Input(0));
                graph.connect(bump, output, Socket::Param(Param::Bump));
            } else {
                graph.connect(lines, output, Socket::Param(Param::SpecularRoughness));
            }
            let program = graph.compile().expect("compiles");
            // One instance for the plane to shade through; the plane itself
            // is analytic.
            let quad = crate::scene::Mesh::new(
                vec![vec3(0.0, 0.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)],
                vec![0, 1, 2],
            );
            let scene = SceneSnapshot::new(
                vec![Arc::new(quad)],
                vec![crate::scene::Instance::new(
                    tequila_core::ids::InstanceId(0),
                    tequila_core::ids::MeshId(0),
                    tequila_core::ids::MaterialId(0),
                )],
                vec![Material::diffuse(Spectrum::splat(0.5))],
                Arc::new(Environment::uniform(Spectrum::ONE)),
            )
            .with_programs(vec![Some(Arc::new(program))], Arc::new(Default::default()));
            let intersector = AnalyticIntersector::new(scene).with_plane(Plane::new(
                Vec3::ZERO,
                Vec3::Z,
                tequila_core::ids::MaterialId(0),
            ));
            let ray = Ray::new(vec3(x, 0.3, 2.0), vec3(0.0, 0.0, -1.0));
            let mut sampler = Sampler::new(0, 0, 0, 3);
            trace_path(&intersector, &IntegratorConfig::default(), ray, Vec2::ZERO, &mut sampler).normal
        };
        // Across a line's shoulder, where the height is changing.
        let mut tilted = 0;
        for i in 0..20 {
            let x = 0.013 + i as f32 * 0.0049;
            let flat = normal_at(false, x);
            assert!((flat - Vec3::Z).length() < 1e-5, "unbumped, the plane's normal moved: {flat:?}");
            let bent = normal_at(true, x);
            assert!(bent.z > 0.0, "a bump turned the surface over: {bent:?}");
            assert!(bent.y.abs() < 1e-4, "lines across x tilted the normal along y: {bent:?}");
            if (bent - Vec3::Z).length() > 0.05 {
                tilted += 1;
            }
        }
        assert!(tilted > 5, "only {tilted} of 20 points on the slopes were bumped");
    }

    #[test]
    fn a_steep_bump_still_reflects_above_the_surface() {
        use tequila_materials::graph::{MaterialGraph, Node, NodeKind, Socket};
        use tequila_materials::material_type::{MaterialType, Param};
        use tequila_texture::procedural::{Axis, Procedural};

        // Grooves a tenth of their spacing deep, as a print's layers are:
        // slopes steep enough to tip the mirror reflection of a view from
        // 60 degrees into the surface, unless the normal is turned after
        // the bump.
        let mut graph = MaterialGraph::from_material(MaterialType::Plastic.defaults());
        let lines = graph.add_node(Node::new(NodeKind::Procedural {
            procedural: Box::new(Procedural::Contour { axis: Axis::X, frequency: 50.0, width: 0.5, softness: 1.0, distortion: 0.0 }),
            seed: 0,
        }));
        let bump = graph.add_node(Node::new(NodeKind::Bump { depth: 0.01 }));
        graph.connect(lines, bump, Socket::Input(0));
        let output = graph.output();
        graph.connect(bump, output, Socket::Param(Param::Bump));
        let program = graph.compile().expect("compiles");
        let quad = crate::scene::Mesh::new(vec![vec3(0.0, 0.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)], vec![0, 1, 2]);
        let scene = SceneSnapshot::new(
            vec![Arc::new(quad)],
            vec![crate::scene::Instance::new(tequila_core::ids::InstanceId(0), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0))],
            vec![Material::diffuse(Spectrum::splat(0.5))],
            Arc::new(Environment::uniform(Spectrum::ONE)),
        )
        .with_programs(vec![Some(Arc::new(program))], Arc::new(Default::default()));
        let intersector = AnalyticIntersector::new(scene).with_plane(Plane::new(Vec3::ZERO, Vec3::Z, tequila_core::ids::MaterialId(0)));
        // Seen from 60 degrees off the normal, across the grooves.
        let direction = vec3(60f32.to_radians().sin(), 0.0, -60f32.to_radians().cos());
        let wo = -direction;
        let (mut steep, mut tilted) = (0, 0);
        for i in 0..200 {
            let x = 0.3 + i as f32 * 0.00037;
            let ray = Ray::new(vec3(x, 0.3, 0.0) - direction * 2.0, direction);
            let mut sampler = Sampler::new(0, 0, 0, 3);
            let n = trace_path(&intersector, &IntegratorConfig::default(), ray, Vec2::ZERO, &mut sampler).normal;
            let mirrored = n * (2.0 * n.dot(wo)) - wo;
            assert!(mirrored.z > 0.0, "at x {x} the reflection about {n:?} goes into the surface: {mirrored:?}");
            if (n - Vec3::Z).length() > 0.05 {
                tilted += 1;
            }
            if n.x.abs() > 0.4 {
                steep += 1;
            }
        }
        assert!(tilted > 50, "only {tilted} of 200 points were bumped");
        assert!(steep > 0, "no slope was steep enough to test the turn");
    }

    fn average_radiance(
        intersector: &AnalyticIntersector,
        config: &IntegratorConfig,
        samples: u32,
    ) -> Spectrum {
        let mut sum = Spectrum::ZERO;
        for i in 0..samples {
            let mut sampler = Sampler::new(0, 0, i, 7);
            // Aim at the sphere from a fixed direction.
            let ray = Ray::new(vec3(0.0, 0.0, 4.0), vec3(0.0, 0.0, -1.0));
            sum += trace_path(intersector, config, ray, Vec2::ZERO, &mut sampler).radiance;
        }
        sum / samples as f32
    }

    /// Cycles' clamping (`IntegratorConfig::clamp_indirect`): light found
    /// past the first surface is brought down to the ceiling, its red, green
    /// and blue summed, keeping its colour; light found at the first surface,
    /// or past the camera's mirrors and clear glass alone, is under the
    /// direct ceiling instead; and what is taken off is counted.
    #[test]
    fn indirect_light_is_clamped_as_cycles_clamps_it() {
        use crate::spectral::Rgb;
        let config = IntegratorConfig { clamp_indirect: Some(10.0), clamp_direct: None, ..IntegratorConfig::default() };
        let bright = Spectrum { r: 12.0, g: 6.0, b: 2.0 };
        let mut clamped = 0.0;
        let kept = clamp_light(&Rgb, bright, light_ceiling(&config, false, 1, 1.0), &mut clamped);
        assert!((kept.r + kept.g + kept.b - 10.0).abs() < 1e-4, "{kept:?} sums to more than the ceiling");
        assert!((kept.r / kept.g - 2.0).abs() < 1e-4 && (kept.g / kept.b - 3.0).abs() < 1e-4, "{kept:?} changed colour");
        assert!((clamped - (bright.luminance() - kept.luminance())).abs() < 1e-4, "counted {clamped}");
        for (chain, found_at) in [(false, 0), (true, 3)] {
            let mut none = 0.0;
            assert_eq!(clamp_light(&Rgb, bright, light_ceiling(&config, chain, found_at, 1.0), &mut none), bright);
            assert_eq!(none, 0.0);
        }
        let dim = Spectrum::splat(3.0);
        assert_eq!(clamp_light(&Rgb, dim, light_ceiling(&config, false, 2, 1.0), &mut clamped), dim);
    }

    /// Russian roulette leaves what the clamps take as it is: a grey ball
    /// on a grey floor under a bright sky, its light found in the bounces
    /// between them clamped, is as bright with the roulette from the first
    /// bounce as without it. Judged with what the roulette scales its
    /// survivors up by, those were clamped as the brightest paths, and the
    /// roulette took a third of the clamped light off.
    #[test]
    fn russian_roulette_leaves_what_the_clamps_take_unchanged() {
        let grey = Material::diffuse(Spectrum::splat(0.5));
        let scene = SceneSnapshot::new(Vec::new(), Vec::new(), vec![grey], Arc::new(Environment::uniform(Spectrum::splat(4.0))));
        let intersector = AnalyticIntersector::new(scene)
            .with_sphere(Sphere::new(vec3(0.0, 1.0, 0.0), 1.0, tequila_core::ids::MaterialId(0)))
            .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
        let mean = |roulette_from: u32| {
            let config = IntegratorConfig {
                clamp_indirect: Some(1.0),
                clamp_direct: None,
                russian_roulette_start_bounce: roulette_from,
                regularization_start_bounce: u32::MAX,
                ..IntegratorConfig::product()
            };
            let samples = 1u32 << 15;
            let mut sum = 0.0f64;
            for i in 0..samples {
                let mut sampler = Sampler::new(0, 0, i, 7);
                // The ball's underside, which sees the floor.
                let ray = Ray::new(vec3(0.0, 0.3, 3.0), vec3(0.0, 0.0, -1.0));
                sum += f64::from(trace_path(&intersector, &config, ray, Vec2::ZERO, &mut sampler).radiance.luminance());
            }
            sum / f64::from(samples)
        };
        let (without, with) = (mean(u32::MAX), mean(1));
        assert!((with / without - 1.0).abs() < 0.03, "clamped, {with:.4} with the roulette from the first bounce, {without:.4} without it");
    }

    /// Drawing only the sky a surface faces (`Environment::sample_facing`)
    /// is a way of drawing the same light: a matte ball under a sky of
    /// narrow bright strips and a dim rest, seen from all round, gathers the
    /// same light either way, with a quarter of the variance.
    #[test]
    fn drawing_the_sky_a_surface_faces_gathers_the_same_light() {
        use tequila_texture::image::{ColorSpace, Image};
        let (w, h) = (256usize, 128usize);
        let mut data = vec![0.05f32; w * h * 3];
        for y in 10..100 {
            for x in (70..76).chain(180..186) {
                for c in 0..3 {
                    data[(y * w + x) * 3 + c] = 30.0;
                }
            }
        }
        let env = Environment::new(Arc::new(Image { width: w, height: h, channels: 3, data, color_space: ColorSpace::LinearSrgb }), 1.0);
        let material = Material { base_weight: 1.0, base_color: Spectrum::splat(0.5), specular_weight: 0.0, ..Material::default() };
        let scene = SceneSnapshot::new(Vec::new(), Vec::new(), vec![material], Arc::new(env));
        let intersector = AnalyticIntersector::new(scene).with_sphere(Sphere::new(Vec3::ZERO, 1.0, tequila_core::ids::MaterialId(0)));
        let config = IntegratorConfig { max_bounces: 1, ..IntegratorConfig::default() };
        let gather = |whole: bool| {
            WHOLE_SKY.with(|x| x.set(whole));
            let n = 400_000u32;
            let (mut s1, mut s2) = (0.0f64, 0.0f64);
            for i in 0..n {
                let mut sampler = Sampler::new(i % 97, i / 97, i, 5);
                let a = ((i as f64 * 0.6180339887) % 1.0) as f32 * std::f32::consts::TAU;
                let b = ((i as f64 * 0.7548776662) % 1.0) as f32 * 2.0 - 1.0;
                let dir = vec3((1.0 - b * b).sqrt() * a.cos(), b, (1.0 - b * b).sqrt() * a.sin());
                let v = trace_path(&intersector, &config, Ray::new(dir * 4.0, -dir), Vec2::ZERO, &mut sampler).radiance.luminance() as f64;
                s1 += v;
                s2 += v * v;
            }
            WHOLE_SKY.with(|x| x.set(false));
            let mean = s1 / n as f64;
            (mean, (s2 / n as f64 - mean * mean) / n as f64)
        };
        let ((facing, facing_var), (whole, whole_var)) = (gather(false), gather(true));
        let spread = (facing_var + whole_var).sqrt();
        assert!((facing - whole).abs() < 4.0 * spread, "facing {facing:.5}, whole sky {whole:.5}, spread {spread:.5}");
        assert!(facing_var < 0.5 * whole_var, "facing variance {facing_var:.3e} against the whole sky's {whole_var:.3e}");
    }

    /// A guided walk (`WalkGuide`) is a way of drawing the same walk: a
    /// coloured translucent ball in a white furnace returns the same light
    /// guided or not, within the noise of either.
    #[test]
    fn guided_and_unguided_walks_return_the_same_light() {
        let config = IntegratorConfig {
            max_bounces: 64,
            max_transmission_bounces: 64,
            ..IntegratorConfig::default()
        };
        let material = Material {
            subsurface_weight: 1.0,
            subsurface_color: Spectrum { r: 0.9, g: 0.6, b: 0.3 },
            subsurface_radius: Spectrum::splat(0.3),
            base_weight: 1.0,
            specular_weight: 0.0,
            ..Material::default()
        };
        let intersector = white_furnace_scene(material);
        let samples = 40_000;
        let guided = average_radiance(&intersector, &config, samples);
        UNGUIDED_WALKS.with(|u| u.set(true));
        let unguided = average_radiance(&intersector, &config, samples);
        UNGUIDED_WALKS.with(|u| u.set(false));
        for (name, a, b) in [("red", guided.r, unguided.r), ("green", guided.g, unguided.g), ("blue", guided.b, unguided.b)] {
            assert!((a - b).abs() < 0.03 * b.max(0.05), "{name}: guided {a:.4}, unguided {b:.4}");
        }
    }

    #[test]
    fn zz_guided_study() {
        let config = IntegratorConfig { max_bounces: 64, max_transmission_bounces: 64, ..IntegratorConfig::default() };
        for (colour, radius) in [(Spectrum { r: 0.9, g: 0.6, b: 0.3 }, 0.3f32), (Spectrum::splat(0.95), 0.3), (Spectrum::splat(0.8), 0.05), (Spectrum::splat(0.99), 1.0)] {
            let material = Material { subsurface_weight: 1.0, subsurface_color: colour, subsurface_radius: Spectrum::splat(radius), base_weight: 1.0, specular_weight: 0.0, ..Material::default() };
            let intersector = white_furnace_scene(material);
            for unguided in [false, true] {
                UNGUIDED_WALKS.with(|u| u.set(unguided));
                let n = 40_000u32;
                let (mut s1, mut s2) = (0.0f64, 0.0f64);
                let t0 = std::time::Instant::now();
                for i in 0..n {
                    let mut sampler = Sampler::new(0, 0, i, 7);
                    let ray = Ray::new(vec3(0.0, 0.0, 4.0), vec3(0.0, 0.0, -1.0));
                    let v = trace_path(&intersector, &config, ray, Vec2::ZERO, &mut sampler).radiance.luminance() as f64;
                    s1 += v; s2 += v * v;
                }
                let mean = s1 / n as f64; let var = s2 / n as f64 - mean * mean;
                eprintln!("colour {:?} radius {radius} {}: mean {mean:.4} sd/sample {:.4} se {:.5} time {:.2}s", (colour.r, colour.g, colour.b), if unguided { "unguided" } else { "guided  " }, var.sqrt(), (var / n as f64).sqrt(), t0.elapsed().as_secs_f64());
            }
            UNGUIDED_WALKS.with(|u| u.set(false));
        }
    }

    /// The integrator's own white furnace: a white object inside a uniform
    /// environment of radiance 1 must be indistinguishable from the
    /// background. Any energy the transport loop loses or invents shows up
    /// here as a visible silhouette.
    ///
    /// This is a stronger statement than the per-lobe furnace tests: it
    /// exercises MIS weighting, Russian roulette compensation, the shading
    /// -normal guard, and the throughput bookkeeping all at once.
    #[test]
    fn white_furnace_holds_through_the_full_transport_loop() {
        let config = IntegratorConfig {
            max_bounces: 40,
            russian_roulette_start_bounce: 3,
            // Regularization is a deliberate bias; it must be off for a test
            // that asserts exact energy conservation.
            regularization_start_bounce: u32::MAX,
            ..IntegratorConfig::product()
        };
        // One per lobe configuration the stack can build, rather than the
        // same diffuse twice: a white furnace only proves what it is pointed
        // at, and layering is where §3.1 says energy is most often lost.
        let cases: [(&str, Material); 15] = [
            ("diffuse", Material::diffuse(Spectrum::ONE)),
            // Transmission was not covered here, and it is the configuration
            // that loses energy most easily: every vertex is a Fresnel split
            // and a refraction, and a sphere sends paths round the inside of
            // itself many times before they leave.
            ("clear glass", Material {
                transmission_weight: 1.0,
                transmission_color: Spectrum::ONE,
                transmission_depth: 0.0,
                geometry_thin_walled: false,
                specular_weight: 1.0,
                specular_roughness: 0.0,
                specular_ior: 1.5,
                base_weight: 1.0,
                base_color: Spectrum::ONE,
                ..Material::default()
            }),
            ("glass at ior 1", Material {
                transmission_weight: 1.0,
                transmission_color: Spectrum::ONE,
                transmission_depth: 0.0,
                geometry_thin_walled: false,
                specular_weight: 1.0,
                specular_roughness: 0.0,
                specular_ior: 1.0,
                base_weight: 1.0,
                base_color: Spectrum::ONE,
                ..Material::default()
            }),
            ("thin glass", Material {
                transmission_weight: 1.0,
                transmission_color: Spectrum::ONE,
                transmission_depth: 0.0,
                geometry_thin_walled: true,
                specular_weight: 1.0,
                specular_roughness: 0.0,
                specular_ior: 1.5,
                base_weight: 1.0,
                base_color: Spectrum::ONE,
                ..Material::default()
            }),
            // Rough enough to be a real test. At 0.3 a broken transmissive
            // path loses a couple of percent and can hide under a tolerance;
            // at 0.6 it loses a fifth of the light and cannot.
            ("rough glass", Material {
                transmission_weight: 1.0,
                transmission_color: Spectrum::ONE,
                transmission_depth: 0.0,
                geometry_thin_walled: false,
                specular_weight: 1.0,
                specular_roughness: 0.6,
                specular_ior: 1.5,
                base_weight: 1.0,
                base_color: Spectrum::ONE,
                ..Material::default()
            }),
            // A rough *shell* is the sharpest case of the lot: its
            // transmitted lobe is spread across the whole far hemisphere, so
            // it is the one most of whose light sits where next-event
            // estimation has to be willing to look.
            ("rough thin glass", Material {
                transmission_weight: 1.0,
                transmission_color: Spectrum::ONE,
                transmission_depth: 0.0,
                geometry_thin_walled: true,
                specular_weight: 1.0,
                specular_roughness: 0.6,
                specular_ior: 1.5,
                base_weight: 1.0,
                base_color: Spectrum::ONE,
                ..Material::default()
            }),
            // Fuzz was not covered here either, and it is the layer that
            // was most recently found inventing light: the sheen lobe
            // reflected up to 2.45 of what fell on it, for as long as the
            // catalog has had a Velvet in it. A furnace case is the check
            // that would have caught it at the transport level — and one at
            // a *tight* roughness is the one that would, because the excess
            // only appears below about 0.1 and no shipped preset goes there.
            ("velvet", Material {
                fuzz_weight: 1.0,
                fuzz_color: Spectrum::ONE,
                fuzz_roughness: 0.3,
                base_weight: 1.0,
                base_color: Spectrum::ONE,
                specular_weight: 0.0,
                ..Material::default()
            }),
            ("tight velvet", Material {
                fuzz_weight: 1.0,
                fuzz_color: Spectrum::ONE,
                fuzz_roughness: 0.05,
                base_weight: 1.0,
                base_color: Spectrum::ONE,
                specular_weight: 0.0,
                ..Material::default()
            }),
            // Anisotropy, which looks up isotropic energy tables with the
            // geometric mean of its two roughnesses. At 0.7 that proxy is
            // good to about a percent; `tequila-materials` carries the
            // measured surface of where it stops being good, which is why
            // the extreme end is pinned there rather than here.
            ("aniso metal", {
                let mut m = Material::metal(metals::ALUMINIUM, 0.3);
                m.metal_ior = ComplexIor {
                    n: Spectrum::splat(1.0),
                    k: Spectrum::splat(1e6),
                };
                m.specular_roughness_anisotropy = 0.7;
                m
            }),
            // Subsurface stands in as tinted diffuse until §6.4's random
            // walk lands. That makes this case a check that the stand-in is
            // at least energy-honest, and a tripwire for the day the real
            // transport replaces it.
            ("subsurface", Material {
                subsurface_weight: 1.0,
                subsurface_color: Spectrum::ONE,
                base_weight: 1.0,
                base_color: Spectrum::ONE,
                specular_weight: 0.0,
                ..Material::default()
            }),
            // A film over a perfect mirror must still be a perfect mirror:
            // interference moves energy between wavelengths and does not
            // make or lose any. Cheap, and it is the only transport-level
            // check the thin film has.
            ("film on metal", {
                let mut m = Material::metal(metals::ALUMINIUM, 0.2);
                m.metal_ior = ComplexIor {
                    n: Spectrum::splat(1.0),
                    k: Spectrum::splat(1e6),
                };
                m.thin_film_weight = 1.0;
                m.thin_film_thickness = 300.0;
                m.thin_film_ior = 2.0;
                m
            }),
            // Clearcoat over metal — car paint, and the most common
            // material in product rendering after plastic. It *invents*
            // three and a half percent, which is the same defect as the
            // velvet allowance below seen from the other side: the coat's
            // trapped-light gain assumes the substrate returns everything,
            // and over a mirror it very nearly does. Written down here
            // rather than left out of the furnace, because a case that is
            // not run is a case nobody is measuring.
            ("coated metal", {
                let mut m = Material::metal(metals::ALUMINIUM, 0.3);
                m.metal_ior = ComplexIor {
                    n: Spectrum::splat(1.0),
                    k: Spectrum::splat(1e6),
                };
                m.coat_weight = 1.0;
                m.coat_color = Spectrum::ONE;
                m
            }),
            ("plastic", Material::plastic(Spectrum::ONE, 0.4)),
            ("white metal", {
                let mut m = Material::metal(metals::ALUMINIUM, 0.3);
                m.metal_ior = ComplexIor {
                    n: Spectrum::splat(1.0),
                    k: Spectrum::splat(1e6),
                };
                m
            }),
            ("coated plastic", Material {
                coat_weight: 1.0,
                coat_color: Spectrum::ONE,
                ..Material::plastic(Spectrum::ONE, 0.4)
            }),
        ];
        let mut bad = Vec::new();
        for (name, material) in cases {
            let intersector = white_furnace_scene(material.clone());
            let result = average_radiance(&intersector, &config, 20_000);
            // Printed rather than only asserted on: when this test fails it
            // is usually one case that moved, and the eight numbers side by
            // side say which part of the stack to look at.
            println!("  {name:18} furnace = {:.4}", result.g);
            // One tolerance for all fifteen. The three cases that used to
            // carry written-down allowances — velvet and tight velvet too
            // dark, coated metal too bright — were all
            // `OpenPbrBsdf::attenuation` composing the layers by multiplying
            // independent per-layer factors, each one assuming everything
            // beneath it returned all of the light. That function now
            // composes the stack recursively and all three land at one, so
            // there is nothing left for an allowance to hold open.
            let tolerance = 0.02;
            if (result.g - 1.0).abs() >= tolerance {
                bad.push(format!("{name} = {:.4}", result.g));
            }
        }
        assert!(
            bad.is_empty(),
            "a white object in a uniform environment of radiance 1 must be \
             invisible; these lost or invented energy: {bad:?}"
        );
    }

    /// Next-event estimation and BSDF sampling must converge to the same
    /// image, and so must their MIS combination (`docs/05` §3.3). Disagreement
    /// localizes a weighting bug immediately.
    #[test]
    fn nee_bsdf_and_mis_agree() {
        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![Material::plastic(Spectrum::splat(0.6), 0.35)],
            Arc::new(Environment::uniform(Spectrum::splat(0.7))),
        );
        let intersector = AnalyticIntersector::new(scene).with_plane(Plane::new(
            Vec3::ZERO,
            Vec3::Y,
            tequila_core::ids::MaterialId(0),
        ));

        let mut config = IntegratorConfig::product();
        config.max_bounces = 4;

        // MIS (both strategies).
        let mis = {
            let mut sum = Spectrum::ZERO;
            let n = 40_000;
            for i in 0..n {
                let mut s = Sampler::new(1, 1, i, 11);
                let ray = Ray::new(vec3(0.0, 1.0, 0.0), vec3(0.3, -0.8, 0.2).normalize());
                sum += trace_path(&intersector, &config, ray, Vec2::ZERO, &mut s).radiance;
            }
            sum / n as f32
        };

        // BSDF sampling only: with NEE disabled the emitter is found purely by
        // scattering, and the MIS weight collapses to 1 because there is no
        // counterpart strategy.
        let bsdf_only = {
            let mut c = config.clone();
            c.direct_lighting = false;
            let mut sum = Spectrum::ZERO;
            let n = 40_000;
            for i in 0..n {
                let mut s = Sampler::new(1, 1, i, 11);
                let ray = Ray::new(vec3(0.0, 1.0, 0.0), vec3(0.3, -0.8, 0.2).normalize());
                sum += trace_path(&intersector, &c, ray, Vec2::ZERO, &mut s).radiance;
            }
            sum / n as f32
        };

        let relative = (mis.g - bsdf_only.g).abs() / bsdf_only.g.max(1e-6);
        assert!(
            relative < 0.02,
            "MIS {} disagrees with BSDF-only {}",
            mis.g,
            bsdf_only.g
        );
    }

    /// A shadowing object must darken what is behind it.
    ///
    /// The occluder is **black**, deliberately. A grey one would both block
    /// the sky and bounce light back, so the measurement would confound
    /// shadowing with inter-reflection and could only support a weak
    /// assertion. With a black occluder the entire difference is shadowing,
    /// and the expected magnitude can be predicted: a sphere of radius 1 whose
    /// centre is 1.2 above the shading point subtends a half-angle of
    /// `asin(1/1.2)`, and a cone of half-angle `a` covers `sin^2(a)` of the
    /// cosine-weighted hemisphere — about 69% of the incoming light.
    #[test]
    fn occluders_cast_shadows() {
        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![
                Material::diffuse(Spectrum::splat(0.8)),
                Material::diffuse(Spectrum::ZERO),
            ],
            Arc::new(Environment::uniform(Spectrum::ONE)),
        );
        let ground = tequila_core::ids::MaterialId(0);
        let black = tequila_core::ids::MaterialId(1);

        let open = AnalyticIntersector::new(scene.clone()).with_plane(Plane::new(
            Vec3::ZERO,
            Vec3::Y,
            ground,
        ));
        let shadowed = AnalyticIntersector::new(scene)
            .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, ground))
            .with_sphere(Sphere::new(vec3(0.0, 1.2, 0.0), 1.0, black));

        let config = IntegratorConfig::product();
        let measure = |i: &AnalyticIntersector| {
            let mut sum = Spectrum::ZERO;
            let n = 20_000;
            for k in 0..n {
                let mut s = Sampler::new(2, 2, k, 13);
                // Approach the origin almost horizontally, so the view ray
                // passes well clear of the occluder overhead. A 45-degree
                // approach would strike the sphere itself and measure nothing
                // but the occluder. A Lambertian surface looks the same from
                // any angle, so the grazing view costs the test nothing.
                let ray = Ray::new(vec3(10.0, 0.5, 0.0), vec3(-10.0, -0.5, 0.0).normalize());
                sum += trace_path(i, &config, ray, Vec2::ZERO, &mut s).radiance;
            }
            (sum / n as f32).g
        };

        let lit = measure(&open);
        let dark = measure(&shadowed);
        let blocked_fraction = 1.0 - dark / lit;
        let expected = (1.0f32 / 1.2).powi(2); // sin^2 of the half-angle

        assert!(
            (blocked_fraction - expected).abs() < 0.1,
            "occluder blocked {blocked_fraction:.3} of the light, geometry predicts \
             {expected:.3} (lit {lit}, shadowed {dark})"
        );
        assert!(
            dark > 0.0,
            "shadow is totally black; ambient light was lost"
        );
    }

    /// A part with its shadow switched off lets a shadow ray through, by
    /// either road: `occluded` in an ordinary scene, and the cutout walk —
    /// which finds surfaces with `intersect`, and so meets every part — once
    /// any material in the scene is a cutout.
    #[test]
    fn a_part_that_casts_no_shadow_lets_the_light_through() {
        let through = |casts_shadows: bool, cutouts: bool| {
            let mut part = crate::scene::Instance::new(
                tequila_core::ids::InstanceId(0),
                tequila_core::ids::MeshId(0),
                tequila_core::ids::MaterialId(0),
            );
            part.casts_shadows = casts_shadows;
            let mut materials = vec![Material::diffuse(Spectrum::splat(0.5))];
            if cutouts {
                // On nothing; a cutout anywhere is what sends shadow rays
                // down the walk.
                materials.push(Material {
                    geometry_opacity: 0.5,
                    ..Material::default()
                });
            }
            let scene = SceneSnapshot::new(
                Vec::new(),
                vec![part],
                materials,
                Arc::new(Environment::uniform(Spectrum::ONE)),
            );
            assert_eq!(scene.has_cutouts(), cutouts);
            let intersector = AnalyticIntersector::new(scene).with_sphere(Sphere::new(
                Vec3::ZERO,
                1.0,
                tequila_core::ids::MaterialId(0),
            ));
            shadow_transmittance(
                &intersector,
                ShadowGlass::Clear,
                vec3(0.0, 5.0, 0.0),
                -Vec3::Y,
                vec3(0.0, -5.0, 0.0),
                Vec3::Y,
                &LightLinks::All,
            )
        };
        for cutouts in [false, true] {
            assert_eq!(through(true, cutouts), Spectrum::ZERO, "an opaque part let light by (cutouts: {cutouts})");
            assert_eq!(
                through(false, cutouts),
                Spectrum::ONE,
                "a part that casts no shadow still blocked the light (cutouts: {cutouts})"
            );
        }
    }

    /// Clear glass lets a light sample by, tinted and less what its two faces
    /// reflect, unless the caustics pass is carrying that light instead;
    /// frosted glass and plain plastic stay solid to it.
    #[test]
    fn clear_glass_lets_a_shadow_ray_through() {
        let through = |material: Material, glass: bool| {
            let scene = SceneSnapshot::new(
                Vec::new(),
                vec![crate::scene::Instance::new(
                    tequila_core::ids::InstanceId(0),
                    tequila_core::ids::MeshId(0),
                    tequila_core::ids::MaterialId(0),
                )],
                vec![material],
                Arc::new(Environment::uniform(Spectrum::ONE)),
            );
            let intersector = AnalyticIntersector::new(scene).with_sphere(Sphere::new(
                Vec3::ZERO,
                1.0,
                tequila_core::ids::MaterialId(0),
            ));
            shadow_transmittance(
                &intersector,
                if glass { ShadowGlass::Clear } else { ShadowGlass::Solid },
                vec3(0.0, 5.0, 0.0),
                -Vec3::Y,
                vec3(0.0, -5.0, 0.0),
                Vec3::Y,
                &LightLinks::All,
            )
        };
        let clear = Material {
            transmission_color: Spectrum::ONE,
            transmission_depth: 0.0,
            ..Material::preset(tequila_materials::material_type::MaterialType::GlassSolid)
        };
        // Head on, each face of 1.5 glass reflects 4%.
        let passed = through(clear.clone(), true);
        let expected = 0.96f32 * 0.96;
        assert!((passed.g - expected).abs() < 2e-3, "clear glass passed {passed:?}, not {expected}");
        assert_eq!(through(clear.clone(), false), Spectrum::ZERO, "glass let light by beside the caustics pass");

        // Tinted at the surface, the colour once in and out again.
        let green = Material { transmission_color: Spectrum { r: 0.25, g: 1.0, b: 0.25 }, ..clear.clone() };
        let tinted = through(green, true);
        assert!((tinted.r - 0.25 * expected).abs() < 2e-3 && (tinted.g - expected).abs() < 2e-3, "tinted glass passed {tinted:?}");

        // A volume absorbs across the ball's diameter, 2: its colour at
        // depth 1, squared.
        let deep = Material { transmission_color: Spectrum::splat(0.5), transmission_depth: 1.0, ..clear.clone() };
        let absorbed = through(deep, true);
        assert!((absorbed.g - 0.25 * expected).abs() < 3e-3, "a volume of glass passed {absorbed:?}");

        let frosted = Material { specular_roughness: 0.4, ..clear };
        assert_eq!(through(frosted, true), Spectrum::ZERO, "frosted glass let light straight through");
        assert_eq!(through(Material::diffuse(Spectrum::splat(0.5)), true), Spectrum::ZERO, "plastic let light by");
    }

    /// A shadow ray through clear glass carries on from just past each face,
    /// not a tenth of a millimetre on: a print 2 µm off the front of a lens
    /// 0.3 mm thick, near the world's origin as a product's is, shades the
    /// mask behind the lens.
    #[test]
    fn a_print_just_past_clear_glass_still_casts_its_shadow() {
        use tequila_core::ids::{InstanceId, MaterialId, MeshId};
        let lit = |printed: bool| {
            let lens = Material {
                transmission_color: Spectrum::ONE,
                geometry_thin_walled: true,
                ..Material::preset(tequila_materials::material_type::MaterialType::GlassSolid)
            };
            let instances = (0..3).map(|i| crate::scene::Instance::new(InstanceId(i), MeshId(0), MaterialId(i.min(1)))).collect();
            let materials = vec![lens, Material::diffuse(Spectrum::splat(0.1))];
            let scene = SceneSnapshot::new(Vec::new(), instances, materials, Arc::new(Environment::uniform(Spectrum::ONE)));
            let mut intersector = AnalyticIntersector::new(scene)
                .with_plane(Plane::new(vec3(0.0, 0.1, -0.0003), -Vec3::Z, MaterialId(0)))
                .with_plane(Plane::new(vec3(0.0, 0.1, 0.0), Vec3::Z, MaterialId(0)));
            if printed {
                intersector = intersector.with_plane(Plane::new(vec3(0.0, 0.1, 2e-6), Vec3::Z, MaterialId(1)));
            }
            // From the mask 4 µm behind the lens, to a lamp in front of it.
            let (mask, lamp) = (vec3(0.01, 0.1, -0.000304), vec3(0.01, 0.1, 1.0));
            shadow_transmittance(&intersector, ShadowGlass::Clear, mask, Vec3::Z, lamp, -Vec3::Z, &LightLinks::All)
        };
        let clear = lit(false);
        assert!(clear.g > 0.85, "the lens alone let by {clear:?}");
        assert_eq!(lit(true), Spectrum::ZERO, "the print on the lens cast no shadow");
    }

    /// Black glass the camera sees in a white sky shows the sky's
    /// reflection, its Fresnel share of it, in every sample: the camera's
    /// path is split there rather than choosing at random between the
    /// reflection and the dark, which left a few white specks on black.
    #[test]
    fn the_first_glass_the_camera_sees_is_split_not_gambled() {
        let black = Material {
            transmission_color: Spectrum::ZERO,
            transmission_depth: 0.0,
            ..Material::preset(tequila_materials::material_type::MaterialType::Glass)
        };
        let scene = SceneSnapshot::new(Vec::new(), Vec::new(), vec![black], Arc::new(Environment::uniform(Spectrum::ONE)));
        let intersector = AnalyticIntersector::new(scene).with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
        let angle = 60f32.to_radians();
        let ray = Ray::new(vec3(0.0, 1.0, 0.0), vec3(angle.sin(), -angle.cos(), 0.0));
        let expected = tequila_materials::fresnel::dielectric(angle.cos(), 1.5);
        for i in 0..64 {
            let mut sampler = Sampler::new(2, 3, i, 5);
            let seen = trace_path(&intersector, &IntegratorConfig::product(), ray, Vec2::ZERO, &mut sampler).radiance;
            assert!((seen.g - expected).abs() < 1e-4, "sample {i} saw {}, not the reflection's {expected}", seen.g);
        }
    }

    /// Light into a medium passes what casts no shadow too, or smoke under a
    /// softbox sits in the shadow of the panel the camera sees it as.
    #[test]
    fn light_reaches_into_a_medium_past_a_part_that_casts_no_shadow() {
        let reaches = |casts_shadows: bool| {
            let instance = |i: u32| {
                crate::scene::Instance::new(
                    InstanceId(i),
                    tequila_core::ids::MeshId(0),
                    tequila_core::ids::MaterialId(0),
                )
            };
            let mut panel = instance(1);
            panel.casts_shadows = casts_shadows;
            let scene = SceneSnapshot::new(
                Vec::new(),
                vec![instance(0), panel],
                vec![Material::default()],
                Arc::new(Environment::uniform(Spectrum::ONE)),
            );
            // The medium round the origin, and the part above it.
            let intersector = AnalyticIntersector::new(scene)
                .with_sphere(Sphere::new(Vec3::ZERO, 1.0, tequila_core::ids::MaterialId(0)))
                .with_sphere(Sphere::new(vec3(0.0, 3.0, 0.0), 0.5, tequila_core::ids::MaterialId(0)));
            let clear = tequila_materials::openpbr::SubsurfaceMedium {
                extinction: Spectrum::ZERO,
                albedo: Spectrum::ONE,
                anisotropy: 0.0,
            };
            medium_transmittance(
                &intersector,
                Vec3::ZERO,
                Vec3::Y,
                10.0,
                InstanceId(0),
                &clear,
                None,
                &mut Sampler::new(0, 0, 0, 1),
                &LightLinks::All,
            )
        };
        assert_eq!(reaches(true), Spectrum::ZERO, "a part that casts shadows let light by");
        assert_eq!(reaches(false), Spectrum::ONE, "a part that casts no shadow still blocked the light");
    }

    /// Radiance must rise monotonically and converge as the bounce limit
    /// rises (`docs/05` §3.3): each extra bounce can only add light.
    #[test]
    fn radiance_converges_as_bounces_increase() {
        // A sphere resting on a plane: the two surfaces see each other, so
        // each extra bounce adds a measurable amount of inter-reflected light.
        // A lone convex object would show no change at all, because there is
        // nothing for it to bounce light off.
        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![Material::diffuse(Spectrum::splat(0.85))],
            Arc::new(Environment::uniform(Spectrum::ONE)),
        );
        let material = tequila_core::ids::MaterialId(0);
        let intersector = AnalyticIntersector::new(scene)
            .with_sphere(Sphere::new(vec3(0.0, 1.0, 0.0), 1.0, material))
            .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, material));
        let mut previous = 0.0f32;
        let mut values = Vec::new();
        for max_bounces in [1u32, 2, 4, 8, 16] {
            let config = IntegratorConfig {
                max_bounces,
                regularization_start_bounce: u32::MAX,
                ..IntegratorConfig::product()
            };
            let v = {
                let mut sum = Spectrum::ZERO;
                let n = 8_000;
                for i in 0..n {
                    let mut s = Sampler::new(0, 0, i, 7);
                    // Look into the crevice where the sphere meets the plane,
                    // which is where inter-reflection is strongest.
                    let ray = Ray::new(vec3(0.0, 0.35, 3.0), vec3(0.0, -0.08, -1.0).normalize());
                    sum += trace_path(&intersector, &config, ray, Vec2::ZERO, &mut s).radiance;
                }
                (sum / n as f32).g
            };
            assert!(
                v >= previous - 1e-3,
                "radiance fell from {previous} to {v} at {max_bounces} bounces"
            );
            previous = v;
            values.push(v);
        }
        // Converged: the last step must add far less than the first.
        let first_step = values[1] - values[0];
        let last_step = values[4] - values[3];
        assert!(
            last_step < first_step * 0.25,
            "not converging: steps {first_step} then {last_step}"
        );
    }

    #[test]
    fn escaped_rays_are_flagged_and_carry_the_background() {
        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![Material::default()],
            Arc::new(Environment::uniform(Spectrum::splat(2.0))),
        );
        let intersector = AnalyticIntersector::new(scene);
        let mut s = Sampler::new(0, 0, 0, 1);
        let r = trace_path(
            &intersector,
            &IntegratorConfig::product(),
            Ray::new(Vec3::ZERO, Vec3::Y),
            Vec2::ZERO,
            &mut s,
        );
        assert!(r.escaped);
        assert!(r.depth.is_infinite());
        assert!((r.radiance.g - 2.0).abs() < 1e-4);
        // All of it background, which an image with alpha leaves out.
        assert!((r.background.g - 2.0).abs() < 1e-4, "{:?}", r.background);
    }

    /// Denoiser guides must come from the first *non-specular* vertex, so that
    /// a mirror reports what it reflects rather than a flat white.
    #[test]
    fn guides_come_from_the_first_diffuse_vertex() {
        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![Material::diffuse(Spectrum {
                r: 0.9,
                g: 0.2,
                b: 0.2,
            })],
            Arc::new(Environment::uniform(Spectrum::ONE)),
        );
        let intersector = AnalyticIntersector::new(scene).with_plane(Plane::new(
            Vec3::ZERO,
            Vec3::Y,
            tequila_core::ids::MaterialId(0),
        ));
        let mut s = Sampler::new(0, 0, 0, 1);
        let r = trace_path(
            &intersector,
            &IntegratorConfig::product(),
            Ray::new(vec3(0.0, 2.0, 0.0), vec3(0.0, -1.0, 0.0)),
            Vec2::ZERO,
            &mut s,
        );
        assert!(
            r.albedo.r > r.albedo.b * 2.0,
            "albedo guide wrong: {:?}",
            r.albedo
        );
        assert!((r.normal - Vec3::Y).length() < 1e-4);
        assert!((r.depth - 2.0).abs() < 1e-3);
    }

    /// Determinism (§4.6): identical inputs must give a bit-identical result.
    #[test]
    fn tracing_is_deterministic() {
        let intersector = white_furnace_scene(Material::plastic(Spectrum::splat(0.5), 0.3));
        let config = IntegratorConfig::product();
        for i in [0u32, 17, 333] {
            let run = || {
                let mut s = Sampler::new(4, 9, i, 21);
                trace_path(
                    &intersector,
                    &config,
                    Ray::new(vec3(0.5, 0.5, 4.0), vec3(0.0, 0.0, -1.0)),
                    Vec2::ZERO,
                    &mut s,
                )
                .radiance
            };
            assert_eq!(run(), run());
        }
    }

    /// Every path must produce finite, non-negative radiance. A single NaN
    /// entering the accumulation buffer poisons that pixel permanently.
    #[test]
    fn radiance_is_always_finite_and_non_negative() {
        let scene = SceneSnapshot::new(
            Vec::new(),
            Vec::new(),
            vec![
                Material::metal(tequila_materials::fresnel::metals::GOLD, 0.0),
                Material::plastic(Spectrum::ONE, 0.0),
            ],
            Arc::new(Environment::uniform(Spectrum::splat(5.0))),
        );
        let intersector = AnalyticIntersector::new(scene)
            .with_sphere(Sphere::new(
                Vec3::ZERO,
                1.0,
                tequila_core::ids::MaterialId(0),
            ))
            .with_plane(Plane::new(
                vec3(0.0, -1.0, 0.0),
                Vec3::Y,
                tequila_core::ids::MaterialId(1),
            ));
        let config = IntegratorConfig::jewelry();
        for i in 0..5_000 {
            let mut s = Sampler::new(i % 31, i % 17, i, 5);
            let jitter = Vec2 {
                x: (i % 23) as f32 / 23.0 - 0.5,
                y: (i % 29) as f32 / 29.0 - 0.5,
            };
            let ray = Ray::new(
                vec3(jitter.x * 3.0, jitter.y * 3.0 + 0.5, 5.0),
                vec3(0.0, 0.0, -1.0),
            );
            let r = trace_path(&intersector, &config, ray, Vec2::ZERO, &mut s);
            assert!(r.radiance.is_finite(), "sample {i}: {:?}", r.radiance);
            assert!(r.radiance.min_component() >= 0.0, "sample {i}");
        }
    }

    /// A shadow-catching floor through the origin with a sphere over it: the
    /// sphere is instance 0 and the floor instance 1, as the analytic
    /// intersector numbers them. A triangle that nothing intersects gives the
    /// scene its size, so a shadow ray towards the sky has a finite end.
    /// A floor seen in a mirror, or through clear glass, has behind it the
    /// sky the mirror shows above the horizon - not the backdrop the camera
    /// sees directly. Here the backdrop (the camera's image) is twice as
    /// bright as the light: a mirror ball's reflection down onto the floor
    /// used to come back with the backdrop's brightness and its reflection up
    /// into the sky with the light's, and through a glass ball that drew a
    /// hard band where the view crossed the horizon.
    #[test]
    fn the_floor_in_a_mirror_shows_the_sky_the_mirror_shows() {
        let mut environment = Environment::uniform(Spectrum::splat(0.5));
        environment.set_camera_image(Some(Arc::new(tequila_texture::Image::constant(16, 8, Vec3::splat(1.0)))));
        let floor = ShadowCatcher { shadows: false, ..ShadowCatcher::default() };
        let size = crate::scene::Mesh::new(vec![vec3(-4.0, 0.0, -4.0), vec3(4.0, 4.0, 4.0), vec3(4.0, 0.0, -4.0)], vec![0, 1, 2]);
        let instances = vec![
            crate::scene::Instance::new(InstanceId(0), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0)),
            crate::scene::Instance::new(InstanceId(1), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0))
                .with_shadow_catcher(floor),
        ];
        let mirror = Material::metal(metals::ALUMINIUM, 0.0);
        let scene = SceneSnapshot::new(vec![Arc::new(size)], instances, vec![mirror], Arc::new(environment));
        let centre = vec3(0.0, 1.0, 0.0);
        let intersector = AnalyticIntersector::new(scene)
            .with_sphere(Sphere::new(centre, 0.5, tequila_core::ids::MaterialId(0)))
            .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));

        // Two camera rays meeting the ball at the same angle, 25 degrees
        // above and below its middle: the same Fresnel, one reflection up
        // into the sky and one down onto the floor.
        let eye = vec3(0.0, 1.0, 5.0);
        let seen = |tilt: f32| {
            let normal = vec3(0.0, tilt.sin(), tilt.cos());
            let ray = Ray::new(eye, (centre + normal * 0.5 - eye).normalize());
            let mut sampler = Sampler::new(1, 1, 0, 0);
            let result = trace_path(&intersector, &IntegratorConfig::product(), ray, Vec2::ZERO, &mut sampler);
            assert_eq!(result.object_id, 0, "the camera ray missed the ball");
            result.radiance.luminance()
        };
        let (sky, floor) = (seen(25f32.to_radians()), seen(-25f32.to_radians()));
        assert!(sky > 0.2, "the ball reflects too little of the sky to compare ({sky:.3})");
        assert!(
            (floor / sky - 1.0).abs() < 0.02,
            "the floor in the mirror came back {floor:.3} against the sky's {sky:.3}: it showed the backdrop \
             the camera sees rather than what the mirror sees beyond it"
        );
    }

    fn catcher_scene(
        environment: Environment,
        lights: Vec<crate::light::Light>,
        sphere: Sphere,
        sphere_material: Material,
    ) -> AnalyticIntersector {
        catcher_scene_with(ShadowCatcher::default(), environment, lights, sphere, sphere_material)
    }

    fn catcher_scene_with(
        catcher: ShadowCatcher,
        environment: Environment,
        lights: Vec<crate::light::Light>,
        sphere: Sphere,
        sphere_material: Material,
    ) -> AnalyticIntersector {
        let size = crate::scene::Mesh::new(
            vec![vec3(-4.0, 0.0, -4.0), vec3(4.0, 4.0, 4.0), vec3(4.0, 0.0, -4.0)],
            vec![0, 1, 2],
        );
        let instances = vec![
            crate::scene::Instance::new(InstanceId(0), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0)),
            crate::scene::Instance::new(InstanceId(1), tequila_core::ids::MeshId(1), tequila_core::ids::MaterialId(0))
                .with_shadow_catcher(catcher),
        ];
        let scene = SceneSnapshot::new(vec![Arc::new(size)], instances, vec![sphere_material], Arc::new(environment))
            .with_lights(Arc::new(crate::light::LightSet::new(lights)));
        AnalyticIntersector::new(scene)
            .with_sphere(sphere)
            .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)))
    }

    /// The share of the light onto the floor at the origin that the scene
    /// blocks, the long way round: a fine grid over the sky, each direction
    /// weighted by the light it brings, and every lamp at its full worth. Of
    /// everything a catcher reports, this is the number it is estimating.
    fn blocked_share(intersector: &AnalyticIntersector) -> f32 {
        let scene = intersector.scene();
        // A step off the floor, as a shadow ray from a hit there starts.
        let floor = tequila_core::math::offset_ray_origin(Vec3::ZERO, Vec3::Y);
        let blocked_towards =
            |direction: Vec3, distance: f32| intersector.occluded(floor, Vec3::Y, direction * distance, -direction);
        let (mut blocked, mut total) = (0.0f64, 0.0f64);
        let (columns, rows) = (1440, 360);
        for row in 0..rows {
            let theta = (row as f32 + 0.5) / rows as f32 * std::f32::consts::FRAC_PI_2;
            for column in 0..columns {
                let phi = (column as f32 + 0.5) / columns as f32 * std::f32::consts::TAU;
                let direction = vec3(theta.sin() * phi.cos(), theta.cos(), theta.sin() * phi.sin());
                let weight = f64::from(scene.environment.radiance(direction).luminance() * theta.cos() * theta.sin());
                total += weight;
                if blocked_towards(direction, 100.0) {
                    blocked += weight;
                }
            }
        }
        // From the grid's sum to irradiance.
        let cell = f64::from(std::f32::consts::FRAC_PI_2 / rows as f32 * std::f32::consts::TAU / columns as f32);
        let (mut blocked, mut total) = (blocked * cell, total * cell);
        for light in scene.lights.lights() {
            let sample = light.sample(Vec3::ZERO, Vec2 { x: 0.5, y: 0.5 }).expect("the lamp lights the floor");
            assert!(sample.is_delta, "the long way round counts a lamp as a point");
            let weight = f64::from(sample.radiance.luminance() * sample.direction.dot(Vec3::Y).max(0.0));
            total += weight;
            if blocked_towards(sample.direction, sample.distance * 0.999) {
                blocked += weight;
            }
        }
        (blocked / total) as f32
    }

    /// The coverage a catcher reports at the origin, averaged over many
    /// samples, and the most any one of them reported.
    fn caught_at_origin(intersector: &AnalyticIntersector) -> (f32, f32) {
        let config = IntegratorConfig { shadows: true, ..IntegratorConfig::product() };
        let n = 24_000u32;
        let (mut sum, mut most) = (0.0f64, 0.0f32);
        for i in 0..n {
            let mut sampler = Sampler::new(3, 5, i, 29);
            // In low from the side, clear of the sphere overhead.
            let ray = Ray::new(vec3(4.0, 1.0, 0.5), vec3(-4.0, -1.0, -0.5).normalize());
            let result = trace_path(intersector, &config, ray, Vec2::ZERO, &mut sampler);
            assert_eq!(result.object_id, 1, "the camera ray missed the floor");
            sum += f64::from(result.coverage);
            most = most.max(result.coverage);
        }
        ((sum / f64::from(n)) as f32, most)
    }

    /// A lamp's shadow under a sky darkens the floor by the lamp's share of
    /// the light, no more. The catcher used to divide one sky sample and one
    /// lamp sample at a time and average the quotients: half the sky samples
    /// fall below the horizon and count for nothing, and with the lamp blocked
    /// each of those reported the floor fully shadowed. The shadow came out
    /// far darker than Cycles'.
    #[test]
    fn a_catcher_darkens_a_lamps_shadow_by_the_lamps_share_of_the_light() {
        let lamp = crate::light::Light::new(crate::light::LightKind::Point(crate::light::PointLight {
            position: vec3(0.0, 4.0, 0.0),
            intensity: Spectrum::splat(10.0),
            radius: 0.0,
        }));
        // The lamp and the sky about equal, so neither hides the other.
        let intersector = catcher_scene(
            Environment::uniform(Spectrum::splat(0.2)),
            vec![lamp],
            Sphere::new(vec3(0.0, 2.0, 0.0), 0.5, tequila_core::ids::MaterialId(0)),
            Material::diffuse(Spectrum::ZERO),
        );
        let expected = blocked_share(&intersector);
        let (caught, most) = caught_at_origin(&intersector);
        assert!(most <= 1.0, "a sample reported more than all of the light blocked: {most}");
        assert!(
            (caught - expected).abs() < 0.02,
            "the catcher reports {caught:.3} of the light blocked; {expected:.3} of it is"
        );
    }

    /// An HDRI's sun, blocked, leaves the floor as dark as the sun's share of
    /// the light says. With one sky sample per estimate, every sample that
    /// fell below the horizon reported the floor unshadowed, and the sun's
    /// shadow came out light: on the bulb, 67 against Cycles' 52.6.
    #[test]
    fn a_catcher_darkens_an_hdri_suns_shadow_by_the_suns_share_of_the_light() {
        let (width, height) = (128usize, 64usize);
        let sky = 0.3f32;
        let mut data = vec![sky; width * height * 3];
        // A sun three texels across, 45 degrees up, worth about three times
        // the rest of the sky on the floor. The ground half of the image is
        // as bright as the sky half, as it is outdoors.
        let (sun_x, sun_y) = (width * 5 / 8, height / 4);
        for y in sun_y - 1..=sun_y + 1 {
            for x in sun_x - 1..=sun_x + 1 {
                data[(y * width + x) * 3..(y * width + x) * 3 + 3].fill(250.0);
            }
        }
        let image = tequila_texture::Image {
            width,
            height,
            channels: 3,
            data,
            color_space: tequila_texture::ColorSpace::LinearSrgb,
        };
        let sun = tequila_core::sampling::equirect_to_direction(Vec2 {
            x: (sun_x as f32 + 0.5) / width as f32,
            y: (sun_y as f32 + 0.5) / height as f32,
        });
        // A black sphere straight towards the sun, wide enough to cover it
        // and its filtered edge.
        let intersector = catcher_scene(
            Environment::new(Arc::new(image), 1.0),
            Vec::new(),
            Sphere::new(sun * 3.0, 1.2, tequila_core::ids::MaterialId(0)),
            Material::diffuse(Spectrum::ZERO),
        );
        let expected = blocked_share(&intersector);
        assert!(expected > 0.6, "the sun is not most of the light: {expected}");
        let (caught, _) = caught_at_origin(&intersector);
        assert!(
            (caught - expected).abs() < 0.02,
            "the catcher reports {caught:.3} of the light blocked; {expected:.3} of it is"
        );
    }

    /// A see-through part casts the shadow its opacity says. Two walls of a
    /// sphere 40% opaque let 36% of the lamp's light through, so the floor
    /// is 64% shadowed. A catcher that called anything under half open fully
    /// blocked rendered it black.
    #[test]
    fn a_see_through_part_casts_a_partial_shadow_on_a_catcher() {
        let lamp = crate::light::Light::new(crate::light::LightKind::Point(crate::light::PointLight {
            position: vec3(0.0, 4.0, 0.0),
            intensity: Spectrum::splat(10.0),
            radius: 0.0,
        }));
        let intersector = catcher_scene(
            Environment::uniform(Spectrum::ZERO),
            vec![lamp],
            Sphere::new(vec3(0.0, 2.0, 0.0), 0.5, tequila_core::ids::MaterialId(0)),
            Material { geometry_opacity: 0.4, ..Material::diffuse(Spectrum::ZERO) },
        );
        assert!(intersector.scene().has_cutouts());
        let (caught, _) = caught_at_origin(&intersector);
        assert!((caught - 0.64).abs() < 0.01, "the floor is {caught:.3} shadowed under a 40%-opaque sphere");
    }

    /// A floor that takes the product's light shows it: a white ball just
    /// over it lightens the shadow under it, a black one does not, and with
    /// the setting off the two cast the same shadow, as they always did.
    /// Under a uniform sky a white diffuse ball sends the floor less than
    /// the sky it hides, so the floor stays darker than in the open: the
    /// light is not counted twice.
    #[test]
    fn a_floor_shows_the_light_a_white_part_sends_onto_it() {
        let floor = |albedo: f32, product_light: bool| -> f32 {
            let intersector = catcher_scene_with(
                ShadowCatcher { product_light, ..ShadowCatcher::default() },
                Environment::uniform(Spectrum::ONE),
                Vec::new(),
                Sphere::new(vec3(0.0, 0.6, 0.0), 0.5, tequila_core::ids::MaterialId(0)),
                Material::diffuse(Spectrum::splat(albedo)),
            );
            let config = IntegratorConfig { shadows: true, ..IntegratorConfig::product() };
            let n = 6_000u32;
            let mut sum = 0.0f64;
            for i in 0..n {
                let mut sampler = Sampler::new(3, 5, i, 29);
                let ray = Ray::new(vec3(4.0, 1.0, 0.5), vec3(-4.0, -1.0, -0.5).normalize());
                let result = trace_path(&intersector, &config, ray, Vec2::ZERO, &mut sampler);
                assert_eq!(result.object_id, 1, "the camera ray missed the floor");
                sum += f64::from(result.radiance.luminance());
            }
            (sum / f64::from(n)) as f32
        };
        let (black_off, black_on) = (floor(0.0, false), floor(0.0, true));
        let (white_off, white_on) = (floor(0.9, false), floor(0.9, true));
        assert!(black_off < 0.8, "the ball casts too little shadow to test with: {black_off:.3}");
        assert!((black_on - black_off).abs() < 0.01, "a black ball lit the floor: {black_off:.3} to {black_on:.3}");
        assert!((white_off - black_off).abs() < 0.01, "with the setting off a white ball lit the floor: {white_off:.3}");
        assert!(white_on > white_off + 0.1, "a white ball sent the floor too little: {white_off:.3} to {white_on:.3}");
        assert!(white_on < 1.0, "the floor under a white ball came out brighter than in the open: {white_on:.3}");
    }

    fn mirrored(normal: Vec3, wo: Vec3) -> Vec3 {
        normal * (2.0 * normal.dot(wo)) - wo
    }

    /// Seen at a grazing angle, a coarse mesh's smoothed normal - leaning
    /// away from the view - reflects the view into the triangle, and the
    /// path ends black: the dark line along every facet at a curved rim.
    /// Turned, it reflects a hundredth above the surface, as Cycles has it.
    #[test]
    fn a_grazing_reflection_off_a_smoothed_facet_stays_above_it() {
        let geometric = vec3(0.0, 0.0, 1.0);
        let wo = vec3(0.99, 0.0, 0.05).normalize();
        let smoothed = vec3(-0.3, 0.0, 1.0).normalize();
        assert!(mirrored(smoothed, wo).dot(geometric) < 0.0, "the case has to reflect into the surface");

        let turned = valid_for_reflection(geometric, wo, smoothed);
        assert!((turned.length() - 1.0).abs() < 1e-5);
        let rise = mirrored(turned, wo).dot(geometric);
        assert!((rise - 0.01).abs() < 1e-3, "the reflection rises {rise}, not 0.01");
        // Turned towards the geometric normal, in the plane of the two,
        // and no further than it has to be.
        assert!(turned.y.abs() < 1e-6);
        assert!(turned.x < 0.0 && turned.x > smoothed.x, "{turned:?} from {smoothed:?}");
    }

    /// A normal whose reflection is already above the surface - nearly
    /// everywhere on a model - is left exactly as it was, so smooth shading
    /// away from the silhouette is untouched.
    #[test]
    fn a_normal_that_already_reflects_above_the_surface_is_left_alone() {
        let geometric = vec3(0.0, 0.0, 1.0);
        for (wo, smoothed) in [
            (vec3(0.3, 0.0, 1.0), vec3(0.1, 0.0, 1.0)),
            (vec3(-0.5, 0.4, 0.7), vec3(0.2, -0.1, 1.0)),
            (vec3(0.0, 0.0, 1.0), vec3(0.0, 0.3, 1.0)),
        ] {
            let (wo, smoothed) = (wo.normalize(), smoothed.normalize());
            assert_eq!(valid_for_reflection(geometric, wo, smoothed), smoothed);
        }
    }

    /// Every way of seeing a surface, against every way its smoothed normal
    /// can lean, reflects at least as high as the turn promises.
    #[test]
    fn every_reflection_is_kept_above_the_surface() {
        let geometric = vec3(0.0, 0.0, 1.0);
        let mut worst = f32::INFINITY;
        for view_height in [0.012f32, 0.03, 0.1, 0.3, 0.7, 1.0] {
            for view_turn in 0..12 {
                let phi = view_turn as f32 * std::f32::consts::TAU / 12.0;
                let across = (1.0 - view_height * view_height).sqrt();
                let wo = vec3(across * phi.cos(), across * phi.sin(), view_height);
                for lean in [0.05f32, 0.2, 0.5, 0.8, 0.95] {
                    for lean_turn in 0..16 {
                        let psi = lean_turn as f32 * std::f32::consts::TAU / 16.0;
                        let smoothed = vec3(lean * psi.cos(), lean * psi.sin(), (1.0 - lean * lean).sqrt());
                        let turned = valid_for_reflection(geometric, wo, smoothed);
                        let promised = (0.9 * view_height).min(0.01);
                        worst = worst.min(mirrored(turned, wo).dot(geometric) - promised);
                        assert!(turned.dot(geometric) > 0.0);
                    }
                }
            }
        }
        assert!(worst > -1e-3, "a reflection fell {worst} short of its promise");
    }

    // ---- Lamps in mirrors, and parts that cast no shadow ------------------

    /// What `samples` paths along `ray` bring back on average, and how much
    /// one path's differs from that: its noise.
    fn seen_along(intersector: &AnalyticIntersector, config: &IntegratorConfig, ray: Ray, samples: u32) -> (f32, f32) {
        let (mut sum, mut squares) = (0.0f64, 0.0f64);
        for i in 0..samples {
            let mut sampler = Sampler::new(3, 5, i, 17);
            let seen = trace_path(intersector, config, ray, Vec2::ZERO, &mut sampler).radiance.g as f64;
            sum += seen;
            squares += seen * seen;
        }
        let mean = sum / samples as f64;
        let deviation = (squares / samples as f64 - mean * mean).max(0.0).sqrt();
        (mean as f32, deviation as f32)
    }

    /// A metal that mirrors all of the light at every angle.
    fn perfect_mirror() -> Material {
        let mut mirror = Material::metal(metals::ALUMINIUM, 0.0);
        mirror.metal_ior = ComplexIor { n: Spectrum::splat(1.0), k: Spectrum::splat(1e6) };
        mirror
    }

    /// A square lamp of `radiance`, `half` across, at `at`, facing `facing`.
    fn panel_lamp(at: Vec3, facing: Vec3, half: f32, radiance: f32) -> crate::light::AreaLight {
        let across = if facing.y.abs() < 0.9 { Vec3::Y.cross(facing).normalize() } else { Vec3::X.cross(facing).normalize() };
        let up = facing.cross(across).normalize();
        // Wound so that it faces `facing`.
        let (half_u, half_v) = if across.cross(up).dot(facing) > 0.0 { (across * half, up * half) } else { (up * half, across * half) };
        crate::light::AreaLight { position: at, half_u, half_v, radiance: Spectrum::splat(radiance), disc: false, two_sided: false, spread: std::f32::consts::PI, falloff: 0.0, fade: 0.0 }
    }

    fn with_lamps(scene: SceneSnapshot, lamps: Vec<crate::light::Light>) -> SceneSnapshot {
        scene.with_lights(Arc::new(crate::light::LightSet::new(lamps)))
    }

    /// The camera, which looks at the floor's origin.
    const EYE: Vec3 = Vec3 { x: 0.0, y: 1.0, z: 2.0 };

    /// The way the floor's origin mirrors the camera.
    fn mirrored_from_origin() -> Vec3 {
        vec3(0.0, 1.0, -2.0).normalize()
    }

    /// A mirror-smooth floor shows a lamp the camera does not see, as a
    /// reflection: all of its radiance where the reflected ray meets it.
    /// Off a mirror-smooth lobe no light sample can find it, and until now
    /// no bounce could either - a lamp showed in a mirror only by its
    /// stand-in, which only a lamp the camera sees has, so a softbox kept out
    /// of the picture for the reflections was missing from a chrome part.
    #[test]
    fn a_mirror_shows_a_lamp_the_camera_does_not_see() {
        use crate::light::{Light, LightKind, Visibility};
        let mirrored = mirrored_from_origin();
        let lamp = Light::new(LightKind::Area(panel_lamp(mirrored * 2.5, -mirrored, 0.3, 10.0))).with_visibility(Visibility::HIDDEN);
        let scene = SceneSnapshot::new(Vec::new(), Vec::new(), vec![perfect_mirror()], Arc::new(Environment::uniform(Spectrum::ZERO)));
        let intersector = AnalyticIntersector::new(with_lamps(scene, vec![lamp])).with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
        let ray = Ray::new(EYE, (-EYE).normalize());
        let (seen, _) = seen_along(&intersector, &IntegratorConfig::product(), ray, 4);
        println!("the lamp in the mirror: {seen:.4} (its radiance 10)");
        assert!((seen - 10.0).abs() < 0.05, "a mirror shows a lamp of radiance 10 at {seen:.4}");
    }

    /// A lamp in a mirror seen in another mirror: the floor mirrors a mirror
    /// wall, which mirrors the lamp.
    #[test]
    fn a_mirror_seen_in_a_mirror_shows_the_lamp() {
        use crate::light::{Light, LightKind};
        let mirrored = mirrored_from_origin();
        // The wall 1.5 behind the floor's origin; the floor's reflection
        // meets it here and turns back up towards the lamp.
        let on_wall = mirrored * (1.5 / -mirrored.z);
        let back = vec3(mirrored.x, mirrored.y, -mirrored.z);
        let lamp = Light::new(LightKind::Area(panel_lamp(on_wall + back * 2.0, -back, 0.3, 10.0)));
        let scene = SceneSnapshot::new(Vec::new(), Vec::new(), vec![perfect_mirror()], Arc::new(Environment::uniform(Spectrum::ZERO)));
        let intersector = AnalyticIntersector::new(with_lamps(scene, vec![lamp]))
            .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)))
            .with_plane(Plane::new(vec3(0.0, 0.0, -1.5), Vec3::Z, tequila_core::ids::MaterialId(0)));
        let ray = Ray::new(EYE, (-EYE).normalize());
        let (seen, _) = seen_along(&intersector, &IntegratorConfig::product(), ray, 4);
        println!("the lamp in a mirror in a mirror: {seen:.4} (its radiance 10)");
        assert!((seen - 10.0).abs() < 0.05, "a mirror in a mirror shows a lamp of radiance 10 at {seen:.4}");
    }

    /// The sun, with a disc, in a chrome floor: the disc's radiance, its
    /// illuminance over the cone it spans.
    #[test]
    fn a_chrome_floor_shows_the_sun() {
        use crate::light::{DistantLight, Light, LightKind};
        let mirrored = mirrored_from_origin();
        let half_angle = 3f32.to_radians();
        let sun = Light::new(LightKind::Distant(DistantLight { direction: -mirrored, irradiance: Spectrum::splat(5.0), half_angle }));
        let scene = SceneSnapshot::new(Vec::new(), Vec::new(), vec![perfect_mirror()], Arc::new(Environment::uniform(Spectrum::ZERO)));
        let intersector = AnalyticIntersector::new(with_lamps(scene, vec![sun])).with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
        let ray = Ray::new(EYE, (-EYE).normalize());
        let (seen, _) = seen_along(&intersector, &IntegratorConfig::product(), ray, 4);
        let disc = 5.0 / (std::f32::consts::PI * half_angle.sin() * half_angle.sin());
        println!("the sun in chrome: {seen:.2} (the disc's radiance {disc:.2})");
        assert!((seen / disc - 1.0).abs() < 1e-3, "chrome shows the sun at {seen:.2}, its disc being {disc:.2}");
    }

    /// A diffuse floor lit by a lamp's reflection in a mirror wall, as by the
    /// lamp's image behind the wall: the light a mirror throws, which no
    /// light sample finds and only a bounce off the floor into the mirror
    /// can. A lamp has no geometry, and that bounce never met it, so a lamp
    /// beside a mirror lit the floor as if the mirror were not there. Met
    /// exactly, with path regularization off, it is the image's light; with
    /// it on, as by default, the mirror past the floor's bounce is blurred
    /// (`filtered_roughness`), the light it throws spread a little wider and
    /// far smoother.
    #[test]
    fn a_floor_is_lit_by_a_lamp_in_a_mirror() {
        use crate::light::{Light, LightKind};
        // The floor point, between the lamp and the wall; the lamp 1.5 up,
        // facing the wall, which mirrors it 2 behind itself.
        let point = vec3(0.0, 0.0, -0.5);
        let lamp = panel_lamp(vec3(0.0, 1.5, 0.0), -Vec3::Z, 0.5, 4.0);
        let image = panel_lamp(vec3(0.0, 1.5, -2.0), Vec3::Z, 0.5, 4.0);
        let exact = IntegratorConfig { max_bounces: 2, regularization_roughness: 0.0, ..IntegratorConfig::product() };
        let blurred = IntegratorConfig { max_bounces: 2, ..IntegratorConfig::product() };
        let ray = Ray::new(point + vec3(3.0, 1.0, 0.0), vec3(-3.0, -1.0, 0.0).normalize());
        let floor = Material::diffuse(Spectrum::splat(0.5));
        let mirrored = |config: &IntegratorConfig| {
            let scene = SceneSnapshot::new(Vec::new(), Vec::new(), vec![floor.clone(), perfect_mirror()], Arc::new(Environment::uniform(Spectrum::ZERO)));
            let intersector = AnalyticIntersector::new(with_lamps(scene, vec![Light::new(LightKind::Area(lamp))]))
                .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)))
                .with_plane(Plane::new(vec3(0.0, 0.0, -1.0), Vec3::Z, tequila_core::ids::MaterialId(1)));
            seen_along(&intersector, config, ray, 40_000)
        };
        let imaged = {
            let scene = SceneSnapshot::new(Vec::new(), Vec::new(), vec![floor.clone()], Arc::new(Environment::uniform(Spectrum::ZERO)));
            let lamps = vec![Light::new(LightKind::Area(lamp)), Light::new(LightKind::Area(image))];
            let intersector = AnalyticIntersector::new(with_lamps(scene, lamps)).with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
            seen_along(&intersector, &exact, ray, 40_000).0
        };
        let ((sharp, sharp_noise), (soft, soft_noise)) = (mirrored(&exact), mirrored(&blurred));
        println!("the floor beside a mirror {sharp:.4} (noise {sharp_noise:.3}), lit by the lamp and its image {imaged:.4}; blurred {soft:.4} (noise {soft_noise:.3})");
        assert!((sharp / imaged - 1.0).abs() < 0.05, "beside a mirror the floor is {sharp:.4}, lit by the lamp and its image {imaged:.4}");
        assert!((soft / imaged - 1.0).abs() < 0.3, "beside a blurred mirror the floor is {soft:.4}, lit by the lamp and its image {imaged:.4}");
        assert!(soft_noise < 0.5 * sharp_noise, "the blurred mirror's light is as noisy as the sharp one's: {soft_noise:.3} against {sharp_noise:.3}");
    }

    /// A scene of a floor and a part above it: the part away, casting
    /// shadows, casting none, or left out of the lamp's shadows.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Part {
        Absent,
        Casting,
        CastingNone,
        LeftOutOfLinks,
    }

    /// A diffuse floor under a uniform sky keeps the sky a part that casts no
    /// shadow would hide. A shadow ray passes such a part, so the floor's
    /// light sample counts the sky behind it; the floor's bounce stopped at
    /// it, and the sky's share by MIS that the bounce was left was lost - most
    /// of it, for a sky sampled no more densely than a diffuse floor's own
    /// bounces: the part cast nearly its whole shadow after all.
    #[test]
    fn a_floor_keeps_the_sky_a_part_that_casts_no_shadow_would_hide() {
        let lit = |part: Part| {
            let mut sphere = crate::scene::Instance::new(InstanceId(0), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(1));
            sphere.casts_shadows = part != Part::CastingNone;
            let floor = crate::scene::Instance::new(InstanceId(1), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0));
            let scene = SceneSnapshot::new(
                Vec::new(),
                vec![sphere, floor],
                vec![Material::diffuse(Spectrum::splat(0.8)), Material::diffuse(Spectrum::ZERO)],
                Arc::new(Environment::uniform(Spectrum::ONE)),
            );
            // Absent: under the floor, where nothing above it sees it.
            let centre = if part == Part::Absent { vec3(0.0, -50.0, 0.0) } else { vec3(0.0, 1.2, 0.0) };
            let intersector = AnalyticIntersector::new(scene)
                .with_sphere(Sphere::new(centre, 1.0, tequila_core::ids::MaterialId(1)))
                .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
            let ray = Ray::new(vec3(10.0, 0.5, 0.0), vec3(-10.0, -0.5, 0.0).normalize());
            seen_along(&intersector, &IntegratorConfig::product(), ray, 20_000).0
        };
        let (open, passed, shadowed) = (lit(Part::Absent), lit(Part::CastingNone), lit(Part::Casting));
        println!("the floor in the open {open:.4}, under a part casting no shadow {passed:.4}, under one casting it {shadowed:.4}");
        assert!(shadowed < 0.5 * open, "the part's shadow is missing: {shadowed:.4} against {open:.4}");
        assert!((passed / open - 1.0).abs() < 0.02, "under a part that casts no shadow the floor is {passed:.4}, in the open {open:.4}");
    }

    /// A ball over a shadow-catching floor, lit by a bright band of sky
    /// below the horizon, is lit as it is with no floor - the same light,
    /// found as often. The floor is no surface to its bounces, which go
    /// straight on through it to the sky below; its light sample's shadow
    /// ray stopped at the floor, so only the odd bounce found the band, at
    /// full weight: unbiased, but fireflies. The sky's shadow rays pass such
    /// floors now (`sky_past_floors`), and a bounce past one keeps its MIS
    /// weight.
    #[test]
    fn the_sky_below_a_floor_lights_a_ball_as_with_no_floor() {
        let (width, height) = (128usize, 64usize);
        let mut data = vec![0.02f32; width * height * 3];
        // A band 22 to 34 degrees below the horizon, all the way round.
        for y in 40..46 {
            data[y * width * 3..(y + 1) * width * 3].fill(30.0);
        }
        let image = tequila_texture::Image { width, height, channels: 3, data, color_space: tequila_texture::ColorSpace::LinearSrgb };
        let environment = Arc::new(Environment::new(Arc::new(image), 1.0));
        let size = crate::scene::Mesh::new(vec![vec3(-4.0, 0.0, -4.0), vec3(4.0, 4.0, 4.0), vec3(4.0, 0.0, -4.0)], vec![0, 1, 2]);
        let centre = vec3(0.0, 1.0, 0.0);
        let lit = |floor: bool, config: &IntegratorConfig| {
            let mut instances = vec![crate::scene::Instance::new(InstanceId(0), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0))];
            if floor {
                instances.push(
                    crate::scene::Instance::new(InstanceId(1), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0))
                        .with_shadow_catcher(ShadowCatcher::default()),
                );
            }
            let scene = SceneSnapshot::new(vec![Arc::new(size.clone())], instances, vec![Material::diffuse(Spectrum::splat(0.5))], environment.clone());
            let mut intersector = AnalyticIntersector::new(scene).with_sphere(Sphere::new(centre, 0.5, tequila_core::ids::MaterialId(0)));
            if floor {
                intersector = intersector.with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
            }
            // Up at the ball's underside, which faces the band.
            let eye = vec3(0.0, 0.3, 5.0);
            let normal = vec3(0.0, -0.6, 0.8);
            let ray = Ray::new(eye, (centre + normal * 0.5 - eye).normalize());
            seen_along(&intersector, config, ray, 40_000)
        };
        let config = IntegratorConfig::product();
        assert!(sky_past_floors(&SceneSnapshot::new(Vec::new(), Vec::new(), Vec::new(), environment.clone()), &config));
        let ((open, open_spread), (floored, floored_spread)) = (lit(false, &config), lit(true, &config));
        println!("the ball's underside with no floor {open:.4} (spread {open_spread:.4}), over the floor {floored:.4} (spread {floored_spread:.4})");
        assert!(open > 0.05, "the band lights the ball too little to compare: {open:.4}");
        // Three standard errors of the two means.
        let tolerance = 3.0 * (open_spread.powi(2) + floored_spread.powi(2)).sqrt() / 40_000f32.sqrt();
        assert!((floored - open).abs() < tolerance, "over the floor the ball is {floored:.4}, with none {open:.4} (tolerance {tolerance:.4})");
        assert!(floored_spread < 1.15 * open_spread, "over the floor the ball's samples spread {floored_spread:.4}, with none {open_spread:.4}");
    }

    /// A glossy floor mirrors a lamp past a part that casts no shadow, or
    /// none of that lamp's (shadow linking), as it mirrors it in the open:
    /// its light sample passes the part, and so now does its bounce, which
    /// met the lamp only in front of the part and lost the share of the
    /// lamp MIS had left it. The part is black, so all the floor shows there
    /// is the lamp.
    #[test]
    fn a_glossy_floor_mirrors_a_lamp_past_a_part_that_casts_no_shadow() {
        use crate::light::{Light, LightKind, LightLinks};
        let mirrored = mirrored_from_origin();
        let mirrors = |part: Part| {
            let mut sphere = crate::scene::Instance::new(InstanceId(0), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(1));
            sphere.casts_shadows = part != Part::CastingNone;
            let floor = crate::scene::Instance::new(InstanceId(1), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0));
            let mut lamp = Light::new(LightKind::Area(panel_lamp(mirrored * 2.5, -mirrored, 0.3, 10.0)));
            if part == Part::LeftOutOfLinks {
                lamp.shadow_links = LightLinks::AllBut(Arc::from(vec![0u32]));
            }
            let scene = SceneSnapshot::new(
                Vec::new(),
                vec![sphere, floor],
                vec![Material::metal(metals::SILVER, 0.1), Material::diffuse(Spectrum::ZERO)],
                Arc::new(Environment::uniform(Spectrum::ZERO)),
            );
            let centre = if part == Part::Absent { vec3(0.0, -50.0, 0.0) } else { mirrored * 1.2 };
            let intersector = AnalyticIntersector::new(with_lamps(scene, vec![lamp]))
                .with_sphere(Sphere::new(centre, 0.25, tequila_core::ids::MaterialId(1)))
                .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
            seen_along(&intersector, &IntegratorConfig::product(), Ray::new(EYE, (-EYE).normalize()), 20_000)
        };
        let (open, open_noise) = mirrors(Part::Absent);
        let (shadowed, _) = mirrors(Part::Casting);
        println!("the lamp in the floor in the open {open:.4} (noise {open_noise:.3}), behind a part casting its shadow {shadowed:.4}");
        assert!(shadowed < 0.1 * open, "the part casting shadows hid little of the lamp: {shadowed:.4} against {open:.4}");
        for part in [Part::CastingNone, Part::LeftOutOfLinks] {
            let (passed, noise) = mirrors(part);
            println!("  {part:?}: {passed:.4} (noise {noise:.3})");
            assert!((passed / open - 1.0).abs() < 0.03, "{part:?}: the floor mirrors the lamp past the part at {passed:.4}, in the open {open:.4}");
            assert!(noise < 1.5 * open_noise, "{part:?}: the lamp past the part is noisier, {noise:.3} against {open_noise:.3}");
        }
    }

    /// A lamp that casts no shadow at all is mirrored by a glossy floor as
    /// smoothly as one that casts them: the floor's bounces meet it too, past
    /// what is in their way as its shadow rays pass it. Its light sample
    /// alone found it before, on so narrow a lobe as specks.
    #[test]
    fn a_lamp_that_casts_no_shadow_is_mirrored_smoothly() {
        use crate::light::{Light, LightKind};
        let mirrored = mirrored_from_origin();
        let mirrors = |shadow: bool| {
            let mut lamp = Light::new(LightKind::Area(panel_lamp(mirrored * 2.5, -mirrored, 0.3, 10.0)));
            lamp.visibility.shadow = shadow;
            let scene = SceneSnapshot::new(Vec::new(), Vec::new(), vec![Material::metal(metals::SILVER, 0.1)], Arc::new(Environment::uniform(Spectrum::ZERO)));
            let intersector = AnalyticIntersector::new(with_lamps(scene, vec![lamp])).with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
            seen_along(&intersector, &IntegratorConfig::product(), Ray::new(EYE, (-EYE).normalize()), 20_000)
        };
        let (casting, casting_noise) = mirrors(true);
        let (none, none_noise) = mirrors(false);
        println!("a lamp casting shadows {casting:.4} (noise {casting_noise:.3}), one casting none {none:.4} (noise {none_noise:.3})");
        assert!((none / casting - 1.0).abs() < 0.03, "a lamp casting no shadow is mirrored at {none:.4}, one casting them at {casting:.4}");
        assert!(none_noise < 1.5 * casting_noise, "a lamp casting no shadow is mirrored with noise {none_noise:.3}, one casting them {casting_noise:.3}");
    }

    /// A reflecting floor that fades its reflection by how near the product
    /// is shows a part that casts no shadow as it shows one that does: the
    /// nearness is how much the floor sees of what stands on it, not a
    /// shadow, and measured as one, a part casting none was not near at all
    /// and was left out of the reflection.
    #[test]
    fn a_floor_fading_its_reflection_by_distance_shows_a_part_that_casts_no_shadow() {
        let share = |casts_shadows: bool| {
            let mut ball = crate::scene::Instance::new(InstanceId(0), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0));
            ball.casts_shadows = casts_shadows;
            let mut floor = crate::scene::Instance::new(InstanceId(1), tequila_core::ids::MeshId(0), tequila_core::ids::MaterialId(0));
            let catcher = ShadowCatcher {
                reflections: 1.0,
                reflection_fade: Some(0.5),
                reflection_fade_by_distance: true,
                ..ShadowCatcher::default()
            };
            floor.shadow_catcher = Some(catcher.clone());
            let scene = SceneSnapshot::new(Vec::new(), vec![ball, floor], vec![Material::diffuse(Spectrum::splat(0.5))], Arc::new(Environment::uniform(Spectrum::ONE)));
            let intersector = AnalyticIntersector::new(scene)
                .with_sphere(Sphere::new(vec3(0.0, 0.3, 0.0), 0.3, tequila_core::ids::MaterialId(0)))
                .with_plane(Plane::new(Vec3::ZERO, Vec3::Y, tequila_core::ids::MaterialId(0)));
            // The floor just in front of the ball, seen from in front and
            // above, mirroring the ball's lower front.
            let at = vec3(0.0, 0.0, 0.35);
            let eye = vec3(0.0, 0.4, 1.5);
            let view = (at - eye).normalize();
            let hit = intersector.intersect(&Ray::new(eye, view)).expect("the floor is in view");
            let mut total = 0.0;
            for i in 0..2000 {
                let mut sampler = Sampler::new(1, 1, i, 3);
                if let Some((_, share)) = floor_reflection(&intersector, &IntegratorConfig::product(), &hit, &catcher, view, Vec3::Y, Vec2::ZERO, &mut sampler) {
                    total += share;
                }
            }
            total / 2000.0
        };
        let (casting, none) = (share(true), share(false));
        println!("the reflection's share beside a ball casting shadows {casting:.4}, one casting none {none:.4}");
        assert!(casting > 0.2, "the floor hardly mirrors the ball: {casting:.4}");
        assert!((none / casting - 1.0).abs() < 0.05, "the floor mirrors a ball casting no shadow at {none:.4}, one casting them at {casting:.4}");
    }
}

//! Image-based lighting: the equirectangular environment and its importance
//! sampler.
//!
//! `TEQUILA_SPEC.md` §1.5 calls HDRI lighting "the second feature (after
//! drag-drop materials) that defines the product" — it is why a render looks
//! photographic within seconds of loading a scene.
//!
//! `docs/01-RENDERER-CORE.md` §5.2 is emphatic that importance sampling here is
//! **mandatory, not an optimization**: an HDRI with a small bright sun is a
//! high-variance light source, and "without it every outdoor scene is
//! unusable".
//!
//! Two details from §5.2 that are easy to get wrong and expensive to
//! discover:
//!
//! - Rows must be weighted by `sin(theta)` to account for the solid-angle
//!   distortion of the equirectangular parameterization. Forgetting it is
//!   "the single most common bug in environment sampling" and over-weights the
//!   poles.
//! - The distribution must describe the function actually being integrated.
//!   Radiance is read *bilinearly*, so a CDF built from raw texel values
//!   describes a different function than the one it is sampling, and the
//!   mismatch is worst exactly where it hurts: a small bright sun. See
//!   [`Environment::new`].
//! - Sampling happens in the environment's **local** space and the result is
//!   rotated into the world. That makes rotation free — no CDF rebuild — which
//!   matters because rotation is the primary tool for placing highlights.

use tequila_core::math::{Mat4, Vec2, Vec3};
use tequila_core::sampling::direction_to_equirect;
use tequila_core::spectrum::Spectrum;
use tequila_texture::Image;
use std::f32::consts::{PI, TAU};
use std::sync::Arc;

/// What the camera sees when a ray escapes the scene.
///
/// `TEQUILA_SPEC.md` §1.5: the lighting environment, a solid colour, or a
/// backplate image decoupled from the lighting.
#[derive(Clone, Debug)]
pub enum Background {
    /// Show the lighting environment itself (hotkey `E`).
    Environment,
    /// A solid colour (hotkey `C`).
    Color(Spectrum),
    /// A backplate, which lights nothing (hotkey `B`).
    ///
    /// Mapped to the film rather than to a direction, because that is what a
    /// backplate *is*: a photograph the product is composited into, which must
    /// not swim about when the camera turns. It is stretched to the frame, so
    /// the render's aspect ratio is expected to match the plate's — which in a
    /// backplate workflow it does, since the plate is what set the resolution.
    /// Glass before it bends it ([`PictureView`](crate::camera::PictureView)).
    Backplate { image: Arc<Image> },
}

/// How much of what is seen through glass is the backdrop, by how far the
/// glass turned the view.
///
/// A backdrop stands behind the product. What the camera sees through the
/// product is that backdrop, and what the glass turns aside is whatever is
/// beside it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassView {
    /// 1 where the view goes on as it was, as through a pane, down to 0
    /// where it has been turned 15 degrees.
    pub straight: f32,
    /// 1 where it meets the backdrop, up to 35 degrees from the view, down
    /// to 0 where it passes the backdrop's edge, at 65.
    pub backdrop: f32,
}

impl GlassView {
    /// The cosines of 3 and 15 degrees, and of 35 and 65.
    pub const STRAIGHT: (f32, f32) = (0.998_629_5, 0.965_925_8);
    pub const BACKDROP: (f32, f32) = (0.819_152, 0.422_618_27);

    /// Of a path the camera set out on along `view`, gone on along
    /// `direction`: both of length 1.
    pub fn of(view: Vec3, direction: Vec3) -> GlassView {
        let turned = view.dot(direction);
        let share = |(whole, none): (f32, f32)| {
            let t = ((turned - none) / (whole - none)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        GlassView { straight: share(Self::STRAIGHT), backdrop: share(Self::BACKDROP) }
    }
}

impl Background {
    /// What the camera sees through glass in `direction`, of a path that set
    /// out along `view`; `film` is the place on a backplate, where the glass
    /// bends the view to ([`PictureView::past_glass`](crate::camera::PictureView::past_glass),
    /// [`Environment::past_glass_from`]). A colour or a backplate is the
    /// backdrop here, and past its edge is the environment that lights.
    pub fn past_glass(&self, environment: &Environment, origin: Vec3, direction: Vec3, film: Vec2, view: Vec3) -> Spectrum {
        if self.is_environment() {
            return environment.past_glass_from(origin, direction, view);
        }
        let backdrop = GlassView::of(view, direction).backdrop;
        let mut total = Spectrum::ZERO;
        if backdrop > 0.0 {
            total += self.radiance(environment, origin, direction, film) * backdrop;
        }
        if backdrop < 1.0 {
            total += environment.radiance_from(origin, direction) * (1.0 - backdrop);
        }
        total
    }

    /// What a camera ray that escaped the scene shows.
    ///
    /// Only ever called for a path that has met nothing, and as the backdrop
    /// seen through glass ([`Self::past_glass`]). Everything else still
    /// sees the lighting environment, which is the entire point of the
    /// control: §1.5's backplate is "decoupled from the lighting", so swapping
    /// it changes the picture behind the product and not one photon landing on
    /// it.
    pub fn radiance(&self, environment: &Environment, origin: Vec3, direction: Vec3, film: Vec2) -> Spectrum {
        match self {
            Background::Environment => {
                environment.background_radiance_from(origin, direction)
            }
            Background::Color(color) => *color,
            Background::Backplate { image } => {
                Spectrum::from_rendering_rgb(image.sample_bilinear_wrap_u(
                    film.x.clamp(0.0, 1.0),
                    film.y.clamp(0.0, 1.0),
                ))
            }
        }
    }

    /// Whether this mode leaves the environment showing.
    pub fn is_environment(&self) -> bool {
        matches!(self, Background::Environment)
    }
}

/// A sampled direction on the environment.
#[derive(Clone, Copy, Debug)]
pub struct EnvironmentSample {
    /// World-space direction towards the light.
    pub direction: Vec3,
    pub radiance: Spectrum,
    /// Solid-angle PDF.
    pub pdf: f32,
    /// How far away the dome is in that direction, or `f32::INFINITY` for a
    /// dome that is infinitely distant. A shadow ray has to stop there: with a
    /// finite dome, geometry beyond it is behind the sky.
    pub distance: f32,
}

/// A direction towards the sky drawn for the light it brings onto a surface
/// ([`Environment::sample_irradiance`]).
#[derive(Clone, Copy, Debug)]
pub struct IrradianceSample {
    /// World-space direction towards the sky.
    pub direction: Vec3,
    /// How far away the dome is that way, as [`EnvironmentSample::distance`].
    pub distance: f32,
    /// The light this direction brings onto the surface, as a fraction of
    /// [`Environment::irradiance_bound`]: the chance a rejection sampler
    /// keeps it, 0 to 1.
    pub keep: f32,
}

/// The surface the environment image is mapped onto (§1.5's Size, Height and
/// Flatten Ground).
///
/// An infinite dome is the usual assumption and the one that makes lighting
/// independent of where a part stands. A *finite* one is what the Size control
/// means, and it is not cosmetic: with a dome a few times the size of the
/// product, moving the product across the floor changes which part of the sky
/// it sees, which is exactly the parallax that makes a large softbox read as a
/// large softbox rather than as a flat gradient.
///
/// Every lookup — radiance, sampling and density — goes through
/// [`Dome::surface_point`], so the three cannot disagree about where the sky
/// is. That matters most for `flatten`, which changes the shape of the dome
/// rather than the image on it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dome {
    /// Radius in scene units. `None` is infinitely far away.
    pub radius: Option<f32>,
    /// Height of the dome's centre above the ground plane.
    pub height: f32,
    /// Replace the below-horizon part of the dome with the ground plane, so
    /// the floor does not visibly curve away (`G`).
    pub flatten: bool,
}

impl Default for Dome {
    fn default() -> Self {
        Dome {
            radius: None,
            height: 0.0,
            flatten: false,
        }
    }
}

/// Where a ray meets the dome, and the surface normal there.
#[derive(Clone, Copy, Debug)]
pub struct DomeHit {
    pub point: Vec3,
    pub normal: Vec3,
    pub distance: f32,
}

impl Dome {
    pub fn is_infinite(&self) -> bool {
        self.radius.is_none_or(|r| !(r > 0.0))
    }

    fn centre(&self) -> Vec3 {
        Vec3 {
            x: 0.0,
            y: self.height,
            z: 0.0,
        }
    }

    /// Where the ray `(origin, direction)` meets the dome.
    ///
    /// `None` for an infinite dome, where there is no point to speak of and
    /// the direction is the whole answer.
    pub fn surface_point(&self, origin: Vec3, direction: Vec3) -> Option<DomeHit> {
        let radius = self.radius.filter(|r| *r > 0.0)?;
        let centre = self.centre();

        // Nearest positive root of |o + t·d - c|² = r². The shading point is
        // inside the dome in every sane scene, which makes exactly one root
        // positive; the max() is what keeps a point outside it from selecting
        // the near side and mapping the sky inside out.
        let oc = origin - centre;
        let b = oc.dot(direction);
        let c = oc.dot(oc) - radius * radius;
        let discriminant = b * b - c;
        if discriminant < 0.0 {
            return None;
        }
        let root = discriminant.sqrt();
        let t_sphere = {
            let far = -b + root;
            let near = -b - root;
            if near > 1e-4 {
                near
            } else if far > 1e-4 {
                far
            } else {
                return None;
            }
        };

        if self.flatten && direction.y < -1e-6 {
            // The ground plane stands in for the lower cap. Only within the
            // dome's own footprint: past that the plane is further away than
            // the sphere and taking it would fold the horizon back on itself.
            let t_plane = -origin.y / direction.y;
            if t_plane > 1e-4 && t_plane < t_sphere {
                let point = origin + direction * t_plane;
                let offset = point - centre;
                if (offset.x * offset.x + offset.z * offset.z) <= radius * radius {
                    return Some(DomeHit {
                        point,
                        normal: -Vec3::Y,
                        distance: t_plane,
                    });
                }
            }
        }

        let point = origin + direction * t_sphere;
        Some(DomeHit {
            // Inward-facing, since the scene is inside the dome.
            normal: (centre - point) / radius,
            point,
            distance: t_sphere,
        })
    }

    /// The direction the image is read along, for a ray from `origin`.
    ///
    /// This is the whole of what Size, Height and Flatten do to a lookup:
    /// find where the ray meets the dome, then read the image in the direction
    /// of that point *from the dome's centre*. An infinite dome skips both
    /// steps, which is why it costs nothing.
    pub fn lookup(&self, origin: Vec3, direction: Vec3) -> (Vec3, f32) {
        match self.surface_point(origin, direction) {
            Some(hit) => {
                let from_centre = hit.point - self.centre();
                (
                    from_centre.try_normalize().unwrap_or(direction),
                    hit.distance,
                )
            }
            None => (direction, f32::INFINITY),
        }
    }

    /// The point on the dome that is seen from its centre along `local`, as
    /// `(direction from origin, jacobian, distance from origin)`.
    ///
    /// The inverse of [`Self::lookup`], which is what sampling needs: the CDF
    /// draws a direction as seen from the centre, and the estimator needs the
    /// direction and density as seen from the shading point. The jacobian is
    /// `dω_centre / dω_origin`, the solid angle a patch of the dome spans from
    /// the centre over the one it spans from `origin`. A density over
    /// directions from the centre is multiplied by it to become a density at
    /// `origin`; a patch nearer `origin` than the centre spans more of its
    /// sky, so the factor is small there and the density spreads thinner.
    fn from_centre(&self, origin: Vec3, local: Vec3) -> Option<(Vec3, f32, f32)> {
        // Found the way every other lookup finds it, from the centre, so that
        // sampling lands on the surface `lookup` reads. That includes taking
        // the ground only where it is nearer than the sphere: elsewhere in
        // the footprint it lies outside the dome, behind the sphere as seen
        // from every point inside.
        let hit = self.surface_point(self.centre(), local)?;
        let (point, normal) = (hit.point, hit.normal);

        let offset = point - origin;
        let distance = offset.length();
        if distance < 1e-4 {
            return None;
        }
        let direction = offset / distance;

        // A patch of area dA spans `dA |local·n| / d_c²` from the centre and
        // `dA |direction·n| / d²` from `origin`; the factor is the first over
        // the second. On the sphere `|local·n|` is 1 and `d_c` the radius.
        let from_centre_distance = hit.distance.max(1e-6);
        let cos_centre = local.dot(normal).abs().max(1e-6);
        let cos_surface = direction.dot(normal).abs().max(1e-6);
        let jacobian = (cos_centre / (from_centre_distance * from_centre_distance))
            * (distance * distance / cos_surface);
        Some((direction, jacobian, distance))
    }

    /// The most a patch of sky can grow by when seen from `origin` rather
    /// than from the centre: a bound on `1 / jacobian` of
    /// [`Self::from_centre`], whose jacobian is the patch's solid angle from
    /// the centre over its solid angle from `origin`. 1 at the centre,
    /// growing as `origin` nears the dome.
    ///
    /// On the sphere that ratio is `r² cos / d²`, and from a point `ρ` off
    /// centre `d` is at least `r - ρ`. The flattened floor has no such bound;
    /// only a surface facing the floor gets more from it than this allows,
    /// and a floor at ground level faces away from it.
    fn spread_bound(&self, origin: Vec3) -> f32 {
        let Some(radius) = self.radius.filter(|r| *r > 0.0) else {
            return 1.0;
        };
        let off = ((origin - self.centre()).length() / radius).min(0.999);
        1.0 / ((1.0 - off) * (1.0 - off))
    }
}

/// An equirectangular environment light with a 2D CDF for importance sampling.
#[derive(Clone, Debug)]
pub struct Environment {
    /// In the rendering space (ACEScg), as everything that paints it
    /// writes: a loaded HDRI is converted as it loads.
    image: Arc<Image>,
    /// Local-to-world rotation. Rotation is applied to directions, never to
    /// the image, so the CDF survives it untouched.
    rotation: Mat4,
    inverse_rotation: Mat4,
    /// What the camera sees, when that differs from what is sampled. `None`
    /// means the two are the same, which is the usual case.
    camera_image: Option<Arc<Image>>,
    /// The backdrop with the lamps in front of it, which is what is there
    /// past clear glass (`past_glass_from`). `None` where nothing is only
    /// backdrop, and the image that lights is that picture already.
    glass_image: Option<Arc<Image>>,
    intensity: f32,
    /// Marginal CDF over rows, `height + 1` entries.
    marginal_cdf: Vec<f32>,
    /// Conditional CDF per row, `height * (width + 1)` entries.
    conditional_cdf: Vec<f32>,
    /// Per-texel luminance of the *reconstructed* image (see
    /// [`Environment::new`]), which is what both the CDF and [`Self::pdf`]
    /// are built from.
    luminance: Vec<f32>,
    /// `sum of luminance * sin(theta)` over every texel: the CDF's
    /// normalization constant.
    weighted_sum: f32,
    /// The marginal CDF again with each row weighted by its mean cosine
    /// towards straight up, `height + 1` entries, and its normalization
    /// constant: the light onto a floor, which the shadow catcher draws from.
    upward_cdf: Vec<f32>,
    upward_sum: f32,
    /// [`Environment::light_onto_a_floor`] at an intensity of one, once it
    /// has been asked for.
    onto_a_floor: std::sync::OnceLock<Spectrum>,
    /// [`Environment::brightest_over`]'s tally: how much of the sky is how
    /// bright, by [`Environment::STEPS`] of brightness, once asked for.
    brightness: std::sync::OnceLock<Vec<f32>>,
    width: usize,
    height: usize,
    /// The surface the image is mapped onto. Not part of the CDF, so changing
    /// it is free.
    dome: Dome,
    /// The image in tiles, for drawing only from what a surface facing one
    /// way can see ([`Environment::sample_facing`]).
    facing: Facing,
}

/// [`Environment::tables`]: the images and the sampling tables, borrowed.
#[derive(Debug)]
pub struct EnvironmentTables<'a> {
    pub image: &'a Image,
    /// What the camera sees; `image` itself when the two are the same.
    pub camera_image: &'a Image,
    /// What clear glass shows past it where it bends the view; `image`
    /// itself when none.
    pub glass_image: Option<&'a Image>,
    pub intensity: f32,
    pub rotation: Mat4,
    pub inverse_rotation: Mat4,
    pub width: usize,
    pub height: usize,
    pub luminance: &'a [f32],
    pub conditional_cdf: &'a [f32],
    pub weighted_sum: f32,
    /// The dome is infinitely far, which is all `sample_facing` handles.
    pub infinite: bool,
    pub tiles_x: usize,
    pub tiles_y: usize,
    pub tile_of_column: &'a [u16],
    pub tile_of_row: &'a [u16],
    pub power: &'a [f32],
    pub rows: &'a [f32],
    pub row_start: &'a [usize],
    pub choice: &'a [f32],
    /// The rows' CDF, `height + 1` entries, that [`Environment::sample_irradiance`]
    /// draws a surface not facing straight up from.
    pub marginal_cdf: &'a [f32],
    /// The rows' CDF weighted by their mean cosine towards straight up,
    /// `height + 1` entries, and its normalization constant: what a floor
    /// facing straight up draws from, and its light
    /// ([`Environment::sample_irradiance`], [`Environment::irradiance_bound`]).
    pub upward_cdf: &'a [f32],
    pub upward_sum: f32,
}

/// The environment cut into tiles, each a cone of directions, and for each
/// of a few hundred ways a surface can face, the chance of drawing from each
/// tile: in proportion to its light and to the most that light can lean onto
/// a surface facing within that range, and nothing from a tile wholly behind
/// it (`docs/07` R1).
///
/// Drawn in proportion to its light alone, the sky sends a surface's samples
/// wherever it is brightest, behind the surface as readily as in front: on
/// the Headphones, lit by rim strips from behind, 63% of them fell below the
/// surface they were lighting and lit nothing, and the dim front of the sky
/// that does light what the camera sees was drawn seldom. Within a tile the
/// draw is as before, by the light of each texel, so the density is the
/// whole image's reweighted tile by tile, and it is known for any direction
/// and any facing, which is what weighing a bounce that met the sky against
/// it needs.
#[derive(Clone, Debug)]
struct Facing {
    tiles_x: usize,
    tiles_y: usize,
    /// Which tile column each image column is in, and which tile row each
    /// image row.
    tile_of_column: Vec<u16>,
    tile_of_row: Vec<u16>,
    /// Each tile's light: `luminance * sin(theta)` summed over its texels,
    /// as the rows below add it up.
    power: Vec<f32>,
    /// Each tile's light row by row, summed up its rows (`rows + 1` entries a
    /// tile, from `row_start`).
    rows: Vec<f32>,
    row_start: Vec<usize>,
    /// For each facing (`FACING_BINS` to a cube face), the chance of each
    /// tile summed up the tiles: `tiles + 1` entries a facing, 1 at the end,
    /// or 0 throughout where nothing lights a surface facing that way.
    choice: Vec<f32>,
}

/// Facings to a side of the cube a surface's normal is binned on.
const FACING_BINS: usize = 8;

/// The tiles across and down: an equirectangular image's 2:1, each tile some
/// eleven degrees of sky.
const TILES_X: usize = 32;
const TILES_Y: usize = 16;

/// A point on the cube of facings: `face` 0 to 5 (+X, -X, +Y, -Y, +Z, -Z),
/// `a` and `b` along the face from -1 to 1.
fn face_point(face: usize, a: f32, b: f32) -> Vec3 {
    let s = if face % 2 == 0 { 1.0 } else { -1.0 };
    match face / 2 {
        0 => Vec3 { x: s, y: a, z: b },
        1 => Vec3 { x: a, y: s, z: b },
        _ => Vec3 { x: a, y: b, z: s },
    }
}

/// The facing bin a normal (in the image's own frame) falls in.
fn facing_bin(n: Vec3) -> usize {
    let (ax, ay, az) = (n.x.abs(), n.y.abs(), n.z.abs());
    let (face, a, b, major) = if ax >= ay && ax >= az {
        (if n.x >= 0.0 { 0 } else { 1 }, n.y, n.z, ax)
    } else if ay >= az {
        (if n.y >= 0.0 { 2 } else { 3 }, n.x, n.z, ay)
    } else {
        (if n.z >= 0.0 { 4 } else { 5 }, n.x, n.y, az)
    };
    let major = major.max(1e-12);
    let cell = |t: f32| (((t / major + 1.0) * 0.5 * FACING_BINS as f32) as usize).min(FACING_BINS - 1);
    (face * FACING_BINS + cell(a)) * FACING_BINS + cell(b)
}

impl Facing {
    fn new(
        width: usize,
        height: usize,
        luminance_row_integrals: &[f32],
        conditional_cdf: &[f32],
    ) -> Facing {
        let tiles_x = TILES_X.min(width).max(1);
        let tiles_y = TILES_Y.min(height).max(1);
        let column_start = |tx: usize| tx * width / tiles_x;
        let row_begin = |ty: usize| ty * height / tiles_y;
        let mut tile_of_column = vec![0u16; width];
        for tx in 0..tiles_x {
            for c in tile_of_column.iter_mut().take(column_start(tx + 1)).skip(column_start(tx)) {
                *c = tx as u16;
            }
        }
        let mut tile_of_row = vec![0u16; height];
        for ty in 0..tiles_y {
            for r in tile_of_row.iter_mut().take(row_begin(ty + 1)).skip(row_begin(ty)) {
                *r = ty as u16;
            }
        }
        let tiles = tiles_x * tiles_y;
        let mut power = vec![0.0f32; tiles];
        let mut rows = Vec::new();
        let mut row_start = vec![0usize; tiles];
        let mut axis = vec![Vec3::Y; tiles];
        let mut spread = vec![0.0f32; tiles];
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let t = ty * tiles_x + tx;
                let (x0, x1) = (column_start(tx), column_start(tx + 1));
                let (y0, y1) = (row_begin(ty), row_begin(ty + 1));
                row_start[t] = rows.len();
                let mut running = 0.0f32;
                rows.push(0.0);
                for y in y0..y1 {
                    let row = &conditional_cdf[y * (width + 1)..(y + 1) * (width + 1)];
                    running += luminance_row_integrals[y] * (row[x1] - row[x0]).max(0.0);
                    rows.push(running);
                }
                power[t] = running;
                // The tile's cone: its middle, and the widest angle out to
                // its edges, where a tile on the image's grid is widest.
                let at = |u: f32, v: f32| {
                    tequila_core::sampling::equirect_to_direction(Vec2 { x: u / width as f32, y: v / height as f32 })
                };
                let middle = at((x0 + x1) as f32 * 0.5, (y0 + y1) as f32 * 0.5);
                let mut edge = Vec::new();
                for k in 0..=8 {
                    let f = k as f32 / 8.0;
                    let (u, v) = (x0 as f32 + (x1 - x0) as f32 * f, y0 as f32 + (y1 - y0) as f32 * f);
                    edge.extend([at(u, y0 as f32), at(u, y1 as f32), at(x0 as f32, v), at(x1 as f32, v)]);
                }
                let mean = edge.iter().fold(middle, |sum, d| sum + *d);
                let a = mean.try_normalize().unwrap_or(middle);
                axis[t] = a;
                // Half again a step along the edge, for the sky between the
                // points measured.
                let widest = edge.iter().map(|d| a.dot(*d).clamp(-1.0, 1.0).acos()).fold(0.0f32, f32::max);
                let step = PI / tiles_y as f32 / 8.0;
                spread[t] = (widest + step).min(PI);
            }
        }
        // Each facing's chances: a tile's light times the most it can lean
        // onto a surface facing anywhere in the bin, nothing from a tile no
        // such surface can see.
        let bins = 6 * FACING_BINS * FACING_BINS;
        let mut choice = vec![0.0f32; bins * (tiles + 1)];
        for face in 0..6 {
            for i in 0..FACING_BINS {
                for j in 0..FACING_BINS {
                    let bin = (face * FACING_BINS + i) * FACING_BINS + j;
                    let at = |k: f32| k / FACING_BINS as f32 * 2.0 - 1.0;
                    let centre = face_point(face, at(i as f32 + 0.5), at(j as f32 + 0.5)).normalize();
                    let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
                    let reach = corners
                        .iter()
                        .map(|(di, dj)| centre.dot(face_point(face, at(i as f32 + di), at(j as f32 + dj)).normalize()).clamp(-1.0, 1.0).acos())
                        .fold(0.0f32, f32::max)
                        + 1e-3;
                    let out = &mut choice[bin * (tiles + 1)..(bin + 1) * (tiles + 1)];
                    let mut running = 0.0f32;
                    for t in 0..tiles {
                        let apart = centre.dot(axis[t]).clamp(-1.0, 1.0).acos() - reach - spread[t];
                        let lean = if apart <= 0.0 {
                            1.0
                        } else if apart >= std::f32::consts::FRAC_PI_2 {
                            0.0
                        } else {
                            apart.cos()
                        };
                        running += power[t] * lean;
                        out[t + 1] = running;
                    }
                    if running > 0.0 {
                        for entry in out.iter_mut().skip(1) {
                            *entry /= running;
                        }
                    }
                }
            }
        }
        Facing { tiles_x, tiles_y, tile_of_column, tile_of_row, power, rows, row_start, choice }
    }

    fn tiles(&self) -> usize {
        self.tiles_x * self.tiles_y
    }

    /// The tile chances for a surface facing `n`, in the image's frame.
    fn choices(&self, n: Vec3) -> &[f32] {
        let bin = facing_bin(n);
        let stride = self.tiles() + 1;
        &self.choice[bin * stride..(bin + 1) * stride]
    }
}

impl Environment {
    /// Build an environment from an equirectangular image.
    ///
    /// Cost is `O(width * height)`; §9.4 requires this to happen off the
    /// render thread, and §5.2 budgets ~10 ms for a 4K map.
    pub fn new(image: Arc<Image>, intensity: f32) -> Self {
        let (width, height) = (image.width.max(1), image.height.max(1));

        // Build the distribution from the *reconstruction filter's* view of
        // the image, not from the raw texels.
        //
        // `radiance` reads bilinearly, so the function being integrated is the
        // bilinear reconstruction, and the sampler's density has to describe
        // that same function or the estimator's variance explodes. Integrating
        // a separable tent over one texel's footprint gives the 1D weights
        // `(1/8, 3/4, 1/8)`; their outer product is the 3x3 kernel below. The
        // result is that the probability assigned to a texel equals the
        // integral of the radiance actually returned across it.
        //
        // Concretely, for a one-texel sun this changes the worst-case
        // radiance-to-density ratio from unbounded — the sampler can land a
        // hair inside a neighbouring texel whose density is a thousand times
        // too small — to under 2.
        // Per texel once, then filtered: nine luminance conversions per texel
        // was most of the cost of a rebuild.
        use rayon::prelude::*;
        let mut texel_luminance = vec![0.0f32; width * height];
        texel_luminance.par_chunks_mut(width).enumerate().for_each(|(y, row)| {
            for (x, out) in row.iter_mut().enumerate() {
                *out = Spectrum::from_rendering_rgb(image.texel(x, y)).luminance().max(0.0);
            }
        });
        let mut luminance = vec![0.0f32; width * height];
        luminance.par_chunks_mut(width).enumerate().for_each(|(y, row)| {
            for (x, out) in row.iter_mut().enumerate() {
                let mut acc = 0.0f32;
                for (dy, wy) in [(-1i64, 0.125f32), (0, 0.75), (1, 0.125)] {
                    for (dx, wx) in [(-1i64, 0.125f32), (0, 0.75), (1, 0.125)] {
                        // Wrap horizontally, clamp vertically: the same
                        // addressing the bilinear lookup uses.
                        let sx = (x as i64 + dx).rem_euclid(width as i64) as usize;
                        let sy = (y as i64 + dy).clamp(0, height as i64 - 1) as usize;
                        acc += wx * wy * texel_luminance[sy * width + sx];
                    }
                }
                *out = acc;
            }
        });

        let mut conditional_cdf = vec![0.0f32; height * (width + 1)];
        let mut marginal_cdf = vec![0.0f32; height + 1];

        let row_integrals: Vec<f32> = conditional_cdf
            .par_chunks_mut(width + 1)
            .enumerate()
            .map(|(y, row)| {
                // Solid angle per texel shrinks towards the poles as
                // sin(theta). Omitting this weight is the classic
                // environment-sampling bug.
                let theta = (y as f32 + 0.5) / height as f32 * PI;
                let sin_theta = theta.sin();
                let mut running = 0.0f32;
                for x in 0..width {
                    running += luminance[y * width + x] * sin_theta;
                    row[x + 1] = running;
                }
                // Normalize the row. A fully black row leaves its CDF at zero
                // and is simply never selected, which the marginal CDF
                // handles.
                if running > 0.0 {
                    let inv = 1.0 / running;
                    for entry in row.iter_mut().skip(1) {
                        *entry *= inv;
                    }
                }
                running
            })
            .collect();

        let mut running = 0.0f32;
        for (y, integral) in row_integrals.iter().enumerate() {
            running += integral;
            marginal_cdf[y + 1] = running;
        }
        let total = running;
        if total > 0.0 {
            let inv = 1.0 / total;
            for entry in marginal_cdf.iter_mut().skip(1) {
                *entry *= inv;
            }
        }
        let facing = Facing::new(width, height, &row_integrals, &conditional_cdf);

        // The same rows, each weighted by how squarely it faces straight up:
        // the light onto a floor, row by row, for `sample_irradiance` to draw
        // in exact proportion to.
        let mut upward_cdf = vec![0.0f32; height + 1];
        let mut running = 0.0f32;
        for (y, integral) in row_integrals.iter().enumerate() {
            running += integral * upward_cosine(y, height);
            upward_cdf[y + 1] = running;
        }
        let upward_sum = running;
        if upward_sum > 0.0 {
            let inv = 1.0 / upward_sum;
            for entry in upward_cdf.iter_mut().skip(1) {
                *entry *= inv;
            }
        }

        Environment {
            image,
            rotation: Mat4::IDENTITY,
            inverse_rotation: Mat4::IDENTITY,
            camera_image: None,
            glass_image: None,
            intensity,
            marginal_cdf,
            conditional_cdf,
            luminance,
            weighted_sum: total,
            upward_cdf,
            upward_sum,
            onto_a_floor: std::sync::OnceLock::new(),
            brightness: std::sync::OnceLock::new(),
            width,
            height,
            dome: Dome::default(),
            facing,
        }
    }

    /// A uniform environment of the given radiance. The white-furnace
    /// reference case, and a sensible default for a scene with no HDRI.
    pub fn uniform(radiance: Spectrum) -> Self {
        Environment::new(
            Arc::new(Image::constant(16, 8, radiance.to_rendering_rgb())),
            1.0,
        )
    }

    /// Spin the environment about the vertical axis.
    ///
    /// Free: it rotates directions, not pixels, so no CDF rebuild is needed.
    /// That is what makes dragging the rotation slider interactive.
    pub fn set_rotation_y(&mut self, radians: f32) {
        self.rotation = Mat4::rotation(Vec3::Y, radians);
        self.inverse_rotation = Mat4::rotation(Vec3::Y, -radians);
    }

    pub fn set_intensity(&mut self, intensity: f32) {
        self.intensity = intensity.max(0.0);
    }

    pub fn set_dome(&mut self, dome: Dome) {
        self.dome = dome;
    }

    pub fn dome(&self) -> Dome {
        self.dome
    }

    pub fn intensity(&self) -> f32 {
        self.intensity
    }

    pub fn image(&self) -> &Arc<Image> {
        &self.image
    }

    /// The image's local-to-world rotation, for a renderer that maps the
    /// image itself (Cycles) and so must turn it the same way.
    pub fn rotation(&self) -> Mat4 {
        self.rotation
    }

    /// The image the camera sees, when it differs from the one that lights.
    pub fn camera_image(&self) -> Option<&Arc<Image>> {
        self.camera_image.as_ref()
    }

    /// Everything [`Self::radiance`], [`Self::background_radiance_from`],
    /// [`Self::sample_facing`], [`Self::pdf_facing`], [`Self::irradiance_bound`]
    /// and [`Self::sample_irradiance`] read (an infinitely far dome), for a renderer
    /// that keeps its own copy: the graphics card's (`tequila-render-gpu`),
    /// which uploads these as they are so it samples the very same light.
    pub fn tables(&self) -> EnvironmentTables<'_> {
        let f = &self.facing;
        EnvironmentTables {
            image: &self.image,
            camera_image: self.camera_image.as_deref().unwrap_or(&self.image),
            glass_image: self.glass_image.as_deref(),
            intensity: self.intensity,
            rotation: self.rotation,
            inverse_rotation: self.inverse_rotation,
            width: self.width,
            height: self.height,
            luminance: &self.luminance,
            conditional_cdf: &self.conditional_cdf,
            weighted_sum: self.weighted_sum,
            infinite: self.dome.is_infinite(),
            tiles_x: f.tiles_x,
            tiles_y: f.tiles_y,
            tile_of_column: &f.tile_of_column,
            tile_of_row: &f.tile_of_row,
            power: &f.power,
            rows: &f.rows,
            row_start: &f.row_start,
            choice: &f.choice,
            marginal_cdf: &self.marginal_cdf,
            upward_cdf: &self.upward_cdf,
            upward_sum: self.upward_sum,
        }
    }

    /// Radiance arriving at `origin` from a world-space direction.
    ///
    /// The same as [`Self::radiance`] for an infinite dome, and the version
    /// every caller that has a position should use: with a finite dome the two
    /// differ, and that difference *is* the Size control.
    /// What the *camera* sees in this direction, which is not always what a
    /// bounce sees.
    ///
    /// A pin marked not to show in the background is painted into the image
    /// the renderer samples and left out of this one. Keeping the difference
    /// here rather than in `Background` is what lets a chrome surface go on
    /// reflecting a softbox while the backdrop behind it stays clean --
    /// switching the background to a flat colour cannot do that, because a
    /// path that has only ever bounced off mirrors is one the camera sees
    /// along and takes the background too.
    pub fn background_radiance_from(&self, origin: Vec3, world_direction: Vec3) -> Spectrum {
        let Some(image) = &self.camera_image else {
            return self.radiance_from(origin, world_direction);
        };
        let direction = if self.dome.is_infinite() {
            world_direction
        } else {
            self.dome.lookup(origin, world_direction).0
        };
        let local = self.inverse_rotation.transform_vector(direction);
        let uv = tequila_core::sampling::direction_to_equirect(local);
        let rgb = image.sample_bilinear_wrap_u(uv.x, uv.y);
        Spectrum::from_rendering_rgb(rgb) * self.intensity
    }

    /// What the camera sees in this direction through glass, of a path it
    /// set out on along `view`.
    ///
    /// Straight through a pane it is what stands beside the pane: the
    /// backdrop, without the lamps kept out of it, or a flat piece of glass
    /// would show lights the picture round it does not have. Bent, it is the
    /// backdrop with those lamps standing in front of it, since they are
    /// there, and lit edges are most of what glass looks like. And bent far
    /// to the side it leaves the backdrop, which stands behind the product
    /// and not round it, for the room that lights the product
    /// ([`GlassView`]).
    ///
    /// It was the room in every direction, so a bottle before a dark
    /// backdrop was filled with a lit grey the picture round it had nowhere.
    pub fn past_glass_from(&self, origin: Vec3, world_direction: Vec3, view: Vec3) -> Spectrum {
        if self.camera_image.is_none() && self.glass_image.is_none() {
            return self.radiance_from(origin, world_direction);
        }
        let seen = GlassView::of(view, world_direction);
        let direction = if self.dome.is_infinite() {
            world_direction
        } else {
            self.dome.lookup(origin, world_direction).0
        };
        let local = self.inverse_rotation.transform_vector(direction);
        let uv = tequila_core::sampling::direction_to_equirect(local);
        let read = |image: &Option<Arc<Image>>, share: f32| {
            if share > 0.0 {
                Spectrum::from_rendering_rgb(image.as_ref().unwrap_or(&self.image).sample_bilinear_wrap_u(uv.x, uv.y)) * share
            } else {
                Spectrum::ZERO
            }
        };
        let bent = 1.0 - seen.straight;
        let total = read(&self.camera_image, seen.straight) + read(&self.glass_image, bent * seen.backdrop) + read(&None, bent * (1.0 - seen.backdrop));
        total * self.intensity
    }

    /// The backdrop with the lamps in front of it, when that is another
    /// picture than the one that lights.
    pub fn glass_image(&self) -> Option<&Arc<Image>> {
        self.glass_image.as_ref()
    }

    /// Give clear glass a picture of its own for what is past it.
    pub fn set_glass_image(&mut self, image: Option<Arc<Image>>) {
        self.glass_image = image;
    }

    /// Give the camera a different image from the one that is sampled.
    pub fn set_camera_image(&mut self, image: Option<Arc<Image>>) {
        self.camera_image = image;
    }

    pub fn radiance_from(&self, origin: Vec3, world_direction: Vec3) -> Spectrum {
        if self.dome.is_infinite() {
            return self.radiance(world_direction);
        }
        let (direction, _) = self.dome.lookup(origin, world_direction);
        self.radiance(direction)
    }

    /// Density of [`Self::sample_from`] having produced `world_direction` at
    /// `origin`.
    pub fn pdf_from(&self, origin: Vec3, world_direction: Vec3) -> f32 {
        if self.dome.is_infinite() {
            return self.pdf(world_direction);
        }
        let Some(hit) = self.dome.surface_point(origin, world_direction) else {
            return 0.0;
        };
        let Some(local) = (hit.point - self.dome.centre()).try_normalize() else {
            return 0.0;
        };
        let Some((_, jacobian, _)) = self.dome.from_centre(origin, local) else {
            return 0.0;
        };
        self.pdf(local) * jacobian
    }

    /// Importance-sample a direction as seen from `origin`.
    pub fn sample_from(&self, origin: Vec3, u: Vec2) -> Option<EnvironmentSample> {
        if self.dome.is_infinite() {
            return self.sample(u);
        }
        let centre_sample = self.sample(u)?;
        let (direction, jacobian, distance) =
            self.dome.from_centre(origin, centre_sample.direction)?;
        let pdf = centre_sample.pdf * jacobian;
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        if !(pdf > 0.0) {
            return None;
        }
        Some(EnvironmentSample {
            direction,
            radiance: centre_sample.radiance,
            pdf,
            distance,
        })
    }

    /// Importance-sample a direction as seen from `origin` by a surface whose
    /// geometric normal, on the side it is lit from, is `facing`: only what
    /// it can see, in proportion to its light and to how squarely it can
    /// lean onto such a surface ([`Facing`]). `None`, a surface lit from
    /// both sides, and a finite dome draw from the whole sky
    /// ([`Self::sample_from`]). [`Self::pdf_facing`] is its density.
    pub fn sample_facing(&self, origin: Vec3, facing: Option<Vec3>, u: Vec2) -> Option<EnvironmentSample> {
        let Some(normal) = facing.filter(|_| self.dome.is_infinite()) else {
            return self.sample_from(origin, u);
        };
        if self.weighted_sum <= 0.0 {
            return None;
        }
        let f = &self.facing;
        let choices = f.choices(self.inverse_rotation.transform_vector(normal));
        let tiles = f.tiles();
        if !(choices[tiles] > 0.0) {
            return None;
        }
        // The tile, and what is left of `u.x` for the column.
        let t = find_interval(choices, u.x);
        let ux = segment_offset(choices, t, u.x);
        let (tx, ty) = (t % f.tiles_x, t / f.tiles_x);
        let (x0, x1) = (tx * self.width / f.tiles_x, (tx + 1) * self.width / f.tiles_x);
        let y0 = ty * self.height / f.tiles_y;
        // The row, by the tile's light row by row.
        let rows = &f.rows[f.row_start[t]..f.row_start[t] + (ty + 1) * self.height / f.tiles_y - y0 + 1];
        let total = rows[rows.len() - 1];
        if !(total > 0.0) {
            return None;
        }
        let along = u.y * total;
        let ry = find_interval(rows, along);
        let dy = segment_offset(rows, ry, along);
        let y = y0 + ry;
        // The column, by the row's own CDF over the tile's columns.
        let row = &self.conditional_cdf[y * (self.width + 1)..(y + 1) * (self.width + 1)];
        let across = row[x0] + ux * (row[x1] - row[x0]);
        let x = find_interval(row, across).clamp(x0, x1 - 1);
        let dx = segment_offset(row, x, across);
        let direction = self.direction_in(x, dx, y, dy);
        let pdf = self.pdf_facing(origin, direction, facing);
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        if !(pdf > 0.0) {
            return None;
        }
        Some(EnvironmentSample { direction, radiance: self.radiance(direction), pdf, distance: f32::INFINITY })
    }

    /// Density of [`Self::sample_facing`] having produced `world_direction`
    /// at `origin`, for a surface facing `facing`.
    pub fn pdf_facing(&self, origin: Vec3, world_direction: Vec3, facing: Option<Vec3>) -> f32 {
        let Some(normal) = facing.filter(|_| self.dome.is_infinite()) else {
            return self.pdf_from(origin, world_direction);
        };
        if self.weighted_sum <= 0.0 {
            return 0.0;
        }
        let f = &self.facing;
        let choices = f.choices(self.inverse_rotation.transform_vector(normal));
        let local = self.inverse_rotation.transform_vector(world_direction);
        let uv = direction_to_equirect(local);
        let x = ((uv.x * self.width as f32) as usize).min(self.width - 1);
        let y = ((uv.y * self.height as f32) as usize).min(self.height - 1);
        let t = f.tile_of_row[y] as usize * f.tiles_x + f.tile_of_column[x] as usize;
        let chance = choices[t + 1] - choices[t];
        let power = f.power[t];
        if !(chance > 0.0 && power > 0.0) {
            return 0.0;
        }
        // The tile's chance, times the texel's share of the tile, over the
        // texel's solid angle - the whole image's density with the tile's
        // chance in place of its share of the whole (see `pdf`).
        chance * self.luminance[y * self.width + x] * (self.width * self.height) as f32 / (power * 2.0 * PI * PI)
    }

    /// Radiance arriving from a world-space direction, with the dome
    /// infinitely far away.
    pub fn radiance(&self, world_direction: Vec3) -> Spectrum {
        // Turned down to nothing, it is black everywhere, without the
        // texture read (`docs/07` R1).
        if self.intensity == 0.0 {
            return Spectrum::ZERO;
        }
        let local = self.inverse_rotation.transform_vector(world_direction);
        let uv = direction_to_equirect(local);
        let rgb = self.image.sample_bilinear_wrap_u(uv.x, uv.y);
        Spectrum::from_rendering_rgb(rgb) * self.intensity
    }

    /// Solid-angle PDF of [`Self::sample`] having produced `world_direction`.
    ///
    /// Required by MIS: when a BSDF sample happens to escape into the
    /// environment, the integrator needs the probability the light-sampling
    /// strategy would have assigned it (§3.1).
    pub fn pdf(&self, world_direction: Vec3) -> f32 {
        if self.weighted_sum <= 0.0 {
            return 0.0;
        }
        let local = self.inverse_rotation.transform_vector(world_direction);
        let uv = direction_to_equirect(local);
        let x = ((uv.x * self.width as f32) as usize).min(self.width - 1);
        let y = ((uv.y * self.height as f32) as usize).min(self.height - 1);
        // The filtered luminance, matching what the CDF was built from. Using
        // the raw texel here instead would make `pdf` describe a different
        // distribution than `sample` draws from.
        let luminance = self.luminance[y * self.width + x];

        // Derivation. The discrete probability of selecting texel (x, y) is
        // `L * sin(theta) / weighted_sum`. Each texel covers `1 / (W * H)` of
        // the unit square, so the image-space density is that times `W * H`.
        // Converting to solid angle divides by the Jacobian of the
        // equirectangular map, `dw / (du dv) = 2 * pi^2 * sin(theta)`.
        //
        // The two `sin(theta)` factors cancel exactly — the row weighting
        // appears in the CDF construction and nowhere else. Writing the
        // cancellation out is worth it: carrying a spurious `sin(theta)` here
        // is the same class of bug as omitting it there, and it is invisible
        // except as a slow brightness drift towards the poles.
        luminance * (self.width * self.height) as f32 / (self.weighted_sum * 2.0 * PI * PI)
    }


    /// The light the sky brings onto a floor facing straight up with nothing
    /// in the way, by colour, the dome infinitely far: its irradiance, and
    /// what [`Self::irradiance_bound`] says in luminance.
    pub fn light_onto_a_floor(&self) -> Spectrum {
        let whole = self.onto_a_floor.get_or_init(|| {
            let across = std::f64::consts::TAU / self.width as f64;
            let light_of = |y: usize| {
                let (top, bottom) = self.row_cosines(y);
                let (top, bottom) = (f64::from(top), f64::from(bottom.max(0.0)));
                let row = (0..self.width).fold([0.0f64; 3], |sum, x| {
                    let t = self.image.texel(x, y);
                    [sum[0] + f64::from(t.x), sum[1] + f64::from(t.y), sum[2] + f64::from(t.z)]
                });
                // The cosine over the row's solid angle, exactly.
                row.map(|v| v * 0.5 * (top * top - bottom * bottom) * across)
            };
            // Plain threads rather than Rayon's, as `energy::table` has them
            // and for its reason: asked first from inside a Rayon worker, this
            // waited on the others, which waited on this.
            let rows: Vec<usize> = (0..self.height.div_ceil(2)).collect();
            let add = |a: [f64; 3], b: [f64; 3]| [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
            let sum = std::thread::scope(|scope| {
                let parts: Vec<_> = rows.chunks(rows.len().div_ceil(8).max(64)).map(|rows| scope.spawn(move || rows.iter().fold([0.0f64; 3], |sum, &y| add(sum, light_of(y))))).collect();
                parts.into_iter().fold([0.0f64; 3], |sum, part| add(sum, part.join().expect("adds up")))
            });
            Spectrum::from_rendering_rgb(Vec3 { x: sum[0] as f32, y: sum[1] as f32, z: sum[2] as f32 })
        });
        *whole * self.intensity
    }

    /// Steps of brightness to each doubling, and the doublings each side of
    /// one, that [`Self::brightest_over`] tells apart.
    const STEPS: (f32, f32) = (8.0, 24.0);

    /// How bright the brightest part of the sky is that takes up `solid_angle`
    /// steradians in all, by its strongest colour, to a tenth: what only a
    /// smaller part, the sun, is above.
    pub fn brightest_over(&self, solid_angle: f32) -> f32 {
        use rayon::prelude::*;
        let (fine, doublings) = Self::STEPS;
        let steps = (2.0 * fine * doublings) as usize;
        let tally = self.brightness.get_or_init(|| {
            let across = std::f32::consts::TAU / self.width as f32;
            let rows = (0..self.height).into_par_iter().fold(
                || vec![0.0f32; steps],
                |mut tally, y| {
                    let (top, bottom) = self.row_cosines(y);
                    let each = (top - bottom).abs() * across;
                    for x in 0..self.width {
                        let t = self.image.texel(x, y);
                        let step = (t.x.max(t.y).max(t.z).max(1e-30).log2() + doublings) * fine;
                        tally[(step.max(0.0) as usize).min(steps - 1)] += each;
                    }
                    tally
                },
            );
            rows.reduce(|| vec![0.0; steps], |a, b| a.iter().zip(&b).map(|(a, b)| a + b).collect())
        });
        let mut over = 0.0;
        let step = (0..steps).rev().find(|&step| {
            over += tally[step];
            over >= solid_angle
        });
        step.map_or(0.0, |step| ((step + 1) as f32 / fine - doublings).exp2()) * self.intensity
    }

    /// The most one direction drawn by [`Self::sample_irradiance`] can bring
    /// onto a surface at `origin` facing `normal`, in luminance.
    ///
    /// For a floor facing straight up under an infinite dome, every draw
    /// brings the same, and this is exactly the light onto it. Otherwise it
    /// is the whole sky's light: what a draw carries, before the surface's
    /// cosine, when the sky is drawn in proportion to its own brightness.
    pub fn irradiance_bound(&self, origin: Vec3, normal: Vec3) -> f32 {
        if self.weighted_sum <= 0.0 {
            return 0.0;
        }
        let per_texel = self.intensity * 2.0 * PI * PI / (self.width * self.height) as f32;
        if self.faces_up(normal) {
            return per_texel * self.upward_sum;
        }
        per_texel * self.weighted_sum * self.dome.spread_bound(origin)
    }

    /// A direction towards the sky for an estimate of the light onto a
    /// surface at `origin` facing `normal`, with the chance of keeping it.
    ///
    /// Drawn from the same CDF as [`Self::sample`], but across each texel in
    /// proportion to its solid angle, where `sample` goes evenly in latitude
    /// and so crowds each row towards the pole. A direction kept with
    /// probability [`IrradianceSample::keep`] is then distributed exactly as
    /// the light arriving on the surface — as the sky's own luminance, texel
    /// by texel, times the cosine — so whether something blocks it is, on
    /// average, the share of that light that is blocked.
    ///
    /// A floor facing straight up, which is nearly every catcher, is drawn
    /// that way outright, and every draw is kept. Turning draws away costs
    /// more than the draws: a sampler that keeps one in four spends its
    /// stratified dimensions on the three it throws away.
    pub fn sample_irradiance(&self, origin: Vec3, normal: Vec3, u: Vec2) -> Option<IrradianceSample> {
        if self.weighted_sum <= 0.0 {
            return None;
        }
        if self.faces_up(normal) {
            if self.upward_sum <= 0.0 {
                return None;
            }
            // Rows in proportion to the light they bring onto the floor, and
            // within a row cos θ in proportion to itself.
            let (x, y, dx, dy) = self.texel_at(&self.upward_cdf, u);
            let (top, bottom) = self.row_cosines(y);
            let bottom = bottom.max(0.0);
            let cos_theta = (bottom * bottom + dy * (top * top - bottom * bottom)).max(0.0).sqrt();
            return Some(IrradianceSample {
                direction: self.direction_at(x, dx, cos_theta),
                distance: f32::INFINITY,
                keep: 1.0,
            });
        }
        let (x, y, dx, dy) = self.texel_at(&self.marginal_cdf, u);
        let direction = self.direction_in(x, dx, y, dy);
        if self.dome.is_infinite() {
            return Some(IrradianceSample {
                direction,
                distance: f32::INFINITY,
                keep: normal.dot(direction).max(0.0),
            });
        }
        // Seen from `origin` rather than from the centre, a patch of sky
        // spans `1 / jacobian` times the solid angle, and brings that much
        // more light.
        let (seen, jacobian, distance) = self.dome.from_centre(origin, direction)?;
        let keep = normal.dot(seen).max(0.0) / (jacobian * self.dome.spread_bound(origin));
        Some(IrradianceSample {
            direction: seen,
            distance,
            keep: keep.min(1.0),
        })
    }

    /// Whether a surface facing `normal` faces straight up, near enough to
    /// be drawn for exactly ([`Self::sample_irradiance`]), under a dome far
    /// enough away for every point of it to see the same sky.
    fn faces_up(&self, normal: Vec3) -> bool {
        self.dome.is_infinite() && self.inverse_rotation.transform_vector(normal).y >= 1.0 - 1e-5
    }

    /// Cosines of the latitudes at the top and the bottom of row `y`.
    fn row_cosines(&self, y: usize) -> (f32, f32) {
        (
            (y as f32 / self.height as f32 * PI).cos(),
            ((y + 1) as f32 / self.height as f32 * PI).cos(),
        )
    }

    /// The world direction `dx` across column `x` at latitude `cos_theta`.
    fn direction_at(&self, x: usize, dx: f32, cos_theta: f32) -> Vec3 {
        let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
        let (sin_phi, cos_phi) = (((x as f32 + dx) / self.width as f32 - 0.5) * TAU).sin_cos();
        let local = Vec3 {
            x: sin_theta * sin_phi,
            y: cos_theta,
            z: -sin_theta * cos_phi,
        };
        self.rotation.transform_vector(local).normalize()
    }

    /// The world direction `dx` across the texel in column `x` of row `y` and
    /// `dy` down it, even over the solid angle the texel has, as the density
    /// says ([`Self::pdf`]).
    ///
    /// Even over its angle, a row's directions crowd towards the pole: under
    /// a sky of 16 by 8, an even one's, the light from right overhead was
    /// counted several times, and a glass ball focused it into a spot on the
    /// floor that is not there.
    fn direction_in(&self, x: usize, dx: f32, y: usize, dy: f32) -> Vec3 {
        let (top, bottom) = self.row_cosines(y);
        self.direction_at(x, dx, top + dy * (bottom - top))
    }

    /// The texel the CDFs put `u` in, with `marginal` choosing the row, and
    /// where in it.
    #[inline]
    fn texel_at(&self, marginal: &[f32], u: Vec2) -> (usize, usize, f32, f32) {
        // Marginal: pick a row.
        let y = find_interval(marginal, u.y);
        let dy = segment_offset(marginal, y, u.y);

        // Conditional: pick a column within it.
        let base = y * (self.width + 1);
        let row = &self.conditional_cdf[base..base + self.width + 1];
        let x = find_interval(row, u.x);
        let dx = segment_offset(row, x, u.x);
        (x, y, dx, dy)
    }

    /// Importance-sample a direction.
    pub fn sample(&self, u: Vec2) -> Option<EnvironmentSample> {
        if self.weighted_sum <= 0.0 {
            return None;
        }

        let (x, y, dx, dy) = self.texel_at(&self.marginal_cdf, u);

        let direction = self.direction_in(x, dx, y, dy);

        let pdf = self.pdf(direction);
        // Negated deliberately, so that a NaN density is rejected too.
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        if !(pdf > 0.0) {
            return None;
        }

        Some(EnvironmentSample {
            direction,
            radiance: self.radiance(direction),
            pdf,
            distance: f32::INFINITY,
        })
    }
}

/// Separate dark from bright, about the image's own mean luminance (§1.5).
///
/// Baked into the image rather than applied at lookup time, because contrast
/// changes the *function* being importance-sampled: leaving the CDF describing
/// the original would mean sampling one distribution and evaluating another,
/// which is the high-variance failure mode §5.2 calls out. So this runs before
/// [`Environment::new`] and the pyramid is built from the result.
///
/// The pivot is the mean of the log luminance — the photographic mid-tone —
/// rather than the arithmetic mean, which in an HDRI is dominated by whatever
/// small bright region is the sun and would make contrast behave like a
/// brightness control.
pub fn apply_contrast(image: &Image, contrast: f32) -> Image {
    if (contrast - 1.0).abs() < 1e-4 {
        return image.clone();
    }
    let contrast = contrast.max(0.01);

    let mut log_sum = 0.0f64;
    let mut counted = 0u64;
    for y in 0..image.height {
        for x in 0..image.width {
            let luminance = image.texel_spectrum(x, y).luminance();
            if luminance > 1e-6 {
                log_sum += (luminance as f64).ln();
                counted += 1;
            }
        }
    }
    if counted == 0 {
        return image.clone();
    }
    let pivot = (log_sum / counted as f64).exp() as f32;

    let mut out = image.clone();
    let channels = out.channels;
    for y in 0..out.height {
        for x in 0..out.width {
            let rgb = out.texel(x, y);
            let luminance = Spectrum::from_rendering_rgb(rgb).luminance();
            if luminance <= 1e-6 {
                continue;
            }
            // Scaled by the luminance ratio rather than raised per channel, so
            // increasing contrast does not also saturate every colour in the
            // sky.
            let scaled = pivot * (luminance / pivot).powf(contrast);
            let adjusted = rgb * (scaled / luminance);
            let base = (y * out.width + x) * channels;
            for (offset, value) in [adjusted.x, adjusted.y, adjusted.z]
                .into_iter()
                .enumerate()
                .take(channels.min(3))
            {
                out.data[base + offset] = value;
            }
        }
    }
    out
}

/// Index of the CDF interval containing `u`, by binary search.
fn find_interval(cdf: &[f32], u: f32) -> usize {
    let n = cdf.len() - 1;
    let mut lo = 0usize;
    let mut hi = n;
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if cdf[mid] <= u {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo.min(n - 1)
}

/// The mean of `max(0, cos θ)` over row `y` of `height`, by solid angle: how
/// squarely the row faces straight up, on average. Solid angle is even in
/// `cos θ`, so it is the mean of the clamped line between the row's edges.
fn upward_cosine(y: usize, height: usize) -> f32 {
    let top = (y as f32 / height as f32 * PI).cos();
    let bottom = ((y + 1) as f32 / height as f32 * PI).cos();
    if bottom >= 0.0 {
        (top + bottom) * 0.5
    } else if top <= 0.0 {
        0.0
    } else {
        top * top / (2.0 * (top - bottom))
    }
}

/// Position of `u` within CDF interval `i`, in `[0, 1)`.
///
/// Reusing the sample this way rather than drawing a fresh one keeps the
/// stratification of the input: a low-discrepancy sample stays low-discrepancy
/// through the warp.
fn segment_offset(cdf: &[f32], i: usize, u: f32) -> f32 {
    let width = cdf[i + 1] - cdf[i];
    if width > 0.0 {
        ((u - cdf[i]) / width).clamp(0.0, 1.0 - f32::EPSILON)
    } else {
        0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::math::{vec2, vec3};
    use tequila_core::rng::Pcg32;
    use tequila_core::sampling::sample_uniform_sphere;
    use tequila_texture::image::ColorSpace;

    fn constant_env(radiance: f32) -> Environment {
        Environment::new(
            Arc::new(Image::constant(64, 32, Vec3::splat(radiance))),
            1.0,
        )
    }

    /// The brightest thing of a size is found whatever is brighter and
    /// smaller, by its strongest colour, and follows the intensity.
    #[test]
    fn the_brightest_part_of_a_size_leaves_out_the_sun() {
        let mut image = Image::constant(512, 256, Vec3::splat(0.2));
        // On the horizon a texel is (2 pi / 512)^2 of a steradian: 1.5e-4.
        let mut paint = |left: usize, wide: usize, high: usize, colour: [f32; 3]| {
            for y in 128..128 + high {
                for x in left..left + wide {
                    image.data[(y * 512 + x) * 3..][..3].copy_from_slice(&colour);
                }
            }
        };
        paint(100, 2, 2, [40_000.0, 30_000.0, 20_000.0]);
        paint(300, 20, 30, [3.0, 12.0, 6.0]);
        let mut env = Environment::new(Arc::new(image), 1.0);
        let close = |is: f32, wanted: f32| assert!(is >= wanted && is < wanted * 1.1, "{is} for {wanted}");
        close(env.brightest_over(2e-4), 40_000.0);
        close(env.brightest_over(2e-3), 12.0);
        close(env.brightest_over(1.0), 0.2);
        env.set_intensity(3.0);
        close(env.brightest_over(2e-3), 36.0);
    }

    /// An environment's pixels are in the rendering space already: a loaded
    /// HDRI is converted as it loads (`tequila_scene::environment`), and the
    /// sky and the pins paint in it. Looking them up must not convert them a
    /// second time. It did, and every HDRI came out a primaries conversion
    /// short of its own colour — a lawn greyer and a sky paler than the file,
    /// next to the same file rendered in Blender.
    #[test]
    fn an_environment_shows_its_pixels_as_they_are() {
        let colour = vec3(0.2, 0.5, 0.1);
        let env = Environment::new(Arc::new(Image::constant(16, 8, colour)), 1.0);
        for direction in [vec3(0.0, 0.0, -1.0), vec3(1.0, 0.0, 0.0), vec3(0.3, 0.8, 0.2).normalize()] {
            let lit = env.radiance(direction).to_rendering_rgb();
            let seen = env.background_radiance_from(Vec3::ZERO, direction).to_rendering_rgb();
            assert!((lit - colour).length() < 1e-4, "lit {lit:?}, pixels {colour:?}");
            assert!((seen - colour).length() < 1e-4, "seen {seen:?}, pixels {colour:?}");
        }
        let radiance = Spectrum { r: 0.3, g: 0.6, b: 0.9 };
        let uniform = Environment::uniform(radiance).radiance(vec3(0.0, 1.0, 0.0));
        assert!((uniform.to_rendering_rgb() - radiance.to_rendering_rgb()).length() < 1e-4, "{uniform:?}");
    }

    fn finite_dome(radius: f32) -> Dome {
        Dome {
            radius: Some(radius),
            height: 0.0,
            flatten: false,
        }
    }

    /// The consistency that makes MIS correct: the density `sample_from`
    /// reports must be the one `pdf_from` would assign to the direction it
    /// produced. If they disagree the weights are computed against a
    /// distribution nothing drew from, and the error shows up as an energy
    /// shift no amount of sampling removes.
    #[test]
    fn a_finite_dome_agrees_with_its_own_density() {
        // Flattened with the centre well above the floor, so that the ground
        // disc is large; the points stay off the floor itself, which sees the
        // whole disc edge-on.
        let flat = Dome {
            radius: Some(50.0),
            height: 20.0,
            flatten: true,
        };
        let mut rng = Pcg32::new(7, 11);
        let cases = [
            (finite_dome(50.0), Vec3::ZERO),
            (finite_dome(50.0), vec3(12.0, 3.0, -7.0)),
            (finite_dome(50.0), vec3(-30.0, 1.0, 20.0)),
            (flat, vec3(12.0, 3.0, -7.0)),
            (flat, vec3(-30.0, 1.0, 20.0)),
        ];
        for (dome, origin) in cases {
            let mut env = sun_env(20, 8, 500.0);
            env.set_dome(dome);
            for _ in 0..2000 {
                let u = vec2(rng.next_f32(), rng.next_f32());
                let Some(sample) = env.sample_from(origin, u) else {
                    continue;
                };
                let recovered = env.pdf_from(origin, sample.direction);
                let ratio = recovered / sample.pdf;
                assert!(
                    (ratio - 1.0).abs() < 2e-2,
                    "{dome:?} at {origin:?}: sample said {} and pdf says {recovered}",
                    sample.pdf
                );
            }
        }
    }

    /// A dome far larger than the scene has to behave like an infinite one.
    /// This is the limit the Size control slides towards, and a mapping that
    /// did not converge to it would make the default setting a special case.
    #[test]
    fn a_very_large_dome_matches_an_infinite_one() {
        let plain = sun_env(20, 8, 500.0);
        let mut large = sun_env(20, 8, 500.0);
        large.set_dome(finite_dome(1.0e6));

        let mut rng = Pcg32::new(3, 5);
        for _ in 0..500 {
            let direction = sample_uniform_sphere(vec2(rng.next_f32(), rng.next_f32()));
            let a = plain.radiance(direction);
            let b = large.radiance_from(vec3(1.0, 2.0, 3.0), direction);
            assert!(
                (a.luminance() - b.luminance()).abs() <= 1e-3 * a.luminance().max(1.0),
                "{a:?} vs {b:?}"
            );
            let pa = plain.pdf(direction);
            let pb = large.pdf_from(vec3(1.0, 2.0, 3.0), direction);
            if pa > 1e-4 {
                assert!((pb / pa - 1.0).abs() < 1e-2, "{pa} vs {pb}");
            }
        }
    }

    /// A uniform sky surrounds every point inside the dome completely, so
    /// the light arriving from all directions is 4πL wherever the point
    /// stands. Agreement between `sample_from` and `pdf_from` cannot show
    /// this, and neither can a dome too large for the point to be off its
    /// centre: a density converted the wrong way round passes both, and only
    /// shows as a sky that brightens towards the dome's wall. Flattened, the
    /// ground stands in for the lower cap, and a centre well above the floor
    /// widens the band of sphere just above the ground's rim, which is easy
    /// to hand to the ground by mistake.
    #[test]
    fn a_close_dome_delivers_the_whole_sky_off_its_centre() {
        let plain = Dome {
            radius: Some(4.0),
            height: 1.0,
            flatten: false,
        };
        let flat = Dome {
            radius: Some(4.0),
            height: 2.5,
            flatten: true,
        };
        let cases = [
            (plain, vec3(0.0, 1.0, 0.0)),
            (plain, vec3(2.5, 0.0, 0.5)),
            (plain, vec3(0.0, 1.0, 3.5)),
            (flat, vec3(0.0, 2.5, 0.0)),
            (flat, vec3(2.0, 0.3, -1.0)),
            (flat, vec3(-0.5, 1.0, 2.8)),
        ];
        let mut failures = Vec::new();
        for (dome, origin) in cases {
            let mut env = constant_env(0.5);
            env.set_dome(dome);
            let expected = 4.0 * PI as f64 * env.radiance(Vec3::Y).luminance() as f64;

            // Stratified, so that 2% is many standard errors wide.
            let n = 400;
            let mut rng = Pcg32::new(13, 17);
            let mut sum = 0.0f64;
            for i in 0..n {
                for j in 0..n {
                    let u = vec2(
                        ((i as f32 + rng.next_f32()) / n as f32).min(1.0 - f32::EPSILON),
                        ((j as f32 + rng.next_f32()) / n as f32).min(1.0 - f32::EPSILON),
                    );
                    if let Some(sample) = env.sample_from(origin, u) {
                        sum += (sample.radiance.luminance() / sample.pdf) as f64;
                    }
                }
            }
            let mean = sum / (n * n) as f64;
            if (mean / expected - 1.0).abs() > 2e-2 {
                failures.push(format!("{dome:?} at {origin:?}: {mean:.4}, not {expected:.4}"));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Size is not cosmetic: with a dome close to the scene, two points see
    /// different parts of the sky. That parallax is the whole reason the
    /// control exists, so a mapping that produced the same lookup everywhere
    /// would be a no-op wearing a slider.
    #[test]
    fn a_close_dome_shows_parallax() {
        // A horizontal ramp, so *every* azimuth reads a different value and
        // the test cannot pass or fail on whether it happened to hit a sun.
        let (w, h) = (64usize, 32usize);
        let mut data = vec![0.0f32; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let value = 0.1 + x as f32 / w as f32;
                for c in 0..3 {
                    data[(y * w + x) * 3 + c] = value;
                }
            }
        }
        let mut env = Environment::new(
            Arc::new(Image {
                width: w,
                height: h,
                channels: 3,
                data,
                color_space: ColorSpace::Raw,
            }),
            1.0,
        );
        env.set_dome(finite_dome(10.0));
        let direction = vec3(0.0, 0.3, -1.0).normalize();
        let near = env.radiance_from(vec3(-6.0, 0.0, 0.0), direction);
        let far = env.radiance_from(vec3(6.0, 0.0, 0.0), direction);
        assert!(
            (near.luminance() - far.luminance()).abs() > 1e-4,
            "the dome looks identical from both sides: {near:?} vs {far:?}"
        );
    }

    /// Flatten replaces the bottom of the dome with the ground plane. A ray
    /// aimed steeply down must therefore read the image from where it meets
    /// the floor, not from the bottom pole — which is what stops the floor
    /// from visibly curving.
    #[test]
    fn flattening_puts_the_lower_dome_on_the_ground() {
        let dome = Dome {
            radius: Some(20.0),
            height: 5.0,
            flatten: true,
        };
        let origin = vec3(0.0, 2.0, 0.0);
        let down = vec3(0.3, -1.0, 0.0).normalize();
        let hit = dome.surface_point(origin, down).expect("a dome hit");
        assert!(
            hit.point.y.abs() < 1e-4,
            "a downward ray should land on the ground, not at {:?}",
            hit.point
        );

        // And the round trip holds: the direction that lookup reports must be
        // the one from_centre maps back to this same point.
        let (local, _) = dome.lookup(origin, down);
        let (direction, _, _) = dome.from_centre(origin, local).expect("an inverse");
        assert!(
            (direction - down).length() < 1e-3,
            "{direction:?} is not {down:?}"
        );
    }

    /// Straight up is unaffected by flattening — only the lower half of the
    /// dome is replaced, and a version that moved the sky would put the sun
    /// somewhere new every time the ground was switched on.
    #[test]
    fn flattening_leaves_the_upper_dome_alone() {
        let plain = Dome {
            radius: Some(20.0),
            height: 0.0,
            flatten: false,
        };
        let flat = Dome {
            flatten: true,
            ..plain
        };
        for direction in [Vec3::Y, vec3(0.5, 0.8, -0.2).normalize()] {
            let (a, _) = plain.lookup(Vec3::ZERO, direction);
            let (b, _) = flat.lookup(Vec3::ZERO, direction);
            assert!((a - b).length() < 1e-6, "{a:?} vs {b:?}");
        }
    }

    /// Contrast separates dark from bright about the image's own mid-tone, so
    /// the mid-tone itself must not move. Otherwise the control is a disguised
    /// brightness slider and the two can never be adjusted independently.
    #[test]
    fn contrast_pivots_on_the_image_mid_tone() {
        let (w, h) = (32usize, 16usize);
        let mut data = vec![0.0f32; w * h * 3];
        // A log-uniform spread, so the geometric mean is a real mid-tone
        // rather than an artefact of two values.
        for i in 0..w * h {
            let value = f32::exp2(-4.0 + 8.0 * (i as f32 / (w * h - 1) as f32));
            for c in 0..3 {
                data[i * 3 + c] = value;
            }
        }
        let image = Image {
            width: w,
            height: h,
            channels: 3,
            data,
            color_space: ColorSpace::Raw,
        };

        let boosted = apply_contrast(&image, 1.8);
        let reduced = apply_contrast(&image, 0.5);

        // The geometric mean is the pivot, and it is where the middle sample
        // sits in a log-uniform ramp.
        let middle = (w * h) / 2;
        let (x, y) = (middle % w, middle / w);
        let original = image.texel(x, y).x;
        for (name, adjusted) in [("boosted", &boosted), ("reduced", &reduced)] {
            let value = adjusted.texel(x, y).x;
            assert!(
                (value / original - 1.0).abs() < 0.05,
                "{name} moved the mid-tone: {original} -> {value}"
            );
        }

        // And it has to actually separate: the brightest texel moves away from
        // the pivot when contrast rises and towards it when it falls.
        let brightest = image.texel(w - 1, h - 1).x;
        assert!(boosted.texel(w - 1, h - 1).x > brightest * 1.5);
        assert!(reduced.texel(w - 1, h - 1).x < brightest * 0.9);
    }

    /// Contrast of exactly 1 must not touch a single texel. A control that
    /// altered the image at its neutral value could not be switched off.
    #[test]
    fn neutral_contrast_is_the_identity() {
        let image = Image::constant(8, 4, Vec3::splat(0.3));
        let out = apply_contrast(&image, 1.0);
        assert_eq!(out.data, image.data);
    }

    /// An image with a single bright texel — a stand-in for the sun, and the
    /// case that makes importance sampling mandatory.
    fn sun_env(sun_x: usize, sun_y: usize, brightness: f32) -> Environment {
        let (w, h) = (64usize, 32usize);
        let mut data = vec![0.01f32; w * h * 3];
        let i = (sun_y * w + sun_x) * 3;
        data[i] = brightness;
        data[i + 1] = brightness;
        data[i + 2] = brightness;
        Environment::new(
            Arc::new(Image {
                width: w,
                height: h,
                channels: 3,
                data,
                color_space: ColorSpace::LinearSrgb,
            }),
            1.0,
        )
    }

    /// Total radiance arriving from the whole sphere, by deterministic
    /// quadrature.
    ///
    /// Uniform Monte Carlo is useless as a reference here: it hits a
    /// one-texel sun roughly once in two thousand samples, so its own error
    /// bars are wider than the discrepancies these tests are looking for.
    /// Quadrature over the sphere has no such problem.
    fn integrate_radiance(env: &Environment) -> f64 {
        const THETA_STEPS: usize = 2048;
        const PHI_STEPS: usize = 4096;
        let d_theta = PI / THETA_STEPS as f32;
        let d_phi = 2.0 * PI / PHI_STEPS as f32;
        let mut sum = 0.0f64;
        for ti in 0..THETA_STEPS {
            let theta = (ti as f32 + 0.5) * d_theta;
            let (sin_theta, cos_theta) = theta.sin_cos();
            for pi in 0..PHI_STEPS {
                let phi = (pi as f32 + 0.5) * d_phi - PI;
                let d = vec3(sin_theta * phi.sin(), cos_theta, -sin_theta * phi.cos());
                sum += (env.radiance(d).luminance() * sin_theta) as f64;
            }
        }
        sum * (d_theta * d_phi) as f64
    }

    /// The PDF must integrate to 1 over the sphere. Everything else in the
    /// sampler is downstream of this.
    #[test]
    fn pdf_integrates_to_one_over_the_sphere() {
        for env in [constant_env(1.0), sun_env(10, 8, 500.0)] {
            let mut rng = Pcg32::new(1, 1);
            let n = 400_000;
            let mut sum = 0.0f64;
            for _ in 0..n {
                let d = sample_uniform_sphere(vec2(rng.next_f32(), rng.next_f32()));
                // Uniform sphere pdf is 1 / 4pi.
                sum += (env.pdf(d) * 4.0 * PI) as f64;
            }
            let integral = sum / n as f64;
            assert!(
                (integral - 1.0).abs() < 0.02,
                "pdf integrates to {integral}"
            );
        }
    }

    /// `sample` must draw from exactly the distribution `pdf` describes.
    ///
    /// If they disagree, `radiance / pdf` is a biased estimator of the
    /// environment's total radiance — and it is biased in a way that looks
    /// like "the HDRI is a bit too bright", which no visual inspection
    /// catches.
    #[test]
    fn sample_and_pdf_agree() {
        for (name, env) in [
            ("uniform", constant_env(2.0)),
            ("one-texel sun", sun_env(40, 20, 800.0)),
        ] {
            let reference = integrate_radiance(&env);
            let mut rng = Pcg32::new(2, 2);
            let n = 400_000;
            let mut estimate = 0.0f64;
            for _ in 0..n {
                if let Some(s) = env.sample(vec2(rng.next_f32(), rng.next_f32())) {
                    estimate += (s.radiance.luminance() / s.pdf) as f64;
                }
            }
            estimate /= n as f64;

            let relative = (estimate - reference).abs() / reference.max(1e-9);
            assert!(
                relative < 0.02,
                "{name}: importance sampling gives {estimate}, quadrature says {reference}"
            );
        }
    }

    /// The point of the exercise: importance sampling must find a small bright
    /// sun with far lower variance than uniform sampling. Without this an
    /// outdoor scene is unusable, per §5.2.
    #[test]
    fn importance_sampling_beats_uniform_on_a_small_sun() {
        let env = sun_env(20, 12, 5000.0);
        let mut rng = Pcg32::new(3, 3);
        let n = 20_000;

        let variance_of = |mut f: Box<dyn FnMut() -> f64>| {
            let mut mean = 0.0f64;
            let mut m2 = 0.0f64;
            for i in 1..=n {
                let x = f();
                let delta = x - mean;
                mean += delta / i as f64;
                m2 += delta * (x - mean);
            }
            (mean, m2 / (n - 1) as f64)
        };

        let env_a = env.clone();
        let mut rng_a = rng;
        let (mean_is, var_is) = variance_of(Box::new(move || {
            match env_a.sample(vec2(rng_a.next_f32(), rng_a.next_f32())) {
                Some(s) => (s.radiance.luminance() / s.pdf) as f64,
                None => 0.0,
            }
        }));

        let env_b = env.clone();
        let (mean_uniform, var_uniform) = variance_of(Box::new(move || {
            let d = sample_uniform_sphere(vec2(rng.next_f32(), rng.next_f32()));
            (env_b.radiance(d).luminance() * 4.0 * PI) as f64
        }));

        // Both estimate the same quantity, and importance sampling gets
        // there accurately with the sample budget given...
        let reference = integrate_radiance(&env);
        assert!(
            (mean_is - reference).abs() / reference < 0.05,
            "importance sampling gives {mean_is}, quadrature says {reference}"
        );
        // ...while uniform sampling, with the same budget, is nowhere near.
        // (Its mean is not asserted: that is exactly the point.)
        assert!(
            var_is * 50.0 < var_uniform,
            "importance sampling only reduced variance from {var_uniform} to {var_is}"
        );
        let _ = mean_uniform;
    }

    /// Row weighting by `sin(theta)`: without it the poles are over-sampled.
    /// A uniform environment must produce directions distributed uniformly
    /// over the *sphere*, not over the image.
    #[test]
    fn sampling_a_uniform_environment_is_uniform_on_the_sphere() {
        let env = constant_env(1.0);
        let mut rng = Pcg32::new(4, 4);
        // Bin by cos(theta): equal-area bands on the sphere.
        const BINS: usize = 10;
        let mut counts = [0u32; BINS];
        let n = 200_000;
        for _ in 0..n {
            if let Some(s) = env.sample(vec2(rng.next_f32(), rng.next_f32())) {
                let bin = (((s.direction.y + 1.0) * 0.5 * BINS as f32) as usize).min(BINS - 1);
                counts[bin] += 1;
            }
        }
        let expected = n as f32 / BINS as f32;
        for (i, &c) in counts.iter().enumerate() {
            let ratio = c as f32 / expected;
            assert!(
                (ratio - 1.0).abs() < 0.06,
                "band {i} has {ratio:.3}x the expected count (poles over-weighted?)"
            );
        }
    }

    /// Rotation must move the lighting without touching the CDF, since that is
    /// what makes the rotation slider interactive.
    #[test]
    fn rotation_moves_the_light_without_rebuilding() {
        let mut env = sun_env(0, 16, 1000.0);
        let before = env.sample(vec2(0.5, 0.5)).unwrap().direction;
        let cdf_before = env.conditional_cdf.clone();

        env.set_rotation_y(std::f32::consts::FRAC_PI_2);
        let after = env.sample(vec2(0.5, 0.5)).unwrap().direction;

        assert_eq!(cdf_before, env.conditional_cdf, "CDF was rebuilt");
        assert!(
            (before - after).length() > 0.5,
            "rotation did not move the light: {before:?} -> {after:?}"
        );
        // The vertical component is unchanged by a rotation about Y.
        assert!((before.y - after.y).abs() < 1e-4);
    }

    #[test]
    fn radiance_scales_with_intensity() {
        let mut env = constant_env(1.0);
        let d = vec3(0.3, 0.5, -0.8).normalize();
        let base = env.radiance(d).luminance();
        env.set_intensity(3.0);
        assert!((env.radiance(d).luminance() / base - 3.0).abs() < 1e-4);
        // Intensity must not disturb the sampling distribution.
        assert!(env.pdf(d) > 0.0);
    }

    #[test]
    fn a_black_environment_samples_nothing_rather_than_dividing_by_zero() {
        let env = Environment::new(Arc::new(Image::constant(8, 4, Vec3::ZERO)), 1.0);
        assert!(env.sample(vec2(0.5, 0.5)).is_none());
        assert_eq!(env.pdf(vec3(0.0, 1.0, 0.0)), 0.0);
        assert!(env.radiance(vec3(0.0, 1.0, 0.0)).is_black());
    }

    /// What a rejection sampler keeps of [`Environment::sample_irradiance`]'s
    /// draws, times the bound, is the light onto the surface. Checked against
    /// quadrature of the radiance itself, under an even sky and with a sun,
    /// facing up (where every draw is kept), sideways and down; and from off
    /// centre in a close dome, where an even sky still brings π·L and a bound
    /// too small for the jacobian there would come out short. Flattened too:
    /// a floor on the ground sees only the sphere above it, whose draws go
    /// through the same lookup from the centre as everything else's.
    ///
    /// No surface here has the sun on its horizon. The sampler weighs the sky
    /// texel by texel and the radiance is read bilinearly; the two agree on
    /// every texel's total but not on where in it the light is, and with a
    /// one-texel sun six degrees across, that decides how much of it is above
    /// a horizon through it.
    /// Light drawn from the sky, each draw over its density, adds up to the
    /// light there is in every part of it: right overhead too, where a row of
    /// a small picture is a wide cap.
    #[test]
    fn draws_from_the_sky_add_up_in_every_part_of_it() {
        let sky = Environment::uniform(Spectrum::ONE);
        // A row's share of the draws is what is to be told apart.
        let (across, down) = (512, 1 << 13);
        for facing in [None, Some(Vec3::Y), Some(vec3(1.0, 0.2, 0.0).normalize())] {
            for (what, middle, reach) in [("overhead", Vec3::Y, 0.12f32), ("overhead, wider", Vec3::Y, 0.3), ("aslant", vec3(0.6, 0.8, 0.0), 0.3), ("aside", vec3(1.0, 0.02, 0.0).normalize(), 0.3)] {
                let mut sum = 0.0f64;
                for i in 0..across * down {
                    let u = Vec2 { x: ((i % across) as f32 + 0.5) / across as f32, y: ((i / across) as f32 + 0.5) / down as f32 };
                    if let Some(sample) = sky.sample_facing(Vec3::ZERO, facing, u) {
                        if sample.direction.dot(middle) > reach.cos() {
                            sum += f64::from(sample.radiance.g / sample.pdf);
                        }
                    }
                }
                let found = (sum / (across * down) as f64) as f32;
                let whole = TAU * (1.0 - reach.cos());
                assert!((found / whole - 1.0).abs() < 0.02, "{what}, facing {facing:?}: {found} of light, and there is {whole}");
            }
        }
    }

    #[test]
    fn kept_irradiance_draws_add_up_to_the_irradiance() {
        let estimate = |env: &Environment, origin: Vec3, normal: Vec3| {
            let mut rng = Pcg32::new(6, 6);
            let n = 200_000;
            let mut kept = 0.0f64;
            for _ in 0..n {
                if let Some(s) = env.sample_irradiance(origin, normal, vec2(rng.next_f32(), rng.next_f32())) {
                    assert!((0.0..=1.0).contains(&s.keep), "kept with a chance of {}", s.keep);
                    assert!((s.direction.length() - 1.0).abs() < 1e-4);
                    // A floor facing straight up is drawn for outright.
                    if normal == Vec3::Y && env.dome().is_infinite() {
                        assert_eq!(s.keep, 1.0);
                    }
                    kept += f64::from(s.keep);
                }
            }
            f64::from(env.irradiance_bound(origin, normal)) * kept / f64::from(n)
        };
        let quadrature = |env: &Environment, normal: Vec3| {
            const THETA_STEPS: usize = 1024;
            const PHI_STEPS: usize = 2048;
            let d_theta = PI / THETA_STEPS as f32;
            let d_phi = 2.0 * PI / PHI_STEPS as f32;
            let mut sum = 0.0f64;
            for ti in 0..THETA_STEPS {
                let (sin_theta, cos_theta) = ((ti as f32 + 0.5) * d_theta).sin_cos();
                for pi in 0..PHI_STEPS {
                    let phi = (pi as f32 + 0.5) * d_phi - PI;
                    let d = vec3(sin_theta * phi.sin(), cos_theta, -sin_theta * phi.cos());
                    sum += (env.radiance(d).luminance() * normal.dot(d).max(0.0) * sin_theta) as f64;
                }
            }
            sum * (d_theta * d_phi) as f64
        };
        for (name, env) in [("an even sky", constant_env(0.5)), ("a sun", sun_env(40, 9, 500.0))] {
            for normal in [Vec3::Y, vec3(0.8, 0.0, -0.6), vec3(0.3, -0.5, 0.81).normalize(), -Vec3::Y] {
                let (got, expected) = (estimate(&env, Vec3::ZERO, normal), quadrature(&env, normal));
                assert!(
                    (got - expected).abs() <= 0.02 * expected + 1e-4,
                    "{name}, facing {normal:?}: {got:.4} against {expected:.4} by quadrature"
                );
            }
        }
        let mut dome = constant_env(0.5);
        dome.set_dome(Dome {
            radius: Some(4.0),
            height: 1.0,
            flatten: false,
        });
        let got = estimate(&dome, vec3(2.5, 0.0, 0.5), Vec3::Y);
        let expected = f64::from(PI * 0.5);
        assert!((got - expected).abs() < 0.02 * expected, "in a close dome: {got:.4} against {expected:.4}");
        dome.set_dome(Dome {
            radius: Some(4.0),
            height: 2.5,
            flatten: true,
        });
        let got = estimate(&dome, vec3(2.5, 0.0, -1.0), Vec3::Y);
        assert!((got - expected).abs() < 0.02 * expected, "in a close, flattened dome: {got:.4} against {expected:.4}");
    }

    /// Drawing only what a surface can see ([`Environment::sample_facing`])
    /// is a density over the sphere for every facing, agrees with its own
    /// draws, puts nothing behind the surface, gives every direction in
    /// front that has light some chance, and estimates the same light onto
    /// the surface as drawing from the whole sky.
    #[test]
    fn drawing_what_a_surface_faces_is_a_density_and_estimates_the_same() {
        let env = sun_env(40, 10, 400.0);
        let mut rng = Pcg32::new(11, 3);
        let normals = [vec3(0.0, 1.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(-0.3, -0.2, 0.93).normalize(), vec3(0.6, -0.7, -0.4).normalize()];
        for n in normals {
            // A density: the integral over the sphere is 1, or 0 where
            // nothing lights a surface facing that way.
            // By quadrature, at four points to each of the image's texels.
            let (gw, gh) = (256usize, 128usize);
            let mut integral = 0.0f64;
            for gy in 0..gh {
                for gx in 0..gw {
                    let uv = vec2((gx as f32 + 0.5) / gw as f32, (gy as f32 + 0.5) / gh as f32);
                    let d = tequila_core::sampling::equirect_to_direction(uv);
                    let solid = 2.0 * std::f64::consts::PI * std::f64::consts::PI * (uv.y as f64 * std::f64::consts::PI).sin() / (gw * gh) as f64;
                    let pdf = env.pdf_facing(Vec3::ZERO, d, Some(n));
                    integral += pdf as f64 * solid;
                    if pdf == 0.0 && d.dot(n) > 0.0 {
                        assert!(env.radiance(d).luminance() == 0.0 || env.pdf(d) == 0.0, "{n:?}: a lit direction in front of the surface could never be drawn: {d:?}");
                    }
                }
            }
            let _ = sample_uniform_sphere(vec2(rng.next_f32(), rng.next_f32()));
            assert!((integral - 1.0).abs() < 0.03, "{n:?}: the density integrates to {integral}");
            // Its draws: their density is the one it reports, none lies
            // wholly behind the surface's tiles, and the light onto the
            // surface they estimate is the whole sky's.
            let (mut facing_estimate, mut whole_estimate) = (0.0f64, 0.0f64);
            let draws = 200_000;
            for i in 0..draws {
                let u = vec2((i as f32 + 0.5) / draws as f32, rng.next_f32());
                if let Some(s) = env.sample_facing(Vec3::ZERO, Some(n), u) {
                    let pdf = env.pdf_facing(Vec3::ZERO, s.direction, Some(n));
                    assert!((pdf - s.pdf).abs() <= 1e-3 * pdf.max(1.0), "{n:?}: sampled pdf {} against {pdf}", s.pdf);
                    facing_estimate += (s.radiance.luminance() * s.direction.dot(n).max(0.0) / s.pdf) as f64;
                }
                if let Some(s) = env.sample(u) {
                    whole_estimate += (s.radiance.luminance() * s.direction.dot(n).max(0.0) / s.pdf) as f64;
                }
            }
            let (a, b) = (facing_estimate / draws as f64, whole_estimate / draws as f64);
            // The light onto the surface by quadrature, over a grid much finer
            // than the image's texels.
            let (gw, gh) = (1024usize, 512usize);
            let mut reference = 0.0f64;
            for gy in 0..gh {
                for gx in 0..gw {
                    let uv = vec2((gx as f32 + 0.5) / gw as f32, (gy as f32 + 0.5) / gh as f32);
                    let d = tequila_core::sampling::equirect_to_direction(uv);
                    let solid = 2.0 * std::f64::consts::PI * std::f64::consts::PI * (uv.y as f64 * std::f64::consts::PI).sin() / (gw * gh) as f64;
                    reference += (env.radiance(d).luminance() * d.dot(n).max(0.0)) as f64 * solid;
                }
            }
            assert!((a - reference).abs() < 0.01 * reference.max(1e-3), "{n:?}: drawn by facing {a}, by quadrature {reference} (from the whole sky {b})");
        }
    }

    #[test]
    fn sampled_directions_are_unit_length_and_finite() {
        let env = sun_env(31, 15, 200.0);
        let mut rng = Pcg32::new(5, 5);
        for _ in 0..20_000 {
            if let Some(s) = env.sample(vec2(rng.next_f32(), rng.next_f32())) {
                assert!((s.direction.length() - 1.0).abs() < 1e-4);
                assert!(s.pdf.is_finite() && s.pdf > 0.0);
                assert!(s.radiance.is_finite());
            }
        }
    }
}

//! Analytic lights and how to sample them (`docs/01-RENDERER-CORE.md` §5.1).
//!
//! ## Why area lights are sampled by solid angle
//!
//! The obvious way to sample a rectangular light is to pick a uniform point on
//! its surface and convert the area density to a solid-angle one by `d²/cosθ`.
//! It is a few lines, and it is what most renderers start with.
//!
//! It also falls apart in exactly the case product rendering is made of: a large
//! softbox close to the subject. Points near the edge of the rectangle subtend a
//! far smaller solid angle than points near the middle, so a uniform draw over
//! the *area* is a wildly non-uniform draw over the *directions that matter*,
//! and the `d²/cosθ` factor swings over orders of magnitude across a single
//! light. The result is a noisy image that more samples clean up only slowly.
//!
//! Sampling the spherical rectangle directly [Ureña et al. 2013] draws uniformly
//! in solid angle instead, so the density is constant and the variance from the
//! light's geometry disappears entirely. §5.1 calls this out as "why this is
//! worth the complexity", and the difference is visible at any sample count.
//!
//! The method needs the shading point to be off the light's plane and outside
//! its extent to be well-conditioned, so [`AreaLight::sample`] falls back to
//! area sampling when the spherical rectangle degenerates — which §5.1 also asks
//! for.
//!
//! ## Delta lights have no MIS partner
//!
//! A point or spot light occupies no solid angle, so a BSDF sample can never hit
//! one by chance. Its PDF is formally infinite, and the MIS weight on the
//! light-sampling side is 1. Representing that as a large finite number instead
//! would make every MIS weight subtly wrong; [`LightSample::is_delta`] says so
//! explicitly and the integrator branches on it.

use crate::ies::IesProfile;
use tequila_core::ids::LightId;
use tequila_core::math::{Aabb, Onb, Vec2, Vec3};
use tequila_core::spectrum::Spectrum;
use std::f32::consts::{PI, TAU};
use std::sync::Arc;

/// What a light may illuminate (§5.4).
///
/// Not a physical property — a real lamp cannot light a surface without
/// appearing in its reflection — but a control every product renderer has,
/// because a photographer's fill light is often wanted for its light and not
/// for the rectangle it leaves in the lacquer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Visibility {
    /// Seen directly by camera rays.
    pub camera: bool,
    /// Contributes to diffuse shading.
    pub diffuse: bool,
    /// Contributes to specular shading, and so appears in reflections.
    pub specular: bool,
    /// Casts shadows.
    pub shadow: bool,
}

impl Default for Visibility {
    fn default() -> Self {
        Visibility {
            camera: true,
            diffuse: true,
            specular: true,
            shadow: true,
        }
    }
}

impl Visibility {
    /// A light that lights but is never seen: the classic invisible fill.
    pub const HIDDEN: Visibility = Visibility {
        camera: false,
        diffuse: true,
        specular: true,
        shadow: true,
    };

    pub fn lights_anything(&self) -> bool {
        self.diffuse || self.specular
    }
}

/// Which of the lamps' light a surface can take, for choosing one that
/// lights it ([`LightSet::select_at`]): a lamp kept to reflections lights a
/// matte floor no more than one that is off does, and a floor whose samples
/// went to a large softbox of that kind had next to none left for the lamp
/// that lights it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Takes {
    /// Light reaches it from both sides: it lets light through.
    pub two_sided: bool,
    /// It has a matte lobe, which takes the light of a lamp that lights
    /// diffusely.
    pub matte: bool,
    /// It has a glossy one, which takes that of a lamp that shows in
    /// reflections. Not a mirror-smooth one, which no light sample can hit.
    pub glossy: bool,
}

impl Takes {
    /// All there is, on the side it faces.
    pub const ALL: Takes = Takes { two_sided: false, matte: true, glossy: true };
    /// A matte surface.
    pub const MATTE: Takes = Takes { two_sided: false, matte: true, glossy: false };

    pub fn of(flags: tequila_materials::BsdfFlags) -> Takes {
        use tequila_materials::BsdfFlags;
        Takes { two_sided: flags.contains(BsdfFlags::TRANSMISSION), matte: flags.contains(BsdfFlags::DIFFUSE), glossy: flags.contains(BsdfFlags::GLOSSY) }
    }
}

/// What the light of a lamp kept to reflections counts for beside another's
/// on a surface that is matte under its gloss, in choosing between them: a
/// plastic or a varnish gives back a twentieth of what falls on it as gloss,
/// more at a slant, and most of the rest as its colour.
pub const GLOSS_OVER_MATTE: f32 = 0.1;

/// One sample of a light, taken towards a shading point.
#[derive(Clone, Copy, Debug)]
pub struct LightSample {
    /// Direction from the shading point towards the light, normalized.
    pub direction: Vec3,
    /// Radiance arriving along it.
    pub radiance: Spectrum,
    /// Distance to the light, for the shadow ray's extent. Infinite for a
    /// directional source.
    pub distance: f32,
    /// Solid-angle density of having drawn this direction. Meaningless for a
    /// delta light.
    pub pdf: f32,
    /// Whether the light occupies no solid angle, so BSDF sampling can never
    /// find it and MIS must not try to weight against it.
    pub is_delta: bool,
}

/// A rectangular or disc area light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AreaLight {
    /// Centre of the emitter.
    pub position: Vec3,
    /// Half-extent along the emitter's local X.
    pub half_u: Vec3,
    /// Half-extent along its local Y.
    pub half_v: Vec3,
    /// Emitted radiance, in nits.
    pub radiance: Spectrum,
    /// A disc rather than a rectangle, inscribed in the same extents.
    pub disc: bool,
    /// Emits from both sides.
    pub two_sided: bool,
    /// The angle its light spreads over, in radians: pi is a plain panel's
    /// whole hemisphere, less a softbox behind a grid, which aims it. Its
    /// power stays the same, gathered into the narrower beam.
    pub spread: f32,
    /// How much of its brightness is lost from its middle out to its
    /// edges, 0 to 1: none is a bare panel, even all over, and 1 edges
    /// that go dark. A softbox's front is brightest over its lamp and falls
    /// off towards its frame, and that is what gloss paint or chrome shows
    /// of it: a sheen that fades towards its edges, where an even panel
    /// leaves a flat white shape with a hard edge. Its power stays the
    /// same, the middle brighter for the edges' loss ([`AreaLight::face`]).
    pub falloff: f32,
    /// A fade along it, from its top edge (+v) to its bottom: the share of
    /// its brightness lost at the far end, negative for a fade the other way,
    /// as a graduated scrim fades the light behind a bottle. Its power stays
    /// the same.
    pub fade: f32,
}

impl AreaLight {
    /// How bright its face is at `(su, sv)`, each -1 to 1 from one edge to
    /// the other along `half_u` and `half_v`, against its average: one
    /// everywhere for an even panel. The falloff is `1 - f x²` along each
    /// axis (by the distance from the middle on a disc), the fade a straight
    /// ramp from one end to the other, and the two together are divided by
    /// their average over the face, so the light gives what its intensity
    /// says. Cycles' area lights are given the same sum as a shader
    /// (`tequila-render-cycles`' `translate`), so the two agree.
    pub fn face(&self, su: f32, sv: f32) -> f32 {
        if self.is_even() {
            return 1.0;
        }
        let falloff = self.falloff.clamp(0.0, 1.0);
        let fade = self.fade.clamp(-1.0, 1.0);
        let (edge, edge_mean) = if self.disc {
            (1.0 - falloff * (su * su + sv * sv).min(1.0), 1.0 - 0.5 * falloff)
        } else {
            let mean = 1.0 - falloff / 3.0;
            ((1.0 - falloff * su * su) * (1.0 - falloff * sv * sv), mean * mean)
        };
        // Nought at the bright end, one at the dim.
        let along = 0.5 * (1.0 - sv.clamp(-1.0, 1.0) * fade.signum());
        let ramp = 1.0 - fade.abs() * along;
        (edge * ramp / (edge_mean * (1.0 - 0.5 * fade.abs()))).max(0.0)
    }

    /// Whether its face is even all over: no falloff and no fade.
    pub fn is_even(&self) -> bool {
        self.falloff <= 0.0 && self.fade == 0.0
    }

    /// [`AreaLight::face`] at a point on its plane.
    pub fn face_at(&self, point: Vec3) -> f32 {
        if self.is_even() {
            return 1.0;
        }
        let offset = point - self.position;
        self.face(
            offset.dot(self.half_u) / self.half_u.length_squared().max(1e-12),
            offset.dot(self.half_v) / self.half_v.length_squared().max(1e-12),
        )
    }

    /// How bright it shows at `point` on its plane, seen along `direction`,
    /// against its radiance: its face there, by what its spread sends that
    /// way. Nought from behind, and past a disc's edge: what
    /// [`AreaLight::met_along`] finds, for its stand-in where the camera
    /// sees it.
    pub fn shown_at(&self, point: Vec3, direction: Vec3) -> f32 {
        let cos_light = -direction.dot(self.normal());
        let cos_light = if self.two_sided { cos_light.abs() } else { cos_light };
        if cos_light <= 1e-6 {
            return 0.0;
        }
        let offset = point - self.position;
        let (su, sv) = (
            offset.dot(self.half_u) / self.half_u.length_squared().max(1e-12),
            offset.dot(self.half_v) / self.half_v.length_squared().max(1e-12),
        );
        if self.disc && su * su + sv * sv > 1.0 {
            return 0.0;
        }
        self.spread_attenuation(cos_light) * self.face(su, sv)
    }

    /// The brightest [`AreaLight::face`] can be: no more than its peak
    /// against its average, which is one over the average.
    fn face_peak(&self) -> f32 {
        if self.is_even() {
            return 1.0;
        }
        // The falloff and the ramp are each at most one before dividing,
        // so the bound is the divisor's inverse.
        let falloff = self.falloff.clamp(0.0, 1.0);
        let fade = self.fade.clamp(-1.0, 1.0).abs();
        let edge_mean = if self.disc { 1.0 - 0.5 * falloff } else { (1.0 - falloff / 3.0).powi(2) };
        1.0 / (edge_mean * (1.0 - 0.5 * fade)).max(1e-3)
    }

    /// How much of its radiance leaves along a direction `cos_light` off
    /// its normal, for a spread below pi: Cycles' softbox grid, the share of
    /// the panel its slats leave uncovered at that angle, scaled so the
    /// light's power is unchanged. One at a spread of pi.
    pub fn spread_attenuation(&self, cos_light: f32) -> f32 {
        if self.spread >= PI - 1e-4 {
            return 1.0;
        }
        let half = 0.5 * self.spread.max(1e-3);
        let tan_half = half.tan();
        // Cycles' normalization, by its Taylor series where the angle is
        // small enough for the difference to lose its digits.
        let normalize = if half > 0.05 { 1.0 / (tan_half - half) } else { 3.0 / (half * half * half) };
        let cos = cos_light.clamp(1e-6, 1.0);
        let tan = (1.0 - cos * cos).max(0.0).sqrt() / cos;
        ((tan_half - tan) * normalize).max(0.0)
    }

    /// The most [`AreaLight::spread_attenuation`] can be: straight out.
    fn spread_peak(&self) -> f32 {
        self.spread_attenuation(1.0)
    }

    pub fn normal(&self) -> Vec3 {
        self.half_u.cross(self.half_v).normalize()
    }

    pub fn area(&self) -> f32 {
        let rect = 4.0 * self.half_u.length() * self.half_v.length();
        if self.disc {
            rect * PI / 4.0
        } else {
            rect
        }
    }

    /// Total power leaving the light, for importance-weighted selection (§5.3).
    pub fn power(&self) -> f32 {
        let sides = if self.two_sided { 2.0 } else { 1.0 };
        self.radiance.luminance() * self.area() * PI * sides
    }

    /// Sample a direction towards the light from `from`.
    pub fn sample(&self, from: Vec3, u: Vec2) -> Option<LightSample> {
        let normal = self.normal();
        let to_light = self.position - from;
        let facing = to_light.dot(normal);
        if !self.two_sided && facing > 0.0 {
            // Behind the emitter.
            return None;
        }

        // The spherical rectangle needs the shading point off the plane and the
        // subtended solid angle well conditioned. Close to the plane, or with a
        // degenerate rectangle, it loses precision — so measure first and fall
        // back rather than producing a direction with a bogus density.
        let spherical = (!self.disc)
            .then(|| SphericalRectangle::build(from, self))
            .flatten();

        match spherical {
            Some(rectangle) => {
                // Uniform in solid angle, so the density is simply the
                // reciprocal of the solid angle the light subtends — no
                // `d²/cosθ` at all. That constant density is the entire point
                // of the method; computing an area density here instead would
                // do all the work and throw away the benefit.
                let direction = rectangle.direction(u);
                let cos_light = -direction.dot(normal);
                let cos_light = if self.two_sided { cos_light.abs() } else { cos_light };
                if cos_light <= 1e-6 {
                    return None;
                }
                let distance = self.distance_along(from, direction, normal)?;
                let spread = self.spread_attenuation(cos_light) * self.face_at(from + direction * distance);
                if spread <= 0.0 {
                    return None;
                }
                Some(LightSample {
                    direction,
                    radiance: self.radiance * spread,
                    distance,
                    pdf: 1.0 / rectangle.solid_angle,
                    is_delta: false,
                })
            }
            None => {
                // Uniform over the surface, converted to solid angle.
                let (su, sv) = if self.disc {
                    // Concentric mapping keeps the distribution even; a naive
                    // polar draw clusters samples at the centre.
                    let radius = u.x.max(0.0).sqrt();
                    let angle = TAU * u.y;
                    (radius * angle.cos(), radius * angle.sin())
                } else {
                    (2.0 * u.x - 1.0, 2.0 * u.y - 1.0)
                };
                let point = self.position + self.half_u * su + self.half_v * sv;
                self.finish(from, point, normal)
            }
        }
    }

    fn finish(&self, from: Vec3, point: Vec3, normal: Vec3) -> Option<LightSample> {
        let offset = point - from;
        let distance_squared = offset.length_squared();
        if distance_squared < 1e-12 {
            return None;
        }
        let distance = distance_squared.sqrt();
        let direction = offset / distance;

        let cos_light = -direction.dot(normal);
        let cos_light = if self.two_sided {
            cos_light.abs()
        } else {
            cos_light
        };
        if cos_light <= 1e-6 {
            return None;
        }

        // Area density to solid angle. This is the conversion the spherical
        // rectangle exists to avoid, and it is used only on the fallback path.
        let pdf = distance_squared / (cos_light * self.area().max(1e-12));
        let spread = self.spread_attenuation(cos_light) * self.face_at(point);
        if spread <= 0.0 {
            return None;
        }

        Some(LightSample {
            direction,
            radiance: self.radiance * spread,
            distance,
            pdf,
            is_delta: false,
        })
    }

    /// Distance from `from` to where `direction` meets the light's plane.
    fn distance_along(&self, from: Vec3, direction: Vec3, normal: Vec3) -> Option<f32> {
        let denominator = direction.dot(normal);
        if denominator.abs() < 1e-9 {
            return None;
        }
        let t = (self.position - from).dot(normal) / denominator;
        (t > 1e-6).then_some(t)
    }

    /// What a ray from `from` along `direction` meets of the light: the
    /// radiance it sees there and how far along the ray that is. `None`
    /// where it misses the light or meets its back.
    pub fn met_along(&self, from: Vec3, direction: Vec3) -> Option<(Spectrum, f32)> {
        let normal = self.normal();
        let denominator = direction.dot(normal);
        if denominator.abs() < 1e-6 {
            return None;
        }
        let t = (self.position - from).dot(normal) / denominator;
        if !(t > 1e-6) {
            return None;
        }
        let offset = from + direction * t - self.position;
        let (su, sv) = (
            offset.dot(self.half_u) / self.half_u.length_squared().max(1e-12),
            offset.dot(self.half_v) / self.half_v.length_squared().max(1e-12),
        );
        let inside = if self.disc { su * su + sv * sv <= 1.0 } else { su.abs() <= 1.0 && sv.abs() <= 1.0 };
        let cos_light = if self.two_sided { denominator.abs() } else { -denominator };
        if !inside || cos_light <= 1e-6 {
            return None;
        }
        let spread = self.spread_attenuation(cos_light) * self.face(su, sv);
        (spread > 0.0).then_some((self.radiance * spread, t))
    }

    /// Density of sampling `direction` from `from`, for MIS.
    ///
    /// Must agree with whichever strategy [`AreaLight::sample`] would have
    /// used from the same point, or every MIS weight is computed against a
    /// density nothing produced.
    pub fn pdf(&self, from: Vec3, direction: Vec3) -> f32 {
        let normal = self.normal();
        let denominator = direction.dot(normal);
        if denominator.abs() < 1e-6 {
            return 0.0;
        }
        let t = (self.position - from).dot(normal) / denominator;
        if t <= 1e-6 {
            return 0.0;
        }
        let point = from + direction * t;
        let offset = point - self.position;
        let (su, sv) = (
            offset.dot(self.half_u) / self.half_u.length_squared().max(1e-12),
            offset.dot(self.half_v) / self.half_v.length_squared().max(1e-12),
        );
        let inside = if self.disc {
            su * su + sv * sv <= 1.0
        } else {
            su.abs() <= 1.0 && sv.abs() <= 1.0
        };
        if !inside {
            return 0.0;
        }

        let cos_light = if self.two_sided {
            denominator.abs()
        } else {
            -denominator
        };
        if cos_light <= 1e-6 {
            return 0.0;
        }

        // The same branch the sampler takes, for the same reason.
        if !self.disc {
            if let Some(rectangle) = SphericalRectangle::build(from, self) {
                return 1.0 / rectangle.solid_angle;
            }
        }
        (t * t) / (cos_light * self.area().max(1e-12))
    }
}

/// The spherical rectangle a planar quad subtends, sampled uniformly in solid
/// angle [Ureña et al. 2013].
#[derive(Clone, Copy, Debug)]
struct SphericalRectangle {
    x: Vec3,
    y: Vec3,
    z: Vec3,
    z0: f32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    b0: f32,
    b1: f32,
    k: f32,
    solid_angle: f32,
}

impl SphericalRectangle {
    fn build(from: Vec3, light: &AreaLight) -> Option<SphericalRectangle> {
        let ex = light.half_u * 2.0;
        let ey = light.half_v * 2.0;
        let origin = light.position - light.half_u - light.half_v;

        let (exl, eyl) = (ex.length(), ey.length());
        if exl < 1e-9 || eyl < 1e-9 {
            return None;
        }
        let x = ex / exl;
        let y = ey / eyl;
        let mut z = x.cross(y);

        let d = origin - from;
        let mut z0 = d.dot(z);
        // Orient the frame so the rectangle is in front.
        if z0 > 0.0 {
            z = -z;
            z0 = -z0;
        }
        // Too close to the plane: the formulation loses all its precision, and
        // a density that is wrong by a factor is worse than a noisier estimator
        // that is right.
        if z0.abs() < 1e-5 {
            return None;
        }

        let x0 = d.dot(x);
        let y0 = d.dot(y);
        let x1 = x0 + exl;
        let y1 = y0 + eyl;

        // The four corner vectors, and the solid angle from their spherical
        // excess.
        let v00 = Vec3 { x: x0, y: y0, z: z0 };
        let v01 = Vec3 { x: x0, y: y1, z: z0 };
        let v10 = Vec3 { x: x1, y: y0, z: z0 };
        let v11 = Vec3 { x: x1, y: y1, z: z0 };
        let n0 = v00.cross(v10).normalize();
        let n1 = v10.cross(v11).normalize();
        let n2 = v11.cross(v01).normalize();
        let n3 = v01.cross(v00).normalize();

        let g0 = (-n0.dot(n1)).clamp(-1.0, 1.0).acos();
        let g1 = (-n1.dot(n2)).clamp(-1.0, 1.0).acos();
        let g2 = (-n2.dot(n3)).clamp(-1.0, 1.0).acos();
        let g3 = (-n3.dot(n0)).clamp(-1.0, 1.0).acos();
        let solid_angle = g0 + g1 + g2 + g3 - TAU;

        if !solid_angle.is_finite() || solid_angle < 1e-7 {
            return None;
        }

        let b0 = n0.z;
        let b1 = n2.z;
        let k = TAU - g2 - g3;

        let _ = origin;
        Some(SphericalRectangle {
            x,
            y,
            z,
            z0,
            x0,
            y0,
            x1,
            y1,
            b0,
            b1,
            k,
            solid_angle,
        })
    }

    /// A direction drawn uniformly over the solid angle the rectangle
    /// subtends.
    fn direction(&self, u: Vec2) -> Vec3 {
        // Compute cu, the azimuthal coordinate, by inverting the spherical
        // excess.
        let au = u.x * self.solid_angle + self.k;
        // Correctly rounded on every system (tequila_core::exact), as the
        // card's are: fu divides by sin(au), small at the far edge.
        let (sin, cos) = tequila_core::exact::sin_cos(au);
        let fu = (cos * self.b0 - self.b1) / sin;
        let cu = (1.0f32).copysign(fu) / (fu * fu + self.b0 * self.b0).sqrt();
        let cu = cu.clamp(-1.0, 1.0);

        let xu = -(cu * self.z0) / (1.0 - cu * cu).max(1e-12).sqrt();
        let xu = xu.clamp(self.x0, self.x1);

        // Then the polar coordinate along that arc.
        let d = (xu * xu + self.z0 * self.z0).sqrt();
        let h0 = self.y0 / (d * d + self.y0 * self.y0).sqrt();
        let h1 = self.y1 / (d * d + self.y1 * self.y1).sqrt();
        let hv = h0 + u.y * (h1 - h0);
        let hv2 = hv * hv;
        let yv = if hv2 < 1.0 - 1e-6 {
            (hv * d) / (1.0 - hv2).sqrt()
        } else {
            self.y1
        };

        // The sampled point, in the frame built around the shading point:
        // `(xu, yv, z0)` are its coordinates there, so the direction is that
        // vector normalized. Reconstructing it in world space and subtracting
        // `from` again would be the same thing with a cancellation in the
        // middle.
        let offset = self.x * xu + self.y * yv + self.z * self.z0;
        offset.try_normalize().unwrap_or(self.z)
    }
}

/// A point light, optionally with a radius that makes it a small sphere.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointLight {
    pub position: Vec3,
    /// Luminous intensity in candela, as a colour.
    pub intensity: Spectrum,
    /// 0 is a true delta; above it the light is a sphere and casts soft
    /// shadows.
    pub radius: f32,
}

impl PointLight {
    pub fn power(&self) -> f32 {
        self.intensity.luminance() * 4.0 * PI
    }

    /// The radiance of one with a radius, alike all over and every way: its
    /// intensity over the disc its sphere shows from any side.
    pub fn radiance(&self) -> Spectrum {
        self.intensity * (1.0 / (PI * self.radius * self.radius))
    }

    /// The directions from `from` its sphere fills: the way to its middle
    /// and one less the cosine of the angle about it, which is two - every
    /// direction - from inside.
    fn cone(&self, from: Vec3) -> (Vec3, f32) {
        let offset = self.position - from;
        let distance_squared = offset.length_squared();
        let axis = offset.try_normalize().unwrap_or(Vec3::Y);
        let sine_squared = self.radius * self.radius / distance_squared.max(1e-30);
        if sine_squared < 1.0 {
            // Not 1 - cos, which has no digits left for a small bulb.
            (axis, sine_squared / (1.0 + (1.0 - sine_squared).sqrt()))
        } else {
            (axis, 2.0)
        }
    }

    /// How far from `from` along `direction` its sphere is met: its near
    /// side, or from inside its far one.
    fn reach_along(&self, from: Vec3, direction: Vec3) -> Option<f32> {
        let offset = self.position - from;
        let middle = offset.dot(direction);
        // How far off its middle the ray passes, by the vector there, which
        // keeps the digits the squares of the distances lose.
        let off = offset - direction * middle;
        let inside = self.radius * self.radius - off.length_squared();
        if inside < 0.0 {
            return None;
        }
        let half = inside.sqrt();
        let t = if middle - half > 1e-6 { middle - half } else { middle + half };
        (t > 1e-6).then_some(t)
    }

    /// What a ray meets of it: the radiance of its sphere and how far along
    /// that is. A point has nothing to meet.
    pub fn met_along(&self, from: Vec3, direction: Vec3) -> Option<(Spectrum, f32)> {
        if self.radius <= 0.0 {
            return None;
        }
        self.reach_along(from, direction).map(|t| (self.radiance(), t))
    }

    /// The density [`PointLight::sample`] draws `direction` with.
    pub fn pdf(&self, from: Vec3, direction: Vec3) -> f32 {
        if self.radius <= 0.0 || self.reach_along(from, direction).is_none() {
            return 0.0;
        }
        1.0 / (TAU * self.cone(from).1)
    }

    /// A point drawn evenly over its whole sphere.
    pub fn point_on(&self, u: Vec2) -> Vec3 {
        let z = 1.0 - 2.0 * u.x;
        let r = (1.0 - z * z).max(0.0).sqrt();
        let phi = TAU * u.y;
        self.position + Vec3 { x: r * phi.cos(), y: r * phi.sin(), z } * self.radius
    }

    /// A point is where it is. One with a radius is a sphere, drawn evenly
    /// over the directions it fills, so its samples differ by nothing but
    /// what is in their way. Its light used to be drawn over its whole
    /// surface, each point of it sending the whole intensity by its own
    /// distance - through the bulb, for the half turned away.
    pub fn sample(&self, from: Vec3, u: Vec2) -> Option<LightSample> {
        if self.radius > 0.0 {
            let (axis, spread) = self.cone(from);
            let away = u.x * spread;
            let (cos, sin) = (1.0 - away, (away * (2.0 - away)).max(0.0).sqrt());
            let phi = TAU * u.y;
            let direction = Onb::from_normal(axis).to_world(Vec3 { x: sin * phi.cos(), y: sin * phi.sin(), z: cos });
            // The cone's own edge, where rounding passes the sphere by, is as
            // far as its silhouette.
            let distance = self.reach_along(from, direction).unwrap_or_else(|| {
                ((self.position - from).length_squared() - self.radius * self.radius).max(0.0).sqrt()
            });
            return Some(LightSample {
                direction,
                radiance: self.radiance(),
                distance,
                pdf: 1.0 / (TAU * spread),
                is_delta: false,
            });
        }
        let offset = self.position - from;
        let distance_squared = offset.length_squared();
        if distance_squared < 1e-12 {
            return None;
        }
        let distance = distance_squared.sqrt();

        Some(LightSample {
            direction: offset / distance,
            // Intensity to irradiance: the inverse-square law, which is the
            // whole of a point light's falloff.
            radiance: self.intensity / distance_squared,
            distance,
            pdf: 1.0,
            is_delta: true,
        })
    }
}

/// A light from far away, the sun: every ray parallel, or within the small
/// cone its disc spans when it has an angle, which softens its shadows. It
/// lights by illuminance: `irradiance` falls on a surface facing it, however
/// near or far.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DistantLight {
    /// The way its light travels, normalized.
    pub direction: Vec3,
    /// Illuminance on a surface facing it, in lux, as a colour.
    pub irradiance: Spectrum,
    /// Half the angle its disc spans, in radians; zero is a delta.
    pub half_angle: f32,
}

impl DistantLight {
    /// For choosing it beside lights that have a power: its illuminance over
    /// a disc a metre across, about what a product scene is.
    pub fn power(&self) -> f32 {
        self.irradiance.luminance() * PI * 0.25
    }

    pub fn is_delta(&self) -> bool {
        self.half_angle <= 1e-5
    }

    pub fn sample(&self, _from: Vec3, u: Vec2) -> Option<LightSample> {
        let towards = -self.direction;
        if self.is_delta() {
            return Some(LightSample { direction: towards, radiance: self.irradiance, distance: f32::INFINITY, pdf: 1.0, is_delta: true });
        }
        // Evenly over the cone of its disc, whose radiance is what makes
        // `irradiance` fall on a surface facing it: L π sin²θ.
        let cos_max = self.half_angle.cos();
        let cos = 1.0 - u.x * (1.0 - cos_max);
        let sin = (1.0 - cos * cos).max(0.0).sqrt();
        let phi = TAU * u.y;
        let direction = Onb::from_normal(towards).to_world(Vec3 { x: sin * phi.cos(), y: sin * phi.sin(), z: cos });
        let sin_max = self.half_angle.sin();
        Some(LightSample {
            direction,
            radiance: self.irradiance * (1.0 / (PI * sin_max * sin_max)),
            distance: f32::INFINITY,
            pdf: 1.0 / (TAU * (1.0 - cos_max)),
            is_delta: false,
        })
    }

    /// The radiance a ray along `direction` sees of the disc, where it
    /// points into it, as [`DistantLight::sample`] has it. A sun with no
    /// disc is never met.
    pub fn met_along(&self, direction: Vec3) -> Option<Spectrum> {
        if self.is_delta() || (-self.direction).dot(direction) < self.half_angle.cos() {
            return None;
        }
        let sin_max = self.half_angle.sin();
        Some(self.irradiance * (1.0 / (PI * sin_max * sin_max)))
    }

    /// The density [`DistantLight::sample`] gives `direction`.
    pub fn pdf_along(&self, direction: Vec3) -> f32 {
        if self.is_delta() || (-self.direction).dot(direction) < self.half_angle.cos() {
            return 0.0;
        }
        1.0 / (TAU * (1.0 - self.half_angle.cos()))
    }
}

/// A spotlight: a point light inside a cone, with a soft edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpotLight {
    pub position: Vec3,
    /// Where the cone points, normalized.
    pub direction: Vec3,
    pub intensity: Spectrum,
    /// Half-angle of the fully-lit core, in radians.
    pub inner_angle: f32,
    /// Half-angle at which the light reaches zero.
    pub outer_angle: f32,
    /// Falloff exponent applied across the penumbra.
    pub falloff: f32,
}

impl SpotLight {
    pub fn power(&self) -> f32 {
        // The solid angle of the outer cone, treating the penumbra as half lit.
        let cone = TAU * (1.0 - self.outer_angle.cos());
        self.intensity.luminance() * cone
    }

    /// The fraction of full intensity at an angle from the axis.
    ///
    /// Smooth-stepped rather than linear across the penumbra (§5.1): a linear
    /// ramp leaves a visible crease at the inner angle, because the derivative
    /// jumps there and the eye is very good at finding those on a smooth wall.
    pub fn falloff_at(&self, cos_angle: f32) -> f32 {
        let cos_outer = self.outer_angle.cos();
        let cos_inner = self.inner_angle.cos();
        if cos_angle <= cos_outer {
            return 0.0;
        }
        if cos_angle >= cos_inner {
            return 1.0;
        }
        let t = ((cos_angle - cos_outer) / (cos_inner - cos_outer).max(1e-6)).clamp(0.0, 1.0);
        let smooth = t * t * (3.0 - 2.0 * t);
        smooth.powf(self.falloff.max(0.0))
    }

    pub fn sample(&self, from: Vec3, _u: Vec2) -> Option<LightSample> {
        let offset = self.position - from;
        let distance_squared = offset.length_squared();
        if distance_squared < 1e-12 {
            return None;
        }
        let distance = distance_squared.sqrt();
        let direction = offset / distance;

        let cos_angle = (-direction).dot(self.direction);
        let falloff = self.falloff_at(cos_angle);
        if falloff <= 0.0 {
            return None;
        }

        Some(LightSample {
            direction,
            radiance: self.intensity * falloff / distance_squared,
            distance,
            pdf: 1.0,
            is_delta: true,
        })
    }
}

/// A luminaire whose distribution comes from a measurement rather than from a
/// formula (§5.1).
///
/// A point light with a photometric web attached, and modelled that way on
/// purpose: everything about how it is sampled — a delta direction, an inverse
/// square falloff, one shadow ray — is a point light's, and the only difference
/// is where the intensity in a given direction comes from. Making it a separate
/// kind of *sampling* would be inventing a difference that is not there.
#[derive(Clone, Debug, PartialEq)]
pub struct IesLight {
    pub position: Vec3,
    /// The aiming axis: the profile's 0° vertical angle.
    pub direction: Vec3,
    /// The zero of the profile's horizontal angle. Only matters for an
    /// asymmetric luminaire; for a symmetric one any perpendicular will do.
    pub right: Vec3,
    /// Colour and overall scale. The profile supplies the shape of the
    /// distribution; this supplies what the user set.
    pub intensity: Spectrum,
    pub profile: Arc<IesProfile>,
}

impl IesLight {
    /// Candela towards a world-space direction.
    pub(crate) fn candela(&self, world: Vec3) -> f32 {
        let up = self.direction.cross(self.right);
        // Into the luminaire's frame, where the profile expects `-Z` forward.
        let local = Vec3 {
            x: world.dot(self.right),
            y: world.dot(up),
            z: -world.dot(self.direction),
        };
        self.profile.candela_towards(local)
    }

    pub fn power(&self) -> f32 {
        // The equivalent isotropic intensity over the whole sphere — the same
        // quantity `PointLight::power` reports, so selection can weigh the two
        // against each other. The *peak* would have a narrow downlight sampled
        // as if it lit the whole room.
        self.intensity.luminance() * self.profile.mean() * 4.0 * PI
    }

    pub fn sample(&self, from: Vec3, _u: Vec2) -> Option<LightSample> {
        let offset = self.position - from;
        let distance_squared = offset.dot(offset);
        if distance_squared < 1e-12 {
            return None;
        }
        let distance = distance_squared.sqrt();
        let direction = offset / distance;

        // The profile is asked about the direction light *leaves* the
        // luminaire in, which is the reverse of the one the shading point looks
        // along. Getting this backwards turns every downlight into an uplight.
        let candela = self.candela(-direction);
        if candela <= 0.0 {
            return None;
        }
        Some(LightSample {
            direction,
            radiance: self.intensity * (candela / distance_squared),
            distance,
            pdf: 1.0,
            is_delta: true,
        })
    }
}

/// One of the analytic light types.
///
/// No longer `Copy`, because a photometric profile is a measured table shared
/// between every instance of the same fitting — a `Copy` light would mean
/// copying that table on every selection.
#[derive(Clone, Debug, PartialEq)]
pub enum LightKind {
    Area(AreaLight),
    Point(PointLight),
    Spot(SpotLight),
    Ies(IesLight),
    Distant(DistantLight),
}

/// Which instances a light lights (light linking): all of them, or only
/// some - a highlight strip for a product's edge that leaves the backdrop
/// and the floor alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum LightLinks {
    #[default]
    All,
    /// Only these instances, by index, sorted.
    Only(std::sync::Arc<[u32]>),
    /// Every instance but these, by index, sorted.
    AllBut(std::sync::Arc<[u32]>),
}

impl LightLinks {
    /// Whether the links take in `instance`: as a light's links, whether
    /// the light lights it; as its shadow links, whether it casts the
    /// light's shadow.
    pub fn lights(&self, instance: u32) -> bool {
        match self {
            LightLinks::All => true,
            LightLinks::Only(these) => these.binary_search(&instance).is_ok(),
            LightLinks::AllBut(these) => these.binary_search(&instance).is_err(),
        }
    }

    pub fn is_all(&self) -> bool {
        *self == LightLinks::All
    }
}

/// A light in the scene, with the flags every light carries (§5.1).
#[derive(Clone, Debug, PartialEq)]
pub struct Light {
    pub kind: LightKind,
    pub visibility: Visibility,
    /// §5.5's light layers, for rendering a scene's lights as separate passes.
    pub layer: u8,
    pub enabled: bool,
    /// The instances it lights, and shadows: a light that does not light the
    /// floor casts no shadow on it.
    pub links: LightLinks,
    /// The instances that cast its shadow (shadow linking); the others let
    /// its light by.
    pub shadow_links: LightLinks,
}

impl Light {
    pub fn new(kind: LightKind) -> Light {
        Light {
            kind,
            visibility: Visibility::default(),
            layer: 0,
            enabled: true,
            links: LightLinks::All,
            shadow_links: LightLinks::All,
        }
    }

    pub fn with_visibility(mut self, visibility: Visibility) -> Light {
        self.visibility = visibility;
        self
    }

    pub fn with_layer(mut self, layer: u8) -> Light {
        self.layer = layer;
        self
    }

    /// Total power, for the importance-weighted selection of §5.3.
    pub fn power(&self) -> f32 {
        if !self.enabled || !self.visibility.lights_anything() {
            return 0.0;
        }
        match &self.kind {
            LightKind::Area(l) => l.power(),
            LightKind::Point(l) => l.power(),
            LightKind::Spot(l) => l.power(),
            LightKind::Ies(l) => l.power(),
            LightKind::Distant(l) => l.power(),
        }
    }

    pub fn sample(&self, from: Vec3, u: Vec2) -> Option<LightSample> {
        if !self.enabled {
            return None;
        }
        match &self.kind {
            LightKind::Area(l) => l.sample(from, u),
            LightKind::Point(l) => l.sample(from, u),
            LightKind::Spot(l) => l.sample(from, u),
            LightKind::Ies(l) => l.sample(from, u),
            LightKind::Distant(l) => l.sample(from, u),
        }
    }

    /// Density of a direction, for MIS. Zero for delta lights, which BSDF
    /// sampling can never reach.
    pub fn pdf(&self, from: Vec3, direction: Vec3) -> f32 {
        match &self.kind {
            LightKind::Area(l) => l.pdf(from, direction),
            LightKind::Point(l) => l.pdf(from, direction),
            // Nothing in the scene a BSDF ray could meet, the sun included.
            LightKind::Spot(_) | LightKind::Ies(_) | LightKind::Distant(_) => 0.0,
        }
    }

    pub fn is_delta(&self) -> bool {
        match &self.kind {
            LightKind::Area(_) => false,
            LightKind::Point(l) => l.radius <= 0.0,
            LightKind::Spot(_) | LightKind::Ies(_) => true,
            LightKind::Distant(l) => l.is_delta(),
        }
    }

    /// Whether a ray can meet this light ([`Light::met_along`]): a panel, a
    /// bulb with a radius, or a sun with a disc. A point, a spot and an IES
    /// light have no extent to meet.
    pub fn can_be_met(&self) -> bool {
        self.enabled
            && match &self.kind {
                LightKind::Area(_) => true,
                LightKind::Distant(l) => !l.is_delta(),
                LightKind::Point(l) => l.radius > 0.0,
                LightKind::Spot(_) | LightKind::Ies(_) => false,
            }
    }

    /// What a ray from `from` along `direction` meets of this light, if it
    /// can be met at all: the radiance it sees and how far along the ray,
    /// infinitely far for a sun. Analytic lights are no geometry, and only
    /// the bounces off a sharp enough reflection look for them
    /// (`integrator::seeing_share`).
    pub fn met_along(&self, from: Vec3, direction: Vec3) -> Option<(Spectrum, f32)> {
        if !self.enabled {
            return None;
        }
        match &self.kind {
            LightKind::Area(l) => l.met_along(from, direction),
            LightKind::Point(l) => l.met_along(from, direction),
            LightKind::Distant(l) => l.met_along(direction).map(|radiance| (radiance, f32::INFINITY)),
            LightKind::Spot(_) | LightKind::Ies(_) => None,
        }
    }

    /// The density a light sample from `from` gives `direction` towards
    /// this light, for a light a ray can meet, before the light is chosen:
    /// [`Light::pdf`], and a sun's over its disc as well.
    pub fn density_along(&self, from: Vec3, direction: Vec3) -> f32 {
        match &self.kind {
            LightKind::Area(l) => l.pdf(from, direction),
            LightKind::Point(l) => l.pdf(from, direction),
            LightKind::Distant(l) => l.pdf_along(direction),
            LightKind::Spot(_) | LightKind::Ies(_) => 0.0,
        }
    }

    /// The most one sample of this light can bring onto a surface at `from`
    /// facing `normal`: a bound on the luminance of `radiance · cos / pdf`
    /// over every sample [`Light::sample`] can return there, for a rejection
    /// sampler to measure samples against.
    ///
    /// Exact for a light that is a point, and as tight as cheap geometry
    /// allows for one that is not: every direction to it lies in the cone of
    /// the sphere around it, and none is nearer than that sphere. Zero for a
    /// light that lights nothing, which selection never picks either.
    pub fn irradiance_bound(&self, from: Vec3, normal: Vec3) -> f32 {
        if !self.enabled || !self.visibility.lights_anything() {
            return 0.0;
        }
        let point = |sample: Option<LightSample>| {
            sample.map_or(0.0, |s| s.radiance.luminance().max(0.0) * s.direction.dot(normal).max(0.0))
        };
        match &self.kind {
            LightKind::Point(l) if l.radius <= 0.0 => point(l.sample(from, Vec2::ZERO)),
            LightKind::Spot(l) => point(l.sample(from, Vec2::ZERO)),
            LightKind::Ies(l) => point(l.sample(from, Vec2::ZERO)),
            LightKind::Distant(l) => l.irradiance.luminance().max(0.0) * cone_cosine(normal, -l.direction, l.half_angle.sin()),
            LightKind::Point(l) => {
                // Drawn evenly over the cone its sphere fills.
                let (axis, spread) = l.cone(from);
                let sine = l.radius / (l.position - from).length().max(1e-15);
                l.radiance().luminance().max(0.0) * cone_cosine(normal, axis, sine) * (TAU * spread)
            }
            LightKind::Area(l) => {
                let to_light = l.position - from;
                let facing = to_light.dot(l.normal());
                if !l.two_sided && facing > 0.0 {
                    return 0.0;
                }
                let distance = to_light.length();
                if distance <= 0.0 {
                    return 0.0;
                }
                let (u, v) = (l.half_u.length(), l.half_v.length());
                let reach = if l.disc { u.max(v) } else { (u * u + v * v).sqrt() };
                let cosine = cone_cosine(normal, to_light / distance, reach / distance);
                // A grid gathers the light into its beam, brightest straight
                // out, and a falloff or a fade into part of its face.
                let radiance = l.radiance.luminance().max(0.0) * l.spread_peak() * l.face_peak();
                if l.disc {
                    // Drawn by area: `cos_light · area / d²` per sample, and
                    // `cos_light / d²` is `h / d³` for a point `h` off the
                    // light's plane, largest at the nearest point.
                    let height = facing.abs();
                    let nearest = (distance - reach).max(height);
                    if nearest <= 0.0 {
                        return 0.0;
                    }
                    radiance * cosine * l.area() * height / (nearest * nearest * nearest)
                } else {
                    // Drawn evenly over the solid angle it subtends, which is
                    // no more than its sphere's cone.
                    let sine = (reach / distance).min(1.0);
                    let cone = TAU * (1.0 - (1.0 - sine * sine).sqrt());
                    radiance * cosine * cone
                }
            }
        }
    }
}

/// The largest cosine against `normal` of any direction within the cone
/// about `axis` whose half-angle has sine `sine`.
///
/// A sine of 1 or more is a point inside the sphere the cone was drawn
/// around, which can see the light in any direction at all.
fn cone_cosine(normal: Vec3, axis: Vec3, sine: f32) -> f32 {
    if sine >= 1.0 {
        return 1.0;
    }
    let sine = sine.max(0.0);
    let cosine = (1.0 - sine * sine).sqrt();
    let to_axis = normal.dot(axis).clamp(-1.0, 1.0);
    if to_axis >= cosine {
        // The normal is inside the cone.
        return 1.0;
    }
    // cos(θ - α), with θ the angle from the normal to the axis and α the
    // cone's half-angle.
    let away = (1.0 - to_axis * to_axis).sqrt();
    (to_axis * cosine + away * sine).max(0.0)
}

// ---------------------------------------------------------------------------
// Selection (§5.3)
// ---------------------------------------------------------------------------

/// How a light is chosen at a shading point.
///
/// §5.3: "For scenes below ~8 lights, use a simple power-weighted alias table —
/// it's cheaper and the BVH's benefit is nil. Choose the strategy at scene-build
/// time based on light count and log which was chosen." The benefit is not nil
/// where some lamp is weak beside the others: chosen by power, a small accent
/// lamp lighting its own corner was sampled one time in forty there, where it
/// was nearly all the light. So a set with a lamp that weak takes the
/// hierarchy too, however few lamps it has ([`LightSet::new`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionStrategy {
    /// Power-weighted alias table. Constant time, ignores position.
    #[default]
    Alias,
    /// Importance-weighted traversal, which accounts for distance and
    /// orientation as well as power.
    Hierarchy,
}

/// Above this many lights, position starts to matter more than the cost of
/// accounting for it.
pub const HIERARCHY_THRESHOLD: usize = 8;

/// A lamp chosen by power this many times less often than it would be by
/// count is weak beside the others, and a set with one takes the hierarchy:
/// where it lights a corner of its own, a table by power starves it.
pub const WEAK_LAMP: f32 = 4.0;

/// The lights of a scene, prepared for sampling.
#[derive(Clone, Debug, Default)]
pub struct LightSet {
    lights: Vec<Light>,
    /// Alias table: (probability, alternative) per light.
    alias: Vec<(f32, u32)>,
    /// Selection probability of each light, for MIS.
    probabilities: Vec<f32>,
    total_power: f32,
    strategy: SelectionStrategy,
    /// The light hierarchy of §5.3, built only when the strategy calls for it.
    nodes: Vec<LightNode>,
    /// Light indices, reordered by the build so each node owns a contiguous
    /// range of them.
    order: Vec<u32>,
    /// The leaf that holds each light, by its index, for the probability of
    /// choosing it from a point ([`LightSet::selection_pdf_at`]).
    leaves: Vec<u32>,
}

impl LightSet {
    pub fn new(lights: Vec<Light>) -> LightSet {
        let count = lights.len();
        // A lamp that lights anything, chosen by power a quarter as often as
        // by count or less: weak beside the rest, and starved by the table
        // wherever it is the light.
        let powers: Vec<f32> = lights.iter().map(|l| l.power()).collect();
        let total: f32 = powers.iter().sum();
        let lit = powers.iter().filter(|&&p| p > 0.0).count();
        let weak = lit >= 2 && powers.iter().any(|&p| p > 0.0 && p * WEAK_LAMP * (lit as f32) < total);
        // And one kept to reflections, or out of them, which the table would
        // choose for surfaces it lights nothing of ([`Takes`]).
        let kept = lit >= 2 && lights.iter().zip(&powers).any(|(l, &p)| p > 0.0 && l.visibility.diffuse != l.visibility.specular);
        // Nor one linked to some parts alone, for the others.
        let linked = lit >= 2 && lights.iter().zip(&powers).any(|(l, &p)| p > 0.0 && !l.links.is_all());
        let strategy = if count > HIERARCHY_THRESHOLD || weak || kept || linked {
            SelectionStrategy::Hierarchy
        } else {
            SelectionStrategy::Alias
        };
        LightSet::with_strategy(lights, strategy)
    }

    /// Build with a chosen strategy rather than the one the light count
    /// implies.
    ///
    /// §5.3 picks the strategy at build time from the light count, and that is
    /// what [`LightSet::new`] does. This exists because the two strategies are
    /// estimators of the *same* quantity, so the only convincing check on
    /// either is to render a scene both ways and compare — which needs a way
    /// to ask for the one the count would not have chosen.
    pub fn with_strategy(lights: Vec<Light>, strategy: SelectionStrategy) -> LightSet {
        let powers: Vec<f32> = lights.iter().map(|l| l.power()).collect();
        let total_power: f32 = powers.iter().sum();
        let count = lights.len();

        let probabilities: Vec<f32> = if total_power > 0.0 {
            powers.iter().map(|p| p / total_power).collect()
        } else {
            vec![if count == 0 { 0.0 } else { 1.0 / count as f32 }; count]
        };

        let (nodes, order, leaves) = if strategy == SelectionStrategy::Hierarchy {
            build_hierarchy(&lights, &powers)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };

        LightSet {
            alias: build_alias(&probabilities),
            probabilities,
            lights,
            total_power,
            strategy,
            nodes,
            order,
            leaves,
        }
    }

    pub fn len(&self) -> usize {
        self.lights.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lights.is_empty()
    }

    pub fn lights(&self) -> &[Light] {
        &self.lights
    }

    pub fn get(&self, id: LightId) -> Option<&Light> {
        self.lights.get(id.0 as usize)
    }

    pub fn strategy(&self) -> SelectionStrategy {
        self.strategy
    }

    pub fn total_power(&self) -> f32 {
        self.total_power
    }

    /// The alias table [`LightSet::select`] reads, as built: (probability,
    /// alternative) per light. For a renderer that chooses lamps itself
    /// (`tequila-render-gpu`), which must choose them from these numbers and
    /// not from a table of its own: Vose's construction rounds, and a table
    /// rebuilt elsewhere can send a draw to the other light.
    pub fn alias_table(&self) -> &[(f32, u32)] {
        &self.alias
    }

    /// Each light's chance of being chosen by power ([`LightSet::selection_pdf`]).
    pub fn probabilities(&self) -> &[f32] {
        &self.probabilities
    }

    /// The light hierarchy [`LightSet::select_at`] descends, node by node in
    /// the order it is stored (the root first); empty under
    /// [`SelectionStrategy::Alias`]. As built, for the reason
    /// [`LightSet::alias_table`] gives: the median split and the cones round
    /// by floating point.
    pub fn hierarchy(&self) -> impl ExactSizeIterator<Item = LightNodeView> + '_ {
        self.nodes.iter().map(|node| LightNodeView {
            centre: node.bounds.center(),
            half: node.bounds.diagonal().length() * 0.5,
            axis: node.axis,
            cos_o: node.cos_o,
            sin_o: node.sin_o,
            cos_e: node.cos_e,
            power: node.power,
            matte: node.matte,
            glossy: node.glossy,
            first: node.first,
            children: node.children,
            parent: node.parent,
            next: node.next,
            links_of: node.links_of,
            distant: node.distant,
        })
    }

    /// The light indices the hierarchy's leaves point into
    /// ([`LightNodeView::first`]).
    pub fn order(&self) -> &[u32] {
        &self.order
    }

    /// The leaf that holds each light, by its index ([`LightSet::selection_pdf_at`]).
    pub fn leaves(&self) -> &[u32] {
        &self.leaves
    }
}

/// One node of the light hierarchy as [`LightSet::hierarchy`] shows it:
/// what [`LightNode::importance`] reads - its bounds as their middle and
/// half their diagonal, which is all it asks of them - and how the nodes
/// link up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightNodeView {
    /// The middle of the bounds of everything that emits in the subtree.
    pub centre: Vec3,
    /// Half the length of those bounds' diagonal.
    pub half: f32,
    pub axis: Vec3,
    pub cos_o: f32,
    pub sin_o: f32,
    pub cos_e: f32,
    /// Of the lights that light matte surfaces and show in glossy ones, of
    /// those kept out of reflections, and of those kept to them.
    pub power: f32,
    pub matte: f32,
    pub glossy: f32,
    /// A leaf's light, at this place in [`LightSet::order`].
    pub first: u32,
    /// The two children, or `None` for a leaf.
    pub children: Option<(u32, u32)>,
    /// The node above, `u32::MAX` at a root.
    pub parent: u32,
    /// At a root, the next one, `u32::MAX` at the last; and a light whose
    /// light links are those of every light under it, `u32::MAX` where they
    /// light every part.
    pub next: u32,
    pub links_of: u32,
    /// The suns' subtree.
    pub distant: bool,
}

impl LightSet {

    /// Choose a light, returning it and the probability of that choice.
    ///
    /// The probability is returned rather than assumed, because the estimator
    /// divides by it. A selection scheme that changes — as this one does at
    /// eight lights — must not require the integrator to know which is in use.
    pub fn select(&self, u: f32) -> Option<(LightId, f32)> {
        if self.lights.is_empty() {
            return None;
        }
        let count = self.lights.len();
        let scaled = (u.clamp(0.0, 1.0) * count as f32) as usize;
        let index = scaled.min(count - 1);
        let (probability, alternative) = self.alias[index];
        let fractional = u * count as f32 - index as f32;
        let chosen = if fractional < probability {
            index
        } else {
            alternative as usize
        };
        let p = self.probabilities[chosen];
        if p <= 0.0 {
            return None;
        }
        Some((LightId(chosen as u32), p))
    }

    /// Choose a light *as seen from a shading point*.
    ///
    /// This is the entry point the integrator uses, and the reason the strategy
    /// can change at eight lights without the integrator knowing. Below the
    /// threshold, with no lamp much weaker than the rest, it is
    /// [`LightSet::select`] — position adds nothing when there are three
    /// lights and they are all worth sampling. Otherwise §5.3's hierarchy,
    /// where a light on the far side of a building is not chosen a hundredth
    /// of the time merely because it is bright, and a weak lamp beside the
    /// point is not passed over merely because it is weak.
    ///
    /// `normal` is the surface's, facing the side the path is on, and `takes`
    /// which light it can take; one that lets light through is lit from both
    /// sides. `instance` is the part it is on, which of the lamps linked to
    /// some parts alone only its own light: `None` where no lamp does.
    pub fn select_at(&self, point: Vec3, normal: Vec3, takes: Takes, instance: u32, u: f32) -> Option<(LightId, f32)> {
        if self.strategy == SelectionStrategy::Alias || self.nodes.is_empty() {
            return self.select(u);
        }

        let (root, mut probability, mut u) = self.tree_at(point, normal, takes, instance, u.clamp(0.0, 1.0))?;
        let mut index = root as usize;

        loop {
            let node = self.nodes[index];
            let Some((left, right)) = node.children else {
                // A leaf. One light, so nothing further to choose.
                let light = *self.order.get(node.first as usize)?;
                if probability <= 0.0 {
                    return None;
                }
                return Some((LightId(light), probability));
            };

            let p_left = self.left_share((left, right), point, normal, takes);
            if u < p_left {
                // Rescaled so the same variate keeps choosing all the way down,
                // rather than each level needing its own dimension — which would
                // make the sampler's dimension count depend on the tree's depth.
                u = if p_left > 0.0 { u / p_left } else { 0.0 };
                probability *= p_left;
                index = left as usize;
            } else {
                let p_right = 1.0 - p_left;
                u = if p_right > 0.0 {
                    (u - p_left) / p_right
                } else {
                    0.0
                };
                probability *= p_right;
                index = right as usize;
            }
            u = u.clamp(0.0, 1.0);
            if probability <= 0.0 {
                return None;
            }
        }
    }

    /// The hierarchies, one for each set of parts the lamps are linked to,
    /// by their roots: those whose lamps light `instance`, and what each is
    /// worth sampling.
    fn trees(&self, point: Vec3, normal: Vec3, takes: Takes, instance: u32) -> impl Iterator<Item = (u32, f32)> + '_ {
        std::iter::successors(Some(0u32), |&root| Some(self.nodes[root as usize].next).filter(|&next| next != u32::MAX))
            .filter(move |&root| self.lights.get(self.nodes[root as usize].links_of as usize).is_none_or(|light| light.links.lights(instance)))
            .map(move |root| (root, self.nodes[root as usize].importance(point, normal, takes)))
    }

    /// Whether the lamps light every part alike, in one hierarchy.
    fn one_tree(&self) -> bool {
        self.nodes[0].next == u32::MAX && self.nodes[0].links_of == u32::MAX
    }

    /// The hierarchy a lamp is chosen from, its chance and what is left of
    /// the variate: by what each is worth of those that light the part, and
    /// one as often as another where none seems to be worth anything.
    ///
    /// A lamp linked to another part was chosen here by its power and then
    /// lit nothing. The brighter it was, the fewer of the samples were left
    /// for the lamps that do light the part, each counting for more, until
    /// they read as fireflies and were cut: a lamp on the ice in a glass took
    /// a quarter of the sun's light off the table it stands on.
    fn tree_at(&self, point: Vec3, normal: Vec3, takes: Takes, instance: u32, u: f32) -> Option<(u32, f32, f32)> {
        if self.one_tree() {
            return Some((0, 1.0, u));
        }
        let (count, total) = self.trees(point, normal, takes, instance).fold((0u32, 0.0f32), |(n, sum), (_, worth)| (n + 1, sum + worth));
        let by_worth = total > 0.0 && total.is_finite();
        let mut below = 0.0f32;
        let mut chosen = None;
        for (root, worth) in self.trees(point, normal, takes, instance) {
            let share = if by_worth { worth / total } else { 1.0 / count as f32 };
            if share <= 0.0 {
                continue;
            }
            chosen = Some((root, share, ((u - below) / share).clamp(0.0, 1.0)));
            below += share;
            if u < below {
                break;
            }
        }
        chosen
    }

    /// The chance [`LightSet::tree_at`] chooses the hierarchy with this root.
    fn tree_share(&self, root: u32, point: Vec3, normal: Vec3, takes: Takes, instance: u32) -> f32 {
        if self.one_tree() {
            return 1.0;
        }
        let (mut count, mut total, mut own) = (0u32, 0.0f32, None);
        for (tree, worth) in self.trees(point, normal, takes, instance) {
            count += 1;
            total += worth;
            if tree == root {
                own = Some(worth);
            }
        }
        match own {
            None => 0.0,
            Some(worth) if total > 0.0 && total.is_finite() => worth / total,
            Some(_) => 1.0 / count as f32,
        }
    }

    /// The share of a choice from `point` the left child of a node gets: its
    /// importance's share (`LightNode::importance`). Where neither child can
    /// light the point by the heuristic's reckoning, a coin flip rather than
    /// giving up, which keeps the estimator unbiased in the corner where the
    /// importance heuristic underestimates; giving up would lose real light.
    fn left_share(&self, (left, right): (u32, u32), point: Vec3, normal: Vec3, takes: Takes) -> f32 {
        let importance_left = self.nodes[left as usize].importance(point, normal, takes);
        let importance_right = self.nodes[right as usize].importance(point, normal, takes);
        let total = importance_left + importance_right;
        if total > 0.0 && total.is_finite() {
            importance_left / total
        } else {
            0.5
        }
    }

    /// The probability that [`LightSet::select`] would have chosen this light,
    /// whatever the point: by power.
    pub fn selection_pdf(&self, id: LightId) -> f32 {
        self.probabilities.get(id.0 as usize).copied().unwrap_or(0.0)
    }

    /// The probability that [`LightSet::select_at`] chooses this light from
    /// `point`, for MIS: what a light sample there divided by, which a bounce
    /// meeting the same lamp is weighed against. The walk down to its leaf,
    /// step by step from the leaf up, each step the share its side got.
    pub fn selection_pdf_at(&self, point: Vec3, normal: Vec3, takes: Takes, instance: u32, id: LightId) -> f32 {
        if self.strategy == SelectionStrategy::Alias || self.nodes.is_empty() {
            return self.selection_pdf(id);
        }
        let Some(&leaf) = self.leaves.get(id.0 as usize) else { return 0.0 };
        let mut probability = 1.0f32;
        let mut node = leaf;
        while let Some(parent) = self.nodes.get(self.nodes[node as usize].parent as usize) {
            let Some(children) = parent.children else { break };
            let left = self.left_share(children, point, normal, takes);
            probability *= if children.0 == node { left } else { 1.0 - left };
            node = self.nodes[node as usize].parent;
        }
        probability * self.tree_share(node, point, normal, takes, instance)
    }
}

// ---------------------------------------------------------------------------
// The light hierarchy (§5.3, after Conty Estevez & Kulla 2018)
// ---------------------------------------------------------------------------

/// One node of the light hierarchy.
///
/// Carries what the importance heuristic needs and nothing else: where the
/// lights in this subtree are, which way they face, how far that facing
/// spreads, and how much power they add up to. The orientation cone is what
/// separates this from a plain power-weighted table — a spot light pointing
/// away from the shading point contributes nothing however bright it is, and a
/// heuristic that only knew power would keep choosing it.
///
/// The suns are a subtree of their own beside the rest (`distant`): nowhere
/// in particular, they are weighed by how they face the point alone.
#[derive(Clone, Copy, Debug)]
struct LightNode {
    /// Everything that emits in this subtree: a panel's whole extent, a
    /// sphere light's whole sphere, not just where each one's centre is.
    bounds: Aabb,
    /// Average emission direction of the subtree.
    axis: Vec3,
    /// The cosine and sine of the half-angle the emission directions spread
    /// over, `theta_o`. `pi` means every direction, which is how an
    /// isotropic point light is represented — its axis is then meaningless,
    /// and saying so here is what keeps the cone term from ever cutting it
    /// down. For suns, how far the directions their light comes from
    /// spread, discs included. Kept as cosine and sine, as `importance`
    /// works with them.
    cos_o: f32,
    sin_o: f32,
    /// The cosine of how far past `theta_o` a light still falls off before
    /// reaching zero, `theta_e`. At most `pi/2`, because the term it feeds
    /// is a cosine and a wider angle would make that cosine negative —
    /// which turns an importance into a *negative* weight, makes one child's
    /// share exceed one, and stops the traversal probabilities being a
    /// distribution at all.
    cos_e: f32,
    /// The lights' power; for suns, pi times their illuminance, which is
    /// what a lamp's power over its distance squared makes on a surface
    /// facing it. Of those that light matte surfaces and show in glossy ones.
    power: f32,
    /// That of the ones kept out of reflections, and of the ones kept to
    /// them ([`Takes`]).
    matte: f32,
    glossy: f32,
    /// Index into the reordered light list. Meaningful only for a leaf.
    first: u32,
    children: Option<(u32, u32)>,
    /// The node above, `u32::MAX` at a root.
    parent: u32,
    /// A root's next root, and one of its lights, whose light links all of
    /// them have; `u32::MAX` for no other, and for links to every part.
    next: u32,
    links_of: u32,
    /// Suns: lights with no place, only a direction.
    distant: bool,
}

impl LightNode {
    /// How much this subtree is worth sampling from `point`.
    ///
    /// The shape is §5.3's, as Cycles' light tree has it: power over distance
    /// squared, times the cosine of the smallest angle between the surface's
    /// normal and any way to the subtree's bounds, times that of the smallest
    /// angle any member's emission makes with the way to the point. The
    /// distance is the bounds' centre's, kept to at least half their radius,
    /// without which a point *inside* a cluster divides by nearly zero and the
    /// traversal commits to whichever child it happens to stand in; a point
    /// inside the bounds sees them every way. The bounds take in each lamp's
    /// whole extent. The old measure kept the distance to the whole radius,
    /// took the bounds of the lights' centres alone, and took a point inside
    /// them to see them over a quarter turn only.
    ///
    /// Cycles also weighs in a lower bound, the share the subtree would have
    /// at worst. Measured over the studio of a softbox and a ring of accent
    /// lamps (`a_weak_lamp_is_chosen_where_it_is_the_light`), half of it made
    /// the variance of a light sample of the twelve-accent studio's unshadowed
    /// light five times what the upper bound alone gives in the accents'
    /// patches, and eight times on the floor round them: the lower bound of a
    /// cluster the point stands in is nothing, however near its lamps.
    fn importance(&self, point: Vec3, normal: Vec3, takes: Takes) -> f32 {
        let power = self.power_for(takes);
        if power <= 0.0 {
            return 0.0;
        }
        // The way to the subtree, how far, and the half-angle its bounds
        // subtend about that way - as its cosine and sine. The angles below
        // are worked with by their cosines throughout, with the sums and
        // differences of angles taken by the identities, as Cycles' light
        // tree does: an `acos` or `asin` at every node of every light
        // sample's descent was 4% of a lamp-lit render (`docs/07` R1).
        let (direction, distance_squared, cos_u, sin_u) = if self.distant {
            (-self.axis, 1.0, self.cos_o, self.sin_o)
        } else {
            let centre = self.bounds.center();
            let half = self.bounds.diagonal().length() * 0.5;
            let offset = centre - point;
            let distance = offset.length();
            let direction = if distance > 1e-6 { offset / distance } else { normal };
            // The cone of the sphere round the bounds; within it, every way.
            // Measured to the box's corners instead, the choice was no
            // better and each step cost eight more directions.
            let (cos_u, sin_u) = if distance > half {
                let sin_u = (half / distance).clamp(0.0, 1.0);
                ((1.0 - sin_u * sin_u).max(0.0).sqrt(), sin_u)
            } else {
                (-1.0, 0.0)
            };
            let distance = distance.max(0.5 * half).max(1e-4);
            (direction, distance * distance, cos_u, sin_u)
        };

        // How the surface faces it: the least it can be turned from the
        // subtree, over every way to its bounds. A light below the horizon
        // contributes nothing, which is the single biggest saving the
        // heuristic makes in a scene lit from one side.
        let mut cos_i = direction.dot(normal).clamp(-1.0, 1.0);
        if takes.two_sided {
            cos_i = cos_i.abs();
        }
        // The angle less the bounds' half-angle, no less than nothing.
        let cos_incident = if cos_i >= cos_u {
            1.0
        } else {
            cos_i * cos_u + (1.0 - cos_i * cos_i).max(0.0).sqrt() * sin_u
        };
        if cos_incident <= 0.0 {
            return 0.0;
        }

        // And how its lights face the point: past their cone by at least
        // the angle the bounds leave. Suns face every point alike.
        let outgoing = if self.distant {
            1.0
        } else {
            // The cone and the bounds' half-angle together, which from a
            // half-turn on take in every way. Both angles are within a
            // half-turn, so their sum reaches one exactly when the bounds'
            // is at least what the cone's leaves of it: `cos_u <= -cos_o`.
            // Read from the sum's sine instead, a point light's whole sphere
            // seen from inside its bounds - a full turn - read as no angle
            // at all, and half the ways out were cut off.
            let cos_out = (-direction).dot(self.axis).clamp(-1.0, 1.0);
            let cos_ou = self.cos_o * cos_u - self.sin_o * sin_u;
            if cos_u <= -self.cos_o || cos_out >= cos_ou {
                1.0
            } else {
                let sin_ou = self.sin_o * cos_u + self.cos_o * sin_u;
                let outside = cos_out * cos_ou + (1.0 - cos_out * cos_out).max(0.0).sqrt() * sin_ou;
                if outside <= self.cos_e {
                    return 0.0;
                }
                outside
            }
        };
        power * cos_incident * outgoing / distance_squared
    }

    /// The power of the lamps that can light a surface by what it takes.
    fn power_for(&self, takes: Takes) -> f32 {
        let gloss = match (takes.glossy, takes.matte) {
            (false, _) => 0.0,
            (true, true) => GLOSS_OVER_MATTE,
            (true, false) => 1.0,
        };
        self.power + if takes.matte { self.matte } else { 0.0 } + self.glossy * gloss
    }
}

/// Build the hierarchy, returning the nodes, the light order they index, and
/// each light's leaf.
///
/// A median split on the widest axis rather than a surface-area heuristic: the
/// tree is built once per scene edit over a handful of lights, and the SAH's
/// advantage is a traversal cost this structure does not pay — every descent
/// visits exactly one child. The suns go in a subtree of their own beside the
/// rest.
///
/// And the lamps linked to some parts alone in hierarchies of their own, one
/// for each set of parts, so that a part's lamps are chosen from those that
/// light it ([`LightSet::tree_at`]).
fn build_hierarchy(lights: &[Light], powers: &[f32]) -> (Vec<LightNode>, Vec<u32>, Vec<u32>) {
    if lights.is_empty() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let is_distant = |i: &u32| matches!(lights[*i as usize].kind, LightKind::Distant(_));
    let mut groups: Vec<Vec<u32>> = Vec::new();
    for id in 0..lights.len() as u32 {
        match groups.iter_mut().find(|group| lights[group[0] as usize].links == lights[id as usize].links) {
            Some(group) => group.push(id),
            None => groups.push(vec![id]),
        }
    }
    let mut order: Vec<u32> = Vec::with_capacity(lights.len());
    let mut nodes: Vec<LightNode> = Vec::with_capacity(lights.len() * 2 + groups.len());
    // Beside other hierarchies the suns have one of their own, weighed
    // against them as suns.
    let several = groups.len() > 1;
    let mut last = None;
    for group in groups {
        let (suns, others): (Vec<u32>, Vec<u32>) = group.iter().partition(|i| is_distant(i));
        let mut roots = Vec::new();
        if several || suns.is_empty() || others.is_empty() {
            for (ids, distant) in [(others, false), (suns, true)] {
                if !ids.is_empty() {
                    let first = order.len();
                    order.extend(&ids);
                    roots.push(split(lights, powers, &mut order, &mut nodes, first, ids.len(), u32::MAX, distant));
                }
            }
        } else {
            // A root over the two, whose own bounds no one asks for.
            order.extend(others.iter().chain(&suns));
            nodes.push(cover(lights, powers, &order, false));
            let left = split(lights, powers, &mut order, &mut nodes, 0, others.len(), 0, false);
            let right = split(lights, powers, &mut order, &mut nodes, others.len(), suns.len(), 0, true);
            nodes[0].children = Some((left, right));
            roots.push(0);
        }
        for root in roots {
            if !lights[group[0] as usize].links.is_all() {
                nodes[root as usize].links_of = group[0];
            }
            if let Some(last) = last.replace(root) {
                nodes[last as usize].next = root;
            }
        }
    }
    let mut leaves = vec![u32::MAX; lights.len()];
    for (index, node) in nodes.iter().enumerate() {
        if node.children.is_none() {
            leaves[order[node.first as usize] as usize] = index as u32;
        }
    }
    (nodes, order, leaves)
}

#[allow(clippy::too_many_arguments)]
fn split(
    lights: &[Light],
    powers: &[f32],
    order: &mut [u32],
    nodes: &mut Vec<LightNode>,
    first: usize,
    count: usize,
    parent: u32,
    distant: bool,
) -> u32 {
    let index = nodes.len() as u32;
    let mut node = cover(lights, powers, &order[first..first + count], distant);
    node.first = first as u32;
    node.parent = parent;
    nodes.push(node);

    if count <= 1 {
        return index;
    }

    // Split on the widest axis of where the lights' middles are, at its
    // median; suns by the way their light comes.
    let mut centres = Aabb::EMPTY;
    for id in &order[first..first + count] {
        centres.extend_point(if distant { light_axis(&lights[*id as usize]) } else { light_bounds(&lights[*id as usize]).center() });
    }
    let diagonal = centres.diagonal();
    let axis = if diagonal.x >= diagonal.y && diagonal.x >= diagonal.z {
        0
    } else if diagonal.y >= diagonal.z {
        1
    } else {
        2
    };
    let key = |id: &u32| -> f32 {
        let light = &lights[*id as usize];
        let p = if distant { light_axis(light) } else { light_bounds(light).center() };
        match axis {
            0 => p.x,
            1 => p.y,
            _ => p.z,
        }
    };
    let slice = &mut order[first..first + count];
    slice.sort_by(|a, b| key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal));

    let middle = count / 2;
    let left = split(lights, powers, order, nodes, first, middle, index, distant);
    let right = split(lights, powers, order, nodes, first + middle, count - middle, index, distant);
    nodes[index as usize].children = Some((left, right));
    index
}

/// The node covering a set of lights: their bounds, their combined emission
/// cone, and their total power.
fn cover(lights: &[Light], powers: &[f32], ids: &[u32], distant: bool) -> LightNode {
    let mut bounds = Aabb::EMPTY;
    let mut axis_sum = Vec3::ZERO;
    let (mut power, mut matte, mut glossy) = (0.0, 0.0, 0.0);
    let mut theta_e: f32 = 0.0;
    for id in ids {
        let light = &lights[*id as usize];
        if !distant {
            bounds.extend(&light_bounds(light));
        }
        // Weighted by power, so a dim light pointing elsewhere does not drag
        // a bright cluster's axis away from where the light actually goes.
        let weight = powers[*id as usize].max(1e-6);
        axis_sum = axis_sum + light_axis(light) * weight;
        let kind = match (light.visibility.diffuse, light.visibility.specular) {
            (true, false) => &mut matte,
            (false, true) => &mut glossy,
            _ => &mut power,
        };
        *kind += match &light.kind {
            // pi times the illuminance, as a lamp's power over its distance
            // squared is pi times what it makes on a surface facing it.
            LightKind::Distant(sun) if light.power() > 0.0 => PI * sun.irradiance.luminance().max(0.0),
            _ => powers[*id as usize],
        };
        theta_e = theta_e.max(light_theta_e(light));
    }
    let axis = axis_sum.try_normalize().unwrap_or(Vec3::Y);

    // The spread: the widest angle any member's *own* cone reaches from the
    // average axis. Exact for one light — a leaf's cone is the light's own —
    // and a conservative cover for a cluster, which is what the heuristic
    // needs, since underestimating it would cull lights that do reach.
    let mut theta_o: f32 = 0.0;
    for id in ids {
        let light = &lights[*id as usize];
        let cos = light_axis(light).dot(axis).clamp(-1.0, 1.0);
        theta_o = theta_o.max(cos.acos() + light_spread(light));
    }
    let theta_o = theta_o.min(std::f32::consts::PI);

    LightNode {
        bounds,
        axis,
        cos_o: theta_o.cos(),
        sin_o: theta_o.sin(),
        cos_e: theta_e.cos(),
        power,
        matte,
        glossy,
        first: 0,
        children: None,
        parent: u32::MAX,
        next: u32::MAX,
        links_of: u32::MAX,
        distant,
    }
}

/// Where a light emits from: a panel's whole extent, a sphere light's
/// sphere, a point.
fn light_bounds(light: &Light) -> Aabb {
    let mut bounds = Aabb::EMPTY;
    match &light.kind {
        LightKind::Area(area) => {
            for (u, v) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                bounds.extend_point(area.position + area.half_u * u + area.half_v * v);
            }
        }
        LightKind::Point(point) => {
            let r = Vec3 { x: point.radius, y: point.radius, z: point.radius };
            bounds.extend_point(point.position - r);
            bounds.extend_point(point.position + r);
        }
        LightKind::Spot(spot) => bounds.extend_point(spot.position),
        LightKind::Ies(ies) => bounds.extend_point(ies.position),
        // In a subtree of their own, which has no bounds.
        LightKind::Distant(_) => {}
    }
    bounds
}

/// The direction a light emits along.
fn light_axis(light: &Light) -> Vec3 {
    match &light.kind {
        LightKind::Area(area) => area.normal(),
        // A point light emits in every direction, so its axis is arbitrary and
        // its `theta_e` covers the whole sphere. Any unit vector will do.
        LightKind::Point(_) => Vec3::Y,
        LightKind::Spot(spot) => spot.direction,
        LightKind::Ies(ies) => ies.direction,
        LightKind::Distant(distant) => distant.direction,
    }
}

/// How wide the set of directions a light emits along is, as a half-angle
/// about [`light_axis`].
fn light_spread(light: &Light) -> f32 {
    match &light.kind {
        // A one-sided panel emits about its normal; a two-sided one emits over
        // the whole sphere, which is a half-angle of pi/2 about either face.
        LightKind::Area(area) => {
            if area.two_sided {
                std::f32::consts::FRAC_PI_2
            } else {
                0.0
            }
        }
        // Every direction, so the cone term can never cut it down.
        LightKind::Point(_) => std::f32::consts::PI,
        LightKind::Spot(_) => 0.0,
        // A measured luminaire emits wherever its table says it does, and the
        // table is not a cone. Claiming a spread of zero would let the
        // hierarchy cull a downlight from directly beneath it.
        LightKind::Ies(_) => std::f32::consts::PI,
        // Its disc: the ways its light comes from.
        LightKind::Distant(sun) => sun.half_angle.max(0.0),
    }
}

/// How far past its spread a light falls off to nothing.
///
/// Capped at `pi/2` for the reason [`LightNode::theta_e`] gives.
fn light_theta_e(light: &Light) -> f32 {
    match &light.kind {
        LightKind::Area(_) | LightKind::Point(_) | LightKind::Ies(_) | LightKind::Distant(_) => {
            std::f32::consts::FRAC_PI_2
        }
        LightKind::Spot(spot) => spot.outer_angle.min(std::f32::consts::FRAC_PI_2),
    }
}

/// Vose's alias method: O(1) sampling from a discrete distribution.
fn build_alias(probabilities: &[f32]) -> Vec<(f32, u32)> {
    let count = probabilities.len();
    if count == 0 {
        return Vec::new();
    }
    let mut table = vec![(1.0f32, 0u32); count];
    let mut scaled: Vec<f32> = probabilities.iter().map(|p| p * count as f32).collect();

    let mut small: Vec<usize> = Vec::new();
    let mut large: Vec<usize> = Vec::new();
    for (i, p) in scaled.iter().enumerate() {
        if *p < 1.0 {
            small.push(i);
        } else {
            large.push(i);
        }
    }

    while let (Some(l), Some(g)) = (small.pop(), large.pop()) {
        table[l] = (scaled[l], g as u32);
        scaled[g] = (scaled[g] + scaled[l]) - 1.0;
        if scaled[g] < 1.0 {
            small.push(g);
        } else {
            large.push(g);
        }
    }
    for i in large.into_iter().chain(small) {
        table[i] = (1.0, i as u32);
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`LightNode::importance`] as it was written with the angles
    /// themselves, before it took them by their cosines.
    fn importance_by_angles(node: &LightNode, theta_o: f32, theta_e: f32, point: Vec3, normal: Vec3, two_sided: bool) -> f32 {
        use std::f32::consts::{FRAC_PI_2, PI};
        if node.power <= 0.0 {
            return 0.0;
        }
        let (direction, distance_squared, theta_u) = if node.distant {
            (-node.axis, 1.0, theta_o)
        } else {
            let centre = node.bounds.center();
            let half = node.bounds.diagonal().length() * 0.5;
            let offset = centre - point;
            let distance = offset.length();
            let direction = if distance > 1e-6 { offset / distance } else { normal };
            let theta_u = if distance > half { (half / distance).clamp(0.0, 1.0).asin() } else { PI };
            let distance = distance.max(0.5 * half).max(1e-4);
            (direction, distance * distance, theta_u)
        };
        let mut cos_incident = direction.dot(normal).clamp(-1.0, 1.0);
        if two_sided {
            cos_incident = cos_incident.abs();
        }
        let theta_incident = (cos_incident.acos() - theta_u).max(0.0);
        if theta_incident >= FRAC_PI_2 {
            return 0.0;
        }
        let outgoing = if node.distant {
            1.0
        } else {
            let theta = (-direction).dot(node.axis).clamp(-1.0, 1.0).acos();
            let outside = (theta - theta_o - theta_u).max(0.0);
            if outside >= theta_e {
                return 0.0;
            }
            outside.cos()
        };
        node.power * theta_incident.cos() * outgoing / distance_squared
    }

    /// Taking the angles by their cosines changes nothing but the rounding:
    /// over every kind of cone - a point light's whole sphere, a panel's
    /// half, a spot's narrow one, a sun's disc - and points near, far and
    /// inside the bounds, it gives what the angles themselves gave.
    #[test]
    fn importance_by_cosines_is_importance_by_angles() {
        use std::f32::consts::{FRAC_PI_2, PI};
        use tequila_core::math::vec3;
        let mut rng = tequila_core::rng::Pcg32::new(17, 3);
        let unit = |rng: &mut tequila_core::rng::Pcg32| loop {
            let v = vec3(rng.next_f32() * 2.0 - 1.0, rng.next_f32() * 2.0 - 1.0, rng.next_f32() * 2.0 - 1.0);
            if let Some(v) = v.try_normalize() {
                return v;
            }
        };
        let mut worst = 0.0f32;
        for case in 0..200_000 {
            let theta_o = match case % 5 {
                0 => PI,
                1 => FRAC_PI_2,
                2 => 0.0,
                _ => rng.next_f32() * PI,
            };
            let theta_e = if case % 3 == 0 { FRAC_PI_2 } else { rng.next_f32() * FRAC_PI_2 };
            let centre = vec3(rng.next_f32() * 4.0 - 2.0, rng.next_f32() * 4.0 - 2.0, rng.next_f32() * 4.0 - 2.0);
            let extent = vec3(rng.next_f32(), rng.next_f32(), rng.next_f32()) * (rng.next_f32() * 2.0);
            let node = LightNode {
                bounds: Aabb::from_points(centre - extent, centre + extent),
                axis: unit(&mut rng),
                cos_o: theta_o.cos(),
                sin_o: theta_o.sin(),
                cos_e: theta_e.cos(),
                power: 1.0,
                matte: 0.0,
                glossy: 0.0,
                first: 0,
                children: None,
                parent: u32::MAX,
                next: u32::MAX,
                links_of: u32::MAX,
                distant: case % 7 == 0,
            };
            let point = vec3(rng.next_f32() * 6.0 - 3.0, rng.next_f32() * 6.0 - 3.0, rng.next_f32() * 6.0 - 3.0);
            let normal = unit(&mut rng);
            let two_sided = case % 2 == 0;
            let by_cosines = node.importance(point, normal, Takes { two_sided, ..Takes::ALL });
            let by_angles = importance_by_angles(&node, theta_o, theta_e, point, normal, two_sided);
            // Where either is next to a cut-off the other may fall either
            // side of it; elsewhere they agree to rounding.
            let scale = by_angles.max(by_cosines).max(1e-6);
            let apart = (by_cosines - by_angles).abs() / scale;
            if apart > 1e-3 {
                let near_edge = by_angles.min(by_cosines) < 1e-3 * scale.max(1.0) || (by_angles - by_cosines).abs() < 2e-3;
                assert!(
                    near_edge,
                    "case {case}: by cosines {by_cosines}, by angles {by_angles} (theta_o {theta_o}, theta_e {theta_e}, distant {})",
                    node.distant
                );
            }
            worst = worst.max((by_cosines - by_angles).abs());
        }
        assert!(worst < 0.05, "the largest difference was {worst}");
    }

    /// A spread keeps an area light's power, gathered into its beam: over
    /// the hemisphere, the attenuation weighted by the cosine averages to
    /// one, straight out it is brighter, and past half the spread there is
    /// nothing.
    #[test]
    fn a_spread_gathers_the_light_without_adding_any() {
        for degrees in [10.0f32, 45.0, 90.0, 150.0] {
            let light = AreaLight {
                position: Vec3::ZERO,
                half_u: Vec3::X,
                half_v: Vec3::Y,
                radiance: Spectrum::ONE,
                disc: false,
                two_sided: false,
                spread: degrees.to_radians(),
                falloff: 0.0,
                fade: 0.0,
            };
            // ∫ a(θ) cosθ sinθ dθ over the hemisphere, against a plain
            // panel's 1/2.
            let steps = 20000;
            let total: f32 = (0..steps)
                .map(|i| {
                    let theta = (i as f32 + 0.5) / steps as f32 * std::f32::consts::FRAC_PI_2;
                    light.spread_attenuation(theta.cos()) * theta.cos() * theta.sin() * std::f32::consts::FRAC_PI_2 / steps as f32
                })
                .sum();
            assert!((total * 2.0 - 1.0).abs() < 0.02, "a {degrees} degree spread gave {} of the light", total * 2.0);
            assert!(light.spread_attenuation(1.0) > 1.0, "straight out was no brighter at {degrees} degrees");
            let outside = (degrees * 0.5 + 2.0).min(89.0).to_radians().cos();
            assert_eq!(light.spread_attenuation(outside), 0.0, "light past a {degrees} degree spread");
        }
    }

    /// A row of point lights, evenly spaced along X.
    fn row(count: usize) -> LightSet {
        LightSet::new(
            (0..count)
                .map(|i| {
                    Light::new(LightKind::Point(PointLight {
                        position: tequila_core::math::vec3(i as f32 * 4.0 - 20.0, 3.0, 0.0),
                        intensity: Spectrum::splat(10.0),
                        radius: 0.0,
                    }))
                })
                .collect(),
        )
    }

    /// §5.3 fixes the crossover at eight lights and asks for it to be chosen at
    /// build time. Both sides of it have to actually take effect, or the
    /// threshold is a comment.
    #[test]
    fn the_strategy_changes_at_the_documented_threshold() {
        assert_eq!(row(HIERARCHY_THRESHOLD).strategy(), SelectionStrategy::Alias);
        assert_eq!(
            row(HIERARCHY_THRESHOLD + 1).strategy(),
            SelectionStrategy::Hierarchy
        );
    }

    /// The property the whole estimator rests on: the probabilities the
    /// traversal reports have to be a distribution. If they sum to less than
    /// one the scene loses light; more, and it gains light out of nothing.
    /// Neither is visible as anything but a scene that is the wrong brightness.
    #[test]
    fn hierarchy_probabilities_sum_to_one() {
        let set = row(16);
        assert_eq!(set.strategy(), SelectionStrategy::Hierarchy);

        for point in [
            tequila_core::math::vec3(0.0, 0.0, 0.0),
            tequila_core::math::vec3(-18.0, 0.0, 2.0),
            tequila_core::math::vec3(30.0, 1.0, -5.0),
        ] {
            let mut total = 0.0;
            let mut seen = vec![false; set.len()];
            // A fine sweep of the variate: every light the traversal can reach
            // appears in some interval of it, and the intervals partition
            // `[0, 1)`, so summing each distinct light's probability once
            // reconstructs the distribution.
            const SWEEP: usize = 20000;
            let mut counts = vec![0usize; set.len()];
            let mut reported = vec![0.0f32; set.len()];
            for i in 0..SWEEP {
                let u = (i as f32 + 0.5) / SWEEP as f32;
                if let Some((id, p)) = set.select_at(point, Vec3::Y, Takes::ALL, 0, u) {
                    counts[id.0 as usize] += 1;
                    if !seen[id.0 as usize] {
                        seen[id.0 as usize] = true;
                        reported[id.0 as usize] = p;
                        total += p;
                    }
                }
            }
            assert!(
                (total - 1.0).abs() < 1e-3,
                "at {point:?} the probabilities sum to {total}"
            );

            // And the reported probability has to be the frequency the
            // traversal actually produces. Those are two different things, and
            // an implementation can get the arithmetic right while routing the
            // variate wrongly — the estimator divides by the reported value, so
            // a light chosen half as often as it claims comes out twice as
            // bright.
            for (id, count) in counts.iter().enumerate() {
                let frequency = *count as f32 / SWEEP as f32;
                let claimed = reported[id];
                assert!(
                    (frequency - claimed).abs() < 1e-3,
                    "light {id} at {point:?} is chosen {frequency} of the time \
                     but reports {claimed}"
                );
            }
        }
    }

    /// What the hierarchy is *for*: a light near the shading point must be
    /// chosen more often than an identical one far away. A power-weighted table
    /// gives them the same probability, which is precisely the behaviour §5.3
    /// says costs a hundred-light scene a hundred times a one-light scene.
    #[test]
    fn the_hierarchy_prefers_lights_that_are_close() {
        let set = row(16);
        let point = tequila_core::math::vec3(-20.0, 0.0, 0.0);

        let mut near = 0.0f32;
        let mut far = 0.0f32;
        for i in 0..20000 {
            let u = (i as f32 + 0.5) / 20000.0;
            let Some((id, p)) = set.select_at(point, Vec3::Y, Takes::ALL, 0, u) else {
                continue;
            };
            let x = match &set.get(id).unwrap().kind {
                LightKind::Point(light) => light.position.x,
                _ => unreachable!(),
            };
            if x < -10.0 {
                near = near.max(p);
            }
            if x > 10.0 {
                far = far.max(p);
            }
        }
        assert!(
            near > far * 4.0,
            "the nearest light is chosen with {near} against the farthest {far}"
        );
    }

    /// A spot light pointing away must not be chosen merely for being bright.
    /// The orientation cone is the part of the heuristic that knows this, and
    /// it is the part a power-only table cannot express.
    #[test]
    fn the_hierarchy_discounts_lights_facing_away() {
        let mut lights: Vec<Light> = Vec::new();
        // Nine spots in a line above the origin, all bright. One points down at
        // the shading point; the rest point straight up.
        for i in 0..9 {
            let up = i != 4;
            lights.push(Light::new(LightKind::Spot(SpotLight {
                position: tequila_core::math::vec3(i as f32 - 4.0, 5.0, 0.0),
                direction: if up { Vec3::Y } else { -Vec3::Y },
                intensity: Spectrum::splat(50.0),
                inner_angle: 0.2,
                outer_angle: 0.4,
                falloff: 1.0,
            })));
        }
        let set = LightSet::new(lights);
        assert_eq!(set.strategy(), SelectionStrategy::Hierarchy);

        let mut downward = 0.0f32;
        let mut upward: f32 = 0.0;
        for i in 0..20000 {
            let u = (i as f32 + 0.5) / 20000.0;
            let Some((id, p)) = set.select_at(Vec3::ZERO, Vec3::Y, Takes::ALL, 0, u) else {
                continue;
            };
            if id.0 == 4 {
                downward = downward.max(p);
            } else {
                upward = upward.max(p);
            }
        }
        assert!(
            downward > upward * 2.0,
            "the one light that can reach the point is chosen with {downward}, \
             against {upward} for one pointing the wrong way"
        );
    }

    /// Even where the heuristic says nothing can contribute, selection must
    /// stay a valid distribution rather than returning nothing. Giving up there
    /// would lose the light the heuristic was wrong about — and it is a
    /// heuristic, not a proof.
    #[test]
    fn selection_still_works_where_the_heuristic_sees_nothing() {
        let set = row(16);
        // Below the lights, facing down: every one of them is behind the
        // surface, so every importance is zero.
        let point = tequila_core::math::vec3(0.0, 10.0, 0.0);
        let mut chosen = 0;
        for i in 0..1000 {
            let u = (i as f32 + 0.5) / 1000.0;
            if let Some((_, p)) = set.select_at(point, -Vec3::Y, Takes::ALL, 0, u) {
                assert!(p > 0.0);
                chosen += 1;
            }
        }
        assert_eq!(chosen, 1000, "selection gave up where importance was zero");
    }
    use tequila_core::math::{vec2, vec3};

    fn softbox() -> AreaLight {
        AreaLight {
            position: vec3(0.0, 2.0, 0.0),
            half_u: vec3(0.5, 0.0, 0.0),
            half_v: vec3(0.0, 0.0, 0.5),
            radiance: Spectrum::splat(10.0),
            disc: false,
            two_sided: false,
            spread: std::f32::consts::PI,
            falloff: 0.0,
            fade: 0.0,
        }
    }

    /// The estimator's correctness condition: sampling the light and dividing
    /// by the density must integrate to the irradiance the light actually
    /// delivers.
    ///
    /// Checked against a reference computed by brute-force area integration,
    /// which shares no code with the sampler — a sampler checked against its own
    /// density agrees with itself whatever it does.
    #[test]
    fn an_area_light_delivers_the_irradiance_it_should() {
        // An even panel, and a softbox falling off to its edges and faded,
        // whose face the reference weighs each point of the panel by.
        for light in [softbox(), AreaLight { falloff: 0.7, fade: -0.5, ..softbox() }] {
            area_light_delivers_its_irradiance(light);
        }
    }

    fn area_light_delivers_its_irradiance(light: AreaLight) {
        let point = vec3(0.0, 0.0, 0.0);
        let normal = Vec3::Y;

        // Reference: integrate over the surface directly, finely.
        const GRID: usize = 400;
        let mut reference = 0.0f64;
        let area_element = light.area() as f64 / (GRID * GRID) as f64;
        for i in 0..GRID {
            for j in 0..GRID {
                let su = 2.0 * (i as f32 + 0.5) / GRID as f32 - 1.0;
                let sv = 2.0 * (j as f32 + 0.5) / GRID as f32 - 1.0;
                let on_light = light.position + light.half_u * su + light.half_v * sv;
                let offset = on_light - point;
                let distance_squared = offset.length_squared();
                let direction = offset / distance_squared.sqrt();
                let cos_surface = direction.dot(normal).max(0.0);
                let cos_light = (-direction).dot(light.normal()).max(0.0);
                reference += (light.radiance.luminance() * light.face(su, sv) * cos_surface * cos_light
                    / distance_squared) as f64
                    * area_element;
            }
        }

        // Estimate by sampling.
        const SAMPLES: usize = 40_000;
        let mut estimate = 0.0f64;
        for i in 0..SAMPLES {
            let u = vec2(
                (i as f32 + 0.5) / SAMPLES as f32,
                ((i * 7919) % SAMPLES) as f32 / SAMPLES as f32,
            );
            if let Some(sample) = light.sample(point, u) {
                if sample.pdf > 0.0 {
                    let cos_surface = sample.direction.dot(normal).max(0.0);
                    estimate +=
                        (sample.radiance.luminance() * cos_surface / sample.pdf) as f64;
                }
            }
        }
        estimate /= SAMPLES as f64;

        let error = (estimate - reference).abs() / reference.max(1e-9);
        assert!(
            error < 0.02,
            "sampling gave {estimate:.5} against a reference of {reference:.5} \
             ({:.1}% off)",
            error * 100.0
        );
    }

    /// A softbox's face averages one over the panel and over the disc, so it
    /// gives the light an even panel gives, with its middle brighter than its
    /// edges and, faded, its top brighter than its bottom, or the bottom
    /// brighter for a fade the other way.
    #[test]
    fn a_softboxs_face_keeps_its_light_and_darkens_its_edges() {
        for disc in [false, true] {
            for (falloff, fade) in [(0.0, 0.0), (0.5, 0.0), (1.0, 0.0), (0.6, 0.8), (0.3, -1.0)] {
                let light = AreaLight { disc, falloff, fade, ..softbox() };
                const GRID: usize = 200;
                let (mut sum, mut count) = (0.0f64, 0usize);
                for i in 0..GRID {
                    for j in 0..GRID {
                        let su = 2.0 * (i as f32 + 0.5) / GRID as f32 - 1.0;
                        let sv = 2.0 * (j as f32 + 0.5) / GRID as f32 - 1.0;
                        if disc && su * su + sv * sv > 1.0 {
                            continue;
                        }
                        sum += f64::from(light.face(su, sv));
                        count += 1;
                    }
                }
                let mean = sum / count as f64;
                assert!((mean - 1.0).abs() < 2e-3, "disc {disc}, falloff {falloff}, fade {fade}: the face averages {mean:.4}");
                let peak = light.face_peak();
                for (su, sv) in [(0.0, 0.0), (0.0, 1.0), (0.0, -1.0), (0.7, 0.7)] {
                    assert!(light.face(su, sv) <= peak + 1e-5, "disc {disc}: the face passes its bound at ({su}, {sv})");
                }
                if falloff > 0.0 {
                    assert!(light.face(0.9, 0.0) < light.face(0.0, 0.0), "disc {disc}, falloff {falloff}: the edge is no darker");
                }
                if fade != 0.0 {
                    let (top, bottom) = (light.face(0.0, 0.9), light.face(0.0, -0.9));
                    assert!(if fade > 0.0 { top > bottom } else { bottom > top }, "fade {fade}: the top is {top}, the bottom {bottom}");
                }
            }
        }
    }

    /// An even panel's face is one wherever it is met, and a softbox's what
    /// [`AreaLight::face`] says where the ray meets it.
    #[test]
    fn a_ray_meets_a_softboxs_face_where_it_lands() {
        let even = softbox();
        let soft = AreaLight { falloff: 0.8, fade: 0.5, ..softbox() };
        // From below, aimed at a quarter of the way across and three
        // quarters up the panel (its v runs along world Z).
        let from = vec3(0.0, 0.0, 0.0);
        let target = soft.position + soft.half_u * 0.5 + soft.half_v * -0.5;
        let direction = (target - from).normalize();
        let (plain, _) = even.met_along(from, direction).expect("meets the even panel");
        let (graded, _) = soft.met_along(from, direction).expect("meets the softbox");
        let expected = soft.face(0.5, -0.5);
        assert!((graded.luminance() / plain.luminance() - expected).abs() < 1e-3, "met at {}, face {expected}", graded.luminance() / plain.luminance());
    }

    /// A sample's reported density must match what `pdf` says about the same
    /// direction, or every MIS weight in the renderer is computed against the
    /// wrong number.
    #[test]
    fn the_reported_density_matches_the_pdf_function() {
        let light = softbox();
        for from in [vec3(0.0, 0.0, 0.0), vec3(0.7, 0.2, -0.3), vec3(-2.0, 0.5, 1.0)] {
            let mut checked = 0;
            for i in 0..64 {
                let u = vec2((i as f32 + 0.5) / 64.0, ((i * 13) % 64) as f32 / 64.0);
                let Some(sample) = light.sample(from, u) else {
                    continue;
                };
                let independent = light.pdf(from, sample.direction);
                assert!(
                    (sample.pdf - independent).abs() <= 0.02 * independent.max(1e-3),
                    "from {from:?}: the sample says {} and pdf() says {independent}",
                    sample.pdf
                );
                checked += 1;
            }
            assert!(checked > 20, "only {checked} samples were usable from {from:?}");
        }
    }

    /// Nothing behind a one-sided emitter is lit by it.
    #[test]
    fn a_one_sided_light_does_not_illuminate_its_own_back() {
        let light = softbox();
        let behind = vec3(0.0, 4.0, 0.0);
        for i in 0..32 {
            let u = vec2((i as f32 + 0.5) / 32.0, 0.5);
            assert!(
                light.sample(behind, u).is_none(),
                "a point above a downward-facing light was lit by it"
            );
        }

        let two_sided = AreaLight {
            two_sided: true,
            ..light
        };
        assert!(
            two_sided.sample(behind, vec2(0.5, 0.5)).is_some(),
            "a two-sided light should light both ways"
        );
    }

    /// A point light falls off with the square of distance, exactly.
    #[test]
    fn a_point_light_obeys_the_inverse_square_law() {
        let light = PointLight {
            position: Vec3::ZERO,
            intensity: Spectrum::splat(100.0),
            radius: 0.0,
        };
        let near = light.sample(vec3(0.0, 0.0, 1.0), vec2(0.5, 0.5)).unwrap();
        let far = light.sample(vec3(0.0, 0.0, 2.0), vec2(0.5, 0.5)).unwrap();

        assert!(
            (near.radiance.luminance() / far.radiance.luminance() - 4.0).abs() < 1e-3,
            "doubling the distance should quarter the irradiance: {} against {}",
            near.radiance.luminance(),
            far.radiance.luminance()
        );
        assert!(near.is_delta, "a zero-radius point light is a delta");
    }

    /// A bulb lights what a point of its intensity does - a sphere that glows
    /// alike all over sends out what a point does, whatever its size - from
    /// next to it to far off; its samples are met by the ray they are drawn
    /// along, at the density they say; and a ray past it meets nothing.
    #[test]
    fn a_round_bulb_lights_as_a_point_and_is_met_where_it_is() {
        let point = PointLight { position: vec3(0.3, 2.0, -0.1), intensity: Spectrum::splat(20.0), radius: 0.0 };
        for (radius, from) in [(0.4, vec3(0.3, 1.5, -0.1)), (0.4, vec3(0.0, 0.0, 0.0)), (0.05, vec3(1.0, 0.0, 2.0)), (0.002, vec3(-3.0, 0.0, 4.0))] {
            let bulb = PointLight { radius, ..point };
            let light = Light::new(LightKind::Point(bulb));
            assert!(light.can_be_met() && !light.is_delta());
            // On a surface facing it, straight on, all of it above the
            // surface: exactly the inverse square of its middle's distance.
            let to = bulb.position - from;
            let normal = to.normalize();
            let mut sum = 0.0f64;
            let n = 64;
            for i in 0..n * n {
                let u = vec2(((i % n) as f32 + 0.5) / n as f32, ((i / n) as f32 + 0.5) / n as f32);
                let sample = light.sample(from, u).expect("lit from everywhere");
                sum += f64::from(sample.radiance.luminance() * sample.direction.dot(normal) / sample.pdf);
                let (met, t) = light.met_along(from, sample.direction).expect("met along its own sample");
                assert_eq!(met, sample.radiance);
                assert!((t - sample.distance).abs() <= 1e-4 * t, "met {t} along, sampled {}", sample.distance);
                let density = light.density_along(from, sample.direction);
                assert!((density - sample.pdf).abs() <= 1e-4 * sample.pdf, "a density of {density} against {}", sample.pdf);
            }
            let expected = f64::from(point.sample(from, Vec2::ZERO).expect("lit").radiance.luminance());
            let got = sum / f64::from(n * n);
            assert!((got / expected - 1.0).abs() < 2e-3, "radius {radius} from {from:?}: {got} against a point's {expected}");
            let aside = (to + normal.cross(vec3(0.6, 0.1, 0.8)).normalize() * (radius * 1.2)).normalize();
            assert!(light.met_along(from, aside).is_none() || to.length() < 2.0 * radius, "met past its edge");
            assert!(light.met_along(from, -normal).is_none(), "met behind");
        }
        // From inside it is met whichever way, and drawn over every way.
        let light = Light::new(LightKind::Point(PointLight { radius: 0.5, ..point }));
        let inside = point.position + vec3(0.1, 0.2, 0.0);
        for i in 0..32 {
            let sample = light.sample(inside, vec2((i as f32 + 0.5) / 32.0, (i * 13 % 32) as f32 / 32.0)).expect("lit");
            assert!((sample.pdf - 0.25 / PI).abs() < 1e-6 && light.met_along(inside, sample.direction).is_some());
        }
    }

    /// A point light with a radius is no longer a delta, because a BSDF sample
    /// can hit it.
    #[test]
    fn a_point_light_with_a_radius_is_not_a_delta() {
        let light = PointLight {
            position: Vec3::ZERO,
            intensity: Spectrum::splat(100.0),
            radius: 0.1,
        };
        let sample = light.sample(vec3(0.0, 0.0, 2.0), vec2(0.3, 0.7)).unwrap();
        assert!(!sample.is_delta);
    }

    /// No sample brings more onto a surface than the light's irradiance
    /// bound, from anywhere and facing any way: a rejection sampler measured
    /// against it would keep too few of the brightest. A point's bound is
    /// exactly what its one direction brings, so none of its samples is
    /// turned away.
    #[test]
    fn no_sample_brings_more_than_the_irradiance_bound() {
        let kinds = [
            LightKind::Point(PointLight { position: vec3(0.0, 2.0, 0.0), intensity: Spectrum::splat(20.0), radius: 0.0 }),
            LightKind::Point(PointLight { position: vec3(0.0, 2.0, 0.0), intensity: Spectrum::splat(20.0), radius: 0.4 }),
            LightKind::Spot(SpotLight {
                position: vec3(0.0, 2.0, 0.0),
                direction: -Vec3::Y,
                intensity: Spectrum::splat(20.0),
                inner_angle: 0.3,
                outer_angle: 0.6,
                falloff: 1.0,
            }),
            LightKind::Area(softbox()),
            LightKind::Area(AreaLight { half_u: vec3(2.0, 0.0, 0.0), ..softbox() }),
            LightKind::Area(AreaLight { disc: true, two_sided: true, ..softbox() }),
        ];
        let mut rng = tequila_core::rng::Pcg32::new(7, 3);
        for kind in kinds {
            let light = Light::new(kind);
            let mut lit = 0;
            for _ in 0..300 {
                let from = vec3(rng.next_f32() * 6.0 - 3.0, rng.next_f32() * 3.0 - 0.5, rng.next_f32() * 6.0 - 3.0);
                let normal = tequila_core::sampling::sample_uniform_sphere(vec2(rng.next_f32(), rng.next_f32()));
                let bound = light.irradiance_bound(from, normal);
                for _ in 0..64 {
                    let Some(sample) = light.sample(from, vec2(rng.next_f32(), rng.next_f32())) else {
                        continue;
                    };
                    let density = if sample.is_delta { 1.0 } else { sample.pdf };
                    let brings = sample.radiance.luminance() * sample.direction.dot(normal).max(0.0) / density;
                    assert!(
                        brings <= bound * 1.0001 + 1e-6,
                        "{:?} from {from:?} facing {normal:?}: a sample brings {brings} against a bound of {bound}",
                        light.kind
                    );
                    if light.is_delta() {
                        assert!((brings - bound).abs() <= 1e-5 * bound.max(1e-3), "{brings} against {bound}");
                    }
                    lit += usize::from(brings > 0.0);
                }
            }
            // The spot lights a narrow cone, and so the fewest of these.
            assert!(lit > 300, "{:?} lit almost nothing: {lit}", light.kind);
        }
    }

    /// The penumbra is smooth-stepped, not linear: a linear ramp leaves a
    /// visible crease at the inner angle because its derivative jumps there.
    #[test]
    fn a_spotlights_penumbra_has_no_crease() {
        let spot = SpotLight {
            position: Vec3::ZERO,
            direction: -Vec3::Y,
            intensity: Spectrum::splat(100.0),
            inner_angle: 0.3,
            outer_angle: 0.5,
            falloff: 1.0,
        };

        assert_eq!(spot.falloff_at(1.0), 1.0, "on axis");
        assert_eq!(spot.falloff_at(0.0), 0.0, "well outside the cone");
        assert_eq!(spot.falloff_at(spot.inner_angle.cos()), 1.0, "at the inner edge");
        assert_eq!(spot.falloff_at(spot.outer_angle.cos()), 0.0, "at the outer edge");

        // The derivative must go to zero at both ends of the penumbra, which is
        // what "no crease" means numerically.
        let step = 1e-4;
        for edge in [spot.inner_angle, spot.outer_angle] {
            let c = edge.cos();
            let slope = (spot.falloff_at(c + step) - spot.falloff_at(c - step)) / (2.0 * step);
            assert!(
                slope.abs() < 0.5,
                "the falloff has a slope of {slope:.3} at the {edge:.2} rad edge; a \
                 linear ramp would leave a visible line there"
            );
        }

        // And it is monotonic across the penumbra.
        let mut previous = 0.0;
        for i in 0..=50 {
            let angle = spot.outer_angle - (spot.outer_angle - spot.inner_angle) * i as f32 / 50.0;
            let value = spot.falloff_at(angle.cos());
            assert!(value >= previous - 1e-6, "the falloff is not monotonic");
            previous = value;
        }
    }

    /// §5.3's threshold: the strategy is chosen from the light count, and
    /// reported.
    #[test]
    fn the_selection_strategy_follows_the_light_count() {
        let make = |n: usize| {
            LightSet::new(
                (0..n)
                    .map(|_| Light::new(LightKind::Area(softbox())))
                    .collect(),
            )
        };
        assert_eq!(make(1).strategy(), SelectionStrategy::Alias);
        assert_eq!(make(HIERARCHY_THRESHOLD).strategy(), SelectionStrategy::Alias);
        assert_eq!(
            make(HIERARCHY_THRESHOLD + 1).strategy(),
            SelectionStrategy::Hierarchy
        );
    }

    /// Selection is power-weighted, and its reported probability is the one it
    /// actually uses — the estimator divides by it, so a mismatch is a
    /// brightness error rather than a noise one.
    #[test]
    fn selection_is_power_weighted_and_reports_its_own_probability() {
        let bright = AreaLight {
            radiance: Spectrum::splat(90.0),
            ..softbox()
        };
        let dim = AreaLight {
            radiance: Spectrum::splat(10.0),
            ..softbox()
        };
        let set = LightSet::new(vec![
            Light::new(LightKind::Area(bright)),
            Light::new(LightKind::Area(dim)),
        ]);

        let mut counts = [0usize; 2];
        const DRAWS: usize = 20_000;
        for i in 0..DRAWS {
            let u = (i as f32 + 0.5) / DRAWS as f32;
            let (id, p) = set.select(u).expect("a light");
            counts[id.0 as usize] += 1;
            assert!(
                (p - set.selection_pdf(id)).abs() < 1e-6,
                "select reported {p} but selection_pdf says {}",
                set.selection_pdf(id)
            );
        }

        let share = counts[0] as f32 / DRAWS as f32;
        assert!(
            (share - 0.9).abs() < 0.02,
            "the nine-times-brighter light was chosen {:.1}% of the time",
            share * 100.0
        );
    }

    /// Selection probabilities must sum to one, or the estimator is biased by
    /// whatever they sum to instead.
    #[test]
    fn selection_probabilities_sum_to_one() {
        for count in [1usize, 2, 3, 7, 8, 9, 32] {
            let set = LightSet::new(
                (0..count)
                    .map(|i| {
                        Light::new(LightKind::Area(AreaLight {
                            radiance: Spectrum::splat(1.0 + i as f32),
                            ..softbox()
                        }))
                    })
                    .collect(),
            );
            let total: f32 = (0..count).map(|i| set.selection_pdf(LightId(i as u32))).sum();
            assert!(
                (total - 1.0).abs() < 1e-4,
                "{count} lights: probabilities sum to {total}"
            );
        }
    }

    /// A light that lights nothing is never chosen, and does not steal
    /// probability from the ones that do.
    #[test]
    fn a_disabled_light_is_never_selected() {
        let mut dark = Light::new(LightKind::Area(softbox()));
        dark.enabled = false;
        let set = LightSet::new(vec![Light::new(LightKind::Area(softbox())), dark]);

        assert_eq!(set.selection_pdf(LightId(1)), 0.0);
        for i in 0..200 {
            let (id, _) = set.select(i as f32 / 200.0).expect("a light");
            assert_eq!(id.0, 0, "a disabled light was selected");
        }
    }

    #[test]
    fn an_empty_light_set_selects_nothing() {
        let set = LightSet::new(Vec::new());
        assert!(set.is_empty());
        assert!(set.select(0.5).is_none());
    }

    /// §5.4's flags: a light hidden from the camera still lights the scene.
    #[test]
    fn a_hidden_light_still_lights() {
        let light = Light::new(LightKind::Area(softbox())).with_visibility(Visibility::HIDDEN);
        assert!(light.power() > 0.0, "a hidden light should still be chosen");
        assert!(!light.visibility.camera);
        assert!(light.visibility.lights_anything());
    }

    /// A big softbox over a product and a ring of `accents` small lamps, each
    /// a fortieth of its power, low round the back, aimed down at a patch of
    /// floor of its own; and the patch under each.
    fn softbox_and_accents(accents: usize) -> (Vec<Light>, Vec<Vec3>) {
        let lamp = |at: Vec3, facing: Vec3, half: f32, radiance: f32| {
            let facing = facing.normalize();
            let across = if facing.y.abs() < 0.9 { Vec3::Y.cross(facing).normalize() } else { Vec3::X.cross(facing).normalize() };
            let up = facing.cross(across).normalize();
            let (half_u, half_v) = if across.cross(up).dot(facing) > 0.0 { (across * half, up * half) } else { (up * half, across * half) };
            Light::new(LightKind::Area(AreaLight { position: at, half_u, half_v, radiance: Spectrum::splat(radiance), disc: false, two_sided: false, spread: PI, falloff: 0.0, fade: 0.0 }))
        };
        let mut lights = vec![lamp(vec3(0.0, 2.8, 1.2), vec3(0.0, -1.0, -0.4), 0.8, 6.0)];
        let mut patches = Vec::new();
        for i in 0..accents {
            let angle = PI * (0.1 + 0.8 * i as f32 / (accents.max(2) - 1) as f32);
            let out = vec3(angle.cos(), 0.0, -angle.sin().abs() * 0.6 + 0.3);
            let at = out * 2.0 + vec3(0.0, 0.3, 0.0);
            let patch = out * 2.4;
            lights.push(lamp(at, patch - at, 0.04, 60.0));
            patches.push(patch);
        }
        (lights, patches)
    }

    /// The share of the light at `point`, facing up, that each light gives:
    /// what a light sample of it brings, averaged over many.
    fn shares_of_the_light(lights: &[Light], point: Vec3) -> Vec<f32> {
        let brought: Vec<f32> = lights
            .iter()
            .map(|light| {
                let mut sum = 0.0;
                for i in 0..4096 {
                    let u = vec2((i % 64) as f32 / 64.0 + 0.5 / 64.0, (i / 64) as f32 / 64.0 + 0.5 / 64.0);
                    if let Some(s) = light.sample(point, u) {
                        sum += s.radiance.luminance() * s.direction.dot(Vec3::Y).max(0.0) / if s.is_delta { 1.0 } else { s.pdf };
                    }
                }
                sum / 4096.0
            })
            .collect();
        let total: f32 = brought.iter().sum();
        brought.iter().map(|b| b / total).collect()
    }

    /// A weak lamp is chosen where it is the light. In the patch an accent
    /// lamp lights, it gives half the light there or so, a fiftieth of the
    /// softbox's power though it has: chosen by power, as a set of seven
    /// lamps was, it was taken one sample in fifty, and a light sample's
    /// variance there was some twenty times the square of the light. Now
    /// each set takes the hierarchy, whose measure finds the lamp near.
    #[test]
    fn a_weak_lamp_is_chosen_where_it_is_the_light() {
        for accents in [6usize, 12] {
            let (lights, patches) = softbox_and_accents(accents);
            let set = LightSet::new(lights.clone());
            assert_eq!(set.strategy(), SelectionStrategy::Hierarchy, "{accents} accents: the weak lamps left the set on the table");
            // The variance of one light sample of the unshadowed light, over
            // its square: the sum over the lights of each one's share
            // squared over its chance, less one.
            let (mut tree, mut table, mut worst) = (0.0f32, 0.0f32, f32::INFINITY);
            for (i, patch) in patches.iter().enumerate() {
                let shares = shares_of_the_light(&lights, *patch);
                let chance = |id: usize| set.selection_pdf_at(*patch, Vec3::Y, Takes::ALL, 0, LightId(id as u32));
                tree += shares.iter().enumerate().map(|(id, s)| s * s / chance(id).max(1e-9)).sum::<f32>() - 1.0;
                table += shares.iter().enumerate().map(|(id, s)| s * s / set.selection_pdf(LightId(id as u32))).sum::<f32>() - 1.0;
                worst = worst.min(chance(i + 1) / shares[i + 1]);
                println!("  accent {i}: {:.3} of the light in its patch; chosen there {:.3}, by power {:.3}", shares[i + 1], chance(i + 1), set.selection_pdf(LightId(i as u32 + 1)));
            }
            let (tree, table) = (tree / patches.len() as f32, table / patches.len() as f32);
            println!("{accents} accents: relative variance in the patches {tree:.3} by the tree, {table:.3} by power; each accent chosen at least {worst:.2} as often as its share");
            assert!(table > 5.0, "{accents} accents: by power the patches were not starved: {table:.3}");
            assert!(tree < 0.5, "{accents} accents: a light sample's relative variance in the accents' patches is {tree:.3}");
            assert!(worst > 0.35, "{accents} accents: an accent lamp is chosen in its own patch only {worst:.2} as often as its share of the light");
        }
    }

    /// What [`LightSet::selection_pdf_at`] says of a light is what
    /// [`LightSet::select_at`] reports choosing it, and how often it does:
    /// the integrator divides a light sample by the one, and weighs a bounce
    /// meeting a lamp against the other. Through a tree with a sun in it.
    #[test]
    fn the_probability_of_choosing_a_light_from_a_point_is_how_often_it_is() {
        let (mut lights, patches) = softbox_and_accents(6);
        lights.push(Light::new(LightKind::Distant(DistantLight { direction: vec3(0.3, -1.0, -0.2).normalize(), irradiance: Spectrum::splat(2.0), half_angle: 0.01 })));
        let set = LightSet::new(lights);
        assert_eq!(set.strategy(), SelectionStrategy::Hierarchy);
        // And with one of them kept to reflections and one out of them.
        let mut kept = set.lights().to_vec();
        kept[0].visibility.diffuse = false;
        kept[3].visibility.specular = false;
        let kept = LightSet::new(kept);
        let through = Takes { two_sided: true, ..Takes::ALL };
        let glossy = Takes { two_sided: false, matte: false, glossy: true };
        for (set, point, normal, takes) in [
            (&set, patches[2], Vec3::Y, Takes::ALL),
            (&set, vec3(0.0, 0.5, 0.0), vec3(0.0, 0.0, 1.0), through),
            (&set, vec3(0.5, 1.0, 0.2), -Vec3::Y, Takes::ALL),
            (&kept, patches[2], Vec3::Y, Takes::ALL),
            (&kept, patches[2], Vec3::Y, Takes::MATTE),
            (&kept, vec3(0.0, 0.5, 0.0), vec3(0.0, 0.0, 1.0), glossy),
        ] {
            const SWEEP: usize = 40000;
            let mut counts = vec![0usize; set.len()];
            let mut total = 0.0;
            for i in 0..SWEEP {
                let u = (i as f32 + 0.5) / SWEEP as f32;
                let (id, p) = set.select_at(point, normal, takes, 0, u).expect("a light");
                counts[id.0 as usize] += 1;
                let at = set.selection_pdf_at(point, normal, takes, 0, id);
                assert!((p - at).abs() < 1e-5 * p.max(1.0), "select_at reported {p} for light {}, selection_pdf_at {at}", id.0);
            }
            for (id, count) in counts.iter().enumerate() {
                let claimed = set.selection_pdf_at(point, normal, takes, 0, LightId(id as u32));
                total += claimed;
                let frequency = *count as f32 / SWEEP as f32;
                assert!((frequency - claimed).abs() < 2e-3, "light {id} from {point:?} is chosen {frequency} of the time, and claims {claimed}");
            }
            assert!((total - 1.0).abs() < 1e-4, "the probabilities from {point:?} sum to {total}");
        }
    }

    /// A lamp kept to reflections takes no light sample from a matte floor,
    /// however much brighter it is than the lamp that lights it; nor one kept
    /// out of them from chrome.
    #[test]
    fn a_lamp_a_surface_cannot_show_is_never_chosen_there() {
        let mut reflected = Light::new(LightKind::Area(AreaLight { radiance: Spectrum::splat(900.0), ..softbox() }));
        reflected.visibility.diffuse = false;
        let mut unseen = Light::new(LightKind::Area(softbox()));
        unseen.visibility.specular = false;
        let set = LightSet::new(vec![reflected, unseen]);
        assert_eq!(set.strategy(), SelectionStrategy::Hierarchy);
        let chrome = Takes { two_sided: false, matte: false, glossy: true };
        for (takes, lit_by) in [(Takes::MATTE, 1), (chrome, 0)] {
            for i in 0..1000 {
                let (id, p) = set.select_at(Vec3::ZERO, Vec3::Y, takes, 0, i as f32 / 1000.0).expect("a light");
                assert!(id.0 == lit_by && p == 1.0, "{takes:?} chose lamp {} at {p}", id.0);
            }
        }
        // A plastic shows both.
        let chance = |id| set.selection_pdf_at(Vec3::ZERO, Vec3::Y, Takes::ALL, 0, LightId(id));
        assert!(chance(0) > 0.5 && chance(1) > 0.0, "{} and {}", chance(0), chance(1));
    }

    /// Lamps of about the same power keep the table, as they always did,
    /// however few: a weak one among them is what the hierarchy is for.
    #[test]
    fn only_a_weak_lamp_sends_a_few_lamps_to_the_hierarchy() {
        let panel = |radiance: f32| Light::new(LightKind::Area(AreaLight { radiance: Spectrum::splat(radiance), ..softbox() }));
        assert_eq!(LightSet::new(vec![panel(10.0), panel(10.0), panel(6.0)]).strategy(), SelectionStrategy::Alias);
        assert_eq!(LightSet::new(vec![panel(10.0), panel(1.0)]).strategy(), SelectionStrategy::Hierarchy);
        // A lamp that lights nothing is no weak lamp.
        let mut dark = panel(10.0);
        dark.enabled = false;
        assert_eq!(LightSet::new(vec![panel(10.0), dark]).strategy(), SelectionStrategy::Alias);
    }

    /// A part's lamps are chosen from those that light it: a lamp linked to
    /// another is never drawn for it, however bright, and the rest are as
    /// often as if it were not there.
    #[test]
    fn a_lamp_linked_to_another_part_is_never_chosen() {
        let lamp = |x: f32, intensity: f32, links: LightLinks| {
            let mut light = Light::new(LightKind::Point(PointLight { position: vec3(x, 2.0, 0.0), intensity: Spectrum::splat(intensity), radius: 0.0 }));
            light.links = links;
            light
        };
        let sun = Light::new(LightKind::Distant(DistantLight { direction: -Vec3::Y, irradiance: Spectrum::splat(1.0), half_angle: 0.0 }));
        let only = |parts: &[u32]| LightLinks::Only(parts.into());
        let lights = vec![sun, lamp(-1.0, 1.0, LightLinks::All), lamp(0.0, 1000.0, only(&[1])), lamp(1.0, 500.0, only(&[1])), lamp(1.0, 5.0, LightLinks::AllBut([2u32].as_slice().into())), lamp(0.5, 50.0, only(&[7]))];
        let set = LightSet::new(lights.clone());
        for instance in 0..4u32 {
            let mut times = [0u32; 6];
            const DRAWS: u32 = 20_000;
            for i in 0..DRAWS {
                let (id, p) = set.select_at(Vec3::ZERO, Vec3::Y, Takes::ALL, instance, (i as f32 + 0.5) / DRAWS as f32).expect("a light");
                assert!(lights[id.0 as usize].links.lights(instance), "part {instance} drew lamp {}, which does not light it", id.0);
                assert!((set.selection_pdf_at(Vec3::ZERO, Vec3::Y, Takes::ALL, instance, id) / p - 1.0).abs() < 1e-5);
                times[id.0 as usize] += 1;
            }
            let mut total = 0.0;
            for (id, &n) in times.iter().enumerate() {
                let p = set.selection_pdf_at(Vec3::ZERO, Vec3::Y, Takes::ALL, instance, LightId(id as u32));
                assert!((n as f32 / DRAWS as f32 - p).abs() < 1e-3, "part {instance}: lamp {id} drawn {n} times of {DRAWS}, its chance {p}");
                assert_eq!(p > 0.0, lights[id].links.lights(instance), "part {instance}, lamp {id}: {p}");
                total += p;
            }
            assert!((total - 1.0).abs() < 1e-4, "part {instance}: the chances add up to {total}");
        }
        // Where no lamp lights a part, none is chosen.
        assert_eq!(LightSet::with_strategy(vec![lamp(0.0, 1.0, only(&[1]))], SelectionStrategy::Hierarchy).select_at(Vec3::ZERO, Vec3::Y, Takes::ALL, 0, 0.5), None);
    }
}

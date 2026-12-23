//! Tequila's lights as Cycles lights, at the same brightness, and changing
//! them in a live session.
//!
//! Tequila states a light physically and Cycles in its own "strength", so
//! each is converted by what Cycles' kernel does with the number: a point or
//! spot light's intensity is strength / 4 pi, an area light's radiance
//! strength / (pi x area). [`asked`] works out what each lamp is to be as a
//! Cycles light, a [`Lamp`]; [`Builder::lights`] makes them, and
//! [`Lamps::change`] gives the lights a session has the settings of others.
//!
//! A lamp added, moved or dimmed sent the whole scene again: 1.5 s for 2,000
//! parts, at each step of a slider. A lamp no longer there stays as a light
//! of no strength, which Cycles leaves out of all it works out, and is the
//! next one added.

use super::*;
use tequila_render_core::ies::IesProfile;
use tequila_render_core::light::LightKind;

/// What one Cycles light is to be: all that sets it apart from another.
#[derive(Clone, Debug, PartialEq)]
struct Lamp {
    /// Cycles' type of light.
    kind: &'static str,
    /// The rays that see it.
    seen_by: u32,
    face: Face,
    /// Light to world, in Cycles' axes.
    place: [f32; 12],
    /// Its sockets of that type, and what they are set to.
    settings: Vec<(&'static str, f32)>,
    ellipse: bool,
    strength: [f32; 3],
    shadow: bool,
}

/// The shader a light shines through.
#[derive(Clone, Debug, PartialEq)]
enum Face {
    /// One white emitter for them all: each light's colour and power is its
    /// strength.
    Even,
    /// A softbox's falloff and fade ([`Builder::softbox_shader`]).
    Softbox { falloff: f32, fade: f32, disc: bool, back: bool },
    /// A photometric profile ([`Builder::ies_shader`]).
    Profile(std::sync::Arc<IesProfile>),
}

/// A Cycles light in the session.
#[derive(Clone, Debug)]
struct Made {
    node: Node,
    /// Its shader, where that is its own.
    face: Option<Node>,
    lamp: Lamp,
}

/// The lights a session has, lit or not.
#[derive(Clone, Debug, Default)]
pub(super) struct Lamps {
    even: Option<Node>,
    made: Vec<Made>,
}

impl Lamp {
    /// Whether a light made as one can be set to be the other. What rays see
    /// a light, and whether its shader is its own, are given as it is made.
    fn can_be(&self, other: &Lamp) -> bool {
        self.kind == other.kind && self.seen_by == other.seen_by && (self.face == Face::Even) == (other.face == Face::Even)
    }

    fn out(&self) -> bool {
        self.strength == [0.0; 3]
    }
}

/// The Cycles lights of `scene`'s lamps, each with its place among them. A
/// panel that shines both ways is two.
fn asked(scene: &SceneSnapshot) -> Vec<(usize, Lamp)> {
    let place = |p: Vec3| Y_UP_TO_Z_UP.transform_point(p);
    let turn = |v: Vec3| Y_UP_TO_Z_UP.transform_vector(v);
    // A frame whose -Z is `facing`, as Cycles aims spots and area lights.
    let aimed = |position: Vec3, facing: Vec3| -> [f32; 12] {
        let z = -turn(facing).normalize();
        let helper = if z.z.abs() < 0.9 { vec3(0.0, 0.0, 1.0) } else { vec3(1.0, 0.0, 0.0) };
        let x = helper.cross(z).normalize();
        let y = z.cross(x);
        let p = place(position);
        [x.x, y.x, z.x, p.x, x.y, y.y, z.y, p.y, x.z, y.z, z.z, p.z]
    };
    let times = |s: Spectrum, k: f32| rgb(s).map(|c| c * k);
    let four_pi = 4.0 * std::f32::consts::PI;

    let mut out = Vec::new();
    for (index, light) in scene.lights.lights().iter().enumerate() {
        if !light.enabled {
            continue;
        }
        let v = &light.visibility;
        let mut seen_by = ffi::VISIBLE_TRANSMISSION;
        if v.camera {
            seen_by |= ffi::VISIBLE_CAMERA;
        }
        // Scattering in a volume goes with diffuse light, as Blender's
        // Volume Scatter visibility is on wherever a lamp lights: left
        // out, Cycles' milky liquids, smoke and frosted media took no
        // light from any lamp, only from the environment.
        if v.diffuse {
            seen_by |= ffi::VISIBLE_DIFFUSE | ffi::VISIBLE_SCATTER;
        }
        if v.specular {
            seen_by |= ffi::VISIBLE_GLOSSY;
        }
        let lamp = |kind, place, settings: &[(&'static str, f32)], strength| Lamp {
            kind,
            seen_by,
            face: Face::Even,
            place,
            settings: settings.to_vec(),
            ellipse: false,
            strength,
            shadow: v.shadow,
        };
        match &light.kind {
            LightKind::Point(point) => {
                let p = place(point.position);
                let matrix = [1.0, 0.0, 0.0, p.x, 0.0, 1.0, 0.0, p.y, 0.0, 0.0, 1.0, p.z];
                out.push((index, lamp("point", matrix, &[("size", point.radius)], times(point.intensity, four_pi))));
            }
            LightKind::Distant(sun) => {
                // Cycles' sun is its distant light, aimed along its -Z, its
                // strength the irradiance on a surface facing it, its angle
                // the disc's whole width.
                out.push((index, lamp("distant", aimed(Vec3::ZERO, sun.direction), &[("angle", 2.0 * sun.half_angle)], rgb(sun.irradiance))));
            }
            LightKind::Spot(spot) => {
                let outer = spot.outer_angle.max(1e-3);
                let cone = [("spot_angle", 2.0 * outer), ("spot_smooth", spot_blend(spot))];
                out.push((index, lamp("spot", aimed(spot.position, spot.direction), &cone, times(spot.intensity, four_pi))));
            }
            LightKind::Area(area) => {
                // Tequila's area light faces cross(u, v); Cycles' its -Z.
                // X along v and Y along u keeps the frame right-handed
                // with -Z on the lit side.
                let normal = area.half_u.cross(area.half_v).normalize();
                let (u, v_axis) = (turn(area.half_v), turn(area.half_u));
                let (len_u, len_v) = (2.0 * u.length(), 2.0 * v_axis.length());
                let (x, y) = (u.normalize(), v_axis.normalize());
                let z = -turn(normal);
                let p = place(area.position);
                let matrix = [x.x, y.x, z.x, p.x, x.y, y.y, z.y, p.y, x.z, y.z, z.z, p.z];
                let sides: &[f32] = if area.two_sided { &[1.0, -1.0] } else { &[1.0] };
                for &side in sides {
                    let back = side < 0.0;
                    let mut m = matrix;
                    if back {
                        // The back face: the same rectangle turned over.
                        for row in 0..3 {
                            m[row * 4] = -m[row * 4];
                            m[row * 4 + 2] = -m[row * 4 + 2];
                        }
                    }
                    let mut a = len_u * len_v;
                    if area.disc {
                        a *= std::f32::consts::FRAC_PI_4;
                    }
                    // The grid's spread: Cycles' softbox, which Tequila's
                    // renderer follows (`AreaLight::spread_attenuation`).
                    let settings = [("size", 1.0), ("sizeu", len_u), ("sizev", len_v), ("spread", area.spread.min(std::f32::consts::PI))];
                    let mut panel = lamp("area", m, &settings, times(area.radiance, std::f32::consts::PI * a));
                    panel.ellipse = area.disc;
                    // An uneven face, a softbox's falloff or a fade, by a
                    // shader of its own; the plain white one otherwise.
                    if !area.is_even() {
                        panel.face = Face::Softbox { falloff: area.falloff, fade: area.fade, disc: area.disc, back };
                    }
                    out.push((index, panel));
                }
            }
            LightKind::Ies(ies) => {
                // A point light whose shader reads the profile. Cycles
                // measures a profile's vertical angle from the light's -Z,
                // as Tequila does from its aim, and its horizontal angle
                // as atan2(x, y) + pi where Tequila's is atan2(up, right):
                // the same angle when the light's X is -up and its Y
                // -right.
                let up = ies.direction.cross(ies.right);
                let (x, y, z) = (turn(-up).normalize(), turn(-ies.right).normalize(), turn(-ies.direction).normalize());
                let p = place(ies.position);
                let matrix = [x.x, y.x, z.x, p.x, x.y, y.y, z.y, p.y, x.z, y.z, z.z, p.z];
                // Cycles turns a profile's candela into watts per steradian
                // at 4 pi / 177.83 and a point light's strength into them
                // at 1 / 4 pi: so the strength that gives the profile's
                // own numbers, as Tequila reads them, is 177.83.
                let mut profiled = lamp("point", matrix, &[("size", 0.0)], times(ies.intensity, 177.83));
                profiled.face = Face::Profile(ies.profile.clone());
                out.push((index, profiled));
            }
        }
    }
    out
}

impl Lamps {
    /// Give the session's lights the settings of `builder.scene`'s lamps:
    /// those there are already as they are, then any light that can be set to
    /// be the lamp, and a new one where none can. The rest go out.
    pub(super) fn change(&mut self, builder: &mut Builder) -> Result<(), String> {
        let asked: Vec<Lamp> = asked(builder.scene).into_iter().map(|(_, lamp)| lamp).collect();
        let mut free: Vec<bool> = vec![true; self.made.len()];
        let mut by: Vec<Option<usize>> = vec![None; asked.len()];
        let fits: [fn(&Lamp, &Lamp) -> bool; 3] = [|a, b| a == b, |a, b| !a.out() && a.can_be(b), Lamp::can_be];
        for fits in fits {
            for (lamp, by) in asked.iter().zip(&mut by).filter(|(_, by)| by.is_none()) {
                *by = (0..free.len()).find(|&i| free[i] && fits(&self.made[i].lamp, lamp));
                if let Some(i) = *by {
                    free[i] = false;
                }
            }
        }
        for (lamp, by) in asked.iter().zip(by) {
            match by {
                Some(i) => builder.set_lamp(&mut self.made[i], lamp)?,
                None => {
                    let made = builder.lamp(&mut self.even, lamp)?;
                    self.made.push(made);
                }
            }
        }
        for made in self.made.iter_mut().zip(free).filter(|(_, free)| *free).map(|(made, _)| made) {
            builder.session.set_float3(made.node, "strength", [0.0; 3])?;
            made.lamp.strength = [0.0; 3];
        }
        Ok(())
    }
}

impl Builder<'_> {
    /// Every lamp of the scene, made.
    pub(super) fn lights(&mut self) -> Result<(), String> {
        let mut lamps = Lamps::default();
        let mut made = Vec::new();
        for (index, lamp) in asked(self.scene) {
            let light = self.lamp(&mut lamps.even, &lamp)?;
            made.push((index, light.node));
            lamps.made.push(light);
        }
        self.out.lamps = lamps;
        self.link_lights(&made)?;
        // Each light in the group of its layer, which is its object's.
        if self.light_groups {
            for &(index, node) in &made {
                let layer = self.scene.lights.lights()[index].layer.min(tequila_render_core::lpe::LAST_LAYER);
                let object = self.session.object_of(node)?;
                self.session.set_string(object, "lightgroup", &format!("LightLayer{layer}"))?;
            }
        }
        Ok(())
    }

    /// A new light, `even` being the shader of those with none of their own,
    /// made for the first of them.
    fn lamp(&mut self, even: &mut Option<Node>, lamp: &Lamp) -> Result<Made, String> {
        let face = self.face(&lamp.face, None)?;
        let shader = match (face, *even) {
            (Some(own), _) => own,
            (None, Some(even)) => even,
            (None, None) => *even.insert(self.even_shader()?),
        };
        let node = self.session.light(lamp.kind, shader, &lamp.place, lamp.seen_by)?;
        self.lamp_sockets(node, lamp)?;
        // As Blender sets them: sampled both from the surface and the light.
        self.session.set_bool(node, "use_mis", true)?;
        Ok(Made { node, face, lamp: lamp.clone() })
    }

    /// `made` as `lamp`, which it can be ([`Lamp::can_be`]).
    fn set_lamp(&mut self, made: &mut Made, lamp: &Lamp) -> Result<(), String> {
        if made.lamp == *lamp {
            return Ok(());
        }
        if made.lamp.face != lamp.face {
            self.face(&lamp.face, made.face)?;
        }
        if made.lamp.place != lamp.place {
            let object = self.session.object_of(made.node)?;
            self.session.set_transform(object, "tfm", &lamp.place)?;
        }
        self.lamp_sockets(made.node, lamp)?;
        made.lamp = lamp.clone();
        Ok(())
    }

    fn lamp_sockets(&mut self, node: Node, lamp: &Lamp) -> Result<(), String> {
        for &(socket, value) in &lamp.settings {
            self.session.set_float(node, socket, value)?;
        }
        if lamp.kind == "area" {
            self.session.set_bool(node, "ellipse", lamp.ellipse)?;
        }
        self.session.set_float3(node, "strength", lamp.strength)?;
        self.session.set_bool(node, "cast_shadow", lamp.shadow)?;
        // Its light through glass by Cycles' manifold next event estimation,
        // as Tequila's renderer finds a lamp's. One that casts no shadow
        // passes glass already.
        if self.manifold_caustics && self.session.set_bool(node, "use_caustics", lamp.shadow).is_err() && lamp.shadow {
            self.out.warn("this Cycles library has no manifold caustics: lamps' light through glass is left out");
        }
        Ok(())
    }

    /// A face's own shader, new or `reuse` built again; none for an even one.
    fn face(&mut self, face: &Face, reuse: Option<Node>) -> Result<Option<Node>, String> {
        match face {
            Face::Even => Ok(None),
            Face::Softbox { falloff, fade, disc, back } => self.softbox_shader(*falloff, *fade, *disc, *back, reuse).map(Some),
            Face::Profile(profile) => self.ies_shader(profile, reuse).map(Some),
        }
    }

    fn even_shader(&mut self) -> Result<Node, String> {
        let shader = self.session.shader("light")?;
        let emission = self.session.node(shader, "emission")?;
        self.session.set_float3(emission, "color", [1.0, 1.0, 1.0])?;
        self.session.set_float(emission, "strength", 1.0)?;
        let output = self.session.node(shader, "output")?;
        self.session.connect(shader, emission, "Emission", output, "Surface")?;
        self.session.commit(shader)
    }

    /// An emitter as bright in each direction as `profile` says.
    fn ies_shader(&mut self, profile: &IesProfile, reuse: Option<Node>) -> Result<Node, String> {
        let shader = self.open("ies light", reuse)?;
        let ies = self.session.node(shader, "ies_light")?;
        self.session.set_string(ies, "ies", &ies_text(profile))?;
        let emission = self.session.node(shader, "emission")?;
        self.session.set_float3(emission, "color", [1.0, 1.0, 1.0])?;
        self.session.connect(shader, ies, "Fac", emission, "Strength")?;
        let output = self.session.node(shader, "output")?;
        self.session.connect(shader, emission, "Emission", output, "Surface")?;
        self.session.commit(shader)
    }

    /// An area light's face lit unevenly, a softbox's falloff to its edges
    /// and a graduated fade: Tequila's `AreaLight::face`, as a shader the
    /// light's strength is multiplied by.
    ///
    /// Cycles hands a light's shader the point it is lit at as the Geometry
    /// node's Parametric, which on an area light is `(u + 1/2, v + 1/2)`
    /// across its own X and Y, each 0 to 1 from edge to edge (`area.h`'s
    /// barycentrics, `1 - u - v` and `u`). [`asked`] lays Cycles' X
    /// along Tequila's `half_v` and its Y along `half_u`, and turns the back
    /// face of a two-sided panel over about Y, so X runs the other way there.
    fn softbox_shader(&mut self, falloff: f32, fade: f32, disc: bool, back: bool, reuse: Option<Node>) -> Result<Node, String> {
        let shader = self.open("softbox", reuse)?;
        let geometry = self.session.node(shader, "geometry")?;
        let split = self.session.node(shader, "separate_xyz")?;
        self.session.connect(shader, geometry, "Parametric", split, "Vector")?;
        let (x, y) = (Slot::Link(split, "X"), Slot::Link(split, "Y"));
        // Tequila's su and sv, each -1 to 1.
        let sv = if back { self.madd(shader, x, num(-2.0), num(1.0))? } else { self.madd(shader, x, num(2.0), num(-1.0))? };
        let su = self.madd(shader, y, num(2.0), num(-1.0))?;
        let falloff = falloff.clamp(0.0, 1.0);
        let fade = fade.clamp(-1.0, 1.0);
        let (edge, edge_mean) = if disc {
            let r2 = self.mul(shader, sv, sv)?;
            let r2 = self.madd(shader, su, su, r2)?;
            let r2 = self.float_op(shader, "minimum", r2, num(1.0))?;
            (self.madd(shader, r2, num(-falloff), num(1.0))?, 1.0 - 0.5 * falloff)
        } else {
            let u2 = self.mul(shader, su, su)?;
            let a = self.madd(shader, u2, num(-falloff), num(1.0))?;
            let v2 = self.mul(shader, sv, sv)?;
            let b = self.madd(shader, v2, num(-falloff), num(1.0))?;
            let mean = 1.0 - falloff / 3.0;
            (self.mul(shader, a, b)?, mean * mean)
        };
        // `1 - |g| (1 - sv sign(g)) / 2`: one at the bright end.
        let g = fade.abs();
        let ramp = self.madd(shader, sv, num(0.5 * g * fade.signum()), num(1.0 - 0.5 * g))?;
        let face = self.mul(shader, edge, ramp)?;
        let face = self.mul(shader, face, num(1.0 / (edge_mean * (1.0 - 0.5 * g)).max(1e-3)))?;
        let face = self.float_op(shader, "maximum", face, num(0.0))?;
        let emission = self.session.node(shader, "emission")?;
        self.session.set_float3(emission, "color", [1.0, 1.0, 1.0])?;
        self.feed(shader, emission, "Strength", face, false)?;
        let output = self.session.node(shader, "output")?;
        self.session.connect(shader, emission, "Emission", output, "Surface")?;
        self.session.commit(shader)
    }
}

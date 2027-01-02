//! What the product's reflections see of a shadow-catching floor.
//!
//! The floor is no surface: only the camera sees Cycles' catcher, as a
//! darkening of what is behind it, and a reflection of a white diffuse floor
//! would show the floor itself. So a mirror looked straight past it, at the
//! environment below the horizon, and a chrome ball standing in its own
//! shadow reflected a floor with no shadow on it: its lower half was one flat
//! tone, and it did not sit on the ground.
//!
//! To a reflection the floor is what the mirror would see without it, times
//! the share of the open floor's light that still reaches the place - the
//! ratio the camera sees, and the one Tequila's own renderer shows a mirror
//! (`integrator::catch_shadow`). A diffuse surface is lit by what reaches it,
//! so its colour does the rest: the environment along the ray, over the
//! light an open floor gets there ([`open_floor`]). In the open the two cancel
//! to the environment, and the floor has no edge.
//!
//! Only along a path of reflections. To a ray off a matte surface, and to one
//! that met a matte surface on its way, the floor is what is past it and no
//! darker: it is no surface that lights the product or shades it. With
//! ground illumination on it is meant to be, and those rays meet a lit white
//! floor; it was the mirrors' too, a white sheet with a hard edge across
//! chrome.
//!
//! It shows them what is past it rather than let them by, for the floor
//! stops the shadow rays. A bounce that got past met the environment weighed
//! against a light sample the floor had stopped, and part of the light from
//! below the horizon was lost, off satin metal as off a wall. What a bounce
//! meets on the floor has no other way to the eye and counts in full. (Were
//! the shadow rays let by instead, a rough reflection would have that light
//! twice, once unshadowed.)

use super::*;
use tequila_core::math::{vec2, Vec2};
use tequila_render_core::integrator::floor_light;
use tequila_render_core::light::{Light, LightKind, SpotLight};
use tequila_render_core::scene::Instance;
use tequila_texture::Image;

/// Texels along each side of the picture of the light on a floor under lamps.
/// A fitted floor is six of the product's diagonals across, so one is a
/// fortieth of that.
const LIT_BY_LAMPS: usize = 256;

/// How many spots the floor's shader works out for itself, at most, a dozen
/// steps each, and how many panels that aim their light have a picture each.
/// Any more are in the one of the whole floor, with the edge of their light
/// as coarse as it is, among that of all the others.
const APART: usize = 16;

/// The floor's shader in the session.
#[derive(Clone, Debug)]
pub(super) struct Floor {
    shader: Node,
    /// The addresses of the pictures of the light on it, in [`Images`].
    pictures: Vec<usize>,
}

/// Whether what stands on `instance` sees it as this module has it: the
/// ground, catching shadows, and not glowing (`ShadowCatcher::bounce`).
pub(super) fn mirrored(instance: &Instance) -> bool {
    instance.shadow_catcher.is_some_and(|c| c.shadows && !c.part && c.bounce.is_none())
}

/// Where `instance` is in Cycles' axes: a floor a hair lower than what stands
/// on it ([`SceneSnapshot::floor_gap`]), if it is not already.
///
/// Glass standing on the floor has its underside where the floor is, and
/// from inside the glass a ray met the one or the other. Where it met the
/// floor there was no underside to mirror it back up, as though the glass
/// were stuck to the floor with water.
pub(super) fn placed(instance: &Instance, mesh: &tequila_render_core::scene::Mesh) -> Mat4 {
    let matrix = instance.transform.matrix;
    if !mirrored(instance) {
        return Y_UP_TO_Z_UP * matrix;
    }
    Y_UP_TO_Z_UP * Mat4::translation(vec3(0.0, -SceneSnapshot::floor_to_lower(mesh), 0.0)) * matrix
}

/// The radiance of a white floor in the open: the sum of these.
///
/// A lamp's pool of light can have an edge, and the floor has to know it as
/// exactly as Cycles draws it. It was in one picture with everything else, in
/// texels wider than it, and a spot's as Tequila's renderer fades one, which
/// is not quite how Cycles does: within the edge the floor had more light
/// than it was said to have in the open, up to many times as much under a dim
/// sky, and a bright line ran through glass and chrome where they showed it.
struct Open {
    /// What is the same all over: the sky's, if no picture has it.
    even: Spectrum,
    pictures: Vec<thrown::Picture>,
    spots: Vec<SpotLight>,
}

impl Builder<'_> {
    /// The ground's shader, new or as `reuse` built again: the catcher's own
    /// surface to the camera, to a reflection what this module says, and to
    /// every other ray what is past it, or with ground illumination on a
    /// white floor.
    pub(super) fn floor_shader(&mut self, ground: usize, view: &View, reuse: Option<Floor>) -> Result<Node, String> {
        let shader = self.open("ground", reuse.as_ref().map(|floor| floor.shader))?;
        let catcher = self.scene.instances[ground].shadow_catcher.unwrap_or_default();
        let camera = self.session.node(shader, "diffuse_bsdf")?;
        self.session.set_float3(camera, "color", [0.8, 0.8, 0.8])?;
        // Seen where a ray meets it, and never looked for as a lamp.
        self.session.set_string(shader.0, "emission_sampling_method", "none")?;
        let past = self.past_the_floor(shader)?;
        let glow = self.glow(shader, past)?;
        let path = self.session.node(shader, "light_path")?;
        // Through glass the backdrop is past it, where a mirror shows what
        // lights the product.
        let mut seen = past;
        if backdrop::stands_in(self.scene) {
            let behind = self.past_glass(shader, backdrop::Lens::of(self.scene, view), past)?;
            if let Slot::Link(node, socket) = self.blend(shader, Slot::Link(path, "Is Transmission Ray"), Slot::Link(past.0, past.1), Slot::Link(behind.0, behind.1))? {
                seen = (node, socket);
            }
        }
        let mut pictures = Vec::new();
        let shadowed = self.floor_in_a_mirror(shader, ground, seen, catcher.shadow_color, &mut pictures)?;
        let unshadowed = self.glow(shader, seen)?;
        // A path at its last bounce sees what glows and nothing that is lit,
        // so a mirror that ends one would show a black floor.
        let mirrors = self.float_op(shader, "greater_than", Slot::Link(path, "Glossy Depth"), num(view.bounces.glossy as f32 - 0.5))?;
        let bounces = self.float_op(shader, "greater_than", Slot::Link(path, "Ray Depth"), num(view.bounces.total as f32 - 0.5))?;
        let panes = self.float_op(shader, "greater_than", Slot::Link(path, "Transmission Depth"), num(view.bounces.transmission as f32 - 0.5))?;
        let last = self.float_op(shader, "maximum", mirrors, bounces)?;
        let last = self.float_op(shader, "maximum", last, panes)?;
        let shadowed = self.either(shader, last, shadowed, unshadowed)?;
        let plain = if view.ground_illumination { (camera, "BSDF") } else { glow };
        // One for a reflection or a view through glass, none or less once
        // something matte was met; a mix takes its share between none and
        // all. To a floor that lights the product the inside of milk is
        // matte too, and its bounces are what is neither off a gloss nor
        // through glass.
        let matte = if view.ground_illumination {
            let clear = self.float_op(shader, "add", Slot::Link(path, "Glossy Depth"), Slot::Link(path, "Transmission Depth"))?;
            self.float_op(shader, "subtract", Slot::Link(path, "Ray Depth"), clear)?
        } else {
            Slot::Link(path, "Diffuse Depth")
        };
        let share = self.float_op(shader, "subtract", Slot::Link(path, "Is Glossy Ray"), matte)?;
        let look = self.either(shader, share, plain, shadowed)?;
        let look = self.either(shader, Slot::Link(path, "Is Camera Ray"), look, (camera, "BSDF"))?;
        let output = self.session.node(shader, "output")?;
        self.session.connect(shader, look.0, look.1, output, "Surface")?;
        let shader = self.session.commit(shader)?;
        for old in reuse.into_iter().flat_map(|floor| floor.pictures) {
            self.images.forget(self.session, old);
        }
        self.out.floor = Some(Floor { shader, pictures });
        Ok(shader)
    }

    /// `yes` by the share `which` is of one, and `no` for the rest.
    pub(super) fn either(&mut self, shader: Shader, which: Slot, no: (Node, &'static str), yes: (Node, &'static str)) -> Result<(Node, &'static str), String> {
        let mix = self.session.node(shader, "mix_closure")?;
        self.feed(shader, mix, "Fac", which, false)?;
        self.session.connect(shader, no.0, no.1, mix, "Closure1")?;
        self.session.connect(shader, yes.0, yes.1, mix, "Closure2")?;
        Ok((mix, "Closure"))
    }

    /// The environment where the ray goes, as [`Builder::world`] has it.
    pub(super) fn past_the_floor(&mut self, shader: Shader) -> Result<(Node, &'static str), String> {
        let geometry = self.session.node(shader, "geometry")?;
        let along = self.vector_op(shader, "scale", (geometry, "Incoming"), None, Some(num(-1.0)))?;
        let scene = self.scene;
        let angle = environment_turn(&scene.environment.rotation());
        let Slot::Link(past, socket) = self.environment_node(shader, scene.environment.image(), angle, Some(along))? else {
            return Err("the environment is no picture".to_string());
        };
        let strength = self.session.node(shader, "vector_math")?;
        self.session.set_string(strength, "math_type", "multiply")?;
        self.session.connect(shader, past, socket, strength, "Vector1")?;
        self.session.set_float3(strength, "Vector2", [scene.environment.intensity(); 3])?;
        Ok((strength, "Vector"))
    }

    /// `colour` as it is, whatever light there is.
    pub(super) fn glow(&mut self, shader: Shader, colour: (Node, &'static str)) -> Result<(Node, &'static str), String> {
        let glow = self.session.node(shader, "emission")?;
        self.session.connect(shader, colour.0, colour.1, glow, "Color")?;
        self.session.set_float(glow, "Strength", 1.0)?;
        Ok((glow, "Emission"))
    }

    /// What is `past` the floor times the share of the light that reaches it,
    /// and towards `tint` as the light is kept from it.
    fn floor_in_a_mirror(
        &mut self,
        shader: Shader,
        ground: usize,
        mut past: (Node, &'static str),
        tint: Spectrum,
        pictures: &mut Vec<usize>,
    ) -> Result<(Node, &'static str), String> {
        // Of a tinted shadow the tint is always there, up to what is past the
        // floor, and the light brings the rest.
        let mut glow = None;
        if !tint.is_black() {
            let least = self.session.node(shader, "vector_math")?;
            self.session.set_string(least, "math_type", "minimum")?;
            self.session.connect(shader, past.0, past.1, least, "Vector1")?;
            self.session.set_float3(least, "Vector2", rgb(tint))?;
            glow = Some(self.glow(shader, (least, "Vector"))?);
            past = self.vector_op(shader, "subtract", past, Some((least, "Vector")), None)?;
        }

        let lit = self.session.node(shader, "diffuse_bsdf")?;
        let colour = self.session.node(shader, "vector_math")?;
        self.session.connect(shader, past.0, past.1, colour, "Vector1")?;
        let open = open_floor(self.scene, ground);
        if open.pictures.is_empty() && open.spots.is_empty() {
            let over = |light: f32| if light > 0.0 { 1.0 / light } else { 0.0 };
            self.session.set_string(colour, "math_type", "multiply")?;
            self.session.set_float3(colour, "Vector2", rgb(open.even).map(over))?;
        } else {
            let mut light = Slot::Value(Value::Color(open.even));
            for picture in &open.pictures {
                pictures.push(std::sync::Arc::as_ptr(&picture.image) as usize);
                let more = self.from_above(shader, "light in the open", picture)?;
                light = self.brighter(shader, light, more)?;
            }
            for spot in &open.spots {
                let more = self.pool(shader, spot)?;
                light = self.brighter(shader, light, more)?;
            }
            // None where there is none: what Cycles divides by nothing is
            // nothing.
            self.session.set_string(colour, "math_type", "divide")?;
            self.feed(shader, colour, "Vector2", light, true)?;
        }
        self.session.connect(shader, colour, "Vector", lit, "Color")?;
        let Some(glow) = glow else { return Ok((lit, "BSDF")) };
        let both = self.session.node(shader, "add_closure")?;
        self.session.connect(shader, glow.0, glow.1, both, "Closure1")?;
        self.session.connect(shader, lit, "BSDF", both, "Closure2")?;
        Ok((both, "Closure"))
    }

    /// The sum of `light` and `more`.
    fn brighter(&mut self, shader: Shader, light: Slot, more: (Node, &'static str)) -> Result<Slot, String> {
        let sum = self.session.node(shader, "vector_math")?;
        self.session.set_string(sum, "math_type", "add")?;
        self.feed(shader, sum, "Vector1", light, true)?;
        self.session.connect(shader, more.0, more.1, sum, "Vector2")?;
        Ok(Slot::Link(sum, "Vector"))
    }

    /// The radiance `spot` gives a white floor where it is being shaded, with
    /// nothing in the way: as Cycles has a spot (`kernel/light/spot.h`), whose
    /// edge [`spot_blend`] sets.
    fn pool(&mut self, shader: Shader, spot: &SpotLight) -> Result<(Node, &'static str), String> {
        let (at, along) = (Y_UP_TO_Z_UP.transform_point(spot.position), Y_UP_TO_Z_UP.transform_vector(spot.direction));
        let geometry = self.session.node(shader, "geometry")?;
        let way = self.session.node(shader, "vector_math")?;
        self.session.set_string(way, "math_type", "subtract")?;
        self.session.connect(shader, geometry, "Position", way, "Vector1")?;
        self.session.set_float3(way, "Vector2", [at.x, at.y, at.z])?;
        let way = (way, "Vector");
        let far = self.vector_op(shader, "length", way, None, None)?;
        let far = Slot::Link(far.0, far.1);
        let axis = self.session.node(shader, "vector_math")?;
        self.session.set_string(axis, "math_type", "dot_product")?;
        self.session.connect(shader, way.0, way.1, axis, "Vector1")?;
        self.session.set_float3(axis, "Vector2", [along.x, along.y, along.z])?;
        let cos = self.float_op(shader, "divide", Slot::Link(axis, "Value"), far)?;
        // A sharp edge is a step, which a map range is not: one from a value
        // to itself is nothing anywhere. It is given the least of a width,
        // outwards, so what rounding leaves between the two is no light with
        // none said to be due, which would be as bright as can be.
        let (edge, whole) = faded_over(spot);
        let there = self.smoothstep(shader, num(edge.min(whole - 1e-6)), num(whole), cos)?;
        // By the square of how far it is, and the cosine on the floor.
        let down = self.split(shader, way)?;
        let down = self.float_op(shader, "minimum", Slot::Link(down, "Z"), num(0.0))?;
        let near = self.float_op(shader, "power", far, num(-3.0))?;
        let near = self.mul(shader, near, num(-std::f32::consts::FRAC_1_PI))?;
        let near = self.mul(shader, near, down)?;
        let share = self.mul(shader, near, there)?;
        let light = self.session.node(shader, "vector_math")?;
        self.session.set_string(light, "math_type", "scale")?;
        self.session.set_float3(light, "Vector1", rgb(spot.intensity))?;
        self.feed(shader, light, "Scale", share, false)?;
        Ok((light, "Vector"))
    }
}

/// The cosines at which Cycles has `spot` at nothing, and at its full
/// brightness.
fn faded_over(spot: &SpotLight) -> (f32, f32) {
    let edge = spot.outer_angle.max(1e-3).cos();
    (edge, edge + (1.0 - edge) * spot_blend(spot))
}

/// The radiance of a white floor in the open, all over `ground`: what a
/// diffuse floor's colour is divided by, for the light on it to come out as a
/// share. Channel by channel, so that a floor under warm lamps shows the
/// environment as it is and not warmed by them.
fn open_floor(scene: &SceneSnapshot, ground: usize) -> Open {
    let (mut spots, mut panels, mut others) = (Vec::new(), Vec::new(), Vec::new());
    for lamp in floor_light::lamps_over(scene, ground) {
        match &lamp.kind {
            LightKind::Spot(spot) if spots.len() < APART => spots.push(*spot),
            LightKind::Spot(spot) => {
                let inner_angle = faded_over(spot).1.clamp(-1.0, 1.0).acos();
                others.push(Light::new(LightKind::Spot(SpotLight { inner_angle, falloff: 1.0, ..*spot })));
            }
            _ => match floor_light::aimed(lamp) {
                Some(panel) if panels.len() < APART => panels.push((panel, lamp)),
                _ => others.push(lamp.clone()),
            },
        }
    }
    let sky = scene.environment.light_onto_a_floor();
    let mut open = Open { even: sky * std::f32::consts::FRAC_1_PI, pictures: Vec::new(), spots };
    let instance = &scene.instances[ground];
    let corners = scene.meshes.get(instance.mesh.index()).map(|mesh| {
        let all = mesh.positions.iter().map(|&p| instance.transform.matrix.transform_point(p));
        all.fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)), |(low, high), p| (low.min(p), high.max(p)))
    });
    let Some((low, high)) = corners.filter(|(low, high)| low.x < high.x && low.z < high.z) else {
        return open;
    };
    let height = 0.5 * (low.y + high.y);
    let (low, high) = (vec2(low.x, low.z), vec2(high.x, high.z));
    for (panel, lamp) in panels {
        // Its own pool, as far as it is on the floor, and a little around it,
        // where there is none of its light: past its edge a picture is as at
        // the edge.
        let (from, to) = floor_light::pool_of(panel, height).unwrap_or((low, high));
        let (from, to) = (vec2(from.x.max(low.x), from.y.max(low.y)), vec2(to.x.min(high.x), to.y.min(high.y)));
        if from.x < to.x && from.y < to.y {
            let around = (to - from) * (2.0 / LIT_BY_LAMPS as f32);
            open.pictures.push(from_lamps(height, from - around, to + around, |place| floor_light::light_of(lamp, place)));
        }
    }
    if !others.is_empty() {
        open.even = Spectrum::ZERO;
        open.pictures.push(from_lamps(height, low, high, |place| others.iter().fold(sky, |sum, lamp| sum + floor_light::light_of(lamp, place))));
    }
    open
}

/// A picture of the radiance of a white floor at `height` from `low` to
/// `high`, X and Z, where each place gets the `light` it does.
fn from_lamps(height: f32, low: Vec2, high: Vec2, light: impl Fn(Vec3) -> Spectrum + Sync) -> thrown::Picture {
    use rayon::prelude::*;
    let n = LIT_BY_LAMPS;
    let mut data = vec![0.0f32; n * n * 3];
    data.par_chunks_mut(n * 3).enumerate().for_each(|(row, line)| {
        for (column, texel) in line.chunks_exact_mut(3).enumerate() {
            let at = |i: usize| (i as f32 + 0.5) / n as f32;
            let place = vec3(low.x + at(column) * (high.x - low.x), height, low.y + at(row) * (high.y - low.y));
            texel.copy_from_slice(&rgb(light(place) * std::f32::consts::FRAC_1_PI));
        }
    });
    // The first row is the picture's top, which Cycles reads at one: the end
    // of the floor furthest along its own Y, against Tequila's Z.
    let image = Image { width: n, height: n, channels: 3, data, color_space: tequila_texture::ColorSpace::Raw };
    thrown::Picture { image: std::sync::Arc::new(image), low: [low.x, -high.y], high: [high.x, -low.y] }
}

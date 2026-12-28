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
//! light an open floor gets there ([`Builder::floor_gain`]). In the open the
//! two cancel to the environment, and the floor has no edge.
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
use tequila_core::math::vec2;
use tequila_render_core::scene::Instance;
use tequila_texture::Image;

/// Texels along each side of the picture of the light on a floor under lamps.
/// A fitted floor is six of the product's diagonals across, so one is a
/// fortieth of that.
const LIT_BY_LAMPS: usize = 256;

/// How far below its place the floor is, as a share of half its side: of a
/// product a metre across, a twentieth of a millimetre.
const GAP: f32 = 1.5e-5;

/// The floor's shader in the session.
#[derive(Clone, Copy, Debug)]
pub(super) struct Floor {
    shader: Node,
    /// The address of the picture of the light on it, in [`Images`].
    picture: Option<usize>,
}

/// Whether what stands on `instance` sees it as this module has it: the
/// ground, catching shadows, and not glowing (`ShadowCatcher::bounce`).
pub(super) fn mirrored(instance: &Instance) -> bool {
    instance.shadow_catcher.is_some_and(|c| c.shadows && !c.part && c.bounce.is_none())
}

/// Where `instance` is in Cycles' axes: a floor a hair lower than it is.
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
    let reach = mesh.positions.iter().fold(0.0f32, |far, p| far.max(p.x.abs()).max(p.z.abs()));
    Y_UP_TO_Z_UP * Mat4::translation(vec3(0.0, -reach * GAP, 0.0)) * matrix
}

/// How much more of a reflection's view a floor returns than the light on it:
/// the same all over, or a picture of it across `low` to `high`, corners in
/// Cycles' axes.
enum Gain {
    Even(Spectrum),
    Picture { image: Image, low: [f32; 2], high: [f32; 2] },
}

impl Builder<'_> {
    /// The ground's shader, new or as `reuse` built again: the catcher's own
    /// surface to the camera, to a reflection what this module says, and to
    /// every other ray what is past it, or with ground illumination on a
    /// white floor.
    pub(super) fn floor_shader(&mut self, ground: usize, view: &View, reuse: Option<Floor>) -> Result<Node, String> {
        let shader = self.open("ground", reuse.map(|floor| floor.shader))?;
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
        let mut picture = None;
        let shadowed = self.floor_in_a_mirror(shader, ground, seen, catcher.shadow_color, &mut picture)?;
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
        // One for a reflection, none or less once a matte surface was met; a
        // mix takes its share between none and all.
        let share = self.float_op(shader, "subtract", Slot::Link(path, "Is Glossy Ray"), Slot::Link(path, "Diffuse Depth"))?;
        let look = self.either(shader, share, plain, shadowed)?;
        let look = self.either(shader, Slot::Link(path, "Is Camera Ray"), look, (camera, "BSDF"))?;
        let output = self.session.node(shader, "output")?;
        self.session.connect(shader, look.0, look.1, output, "Surface")?;
        let shader = self.session.commit(shader)?;
        if let Some(old) = reuse.and_then(|floor| floor.picture) {
            self.images.forget(self.session, old);
        }
        self.out.floor = Some(Floor { shader, picture });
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
        picture: &mut Option<usize>,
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
        self.session.set_string(colour, "math_type", "multiply")?;
        self.session.connect(shader, past.0, past.1, colour, "Vector1")?;
        match floor_gain(self.scene, ground) {
            Gain::Even(gain) => self.session.set_float3(colour, "Vector2", rgb(gain))?,
            Gain::Picture { image, low, high } => {
                let image = std::sync::Arc::new(image);
                let key = std::sync::Arc::as_ptr(&image) as usize;
                let id = self.session.image("light on the ground", image.width, image.height, image.channels, &image.data)?;
                self.images.insert(key, Kept::Picture(image), id);
                *picture = Some(key);
                let place = self.session.node(shader, "vector_math")?;
                self.session.set_string(place, "math_type", "multiply_add")?;
                let geometry = self.session.node(shader, "geometry")?;
                self.session.connect(shader, geometry, "Position", place, "Vector1")?;
                let across = [1.0 / (high[0] - low[0]).max(1e-9), 1.0 / (high[1] - low[1]).max(1e-9)];
                self.session.set_float3(place, "Vector2", [across[0], across[1], 0.0])?;
                self.session.set_float3(place, "Vector3", [-low[0] * across[0], -low[1] * across[1], 0.0])?;
                let node = self.image_node(shader, id, &Mapping { wrap_u: tequila_texture::Wrap::Clamp, ..Mapping::default() }, false, Some((place, "Vector")))?;
                self.session.connect(shader, node, "Color", colour, "Vector2")?;
            }
        }
        self.session.connect(shader, colour, "Vector", lit, "Color")?;
        let Some(glow) = glow else { return Ok((lit, "BSDF")) };
        let both = self.session.node(shader, "add_closure")?;
        self.session.connect(shader, glow.0, glow.1, both, "Closure1")?;
        self.session.connect(shader, lit, "BSDF", both, "Closure2")?;
        Ok((both, "Closure"))
    }
}

/// One over the radiance of a white floor in the open, all over `ground`:
/// what a diffuse floor's colour is times, for the light on it to come out as
/// a share. Channel by channel, so that a floor under warm lamps shows the
/// environment as it is and not warmed by them.
fn floor_gain(scene: &SceneSnapshot, ground: usize) -> Gain {
    let sky = scene.environment.light_onto_a_floor();
    let over = |e: f32| if e > 0.0 { std::f32::consts::PI / e } else { 0.0 };
    let gain = |light: Spectrum| Spectrum { r: over(light.r), g: over(light.g), b: over(light.b) };
    let lamps: Vec<&tequila_render_core::light::Light> =
        scene.lights.lights().iter().filter(|light| light.enabled && light.visibility.diffuse && light.links.lights(ground as u32)).collect();
    let instance = &scene.instances[ground];
    let corners = scene.meshes.get(instance.mesh.index()).map(|mesh| {
        let all = mesh.positions.iter().map(|&p| instance.transform.matrix.transform_point(p));
        all.fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)), |(low, high), p| (low.min(p), high.max(p)))
    });
    let Some((low, high)) = corners.filter(|(low, high)| !lamps.is_empty() && low.x < high.x && low.z < high.z) else {
        return Gain::Even(gain(sky));
    };
    // Each lamp's light on each place of the floor, from all over the lamp.
    use rayon::prelude::*;
    let n = LIT_BY_LAMPS;
    let mut data = vec![0.0f32; n * n * 3];
    data.par_chunks_mut(n * 3).enumerate().for_each(|(row, line)| {
        for (column, texel) in line.chunks_exact_mut(3).enumerate() {
            let at = |i: usize| (i as f32 + 0.5) / n as f32;
            let place = tequila_core::math::vec3(low.x + at(column) * (high.x - low.x), 0.5 * (low.y + high.y), low.z + at(row) * (high.z - low.z));
            let light = lamps.iter().fold(sky, |sum, lamp| sum + light_of(lamp, place));
            texel.copy_from_slice(&rgb(gain(light)));
        }
    });
    // The first row is the picture's top, which Cycles reads at one: the end
    // of the floor furthest along its own Y, against Tequila's Z.
    let image = Image { width: n, height: n, channels: 3, data, color_space: tequila_texture::ColorSpace::Raw };
    Gain::Picture { image, low: [low.x, -high.z], high: [high.x, -low.z] }
}

/// The light `lamp` brings onto a floor facing up at `place`, with nothing in
/// the way.
fn light_of(lamp: &tequila_render_core::light::Light, place: Vec3) -> Spectrum {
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

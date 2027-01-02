//! The light the product's glass and metal throw on the floor
//! ([`FloorLight`]), in Cycles' picture.
//!
//! Cycles' own floor cannot show it twice over. Its light samples stop at
//! glass, or pass it as though it bent nothing, and a bounce finds a lamp
//! through it once in a thousand tries, as a speck; and what its shadow
//! catcher shows is a darkening alone, which has nothing brighter than an
//! open floor. So Tequila traces that light into a picture of the floor from
//! above, and it goes over the floor as a clear sheet that glows: with what
//! is behind the floor there, times the light thrown on it as a share of the
//! light in the open - what the floor would show of its backdrop if it were
//! lit that much more. The camera sees the sheet, and what mirrors the floor
//! to it or shows it through glass; to a matte surface it is not there.
//!
//! The sheet has all of that light, so the floor's own rays may find none of
//! it: a surface that throws light is black to them ([`Throws`]). Only to
//! theirs. A label under the glass, a part beside it, is lit through it as
//! ever. A shader cannot ask what a ray left, but it can tell where: the
//! floor is a hair below all that stands on it ([`floor::placed`]).

use super::*;
use std::sync::Arc;
use tequila_render_core::integrator::floor_light::{self, FloorLight, Throws};
use tequila_texture::Image;

/// The light thrown on a floor, as pictures for a session.
#[derive(Clone, Debug, Default)]
pub struct Thrown {
    pictures: Vec<Picture>,
}

/// A picture of part of the floor from above, its first row furthest along
/// Cycles' Y, and the corners of that part in Cycles' axes.
#[derive(Clone, Debug)]
pub(super) struct Picture {
    pub image: Arc<Image>,
    pub low: [f32; 2],
    pub high: [f32; 2],
}

impl Thrown {
    pub fn of(light: &FloorLight) -> Thrown {
        let picture = |patch: &floor_light::Patch| {
            let (width, height) = (patch.width, patch.height);
            Picture {
                image: Arc::new(Image { width, height, channels: 3, data: patch.light.clone(), color_space: tequila_texture::ColorSpace::Raw }),
                low: [patch.low.x, -patch.high.y],
                high: [patch.high.x, -patch.low.y],
            }
        };
        Thrown { pictures: light.patches.iter().map(picture).collect() }
    }

    fn addresses(&self) -> impl Iterator<Item = usize> + '_ {
        self.pictures.iter().map(|picture| Arc::as_ptr(&picture.image) as usize)
    }
}

/// The sheet in the session.
#[derive(Clone, Debug)]
pub(super) struct Sheet {
    object: Node,
    shader: Node,
    /// What it shows.
    pub light: Arc<Thrown>,
    lies: Lies,
}

/// Where a sheet lies, and whose number it has: the floor's, so that what is
/// picked where the light falls is the floor.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lies {
    placed: [f32; 12],
    floor: Option<tequila_core::ids::InstanceId>,
}

impl Lies {
    /// Of a sheet with `light` on the floor of `scene`, below which the
    /// floor's own rays start at `line`: a square of a side of one, laid over
    /// all the pictures, just above the floor.
    fn of(scene: &SceneSnapshot, line: Option<f32>, light: &Thrown) -> Lies {
        let floor = scene.ground().map(|ground| scene.instances[ground].id);
        let corners = light.pictures.iter().map(|p| (p.low, p.high));
        let whole = corners.reduce(|(low, high), (l, h)| ([low[0].min(l[0]), low[1].min(l[1])], [high[0].max(h[0]), high[1].max(h[1])]));
        let placed = match (line, whole) {
            (Some(line), Some((low, high))) => [high[0] - low[0], 0.0, 0.0, low[0], 0.0, high[1] - low[1], 0.0, low[1], 0.0, 0.0, 1.0, line],
            // Nothing to show: too small for a ray to meet, rather than of no
            // size, which a graphics card's ray tracing does not take.
            _ => [1e-6, 0.0, 0.0, 0.0, 0.0, 1e-6, 0.0, 0.0, 0.0, 0.0, 1.0, line.unwrap_or(0.0)],
        };
        Lies { placed, floor }
    }
}

impl Sheet {
    /// Have it lie on the floor of `scene`, which may be another size, and so
    /// another height, or have another number.
    pub fn follow(&mut self, session: &mut Session, scene: &SceneSnapshot, view: &View) -> Result<(), String> {
        self.lie(session, scene, Lies::of(scene, line(scene, view), &self.light))
    }

    fn lie(&mut self, session: &mut Session, scene: &SceneSnapshot, lies: Lies) -> Result<(), String> {
        if lies.placed != self.lies.placed {
            session.set_transform(self.object, "tfm", &lies.placed)?;
        }
        if lies.floor != self.lies.floor {
            if let Some(ground) = scene.ground() {
                number(session, self.object, &scene.instances[ground])?;
            }
        }
        self.lies = lies;
        Ok(())
    }
}

/// Whether `view` has the floor told of the light thrown on it: with caustics
/// as photons, by which Tequila's renderer finds it.
pub fn wanted(view: &View) -> bool {
    view.shadow_glass == tequila_render_core::settings::ShadowGlass::Solid
}

/// The height below which a ray is the floor's own, where the floor is told of
/// the light thrown on it.
pub(super) fn line(scene: &SceneSnapshot, view: &View) -> Option<f32> {
    wanted(view).then(|| floor_light::floor_line(scene, None)).flatten()
}

/// Whether material `index` of `scene` is another to the floor's own rays than
/// to the rest, in a view that tells the floor of its light.
pub(super) fn apart(scene: &SceneSnapshot, index: usize) -> bool {
    floor_light::throws(scene, tequila_core::ids::MaterialId(index as u32), floor_light::shows_rough(scene)) != Throws::Nothing
}

/// The clear glass shadow rays pass in `view`: all of it, where only the
/// floor's rays are to stop at any.
pub(super) fn shadow_glass(view: &View) -> tequila_render_core::settings::ShadowGlass {
    if wanted(view) {
        tequila_render_core::settings::ShadowGlass::Clear
    } else {
        view.shadow_glass
    }
}

impl Builder<'_> {
    /// `surface` of material `index`, black to the floor's own rays where all
    /// the light it deals with is told to the floor. Its holes, one less
    /// `opacity`, let them by.
    pub(super) fn apart_from_the_floor(&mut self, shader: Shader, index: usize, opacity: Slot, surface: (Node, &'static str)) -> Result<(Node, &'static str), String> {
        if self.throws(index) != Throws::All {
            return Ok(surface);
        }
        let mut dark = self.dark(shader)?;
        if !matches!(opacity, Slot::Value(v) if v.as_float() >= 1.0) {
            let hole = self.session.node(shader, "transparent_bsdf")?;
            self.session.set_float3(hole, "Color", [1.0, 1.0, 1.0])?;
            dark = self.either(shader, opacity, (hole, "BSDF"), dark)?;
        }
        self.to_the_floor(shader, surface, dark)
    }

    /// What a thin wall of material `index` throws back, `glossy`, which is
    /// told to the floor though what goes through the wall is not.
    pub(super) fn thrown_back(&mut self, shader: Shader, index: usize, glossy: (Node, &'static str)) -> Result<(Node, &'static str), String> {
        if self.throws(index) != Throws::Reflected {
            return Ok(glossy);
        }
        let dark = self.dark(shader)?;
        self.to_the_floor(shader, glossy, dark)
    }

    fn throws(&self, index: usize) -> Throws {
        match self.floor_line {
            Some(_) => floor_light::throws(self.scene, tequila_core::ids::MaterialId(index as u32), floor_light::shows_rough(self.scene)),
            None => Throws::Nothing,
        }
    }

    fn dark(&mut self, shader: Shader) -> Result<(Node, &'static str), String> {
        let dark = self.session.node(shader, "diffuse_bsdf")?;
        self.session.set_float3(dark, "color", [0.0; 3])?;
        Ok((dark, "BSDF"))
    }

    /// `floors` to a light sample or a bounce from the floor, `surface` to
    /// every other ray.
    fn to_the_floor(&mut self, shader: Shader, surface: (Node, &'static str), floors: (Node, &'static str)) -> Result<(Node, &'static str), String> {
        let Some(line) = self.floor_line else { return Ok(surface) };
        let geometry = self.session.node(shader, "geometry")?;
        let path = self.session.node(shader, "light_path")?;
        let back = self.vector_op(shader, "scale", (geometry, "Incoming"), None, Some(Slot::Link(path, "Ray Length")))?;
        let from = self.vector_op(shader, "add", (geometry, "Position"), Some(back), None)?;
        let from = self.split(shader, from)?;
        let below = self.float_op(shader, "less_than", Slot::Link(from, "Z"), num(line))?;
        let either = self.float_op(shader, "maximum", Slot::Link(path, "Is Shadow Ray"), Slot::Link(path, "Is Diffuse Ray"))?;
        let own = self.mul(shader, below, either)?;
        self.either(shader, own, surface, floors)
    }

    /// The sheet `light` glows on, new or in place of `held`: `None` where
    /// there is neither, or no floor to lay it on.
    pub(super) fn sheet(&mut self, view: &View, light: Arc<Thrown>, held: Option<Sheet>) -> Result<Option<Sheet>, String> {
        let lies = Lies::of(self.scene, self.floor_line, &light);
        if self.floor_line.is_none() || light.pictures.is_empty() {
            // The shader stays as it is, and what it shows with it.
            let Some(mut sheet) = held else { return Ok(None) };
            sheet.lie(self.session, self.scene, Lies::of(self.scene, None, &light))?;
            return Ok(Some(sheet));
        }
        let shader = self.open("light on the ground", held.as_ref().map(|sheet| sheet.shader))?;
        // Seen where a ray meets it, and never looked for as a lamp.
        self.session.set_string(shader.0, "emission_sampling_method", "none")?;
        let mut thrown: Option<(Node, &'static str)> = None;
        for picture in &light.pictures {
            let node = self.from_above(shader, "light on the ground", picture)?;
            thrown = Some(match thrown {
                Some(before) => self.vector_op(shader, "add", before, Some(node), None)?,
                None => node,
            });
        }
        let thrown = thrown.ok_or("no light to lay on the floor")?;
        // What is past the floor there: to the camera its backdrop, and to
        // what mirrors the floor or shows it through glass what that shows
        // past it, as the floor's own shader has it.
        let lens = backdrop::Lens::of(self.scene, view);
        let past = self.past_the_floor(shader)?;
        let path = self.session.node(shader, "light_path")?;
        let mut seen = Slot::Link(past.0, past.1);
        if backdrop::stands_in(self.scene) {
            let behind = self.past_glass(shader, lens, past)?;
            seen = self.blend(shader, Slot::Link(path, "Is Transmission Ray"), seen, Slot::Link(behind.0, behind.1))?;
            let backdrop = self.behind_the_scene(shader, lens)?;
            seen = self.blend(shader, Slot::Link(path, "Is Camera Ray"), seen, backdrop)?;
        }
        let Slot::Link(node, socket) = seen else { return Err("what is past the floor is no picture".to_string()) };
        let lit = self.vector_op(shader, "multiply", (node, socket), Some(thrown), None)?;
        // Not along a path that met a matte surface.
        let mirrored = self.float_op(shader, "subtract", Slot::Link(path, "Is Glossy Ray"), Slot::Link(path, "Diffuse Depth"))?;
        let share = self.float_op(shader, "maximum", Slot::Link(path, "Is Camera Ray"), mirrored)?;
        let share = self.float_op(shader, "maximum", share, num(0.0))?;
        let lit = self.vector_op(shader, "scale", lit, None, Some(share))?;
        let glow = self.glow(shader, lit)?;
        let clear = self.session.node(shader, "transparent_bsdf")?;
        self.session.set_float3(clear, "Color", [1.0, 1.0, 1.0])?;
        let both = self.session.node(shader, "add_closure")?;
        self.session.connect(shader, glow.0, glow.1, both, "Closure1")?;
        self.session.connect(shader, clear, "BSDF", both, "Closure2")?;
        let output = self.session.node(shader, "output")?;
        self.session.connect(shader, both, "Closure", output, "Surface")?;
        let shader = self.session.commit(shader)?;

        let mut sheet = match held {
            Some(sheet) => {
                for old in sheet.light.addresses().filter(|&old| light.addresses().all(|new| new != old)) {
                    self.images.forget(self.session, old);
                }
                Sheet { shader, light, ..sheet }
            }
            None => {
                let corners = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];
                let mesh = self.session.mesh(&corners, None, &[[0, 1, 2], [0, 2, 3]], None, &[shader])?;
                let object = self.session.object(mesh, &lies.placed, ffi::VISIBLE_CAMERA | ffi::VISIBLE_GLOSSY | ffi::VISIBLE_TRANSMISSION, false)?;
                if self.light_groups {
                    self.session.set_string(object, "lightgroup", "Environment")?;
                }
                Sheet { object, shader, light, lies: Lies { floor: None, ..lies } }
            }
        };
        sheet.lie(self.session, self.scene, lies)?;
        Ok(Some(sheet))
    }

    /// `picture` where the point being shaded is on it.
    pub(super) fn from_above(&mut self, shader: Shader, name: &str, picture: &Picture) -> Result<(Node, &'static str), String> {
        let Picture { image, low, high } = picture;
        let key = Arc::as_ptr(image) as usize;
        let id = match self.images.get(key) {
            Some(id) => id,
            None => {
                let id = self.session.image(name, image.width, image.height, image.channels, &image.data)?;
                self.images.insert(key, Kept::Picture(image.clone()), id);
                id
            }
        };
        let place = self.session.node(shader, "vector_math")?;
        self.session.set_string(place, "math_type", "multiply_add")?;
        let geometry = self.session.node(shader, "geometry")?;
        self.session.connect(shader, geometry, "Position", place, "Vector1")?;
        let across = [1.0 / (high[0] - low[0]).max(1e-9), 1.0 / (high[1] - low[1]).max(1e-9)];
        self.session.set_float3(place, "Vector2", [across[0], across[1], 0.0])?;
        self.session.set_float3(place, "Vector3", [-low[0] * across[0], -low[1] * across[1], 0.0])?;
        let node = self.image_node(shader, id, &Mapping { wrap_u: tequila_texture::Wrap::Clamp, ..Mapping::default() }, false, Some((place, "Vector")))?;
        Ok((node, "Color"))
    }
}

/// Lay `light` over the floor of `scene`, which `session` has as a translation
/// in `view` made it.
pub fn lay_floor_light(session: &mut Session, scene: &SceneSnapshot, view: &View, images: &mut Images, light: &FloorLight) -> Result<(), String> {
    let mut out = Translation::default();
    Builder::changing(session, scene, view, images, &mut out).sheet(view, Arc::new(Thrown::of(light)), None).map(|_| ())
}

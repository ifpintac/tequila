//! Glass that spreads light into its colours, in Cycles' picture.
//!
//! Cycles' light has three colours, red, green and blue, and its glass bends
//! all three alike. Three glasses that each pass one of them
//! (`Builder::dispersed_glass`) part a white edge into three edges; a rainbow
//! has every colour between.
//!
//! For that each path of light has to be of one wavelength, the same one at
//! every surface it meets. Cycles has nothing to give a path that a shader
//! could read again further on, but for one thing: its moment, drawn for each
//! path between the shutter's opening and its closing, for the blur of what
//! moves. Nothing in Tequila's pictures moves. So the shutter is opened, the
//! glass moves along Cycles' X by less than any picture can show ([`shift`]),
//! and a glass shader reads the path's moment from where its object is. The
//! moment stands for a wavelength ([`tables`]): the glass bends the path by
//! its index there, and where a path first goes through glass it takes on the
//! wavelength's colour. Over all the moments the colours come to white.
//!
//! A path takes its colour on once. A shader knows whether the path has been
//! through glass, not through which, so all clear glass gives it, whether it
//! spreads light itself or not, in a scene where any does.

use super::*;
use std::sync::{Arc, OnceLock};
use tequila_texture::Image;

/// How many wavelengths the pictures of them hold.
const STEPS: usize = 1024;

/// How far a glass whose origin is at `x` moves: far enough for the thousandth
/// of it to show in where it is, as a number of 24 bits. For a part a tenth of
/// a metre from the middle of the scene it is a hundredth of a millimetre.
fn shift(x: f32) -> f32 {
    (x.abs() / 8192.0).max(1e-7)
}

/// The wavelengths over a path's moments, as pictures `STEPS` across and one
/// high: the colour of each, and how much more its index is than the glass's
/// own, for a glass whose index less one is its Abbe number.
fn tables() -> &'static (Arc<Image>, Arc<Image>) {
    static TABLES: OnceLock<(Arc<Image>, Arc<Image>)> = OnceLock::new();
    TABLES.get_or_init(|| {
        let moments = || (0..STEPS).map(|i| tequila_render_core::spectral::alone_within((i as f32 + 0.5) / STEPS as f32));
        // To white exactly, of as many as there are here.
        let mut colours: Vec<[f32; 3]> = moments().map(|(_, colour)| rgb(colour)).collect();
        for c in 0..3 {
            let mean = colours.iter().map(|colour| f64::from(colour[c])).sum::<f64>() / STEPS as f64;
            colours.iter_mut().for_each(|colour| colour[c] = (f64::from(colour[c]) / mean) as f32);
        }
        let bends = moments().map(|(wavelength, _)| [tequila_materials::dispersion::ior_at(2.0, 1.0, wavelength) - 2.0; 3]);
        let picture = |data: Vec<f32>| Arc::new(Image { width: STEPS, height: 1, channels: 3, data, color_space: tequila_texture::ColorSpace::Raw });
        (picture(colours.concat()), picture(bends.collect::<Vec<_>>().concat()))
    })
}

/// Whether glass in `scene` spreads light into all its colours in `session`.
pub(super) fn wanted(session: &Session, scene: &SceneSnapshot) -> bool {
    session.has_object_motion() && scene.has_dispersion()
}

/// Whether `material` of `scene` is glass, of which some or all may tell a
/// path its wavelength.
fn glass(scene: &SceneSnapshot, material: tequila_core::ids::MaterialId) -> bool {
    let own = scene.material(material);
    let driven = scene.program(material).is_some_and(|program| program.driven.iter().any(|(param, _)| *param == Param::TransmissionWeight));
    !own.geometry_thin_walled && (own.transmission_weight > 0.0 || driven)
}

/// Have the glass among `objects`, which are `scene`'s parts where it has
/// them, show each path its moment, and nothing else move.
pub fn follow(session: &mut Session, scene: &SceneSnapshot, objects: &[Option<Node>]) -> Result<(), String> {
    if !session.has_object_motion() {
        return Ok(());
    }
    let spreads = wanted(session, scene);
    let integrator = session.scene_node("integrator")?;
    session.set_bool(integrator, "motion_blur", spreads)?;
    let mut moving = Vec::new();
    for (instance, object) in scene.instances.iter().zip(objects) {
        let Some(object) = *object else { continue };
        if !spreads || instance.shadow_catcher.is_some() || !glass(scene, instance.material) {
            session.object_motion(object, &[])?;
            continue;
        }
        let placed = rows(&(Y_UP_TO_Z_UP * instance.transform.matrix));
        let (x, by) = (placed[3], shift(placed[3]));
        let at = |x: f32| {
            let mut placed = placed;
            placed[3] = x;
            placed
        };
        let (first, last) = (x - 0.5 * by, x + 0.5 * by);
        let places = [at(first), at(last)];
        session.object_motion(object, &places)?;
        moving.push((object, places));
        // What the shader tells the moment by, where nothing else looks.
        session.set_float3(object, "dupli_generated", [first, 1.0 / (last - first), 0.0])?;
    }
    if session.movers_changed() {
        // Told the same places again, Cycles would take nothing to be new.
        for (object, places) in &moving {
            session.object_motion(*object, &[])?;
            session.object_motion(*object, places)?;
        }
        session.movers_changed();
    }
    Ok(())
}

impl Builder<'_> {
    /// `picture` at the moment of the path being shaded.
    fn at_the_moment(&mut self, shader: Shader, moment: Slot, name: &str, picture: &Arc<Image>) -> Result<(Node, &'static str), String> {
        let key = Arc::as_ptr(picture) as usize;
        let id = match self.images.get(key) {
            Some(id) => id,
            None => {
                let id = self.session.image(name, picture.width, picture.height, picture.channels, &picture.data)?;
                self.images.insert(key, Kept::Picture(picture.clone()), id);
                id
            }
        };
        let place = self.session.node(shader, "combine_xyz")?;
        self.feed(shader, place, "X", moment, false)?;
        self.session.set_float(place, "Y", 0.5)?;
        let node = self.image_node(shader, id, &Mapping { wrap_u: tequila_texture::Wrap::Clamp, ..Mapping::default() }, false, Some((place, "Vector")))?;
        Ok((node, "Color"))
    }

    /// Glass of index `ior` and Abbe number `abbe` (none: it bends all colours
    /// alike), which passes `tint` of what crosses it once: what it reflects
    /// and what goes through, by the Fresnel, the path's wavelength bent by
    /// its own index.
    pub(super) fn rainbow_glass(
        &mut self,
        shader: Shader,
        ior: f32,
        abbe: f32,
        tint: Slot,
        roughness: Slot,
        normal: Option<(Node, &'static str)>,
    ) -> Result<(Node, &'static str), String> {
        let info = self.session.node(shader, "object_info")?;
        let own = self.session.node(shader, "texture_coordinate")?;
        self.session.set_bool(own, "from_dupli", true)?;
        let is = self.split(shader, (info, "Location"))?;
        let was = self.split(shader, (own, "Generated"))?;
        let moved = self.float_op(shader, "subtract", Slot::Link(is, "X"), Slot::Link(was, "X"))?;
        let moment = self.mul(shader, moved, Slot::Link(was, "Y"))?;

        // Whether the path has yet to go through glass, and so to take on its
        // wavelength's colour.
        let path = self.session.node(shader, "light_path")?;
        let first = self.float_op(shader, "less_than", Slot::Link(path, "Transmission Depth"), num(0.5))?;

        // What a path with no colour of its own finds thrown back is white
        // light's share. By its wavelength's index it would be the mean over
        // all of them alike, the ends of the rainbow that hardly show among
        // them, and what is thrown back and what goes through would come to
        // more than there is.
        let (colours, bends) = tables();
        let (index, share) = if abbe > 0.0 {
            let bend = self.at_the_moment(shader, moment, "indices by wavelength", bends)?;
            let bend = self.split(shader, bend)?;
            let more = self.mul(shader, Slot::Link(bend, "X"), num((ior - 1.0) / abbe))?;
            let coloured = self.float_op(shader, "subtract", num(1.0), first)?;
            let own = self.mul(shader, more, coloured)?;
            (self.float_op(shader, "add", more, num(ior))?, self.float_op(shader, "add", own, num(ior))?)
        } else {
            (num(ior), num(ior))
        };
        let index = self.against_outside(shader, index)?;
        let share = self.against_outside(shader, share)?;

        let colour = self.at_the_moment(shader, moment, "colours by wavelength", colours)?;
        let colour = self.blend(shader, first, Slot::Value(Value::Color(Spectrum::ONE)), Slot::Link(colour.0, colour.1))?;
        let colour = self.apply(shader, &NodeKind::Multiply, &[tint, colour], 0)?;

        let mirror = self.session.node(shader, "glossy_bsdf")?;
        self.session.set_float3(mirror, "Color", [1.0; 3])?;
        let through = self.session.node(shader, "refraction_bsdf")?;
        self.feed(shader, through, "Color", colour, true)?;
        self.feed(shader, through, "IOR", index, false)?;
        let fresnel = self.session.node(shader, "fresnel")?;
        self.feed(shader, fresnel, "IOR", share, false)?;
        for part in [mirror, through] {
            self.feed(shader, part, "Roughness", roughness, false)?;
        }
        if let Some((node, socket)) = normal {
            for part in [mirror, through, fresnel] {
                self.session.connect(shader, node, socket, part, "Normal")?;
            }
        }
        self.either(shader, Slot::Link(fresnel, "Fac"), (through, "BSDF"), (mirror, "BSDF"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The colours come to white, each is one, and the glass bends the blue
    /// end most: by the Abbe number's own definition between the F and the C
    /// line.
    #[test]
    fn the_moments_are_a_rainbow_that_comes_to_white() {
        let (colours, bends) = tables();
        for c in 0..3 {
            let mean = colours.data.iter().skip(c).step_by(3).map(|&v| f64::from(v)).sum::<f64>() / STEPS as f64;
            assert!((mean - 1.0).abs() < 1e-3, "channel {c} comes to {mean}");
        }
        assert!(colours.data.iter().all(|&v| (0.0..8.0).contains(&v)));
        let bend: Vec<f32> = bends.data.iter().step_by(3).copied().collect();
        assert!(bend.windows(2).all(|w| w[1] <= w[0]), "the index falls from blue to red");
        let near = |line: f32| {
            let i = (0..STEPS).min_by(|&a, &b| {
                let off = |i: usize| (tequila_render_core::spectral::alone((i as f32 + 0.5) / STEPS as f32).0 - line).abs();
                off(a).total_cmp(&off(b))
            });
            bend[i.unwrap_or(0)]
        };
        assert!((near(486.1) - near(656.3) - 1.0).abs() < 0.02, "an index less one of 1 at an Abbe number of 1 is {} apart from F to C", near(486.1) - near(656.3));
        assert!(near(587.6).abs() < 0.01, "at the d line it is the index itself");
    }

    /// A glass's moment is told to a thousandth from where it is, wherever in
    /// a scene that is, and what tells it is too little to see.
    #[test]
    fn a_moment_is_told_from_a_shift_too_small_to_see() {
        for x in [0.0f32, 1e-4, 0.013, -0.21, 1.7, -40.0] {
            let by = shift(x);
            assert!(by <= x.abs() / 8000.0 + 2e-7);
            let (first, last) = (x - 0.5 * by, x + 0.5 * by);
            for i in 0..=100 {
                let t = i as f32 / 100.0;
                // As Cycles goes between the two.
                let is = (1.0 - t) * first + t * last;
                let told = (is - first) * (1.0 / (last - first));
                assert!((told - t).abs() < 2e-3, "at {x}, {t} reads {told}");
            }
        }
    }
}

//! What the camera sees through glass: the backdrop behind the product.
//!
//! Cycles' world tells the camera's own rays from all others, and to a ray
//! that came through glass it showed what lights the product. A bottle before
//! a dark backdrop was filled with the grey of the room, and frosted glass on
//! a red background was grey. Tequila's renderer shows the backdrop there, as
//! far as the glass has not turned the view aside from it
//! ([`Background::past_glass`]).
//!
//! The world cannot tell where a ray came from, only where it goes, and how
//! much of the backdrop is seen goes by the angle between the two. So the
//! backdrop is an object: a box round everything, which only rays that go
//! through glass can meet, and which shows them that rule. A ray on its way
//! from a matte surface goes on through it to the world. Shading a surface
//! Cycles knows how far the ray has come, and with it where it left the
//! glass; from there to the camera is where the camera looked.
//!
//! Rough glass finds the world a second way: by light samples, which bring
//! the light of the room through it whatever its rays meet, and the two are
//! weighed against each other. So a ray rough glass turned goes on to the
//! world as well, and takes of the backdrop only what that is more or less
//! than the room. A lamp too small for a ray to find it, as the sun is, is
//! left in: it shines through frosted glass from behind the backdrop, as one
//! does.

use super::*;
use tequila_render_core::camera::PictureView;
use tequila_render_core::environment::GlassView;

/// How much further off than the scene is large the backdrop stands. Only its
/// being outside of everything matters.
const FAR: f32 = 200.0;

/// How near it may come as the scene grows, before it is moved out again.
const NEAR: f32 = 4.0;

/// How much of the sky, in steradians, a light has to take up to be a thing
/// rays find: a disc three degrees across, six times the sun's width.
const FOUND: f32 = 0.002;

/// The backdrop in the session.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Behind {
    made: Option<Backdrop>,
    /// The lens it is built for, and so is the floor's shader, through glass.
    lens: Lens,
}

#[derive(Clone, Copy, Debug)]
struct Backdrop {
    object: Node,
    shader: Node,
    /// Half its side: nothing, while it shows nothing, for no ray to meet it.
    reach: f32,
    /// Whether it shows anything.
    shown: bool,
}

/// The camera's lens, as far as what is seen through glass goes by it. Where
/// the camera is and where it looks are read as the picture is made.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Lens {
    /// Rays from one point, which is all that needs to be known.
    #[default]
    Point,
    /// Rays side by side.
    Parallel,
    /// Where on the picture a point is, for a backplate: the picture's
    /// middle and half its size, in the camera's space - at a distance of one
    /// with `true`, for a camera whose rays come from a point. And the
    /// floor's height, for the plate is seen where the view meets it.
    Plate { middle: [f32; 2], half: [f32; 2], point: bool, ground: Option<f32> },
}

impl Lens {
    pub(super) fn of(scene: &SceneSnapshot, view: &View) -> Lens {
        let aspect = view.width as f32 / view.height.max(1) as f32;
        let parallel = matches!(view.camera.projection, Projection::Orthographic { .. });
        if !matches!(scene.background, Background::Backplate { .. }) {
            return if parallel { Lens::Parallel } else { Lens::Point };
        }
        let ground = scene.ground_height();
        match view.camera.projection {
            Projection::Orthographic { scale } => Lens::Plate { middle: [0.0; 2], half: [0.5 * scale * aspect, 0.5 * scale], point: false, ground },
            projection => {
                let up = (view.camera.vertical_fov(aspect) * 0.5).tan();
                let half = [up * aspect, up];
                let shift = if let Projection::Shift { shift_x, shift_y, .. } = projection { [shift_x, shift_y] } else { [0.0; 2] };
                Lens::Plate { middle: [2.0 * shift[0] * half[0], 2.0 * shift[1] * half[1]], half, point: true, ground }
            }
        }
    }

    /// Whether a picture through `other` is the same to within a pixel or
    /// so: a moving view's, a whole fraction of the still one's size, has not
    /// quite its shape.
    fn near(&self, other: &Lens) -> bool {
        match (self, other) {
            (Lens::Plate { middle: a, half: b, point: p, ground: g }, Lens::Plate { middle: c, half: d, point: q, ground: h }) => {
                let close = |a: f32, b: f32, size: f32| (a - b).abs() <= 2e-3 * size.abs();
                p == q && g == h && (0..2).all(|i| close(a[i], c[i], b[i]) && close(b[i], d[i], b[i]))
            }
            _ => self == other,
        }
    }
}

/// Whether what the camera sees behind the scene is something else than what
/// lights it.
pub(super) fn stands_in(scene: &SceneSnapshot) -> bool {
    !scene.background.is_environment() || scene.environment.camera_image().is_some() || scene.environment.glass_image().is_some()
}

/// Whether light passes through `material`, anywhere on it.
fn transmits(scene: &SceneSnapshot, material: usize) -> bool {
    fn within(program: &CompiledGraph) -> bool {
        program.constants.is_transmissive()
            || program.driven.iter().any(|(param, _)| *param == Param::TransmissionWeight)
            || program.layer.as_ref().is_some_and(|layer| within(&layer.shader))
    }
    scene.materials.get(material).is_some_and(Material::is_transmissive)
        || scene.programs.get(material).and_then(|p| p.as_ref()).is_some_and(|program| within(program))
}

/// Whether `scene` has glass, and something else to show through it than what
/// lights it.
fn shown(scene: &SceneSnapshot) -> bool {
    stands_in(scene) && scene.instances.iter().any(|i| i.shadow_catcher.is_none() && transmits(scene, i.material.index()))
}

/// How far from the origin anything of `scene` is.
fn extent(scene: &SceneSnapshot) -> f32 {
    use tequila_render_core::light::LightKind;
    let bounds = scene.bounds();
    let far = |p: Vec3| p.x.abs().max(p.y.abs()).max(p.z.abs());
    let lamps = scene.lights.lights().iter().map(|light| match &light.kind {
        LightKind::Point(point) => far(point.position) + point.radius,
        LightKind::Spot(spot) => far(spot.position),
        LightKind::Area(area) => far(area.position) + far(area.half_u) + far(area.half_v),
        LightKind::Ies(ies) => far(ies.position),
        LightKind::Distant(_) => 0.0,
    });
    lamps.chain([far(bounds.min), far(bounds.max)]).filter(|d| d.is_finite()).fold(1e-3, f32::max)
}

impl Behind {
    /// Whether it is another for `scene` in `view`, the world being the same.
    pub(super) fn outdated(&self, scene: &SceneSnapshot, view: &View) -> bool {
        let there = self.made.as_ref().is_some_and(|made| made.shown);
        shown(scene) != there || self.of_another_lens(scene, view) || self.made.is_some_and(|made| there && extent(scene) * NEAR > made.reach)
    }

    /// Whether what stands behind `scene` was built for another lens than
    /// `view`'s, the floor's shader with it.
    pub(super) fn of_another_lens(&self, scene: &SceneSnapshot, view: &View) -> bool {
        stands_in(scene) && !self.lens.near(&Lens::of(scene, view))
    }
}

impl Builder<'_> {
    /// The backdrop, where glass has one to show: made, or `held`'s with its
    /// shader built again and its size what the scene now takes.
    pub(super) fn backdrop(&mut self, view: &View, held: Option<Behind>) -> Result<(), String> {
        let scene = self.scene;
        let lens = Lens::of(scene, view);
        self.out.backdrop = Behind { made: None, lens };
        let shown = shown(scene);
        let held = held.and_then(|behind| behind.made);
        if !shown && held.is_none() {
            return Ok(());
        }
        let shader = self.backdrop_shader(shown, lens, held.map(|b| b.shader))?;
        let (extent, reach) = (extent(scene), if shown { extent(scene) * FAR } else { 0.0 });
        let placed = |reach: f32| [reach, 0.0, 0.0, 0.0, 0.0, reach, 0.0, 0.0, 0.0, 0.0, reach, 0.0];
        let (object, reach) = match held {
            Some(held) if shown && extent * NEAR <= held.reach => (held.object, held.reach),
            Some(held) => {
                self.session.set_transform(held.object, "tfm", &placed(reach))?;
                (held.object, reach)
            }
            None => {
                let corner = |i: u32| [i & 1, i >> 1 & 1, i >> 2 & 1].map(|side| if side == 1 { 1.0 } else { -1.0 });
                let corners: Vec<[f32; 3]> = (0..8).map(corner).collect();
                let sides: [[i32; 4]; 6] = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
                let triangles: Vec<[i32; 3]> = sides.iter().flat_map(|&[a, b, c, d]| [[a, b, c], [a, c, d]]).collect();
                let mesh = self.session.mesh(&corners, None, &triangles, None, &[shader])?;
                let object = self.session.object(mesh, &placed(reach), ffi::VISIBLE_TRANSMISSION, false)?;
                if self.light_groups {
                    self.session.set_string(object, "lightgroup", "Environment")?;
                }
                (object, reach)
            }
        };
        self.out.backdrop.made = Some(Backdrop { object, shader, reach, shown });
        Ok(())
    }

    /// The backdrop's shader: nothing, unless it is `shown`.
    fn backdrop_shader(&mut self, shown: bool, lens: Lens, reuse: Option<Node>) -> Result<Node, String> {
        let shader = self.open("backdrop", reuse)?;
        // Seen where a ray meets it, and never looked for as a lamp.
        self.session.set_string(shader.0, "emission_sampling_method", "none")?;
        let clear = self.session.node(shader, "transparent_bsdf")?;
        self.session.set_float3(clear, "Color", [1.0, 1.0, 1.0])?;
        let mut look = (clear, "BSDF");
        if shown {
            let past = self.past_the_floor(shader)?;
            let seen = self.past_glass(shader, lens, past)?;
            let glow = self.glow(shader, seen)?;
            let path = self.session.node(shader, "light_path")?;
            // Of all the path's bounces, those that were neither through
            // glass nor off a mirror: a path with any is light on its way to
            // a matte surface, and has the light of the room.
            let others = self.sub(shader, Slot::Link(path, "Ray Depth"), Slot::Link(path, "Transmission Depth"))?;
            let others = self.sub(shader, others, Slot::Link(path, "Glossy Depth"))?;
            let others = self.float_op(shader, "maximum", others, Slot::Link(path, "Is Diffuse Ray"))?;
            let sees = self.float_op(shader, "less_than", others, num(0.5))?;
            // Off rough glass, what sets it apart from the room.
            let least = self.session.node(shader, "vector_math")?;
            self.session.set_string(least, "math_type", "minimum")?;
            self.session.connect(shader, past.0, past.1, least, "Vector1")?;
            self.session.set_float3(least, "Vector2", [self.scene.environment.brightest_over(FOUND); 3])?;
            let more = self.vector_op(shader, "subtract", seen, Some((least, "Vector")), None)?;
            let more = self.glow(shader, more)?;
            let besides = self.session.node(shader, "add_closure")?;
            self.session.connect(shader, more.0, more.1, besides, "Closure1")?;
            self.session.connect(shader, clear, "BSDF", besides, "Closure2")?;
            let whole = self.either(shader, Slot::Link(path, "Is Singular Ray"), (besides, "Closure"), glow)?;
            look = self.either(shader, sees, look, whole)?;
        }
        let output = self.session.node(shader, "output")?;
        self.session.connect(shader, look.0, look.1, output, "Surface")?;
        self.session.commit(shader)
    }

    /// What a ray that came through glass to the surface being shaded sees
    /// beyond it, where `room` is what lights the product there:
    /// [`Background::past_glass`].
    pub(super) fn past_glass(&mut self, shader: Shader, lens: Lens, room: (Node, &'static str)) -> Result<(Node, &'static str), String> {
        let geometry = self.session.node(shader, "geometry")?;
        let path = self.session.node(shader, "light_path")?;
        let along = self.vector_op(shader, "scale", (geometry, "Incoming"), None, Some(num(-1.0)))?;
        // Where it left the glass.
        let back = self.vector_op(shader, "scale", (geometry, "Incoming"), None, Some(Slot::Link(path, "Ray Length")))?;
        let left = self.vector_op(shader, "add", (geometry, "Position"), Some(back), None)?;
        let from_camera = |builder: &mut Self, kind: &str, vector: [f32; 3]| -> Result<(Node, &'static str), String> {
            let turn = builder.session.node(shader, "vector_transform")?;
            builder.session.set_string(turn, "transform_type", kind)?;
            builder.session.set_string(turn, "convert_from", "camera")?;
            builder.session.set_string(turn, "convert_to", "world")?;
            builder.session.set_float3(turn, "Vector", vector)?;
            Ok((turn, "Vector"))
        };
        let view = if matches!(lens, Lens::Parallel | Lens::Plate { point: false, .. }) {
            from_camera(self, "vector", [0.0, 0.0, 1.0])?
        } else {
            let camera = from_camera(self, "point", [0.0; 3])?;
            let view = self.vector_op(shader, "subtract", left, Some(camera), None)?;
            self.vector_op(shader, "normalize", view, None, None)?
        };
        let turned = self.vector_op(shader, "dot_product", view, Some(along), None)?;
        let share = |builder: &mut Self, (whole, none): (f32, f32)| -> Result<Slot, String> {
            let over = 1.0 / (whole - none);
            let t = builder.madd(shader, Slot::Link(turned.0, turned.1), num(over), num(-none * over))?;
            let t = builder.float_op(shader, "minimum", t, num(1.0))?;
            let t = builder.float_op(shader, "maximum", t, num(0.0))?;
            let slope = builder.madd(shader, t, num(-2.0), num(3.0))?;
            let t2 = builder.mul(shader, t, t)?;
            builder.mul(shader, t2, slope)
        };
        let scene = self.scene;
        let backdrop = share(self, GlassView::BACKDROP)?;
        let room = Slot::Link(room.0, room.1);
        let seen = match &scene.background {
            Background::Environment => {
                let angle = environment_turn(&scene.environment.rotation());
                let strength = scene.environment.intensity();
                let mut seen = room;
                if let Some(image) = scene.environment.glass_image() {
                    let lamps = self.environment_node(shader, image, angle, Some(along))?;
                    let lamps = self.brightened(shader, lamps, strength)?;
                    seen = self.blend(shader, backdrop, seen, lamps)?;
                }
                let straight = share(self, GlassView::STRAIGHT)?;
                let behind = match scene.environment.camera_image() {
                    Some(image) => {
                        let behind = self.environment_node(shader, image, angle, Some(along))?;
                        self.brightened(shader, behind, strength)?
                    }
                    None => room,
                };
                self.blend(shader, straight, seen, behind)?
            }
            Background::Color(colour) => self.blend(shader, backdrop, room, Slot::Value(Value::Color(*colour)))?,
            Background::Backplate { image } => {
                let Lens::Plate { point, ground, .. } = lens else { return Err("a backplate needs the camera's lens".to_string()) };
                let mut at = if point { along } else { left };
                if let Some(ground) = ground {
                    // Going down, to where it meets the floor.
                    let (from, way) = (self.split(shader, left)?, self.split(shader, along)?);
                    let down = self.float_op(shader, "less_than", Slot::Link(way, "Z"), num(-1e-6))?;
                    let over = self.float_op(shader, "subtract", num(ground), Slot::Link(from, "Z"))?;
                    let slope = self.float_op(shader, "minimum", Slot::Link(way, "Z"), num(-1e-6))?;
                    let far = self.float_op(shader, "divide", over, slope)?;
                    let far = self.float_op(shader, "maximum", far, num(0.0))?;
                    let step = self.vector_op(shader, "scale", along, None, Some(far))?;
                    let mut met = self.vector_op(shader, "add", left, Some(step), None)?;
                    if point {
                        let camera = from_camera(self, "point", [0.0; 3])?;
                        met = self.vector_op(shader, "subtract", met, Some(camera), None)?;
                        met = self.vector_op(shader, "normalize", met, None, None)?;
                    }
                    if let Slot::Link(node, socket) = self.blend(shader, down, Slot::Link(at.0, at.1), Slot::Link(met.0, met.1))? {
                        at = (node, socket);
                    }
                }
                let plate = self.plate(shader, image, lens, at)?;
                self.blend(shader, backdrop, room, plate)?
            }
        };
        match seen {
            Slot::Link(node, socket) => Ok((node, socket)),
            Slot::Value(_) => Err("what is past the glass is no picture".to_string()),
        }
    }

    /// What the camera sees behind the scene where it looks at the surface
    /// being shaded ([`background`]).
    pub(super) fn behind_the_scene(&mut self, shader: Shader, lens: Lens) -> Result<Slot, String> {
        let geometry = self.session.node(shader, "geometry")?;
        let along = self.vector_op(shader, "scale", (geometry, "Incoming"), None, Some(num(-1.0)))?;
        let scene = self.scene;
        match &scene.background {
            Background::Environment => {
                let image = scene.environment.camera_image().unwrap_or(scene.environment.image());
                let seen = self.environment_node(shader, image, environment_turn(&scene.environment.rotation()), Some(along))?;
                self.brightened(shader, seen, scene.environment.intensity())
            }
            Background::Color(colour) => Ok(Slot::Value(Value::Color(*colour))),
            Background::Backplate { image } => {
                let at = if matches!(lens, Lens::Plate { point: true, .. }) { along } else { (geometry, "Position") };
                self.plate(shader, image, lens, at)
            }
        }
    }

    /// `image` stretched over the picture, at the place on it `at` is: a way
    /// out from the camera, or for rays side by side a point
    /// ([`tequila_render_core::camera::PictureView`]).
    fn plate(&mut self, shader: Shader, image: &std::sync::Arc<tequila_texture::Image>, lens: Lens, at: (Node, &'static str)) -> Result<Slot, String> {
        let Lens::Plate { middle, half, point, .. } = lens else { return Err("a backplate needs the camera's lens".to_string()) };
        let key = std::sync::Arc::as_ptr(image) as usize;
        let id = match self.images.get(key) {
            Some(id) => id,
            None => {
                let id = self.session.image("backplate", image.width, image.height, image.channels, &image.data)?;
                self.images.insert(key, Kept::Picture(image.clone()), id);
                id
            }
        };
        let turn = self.session.node(shader, "vector_transform")?;
        self.session.set_string(turn, "transform_type", if point { "vector" } else { "point" })?;
        self.session.set_string(turn, "convert_from", "world")?;
        self.session.set_string(turn, "convert_to", "camera")?;
        self.session.connect(shader, at.0, at.1, turn, "Vector")?;
        let split = self.split(shader, (turn, "Vector"))?;
        let join = self.session.node(shader, "combine_xyz")?;
        let off = self.float_op(shader, "maximum", Slot::Link(split, "Z"), num(PictureView::LEAST))?;
        for (axis, (middle, half)) in ["X", "Y"].into_iter().zip(middle.into_iter().zip(half)) {
            let mut place = Slot::Link(split, axis);
            if point {
                place = self.float_op(shader, "divide", place, off)?;
            }
            // From -1 to 1 across the picture, and so from 0 to 1.
            let place = self.madd(shader, place, num(0.5 / half), num(0.5 - 0.5 * middle / half))?;
            self.feed(shader, join, axis, place, false)?;
        }
        let node = self.image_node(shader, id, &Mapping { wrap_u: tequila_texture::Wrap::Mirror, ..Mapping::default() }, false, Some((join, "Vector")))?;
        Ok(Slot::Link(node, "Color"))
    }

    /// `colour`, `strength` times as bright.
    fn brightened(&mut self, shader: Shader, colour: Slot, strength: f32) -> Result<Slot, String> {
        let bright = self.session.node(shader, "vector_math")?;
        self.session.set_string(bright, "math_type", "multiply")?;
        self.feed(shader, bright, "Vector1", colour, true)?;
        self.session.set_float3(bright, "Vector2", [strength; 3])?;
        Ok(Slot::Link(bright, "Vector"))
    }

    /// `yes` by the share `which` is of one, and `no` for the rest.
    pub(super) fn blend(&mut self, shader: Shader, which: Slot, no: Slot, yes: Slot) -> Result<Slot, String> {
        let mix = self.session.node(shader, "mix")?;
        self.feed(shader, mix, "Fac", which, false)?;
        self.feed(shader, mix, "Color1", no, true)?;
        self.feed(shader, mix, "Color2", yes, true)?;
        Ok(Slot::Link(mix, "Color"))
    }
}

//! Rendering through Cycles.
//!
//! Cycles is Blender's path tracer, and an Apache-2.0 project of its own. It
//! is reached through `tequila_cycles.dll`, a thin C interface over its C++
//! API (`native/cycles`), which is loaded at runtime: without it Tequila
//! builds and runs exactly as before, and [`available`] says why Cycles is not
//! there.
//!
//! The division of labour: Cycles traces paths. Tequila decides what the
//! scene is ([`translate`] turns a render-core
//! [`SceneSnapshot`](tequila_render_core::scene::SceneSnapshot) into Cycles
//! nodes) and what the result looks like (the pixels come back scene-linear
//! and go through Tequila's own develop step, as its renderer's do).

pub mod devices;
pub mod ffi;
pub mod media;
pub mod prepare;
pub mod translate;

use std::ffi::{c_int, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// A Cycles node, as a session handed it out. Opaque, so only a session
/// makes one: the methods that take one pass it to C, and taking a bare
/// pointer from safe code would let any pointer through.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Node(ffi::Node);

/// Whether Cycles can be used here, and if not, why.
pub fn available() -> Result<(), String> {
    ffi::api().map(|_| ())
}

/// Whether the installed library keeps passes beside a final render's image
/// (`Session::add_pass`): one from before renders the image alone.
pub fn has_passes() -> bool {
    ffi::api().is_ok_and(|api| {
        api.fsc_add_pass.is_some() && api.fsc_render_pass.is_some() && api.fsc_cryptomatte.is_some() && api.fsc_object_of.is_some() && api.fsc_set_name.is_some()
    })
}

/// Whether the installed library hands out a final render's picture as it
/// goes (`Session::watched`): one from before shows nothing until the end.
pub fn has_watched_renders() -> bool {
    ffi::api().is_ok_and(|api| api.fsc_create_watched.is_some() && api.fsc_render_preview.is_some())
}

/// Whether the installed library takes fibres, as hair (`Session::curves`):
/// one from before leaves them out of its renders.
pub fn has_curves() -> bool {
    ffi::api().is_ok_and(|api| api.fsc_curves.is_some())
}

/// Whether the installed library gives fibres colours of their own, taken
/// from a textured sheen where each is rooted: one from before fibres took
/// them renders them in the sheen's constant colour.
pub fn has_curve_attributes() -> bool {
    ffi::api().is_ok_and(|api| api.fsc_curves_attribute.is_some())
}

/// Whether the installed library can have an object move, which is what glass
/// needs to spread light into all its colours (`translate::rainbow`): with
/// one from before, it parts red, green and blue alone.
pub fn has_object_motion() -> bool {
    ffi::api().is_ok_and(|api| api.fsc_object_motion.is_some())
}

/// The devices Cycles can render on, as (type, description, id).
pub fn devices() -> Result<Vec<(String, String, String)>, String> {
    let api = ffi::api()?;
    // The kernel folder first: listed before it is set, the devices leave
    // out the graphics card, and leave it out for the rest of the process.
    let kernels = c(&kernel_folder(api, None).to_string_lossy());
    unsafe { (api.fsc_init)(kernels.as_ptr()) };
    let text = unsafe { std::ffi::CStr::from_ptr((api.fsc_devices)()) }
        .to_string_lossy()
        .into_owned();
    Ok(parse_devices(&text))
}

/// The library's list of devices, a line each: "TYPE\tdescription\tid".
fn parse_devices(text: &str) -> Vec<(String, String, String)> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            Some((parts.next()?.to_string(), parts.next()?.to_string(), parts.next()?.to_string()))
        })
        .collect()
}

/// The kind of graphics card Cycles renders on here, best first: OptiX on an
/// NVIDIA card with ray-tracing cores, CUDA on any other NVIDIA card, HIP
/// on an AMD one, Metal on a Mac - or none. Asked once: listing the devices
/// wakes every graphics driver.
pub fn best_gpu() -> Option<&'static str> {
    static BEST: OnceLock<Option<&'static str>> = OnceLock::new();
    *BEST.get_or_init(|| {
        let found = devices().ok()?;
        best_of(found.iter().map(|(kind, name, _)| (kind.as_str(), name.as_str())))
    })
}

/// The best of the devices listed, (kind, card name) as `fsc_devices` lists
/// them, as [`best_gpu`] chooses: OptiX only where a card listed with it has
/// ray-tracing cores (`tequila_render_core::devices::has_ray_tracing_cores`)
/// - on one without, OptiX traces in software, slower than CUDA, after
/// minutes building its programs - or where nothing else is listed.
pub fn best_of<'a>(devices: impl Iterator<Item = (&'a str, &'a str)> + Clone) -> Option<&'static str> {
    let has = |wanted: &str| devices.clone().any(|(kind, _)| kind == wanted);
    let optix_with_cores = devices.clone().any(|(kind, name)| kind == "OPTIX" && tequila_render_core::devices::has_ray_tracing_cores(name));
    ["OPTIX", "CUDA", "HIP", "METAL"]
        .into_iter()
        .find(|wanted| has(wanted) && (*wanted != "OPTIX" || optix_with_cores || !has("CUDA")))
}

#[cfg(test)]
mod gpu_tests {
    use super::best_of;

    #[test]
    fn the_best_card_is_chosen_whoever_made_it() {
        let of = |list: &[(&'static str, &'static str)]| best_of(list.iter().copied());
        let rtx = "NVIDIA GeForce RTX 3060";
        assert_eq!(of(&[("CPU", "Processor"), ("CUDA", rtx), ("OPTIX", rtx)]), Some("OPTIX"));
        assert_eq!(of(&[("CPU", "Processor"), ("CUDA", rtx)]), Some("CUDA"));
        assert_eq!(of(&[("HIP", "AMD Radeon RX 7900 XTX"), ("CPU", "Processor")]), Some("HIP"), "an AMD card");
        assert_eq!(of(&[("HIP", "AMD Radeon RX 7900 XTX"), ("CUDA", rtx)]), Some("CUDA"));
        assert_eq!(of(&[("METAL", "Apple M3 Max (GPU - 40 cores)"), ("CPU", "Apple M3 Max")]), Some("METAL"));
        assert_eq!(of(&[("CPU", "Processor")]), None, "the processor is not a card");
    }

    /// A card without ray-tracing cores renders through CUDA, though Cycles
    /// lists OptiX on it too.
    #[test]
    fn optix_only_where_a_card_has_ray_tracing_cores() {
        let of = |list: &[(&'static str, &'static str)]| best_of(list.iter().copied());
        let t550 = "NVIDIA T550 Laptop GPU";
        assert_eq!(of(&[("CPU", "Processor"), ("CUDA", t550), ("OPTIX", t550)]), Some("CUDA"));
        assert_eq!(of(&[("CUDA", "NVIDIA GeForce GTX 1650 (Display)"), ("OPTIX", "NVIDIA GeForce GTX 1650 (Display)")]), Some("CUDA"));
        assert_eq!(of(&[("OPTIX", t550)]), Some("OPTIX"), "OptiX where it is all there is");
        let rtx = "NVIDIA GeForce RTX 3060";
        assert_eq!(of(&[("CUDA", t550), ("CUDA", rtx), ("OPTIX", t550), ("OPTIX", rtx)]), Some("OPTIX"), "beside an RTX");
    }
}

/// The folder holding Cycles' `lib/` of GPU kernels: `explicit`, else
/// `TEQUILA_CYCLES_KERNELS`, else the library's own folder, which is where
/// a packaged build keeps them - or, in a Mac app bundle, the kernel
/// sources' folder in its Resources.
pub(crate) fn kernel_folder(api: &ffi::Api, explicit: Option<&std::path::Path>) -> std::path::PathBuf {
    explicit
        .map(std::path::Path::to_path_buf)
        .or_else(|| std::env::var_os("TEQUILA_CYCLES_KERNELS").map(Into::into))
        .or_else(|| bundle_kernels(&api.folder))
        .unwrap_or_else(|| api.folder.clone())
}

/// In a Mac app bundle the library is in `Contents/Frameworks/cycles`, where
/// only code may go, and the kernel sources Metal compiles from at the first
/// GPU render in `Contents/Resources/cycles/source`: Cycles is pointed at
/// the folder holding them.
fn bundle_kernels(library_folder: &std::path::Path) -> Option<std::path::PathBuf> {
    let frameworks = library_folder.parent()?;
    let contents = frameworks.parent()?;
    if frameworks.file_name()? != "Frameworks" || contents.file_name()? != "Contents" {
        return None;
    }
    let resources = contents.join("Resources").join("cycles");
    resources.join("source").is_dir().then_some(resources)
}

pub(crate) fn c(text: &str) -> CString {
    CString::new(text.replace('\0', " ")).expect("NULs replaced")
}

/// A Cycles session: one scene on one device.
pub struct Session {
    api: &'static ffi::Api,
    raw: *mut ffi::Session,
    /// Made by [`Session::watched`] from a library that hands out a final
    /// render's picture as it goes.
    watched: bool,
    /// The objects that move, and whether others do than when they were last
    /// all told where ([`Session::movers_changed`]).
    movers: std::collections::HashSet<Node>,
    movers_changed: bool,
}

// The library serializes scene edits under Cycles' own scene mutex, and a
// session is only ever driven from one thread at a time by `&mut self`.
unsafe impl Send for Session {}

/// Where a live frame is copied: colour (RGBA), the denoising guides (RGB
/// each) and the pass id of the object each pixel shows, reused from frame
/// to frame.
#[derive(Default)]
pub struct FrameBuffers {
    pub rgba: Vec<f32>,
    pub albedo: Vec<f32>,
    pub normal: Vec<f32>,
    pub object: Vec<f32>,
}

/// A live session's frame: its size and how many samples it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub samples: u32,
}

/// A watched final render's picture so far ([`Session::render_watched`]):
/// premultiplied scene-linear RGBA, as [`Session::render`] hands back the
/// finished one, not yet denoised, shrunk to the size asked for, rows top
/// first.
pub struct Picture<'a> {
    pub width: usize,
    pub height: usize,
    pub samples: u32,
    pub rgba: &'a [f32],
}

/// What kind of session to make.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Final,
    Watched,
    Live,
}

/// A shader being built. Nodes are added to it until [`Session::commit`].
#[derive(Clone, Copy, Debug)]
pub struct Shader(pub(crate) Node);

impl Session {
    /// A session on `device`: "CPU", "OPTIX", "CUDA", or an id from
    /// [`devices()`] - or several, a line each, from a library that takes
    /// them ([`devices::has_device_lists`]; [`devices::plan`] makes them).
    /// `kernels` is the folder holding Cycles' `lib/` of GPU kernels: by
    /// default `TEQUILA_CYCLES_KERNELS`, else the library's own folder,
    /// which is where a packaged build keeps them.
    pub fn new(device: &str, threads: usize, kernels: Option<&std::path::Path>) -> Result<Session, String> {
        Session::create(device, threads, kernels, Kind::Final)
    }

    /// The same, for a final render someone watches: while it renders it
    /// hands out its picture so far, every second or two
    /// ([`Session::render_watched`]). From a library that predates that, a
    /// plain session, which [`Session::hands_out_pictures`] tells.
    pub fn watched(device: &str, threads: usize, kernels: Option<&std::path::Path>) -> Result<Session, String> {
        Session::create(device, threads, kernels, Kind::Watched)
    }

    /// Whether this session's renders hand out their picture as they go.
    pub fn hands_out_pictures(&self) -> bool {
        self.watched
    }

    /// The devices it renders on, as [`devices()`] lists them: (type,
    /// description, id), one each of several rendering together. `None`
    /// from a library that cannot say.
    pub fn devices(&self) -> Option<Vec<(String, String, String)>> {
        let listed = self.api.fsc_session_devices?;
        // SAFETY: a live session, and a string the library keeps until the
        // next call, copied at once.
        let text = unsafe { std::ffi::CStr::from_ptr(listed(self.raw)) }.to_string_lossy().into_owned();
        Some(parse_devices(&text))
    }

    /// A live session, for a viewport: it renders continuously, refining one
    /// image, and restarts it at every [`Session::end_edit`].
    pub fn live(device: &str, threads: usize, kernels: Option<&std::path::Path>) -> Result<Session, String> {
        Session::create(device, threads, kernels, Kind::Live)
    }

    fn create(device: &str, threads: usize, kernels: Option<&std::path::Path>, kind: Kind) -> Result<Session, String> {
        // "GPU": whichever kind of card this computer has, every one of it.
        let device = if device.eq_ignore_ascii_case("GPU") {
            best_gpu().ok_or_else(|| "Cycles found no graphics card it can use".to_string())?
        } else {
            device
        };
        match (Session::create_on(device, threads, kernels, kind), devices::without_optix(device)) {
            // OptiX needs RTX hardware and a recent driver; CUDA runs on any
            // NVIDIA card Cycles supports, a little slower: the same cards
            // through CUDA, where OptiX would not start.
            (Err(_), Some(cuda)) => Session::create_on(&cuda, threads, kernels, kind),
            (result, _) => result,
        }
    }

    fn create_on(device: &str, threads: usize, kernels: Option<&std::path::Path>, kind: Kind) -> Result<Session, String> {
        let api = ffi::api()?;
        let kernels = Some(c(&kernel_folder(api, kernels).to_string_lossy()));
        // Watched only from a library that can say what it has so far.
        let watched = match (api.fsc_create_watched, api.fsc_render_preview) {
            (Some(create), Some(_)) if kind == Kind::Watched => Some(create),
            _ => None,
        };
        let create = match (kind, watched) {
            (Kind::Live, _) => api.fsc_create_live,
            (_, Some(create)) => create,
            _ => api.fsc_create,
        };
        let raw = unsafe {
            create(
                c(device).as_ptr(),
                threads as c_int,
                kernels.as_ref().map_or(std::ptr::null(), |k| k.as_ptr()),
            )
        };
        if raw.is_null() {
            return Err(ffi::last_error(api));
        }
        Ok(Session { api, raw, watched: watched.is_some(), movers: Default::default(), movers_changed: false })
    }

    fn check(&self, ok: c_int) -> Result<(), String> {
        if ok != 0 {
            Ok(())
        } else {
            Err(ffi::last_error(self.api))
        }
    }

    fn node_or_error(&self, node: ffi::Node) -> Result<Node, String> {
        if node.is_null() {
            Err(ffi::last_error(self.api))
        } else {
            Ok(Node(node))
        }
    }

    /// "integrator", "film", "background" or "camera".
    pub fn scene_node(&mut self, which: &str) -> Result<Node, String> {
        let node = unsafe { (self.api.fsc_scene_node)(self.raw, c(which).as_ptr()) };
        self.node_or_error(node)
    }

    pub fn set_float(&mut self, node: Node, socket: &str, value: f32) -> Result<(), String> {
        self.check(unsafe { (self.api.fsc_set_float)(node.0, c(socket).as_ptr(), value) })
    }

    pub fn set_float3(&mut self, node: Node, socket: &str, value: [f32; 3]) -> Result<(), String> {
        self.check(unsafe {
            (self.api.fsc_set_float3)(node.0, c(socket).as_ptr(), value[0], value[1], value[2])
        })
    }

    pub fn set_int(&mut self, node: Node, socket: &str, value: i32) -> Result<(), String> {
        self.check(unsafe { (self.api.fsc_set_int)(node.0, c(socket).as_ptr(), value) })
    }

    pub fn set_bool(&mut self, node: Node, socket: &str, value: bool) -> Result<(), String> {
        self.check(unsafe { (self.api.fsc_set_bool)(node.0, c(socket).as_ptr(), value as c_int) })
    }

    /// Strings, and enums by their option name.
    pub fn set_string(&mut self, node: Node, socket: &str, value: &str) -> Result<(), String> {
        self.check(unsafe { (self.api.fsc_set_string)(node.0, c(socket).as_ptr(), c(value).as_ptr()) })
    }

    /// A 3x4 row-major transform.
    pub fn set_transform(&mut self, node: Node, socket: &str, matrix: &[f32; 12]) -> Result<(), String> {
        self.check(unsafe { (self.api.fsc_set_transform)(node.0, c(socket).as_ptr(), matrix.as_ptr()) })
    }

    /// Whether this library can have an object move (`Session::object_motion`).
    pub fn has_object_motion(&self) -> bool {
        self.api.fsc_object_motion.is_some()
    }

    /// Where `object` is at each of a few moments, evenly from when a picture
    /// is begun to when it is done, as 3x4 row-major transforms; with none, it
    /// stays where its transform says.
    pub fn object_motion(&mut self, object: Node, places: &[[f32; 12]]) -> Result<(), String> {
        let Some(set) = self.api.fsc_object_motion else {
            return Err("this Cycles library has no moving objects".to_string());
        };
        self.movers_changed |= if places.len() > 1 { self.movers.insert(object) } else { self.movers.remove(&object) };
        self.check(unsafe { set(object.0, places.len() as c_int, places.as_ptr().cast()) })
    }

    /// Whether other objects move than when this was last asked. Cycles keeps
    /// where they all go in one list, end to end, and as objects join and
    /// leave it writes only the places of those told anew: the rest read
    /// another's, or nothing's. So then each is to be told again.
    fn movers_changed(&mut self) -> bool {
        std::mem::take(&mut self.movers_changed)
    }

    pub fn shader(&mut self, name: &str) -> Result<Shader, String> {
        let node = unsafe { (self.api.fsc_shader_new)(self.raw, c(name).as_ptr()) };
        self.node_or_error(node).map(Shader)
    }

    /// A node of Cycles type `kind` ("principled_bsdf", "image_texture", ...)
    /// in `shader`. "output" is the shader's output.
    pub fn node(&mut self, shader: Shader, kind: &str) -> Result<Node, String> {
        let node = unsafe { (self.api.fsc_shader_node)(self.raw, shader.0.0, c(kind).as_ptr()) };
        self.node_or_error(node)
    }

    pub fn connect(&mut self, shader: Shader, from: Node, output: &str, to: Node, input: &str) -> Result<(), String> {
        self.check(unsafe {
            (self.api.fsc_connect)(self.raw, shader.0.0, from.0, c(output).as_ptr(), to.0, c(input).as_ptr())
        })
    }

    pub fn commit(&mut self, shader: Shader) -> Result<Node, String> {
        self.check(unsafe { (self.api.fsc_shader_commit)(self.raw, shader.0.0) })?;
        Ok(shader.0)
    }

    /// Whether this library can open a committed shader again
    /// ([`Session::reopen`]).
    pub fn can_reopen(&self) -> bool {
        self.api.fsc_shader_reopen.is_some()
    }

    /// Open a committed shader again, empty, for a new graph to replace its
    /// old one at [`Session::commit`]: what uses the shader keeps it. `None`
    /// from a library that predates it.
    pub fn reopen(&mut self, shader: Node) -> Option<Result<Shader, String>> {
        let reopen = self.api.fsc_shader_reopen?;
        Some(self.check(unsafe { reopen(self.raw, shader.0) }).map(|()| Shader(shader)))
    }

    pub fn set_world(&mut self, shader: Node) {
        unsafe { (self.api.fsc_set_world)(self.raw, shader.0) }
    }

    /// Linear float pixels, rows top to bottom.
    pub fn image(&mut self, name: &str, width: usize, height: usize, channels: usize, pixels: &[f32]) -> Result<i32, String> {
        assert!(pixels.len() >= width * height * channels);
        let id = unsafe {
            (self.api.fsc_image)(
                self.raw,
                c(name).as_ptr(),
                width as c_int,
                height as c_int,
                channels as c_int,
                pixels.as_ptr(),
            )
        };
        if id < 0 {
            Err(ffi::last_error(self.api))
        } else {
            Ok(id)
        }
    }

    /// The same from 8-bit pixels: `srgb` for colour with the sRGB curve on
    /// it, which Cycles decodes as it samples.
    pub fn image_bytes(
        &mut self,
        name: &str,
        width: usize,
        height: usize,
        channels: usize,
        pixels: &[u8],
        srgb: bool,
    ) -> Result<i32, String> {
        assert!(pixels.len() >= width * height * channels);
        let id = unsafe {
            (self.api.fsc_image_bytes)(
                self.raw,
                c(name).as_ptr(),
                width as c_int,
                height as c_int,
                channels as c_int,
                pixels.as_ptr(),
                srgb as c_int,
            )
        };
        if id < 0 {
            Err(ffi::last_error(self.api))
        } else {
            Ok(id)
        }
    }

    /// Let go of an image's pixels on this side.
    pub fn forget_image(&mut self, image: i32) {
        unsafe { (self.api.fsc_forget_image)(self.raw, image) }
    }

    pub fn set_image(&mut self, node: Node, image: i32) -> Result<(), String> {
        self.check(unsafe { (self.api.fsc_set_image)(self.raw, node.0, image) })
    }

    /// A triangle mesh. `uvs` are per triangle corner.
    pub fn mesh(
        &mut self,
        positions: &[[f32; 3]],
        normals: Option<&[[f32; 3]]>,
        triangles: &[[i32; 3]],
        uvs: Option<&[[f32; 2]]>,
        shaders: &[Node],
    ) -> Result<Node, String> {
        if let Some(n) = normals {
            assert_eq!(n.len(), positions.len());
        }
        if let Some(uv) = uvs {
            assert_eq!(uv.len(), triangles.len() * 3);
        }
        let node = unsafe {
            (self.api.fsc_mesh)(
                self.raw,
                positions.len() as c_int,
                positions.as_ptr().cast(),
                normals.map_or(std::ptr::null(), |n| n.as_ptr().cast()),
                triangles.len() as c_int,
                triangles.as_ptr().cast(),
                uvs.map_or(std::ptr::null(), |u| u.as_ptr().cast()),
                std::ptr::null(),
                shaders.len() as c_int,
                // `Node` is transparent over the pointer.
                shaders.as_ptr().cast(),
            )
        };
        self.node_or_error(node)
    }

    /// Whether this library takes vertex colours (`mesh_colors`); one built
    /// before them does not.
    pub fn has_vertex_colours(&self) -> bool {
        self.api.fsc_mesh_colors.is_some()
    }

    /// Colours painted on `mesh`'s vertices, RGBA in the rendering space, one
    /// per vertex: the "tq_color" attribute.
    pub fn mesh_colors(&mut self, mesh: Node, rgba: &[[f32; 4]]) -> Result<(), String> {
        let Some(send) = self.api.fsc_mesh_colors else {
            return Err("this Cycles library predates vertex colours".into());
        };
        self.check(unsafe { send(self.raw, mesh.0, rgba.len() as c_int, rgba.as_ptr().cast()) })
    }

    /// Whether this library sets Cycles' light linking.
    pub fn has_light_linking(&self) -> bool {
        self.api.fsc_light_linking.is_some()
    }

    /// An object's - or a light's - light linking: the receiver sets it
    /// lights as an emitter (`membership`, a bit each), and the set it
    /// takes its light from as a receiver (0 is every light's).
    pub fn light_linking(&mut self, node: Node, membership: u64, receiver_set: u32) -> Result<(), String> {
        let Some(link) = self.api.fsc_light_linking else {
            return Err("this Cycles library predates light linking".into());
        };
        self.check(unsafe { link(self.raw, node.0, membership, receiver_set) })
    }

    /// Whether this library takes vertex attributes of the caller's own
    /// (`Session::mesh_attribute`).
    pub fn has_mesh_attributes(&self) -> bool {
        self.api.fsc_mesh_attribute.is_some()
    }

    /// Four numbers a vertex as the attribute `name`.
    pub fn mesh_attribute(&mut self, mesh: Node, name: &str, rgba: &[[f32; 4]]) -> Result<(), String> {
        let Some(send) = self.api.fsc_mesh_attribute else { return Err("this Cycles library predates vertex attributes".into()) };
        self.check(unsafe { send(self.raw, mesh.0, c(name).as_ptr(), rgba.len() as c_int, rgba.as_ptr().cast()) })
    }

    /// Whether this library takes fibres, as hair (`Session::curves`).
    pub fn has_curves(&self) -> bool {
        self.api.fsc_curves.is_some()
    }

    /// Fibres as Cycles hair: `points_per_curve` keys a curve, root first,
    /// with a radius each, and a number a curve as its "tq_fibre_random"
    /// attribute; shaded by `shader`.
    pub fn curves(&mut self, points_per_curve: usize, keys: &[[f32; 3]], radii: &[f32], random: &[f32], shader: Node) -> Result<Node, String> {
        let Some(send) = self.api.fsc_curves else {
            return Err("this Cycles library predates fibres".into());
        };
        assert_eq!(keys.len(), radii.len());
        assert_eq!(keys.len(), random.len() * points_per_curve);
        let node = unsafe {
            send(
                self.raw,
                random.len() as c_int,
                points_per_curve as c_int,
                keys.as_ptr().cast(),
                radii.as_ptr(),
                random.as_ptr(),
                shader.0,
            )
        };
        self.node_or_error(node)
    }

    /// Whether this library takes attributes of fibres' own
    /// (`Session::curves_attribute`).
    pub fn has_curve_attributes(&self) -> bool {
        self.api.fsc_curves_attribute.is_some()
    }

    /// Four numbers a fibre, on fibres `curves` made, as the attribute
    /// `name`.
    pub fn curves_attribute(&mut self, curves: Node, name: &str, rgba: &[[f32; 4]]) -> Result<(), String> {
        let Some(send) = self.api.fsc_curves_attribute else { return Err("this Cycles library predates fibres' own colours".into()) };
        self.check(unsafe { send(self.raw, curves.0, c(name).as_ptr(), rgba.len() as c_int, rgba.as_ptr().cast()) })
    }

    /// Whether this library keeps passes beside a final render's image.
    pub fn has_passes(&self) -> bool {
        self.api.fsc_add_pass.is_some() && self.api.fsc_render_pass.is_some() && self.api.fsc_cryptomatte.is_some() && self.api.fsc_object_of.is_some() && self.api.fsc_set_name.is_some()
    }

    /// A pass of Cycles type `kind` named `name`, `channels` wide, kept by
    /// the next render; `lightgroup` for a light group's.
    pub fn add_pass(&mut self, name: &str, kind: &str, channels: usize, lightgroup: Option<&str>) -> Result<(), String> {
        let Some(add) = self.api.fsc_add_pass else { return Err("this Cycles library predates passes".into()) };
        let group = lightgroup.map(c);
        let group_ptr = group.as_ref().map_or(std::ptr::null(), |g| g.as_ptr());
        self.check(unsafe { add(self.raw, c(name).as_ptr(), c(kind).as_ptr(), channels as c_int, group_ptr) })
    }

    /// Cryptomatte for objects and materials, `layers` layers of two ranks.
    pub fn cryptomatte(&mut self, layers: usize) -> Result<(), String> {
        let Some(crypto) = self.api.fsc_cryptomatte else { return Err("this Cycles library predates passes".into()) };
        self.check(unsafe { crypto(self.raw, layers as c_int) })
    }

    /// A pass the last render kept, rows top first.
    pub fn render_pass(&mut self, name: &str, channels: usize, width: usize, height: usize) -> Result<Vec<f32>, String> {
        let Some(read) = self.api.fsc_render_pass else { return Err("this Cycles library predates passes".into()) };
        let mut out = vec![0.0f32; width * height * channels];
        self.check(unsafe { read(self.raw, c(name).as_ptr(), out.as_mut_ptr(), out.len() as c_int) })?;
        Ok(out)
    }

    /// The object a node - a light - stands for.
    pub fn object_of(&mut self, node: Node) -> Result<Node, String> {
        let Some(find) = self.api.fsc_object_of else { return Err("this Cycles library predates passes".into()) };
        let object = unsafe { find(self.raw, node.0) };
        self.node_or_error(object)
    }

    /// A node's name, which Cryptomatte hashes.
    pub fn set_name(&mut self, node: Node, name: &str) -> Result<(), String> {
        let Some(set) = self.api.fsc_set_name else { return Err("this Cycles library predates passes".into()) };
        self.check(unsafe { set(node.0, c(name).as_ptr()) })
    }

    /// Whether this library sets Cycles' shadow linking.
    pub fn has_shadow_linking(&self) -> bool {
        self.api.fsc_shadow_linking.is_some()
    }

    /// An object's - or a light's - shadow linking: the blocker sets that
    /// cast its shadow as an emitter (`membership`, a bit each), and the set
    /// it belongs to as a blocker (0 blocks every light).
    pub fn shadow_linking(&mut self, node: Node, membership: u64, blocker_set: u32) -> Result<(), String> {
        let Some(link) = self.api.fsc_shadow_linking else {
            return Err("this Cycles library predates shadow linking".into());
        };
        self.check(unsafe { link(self.raw, node.0, membership, blocker_set) })
    }

    pub fn object(&mut self, mesh: Node, matrix: &[f32; 12], visibility: u32, shadow_catcher: bool) -> Result<Node, String> {
        let node = unsafe { (self.api.fsc_object)(self.raw, mesh.0, matrix.as_ptr(), visibility, shadow_catcher as c_int) };
        self.node_or_error(node)
    }

    /// A light of Cycles type `kind` ("point", "area", "background", ...)
    /// emitting through `shader`, seen by the rays in `visibility`
    /// ([`ffi::VISIBLE_ALL`] and friends).
    pub fn light(&mut self, kind: &str, shader: Node, matrix: &[f32; 12], visibility: u32) -> Result<Node, String> {
        let node = unsafe { (self.api.fsc_light)(self.raw, c(kind).as_ptr(), shader.0, matrix.as_ptr(), visibility) };
        self.node_or_error(node)
    }

    /// `matrix` is camera to world, looking along +Z with +Y up; `fov` is the
    /// full angle across the image's shorter side.
    pub fn camera(&mut self, matrix: &[f32; 12], fov: f32, width: usize, height: usize) {
        unsafe { (self.api.fsc_camera)(self.raw, matrix.as_ptr(), fov, width as c_int, height as c_int) }
    }

    /// The camera's viewplane, `[left, right, bottom, top]`, in place of the
    /// one fitted to the picture; `None` for the fitted one. `false` from a
    /// library that predates it, where every camera is fitted.
    pub fn camera_viewplane(&mut self, viewplane: Option<[f32; 4]>) -> bool {
        let Some(set) = self.api.fsc_camera_viewplane else { return false };
        let [left, right, bottom, top] = viewplane.unwrap_or([0.0; 4]);
        unsafe { set(self.raw, left, right, bottom, top) };
        true
    }

    /// The colour of a shadow catcher's shadow, in the working space: the
    /// images handed back mix towards it by how much the catcher is shadowed,
    /// where Cycles' own shadow is a darkening to black.
    pub fn set_shadow_tint(&mut self, rgb: [f32; 3]) {
        unsafe { (self.api.fsc_set_shadow_tint)(self.raw, rgb[0], rgb[1], rgb[2]) }
    }

    /// Stop the next renders after `seconds`, or never.
    pub fn set_time_limit(&mut self, seconds: Option<f64>) {
        unsafe { (self.api.fsc_set_time_limit)(self.raw, seconds.unwrap_or(0.0)) }
    }

    /// Render and wait. Scene-linear RGBA in Cycles' working space (linear
    /// Rec.709), rows top to bottom, colour premultiplied by alpha.
    /// `progress` hears the fraction done and the samples a pixel has had.
    pub fn render(&mut self, width: usize, height: usize, samples: u32, progress: impl FnMut(f32, u32)) -> Result<Vec<f32>, String> {
        self.render_until(width, height, samples, progress, None)
    }

    /// The same, stopping early with what it has when `cancel` is set.
    pub fn render_until(
        &mut self,
        width: usize,
        height: usize,
        samples: u32,
        mut progress: impl FnMut(f32, u32),
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<f32>, String> {
        self.render_with(width, height, samples, &mut progress, None, cancel)
    }

    /// The same, from a session made by [`Session::watched`], handing each
    /// new picture of the render so far to `picture`, shrunk to fit the
    /// size `fit` gives, asked each time: (0, 0) makes none for now, at no
    /// cost to the render. Pictures come at most once a second, on Cycles'
    /// own thread, as `progress` does; from a session that does not hand
    /// them out, none come.
    ///
    /// `progress` may keep that thread waiting, which holds the render
    /// between stretches of samples with nothing lost: how a final render
    /// is paused, since a session made for one ignores
    /// [`Session::set_paused`]. Cycles' own clock, for a time limit, goes on.
    #[allow(clippy::too_many_arguments)]
    pub fn render_watched(
        &mut self,
        width: usize,
        height: usize,
        samples: u32,
        mut progress: impl FnMut(f32, u32),
        fit: impl Fn() -> (usize, usize),
        mut picture: impl FnMut(Picture<'_>),
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<f32>, String> {
        self.render_with(width, height, samples, &mut progress, Some((&fit, &mut picture)), cancel)
    }

    #[allow(clippy::type_complexity)]
    fn render_with(
        &mut self,
        width: usize,
        height: usize,
        samples: u32,
        progress: &mut dyn FnMut(f32, u32),
        mut watch: Option<(&dyn Fn() -> (usize, usize), &mut dyn FnMut(Picture<'_>))>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<f32>, String> {
        let (api, raw) = (self.api, self.raw as usize);
        let ask = api.fsc_render_preview.filter(|_| self.watched && watch.is_some());
        let mut seen = 0u64;
        let mut pixels: Vec<f32> = Vec::new();
        // The size, before the first picture is made.
        if let (Some(ask), Some((fit, _))) = (ask, &watch) {
            let (w, h) = fit();
            let none = std::ptr::null_mut();
            unsafe { ask(raw as *mut ffi::Session, w as c_int, h as c_int, std::ptr::null_mut(), 0, none, none, none, &mut seen) };
        }
        // Progress is reported from Cycles' own thread, which is also the
        // one place that can notice the flag while the render runs, and
        // hear of a new picture. `progress` may hold that thread for a
        // while - a pause, between stretches of samples - so the flag is
        // looked at after it, and a stop asked meanwhile is heard at once.
        let mut progress = move |fraction: f32| {
            let done = unsafe { (api.fsc_rendered_samples)(raw as *mut ffi::Session) };
            progress(fraction, done.max(0) as u32);
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                unsafe { (api.fsc_cancel)(raw as *mut ffi::Session) };
            }
            if let (Some(ask), Some((fit, picture))) = (ask, watch.as_mut()) {
                let (w, h) = fit();
                pixels.resize(w * h * 4, 0.0);
                let (mut pw, mut ph, mut ps) = (0, 0, 0);
                let got = unsafe {
                    ask(raw as *mut ffi::Session, w as c_int, h as c_int, pixels.as_mut_ptr(), (w * h) as c_int, &mut pw, &mut ph, &mut ps, &mut seen)
                };
                let (pw, ph) = (pw.max(0) as usize, ph.max(0) as usize);
                if got != 0 && pw * ph * 4 <= pixels.len() {
                    picture(Picture { width: pw, height: ph, samples: ps.max(0) as u32, rgba: &pixels[..pw * ph * 4] });
                }
            }
        };
        unsafe extern "C" fn trampoline<F: FnMut(f32)>(user: *mut c_void, fraction: f32) {
            let f = &mut *(user as *mut F);
            f(fraction);
        }
        fn trampoline_for<F: FnMut(f32)>(_: &F) -> unsafe extern "C" fn(*mut c_void, f32) {
            trampoline::<F>
        }
        let callback = trampoline_for(&progress);
        let mut rgba = vec![0.0f32; width * height * 4];
        let user = &mut progress as *mut _ as *mut c_void;
        let ok = unsafe {
            (self.api.fsc_render)(
                self.raw,
                width as c_int,
                height as c_int,
                samples as c_int,
                rgba.as_mut_ptr(),
                Some(callback),
                user,
            )
        };
        self.check(ok)?;
        Ok(rgba)
    }

    /// Start changing a live session's scene. Everything else on the session
    /// may be called until [`Session::end_edit`].
    pub fn begin_edit(&mut self) {
        unsafe { (self.api.fsc_edit_begin)(self.raw) }
    }

    /// Finish the change and restart the image at this size and sample count.
    pub fn end_edit(&mut self, width: usize, height: usize, samples: u32) {
        unsafe { (self.api.fsc_edit_end)(self.raw, width as c_int, height as c_int, samples as c_int) }
    }

    /// Remove every object, mesh, light and shader, keeping the device and its
    /// loaded kernels: cheaper than a new session for a new scene.
    pub fn clear_scene(&mut self) {
        self.movers.clear();
        unsafe { (self.api.fsc_clear_scene)(self.raw) }
    }

    /// A live session's newest frame, if it is newer than `seen`: RGBA rows
    /// top to bottom into `frame.rgba`, at the size it was rendered, with its
    /// albedo and normal for a denoiser.
    pub fn latest_frame(&mut self, frame: &mut FrameBuffers, capacity: (usize, usize), seen: &mut u64) -> Option<Frame> {
        let pixels = capacity.0 * capacity.1;
        frame.rgba.resize(pixels * 4, 0.0);
        frame.albedo.resize(pixels * 3, 0.0);
        frame.normal.resize(pixels * 3, 0.0);
        frame.object.resize(pixels, 0.0);
        let (mut width, mut height, mut samples) = (0, 0, 0);
        let got = unsafe {
            (self.api.fsc_live_frame)(
                self.raw,
                frame.rgba.as_mut_ptr(),
                frame.albedo.as_mut_ptr(),
                frame.normal.as_mut_ptr(),
                frame.object.as_mut_ptr(),
                pixels as c_int,
                &mut width,
                &mut height,
                &mut samples,
                seen,
            )
        };
        (got != 0).then(|| {
            let n = width as usize * height as usize;
            frame.rgba.truncate(n * 4);
            frame.albedo.truncate(n * 3);
            frame.normal.truncate(n * 3);
            frame.object.truncate(n);
            Frame { width: width as usize, height: height as usize, samples: samples.max(0) as u32 }
        })
    }

    /// What the session says it is doing, or `Err` with why it stopped.
    pub fn status(&self) -> Result<String, String> {
        let text = unsafe { std::ffi::CStr::from_ptr((self.api.fsc_status)(self.raw)) }
            .to_string_lossy()
            .into_owned();
        match text.strip_prefix("error: ") {
            Some(error) => Err(error.to_string()),
            None => Ok(text),
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        unsafe { (self.api.fsc_set_paused)(self.raw, paused as c_int) }
    }

    /// How many times this live session has loaded its render kernels, from
    /// a library that counts them: once for its first picture, and again
    /// whenever the scene needs kernels other than those loaded - which on
    /// a graphics card can compile for minutes before anything new shows.
    pub fn kernel_loads(&self) -> Option<u32> {
        self.api.fsc_live_kernel_loads.map(|loads| unsafe { loads(self.raw) }.max(0) as u32)
    }

    /// Whether a live view follows a moving camera: its pictures then come
    /// without their denoising guides, which they do not use. A library
    /// from before the switch carries on as for a still view.
    pub fn set_moving(&mut self, moving: bool) {
        if let Some(set) = self.api.fsc_live_set_moving {
            unsafe { set(self.raw, moving as c_int) }
        }
    }

    /// Drop everything added, to build a different scene.
    pub fn clear(&mut self) {
        self.movers.clear();
        unsafe { (self.api.fsc_clear)(self.raw) }
    }
}

impl Session {
    /// End the session now, before another is made: Cycles stops rendering,
    /// and lets go of the device and everything on it. Nothing else may be
    /// asked of it afterwards; only dropping it.
    pub fn close(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.api.fsc_destroy)(self.raw) };
            self.raw = std::ptr::null_mut();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod bundle_tests {
    use super::*;

    #[test]
    fn a_mac_bundle_compiles_its_kernels_from_its_resources() {
        let root = std::env::temp_dir().join(format!("tequila-cycles-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let contents = root.join("Tequila.app").join("Contents");
        let library = contents.join("Frameworks").join("cycles");
        std::fs::create_dir_all(&library).unwrap();
        // Without the sources, the library's own folder, as on Windows.
        assert_eq!(bundle_kernels(&library), None);
        std::fs::create_dir_all(contents.join("Resources").join("cycles").join("source").join("kernel")).unwrap();
        assert_eq!(bundle_kernels(&library), Some(contents.join("Resources").join("cycles")));
        // Not a bundle: a `cycles` folder beside an executable.
        std::fs::create_dir_all(root.join("Tequila").join("cycles")).unwrap();
        assert_eq!(bundle_kernels(&root.join("Tequila").join("cycles")), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}

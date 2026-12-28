//! The environment light on the card: its images and its sampling tables as
//! `Environment::tables` hands them over, uploaded unchanged, so the card
//! draws from the very sky the processor draws from (`environment.wgsl`):
//! the lights' and, for the shadow catcher, the floor's. And a backplate's
//! picture, after the camera's image in its buffer.

use std::sync::{Arc, Weak};

use tequila_render_core::environment::{Background, Environment, EnvironmentTables};
use tequila_texture::Image;
use wgpu::util::DeviceExt;

/// Where each table starts in the two packed buffers, and the numbers
/// [`crate::transport::FrameParams`] carries about them.
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvLayout {
    pub width: u32,
    pub height: u32,
    pub tiles_x: u32,
    pub tiles_y: u32,
    pub intensity: f32,
    pub weighted_sum: f32,
    pub infinite: bool,
    pub rotation: [[f32; 4]; 3],
    pub inverse_rotation: [[f32; 4]; 3],
    pub off_luminance: u32,
    pub off_cdf: u32,
    pub off_power: u32,
    pub off_rows: u32,
    pub off_choice: u32,
    pub off_tile_column: u32,
    pub off_tile_row: u32,
    pub off_row_start: u32,
    /// The rows' CDF a surface not facing straight up draws its light from,
    /// and the one weighted towards straight up a floor draws from, with its
    /// sum (`Environment::sample_irradiance`, the shadow catcher's).
    pub off_marginal: u32,
    pub off_upward: u32,
    pub upward_sum: f32,
    /// A backplate's picture (`Background::Backplate`), one `vec4` a texel
    /// from `plate_offset` in the camera's image buffer; 0 by 0 for none.
    pub plate_offset: u32,
    pub plate_width: u32,
    pub plate_height: u32,
    /// Where the backdrop with the lamps before it starts there
    /// (`Environment::glass_image`), as large as the environment; 0 for none.
    pub glass_offset: u32,
}

pub struct GpuEnvironment {
    pub image: wgpu::Buffer,
    pub camera_image: wgpu::Buffer,
    /// The tables and the tiles, as 32-bit words (`env_words`).
    pub words: wgpu::Buffer,
    pub layout: EnvLayout,
    /// The images these were made from, held weakly, as `Shapes` holds its
    /// meshes.
    made_of: Images,
}

/// The images an environment's buffers are made from: the one that lights,
/// the camera's and clear glass's where those are others, and a backplate's. The sampling
/// tables are the first one's alone (`Environment::new`): a turned sky, a
/// brighter one and a dome of another size have the same.
struct Images {
    light: Weak<Image>,
    camera: Option<Weak<Image>>,
    glass: Option<Weak<Image>>,
    plate: Option<Weak<Image>>,
}

fn plate(background: &Background) -> Option<&Arc<Image>> {
    match background {
        Background::Backplate { image } => Some(image),
        _ => None,
    }
}

impl Images {
    fn of(environment: &Environment, background: &Background) -> Images {
        Images {
            light: Arc::downgrade(environment.image()),
            camera: environment.camera_image().map(Arc::downgrade),
            glass: environment.glass_image().map(Arc::downgrade),
            plate: plate(background).map(Arc::downgrade),
        }
    }

    fn are(&self, environment: &Environment, background: &Background) -> bool {
        let same = |made_of: &Weak<Image>, image: &Arc<Image>| std::ptr::eq(made_of.as_ptr(), Arc::as_ptr(image));
        let either = |made_of: &Option<Weak<Image>>, image: Option<&Arc<Image>>| match (made_of, image) {
            (Some(made_of), Some(image)) => same(made_of, image),
            (None, None) => true,
            _ => false,
        };
        same(&self.light, environment.image())
            && either(&self.camera, environment.camera_image())
            && either(&self.glass, environment.glass_image())
            && either(&self.plate, plate(background))
    }
}

/// The bytes [`GpuEnvironment::upload`] makes of `environment`'s tables.
pub fn table_bytes(environment: &Environment) -> u64 {
    let t = environment.tables();
    let floats = t.luminance.len() + t.conditional_cdf.len() + t.power.len() + t.rows.len() + t.choice.len() + t.marginal_cdf.len() + t.upward_cdf.len();
    let words = t.tile_of_column.len() + t.tile_of_row.len() + t.row_start.len();
    ((floats + words).max(1) * 4) as u64
}

fn rows(m: &tequila_core::math::Mat4) -> [[f32; 4]; 3] {
    [m.m[0], m.m[1], m.m[2]]
}

/// An image as RGBA, one `vec4` a texel.
fn texels(image: &Image) -> Vec<[f32; 4]> {
    let channels = image.channels.max(1);
    (0..image.width * image.height)
        .map(|i| {
            let p = &image.data[i * channels..i * channels + channels];
            if channels >= 3 {
                [p[0], p[1], p[2], 0.0]
            } else {
                [p[0], p[0], p[0], 0.0]
            }
        })
        .collect()
}

impl GpuEnvironment {
    /// The bytes it takes on the card.
    pub fn bytes(&self) -> u64 {
        self.image.size() + self.camera_image.size() + self.words.size()
    }

    /// Whether these are `environment`'s images and tables, and
    /// `background`'s: all that is left to change is how it is turned, how
    /// bright it is and its dome.
    pub fn holds(&self, environment: &Environment, background: &Background) -> bool {
        self.made_of.are(environment, background)
    }

    /// The environment turned, dimmed and set in its dome as `environment`
    /// is, whose images and tables these are: numbers of the frame's.
    pub fn turn(&mut self, environment: &Environment) {
        let t = environment.tables();
        self.layout.intensity = t.intensity;
        self.layout.infinite = t.infinite;
        self.layout.rotation = rows(&t.rotation);
        self.layout.inverse_rotation = rows(&t.inverse_rotation);
    }

    /// [`GpuEnvironment::upload`], taking `before`'s images and tables where
    /// they are the same ([`GpuEnvironment::holds`]).
    pub fn upload_after(device: &wgpu::Device, environment: &Environment, background: &Background, before: Option<GpuEnvironment>) -> GpuEnvironment {
        match before {
            Some(mut kept) if kept.holds(environment, background) => {
                kept.turn(environment);
                kept
            }
            before => {
                drop(before);
                GpuEnvironment::upload(device, environment, background)
            }
        }
    }

    /// `environment`'s images and tables, and `background`'s backplate if
    /// it is one.
    pub fn upload(device: &wgpu::Device, environment: &Environment, background: &Background) -> GpuEnvironment {
        let t: EnvironmentTables = environment.tables();
        let mut floats: Vec<f32> = Vec::new();
        let mut push_f = |values: &[f32]| {
            let at = floats.len() as u32;
            floats.extend_from_slice(values);
            at
        };
        let off_luminance = push_f(t.luminance);
        let off_cdf = push_f(t.conditional_cdf);
        let off_power = push_f(t.power);
        let off_rows = push_f(t.rows);
        let off_choice = push_f(t.choice);
        let off_marginal = push_f(t.marginal_cdf);
        let off_upward = push_f(t.upward_cdf);
        // The whole numbers follow the floats in the same buffer, as words
        // (environment.wgsl's env_words): Metal gives a kernel 31 buffers.
        let mut words: Vec<u32> = floats.iter().map(|f| f.to_bits()).collect();
        let mut push_u = |values: &mut dyn Iterator<Item = u32>| {
            let at = words.len() as u32;
            words.extend(values);
            at
        };
        let off_tile_column = push_u(&mut t.tile_of_column.iter().map(|&v| v as u32));
        let off_tile_row = push_u(&mut t.tile_of_row.iter().map(|&v| v as u32));
        let off_row_start = push_u(&mut t.row_start.iter().map(|&v| v as u32));
        if words.is_empty() {
            words.push(0);
        }
        let mut layout = EnvLayout {
            width: t.width as u32,
            height: t.height as u32,
            tiles_x: t.tiles_x as u32,
            tiles_y: t.tiles_y as u32,
            intensity: t.intensity,
            weighted_sum: t.weighted_sum,
            infinite: t.infinite,
            rotation: rows(&t.rotation),
            inverse_rotation: rows(&t.inverse_rotation),
            off_luminance,
            off_cdf,
            off_power,
            off_rows,
            off_choice,
            off_tile_column,
            off_tile_row,
            off_row_start,
            off_marginal,
            off_upward,
            upward_sum: t.upward_sum,
            plate_offset: 0,
            plate_width: 0,
            plate_height: 0,
            glass_offset: 0,
        };
        let storage = wgpu::BufferUsages::STORAGE;
        let init = |label: &str, contents: &[u8]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage: storage })
        };
        let lit = texels(t.image);
        let mut seen = texels(t.camera_image);
        if let Some(image) = t.glass_image {
            layout.glass_offset = seen.len() as u32;
            seen.extend(texels(image));
        }
        if let Background::Backplate { image } = background {
            layout.plate_offset = seen.len() as u32;
            layout.plate_width = image.width as u32;
            layout.plate_height = image.height as u32;
            seen.extend(texels(image));
        }
        GpuEnvironment {
            image: init("environment", bytemuck::cast_slice(&lit)),
            camera_image: init("environment, seen", bytemuck::cast_slice(&seen)),
            words: init("environment tables", bytemuck::cast_slice(&words)),
            layout,
            made_of: Images::of(environment, background),
        }
    }
}

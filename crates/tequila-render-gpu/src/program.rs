//! Material graphs on the card (`docs/07` R3, stage 1): a material's
//! compiled program (`tequila_materials::graph::CompiledGraph`) lowered to
//! the bytecode `program.wgsl` interprets, one generic loop for every
//! material, so no shader is compiled because a material changed.
//!
//! The lowering, on the processor:
//! - literals become a constant pool, and an operand reads one directly;
//! - only what a driven parameter needs is kept (`restricted_to` all of
//!   them);
//! - every node is one instruction: the outputs the compiler applies one by
//!   one (a Noise read for its Fac and its Color) are one instruction
//!   writing a register the readers take their lane of, and Separate XYZ
//!   (or Separate Color in RGB) is no instruction at all, its readers
//!   reading the lane straight from the vector;
//! - registers are allocated by liveness into the card's fixed [`REGISTERS`];
//! - an operand is a register or a constant, read as it is, as one lane, or
//!   - a colour read as a number - as its luminance (`Value::as_float`);
//! - the driven parameters' write-back into the material (`shade.rs`'s
//!   `write_param`: colours and vectors as colours, scalars as numbers), the
//!   Bump and Tangent slots kept for the integrator;
//! - and for a height bump, the program restricted to the Bump alone, which
//!   the card evaluates twice more a step along the surface
//!   (`surface_bump.rs`).
//!
//! Its labels are instructions after the graph's own, each printing over
//! what the one before it left of the colour, the metalness, the
//! transmission and the roughness.
//!
//! A material mixed with another by a Mix or Add Shader has its layers'
//! programs, each a surface or a mix's factor, after the scene's materials'
//! own ([`ProgramTable::layers`]): the kernel runs the factor and shades the
//! one surface the path sees.
//!
//! What the card cannot run yet - a node not ported, a parameter the card's
//! stack does not read - it refuses, with the reason: the material then
//! renders as its constants, and says so. Never silently wrong.

use bytemuck::{Pod, Zeroable};
use std::collections::HashMap;
use tequila_materials::graph::{CompiledGraph, CompiledLayer, CurvatureMode, Instruction, NodeKind, Register, SocketType, Value};
use tequila_materials::decal::{Decal, DecalSide};
use tequila_materials::material_type::Param;
use tequila_materials::nodes::{MixData, PointInput, ShaderNode};
use tequila_texture::cycles::noise::FractalKind;
use tequila_texture::cycles::ops::{BlendMode, ColorModel, MapRangeKind, MappingKind, MathOp, VectorMathOp};
use tequila_texture::cycles::textures::{GaborKind, GradientKind, WaveDirection, WaveKind, WaveProfile};
use tequila_texture::cycles::voronoi::{VoronoiFeature, VoronoiMetric};
use tequila_texture::gradient::Interpolation;
use tequila_texture::mip::Wrap;
use tequila_texture::noise::{Basis, Fractal, Metric};
use tequila_texture::procedural::{CellOutput, HoleShape, Procedural, WeavePattern};
use tequila_texture::projection::{Axis, Mapping, Projection};
use tequila_texture::wear;
use crate::textures::{CardLabel, Pictures, MAX_PYRAMIDS};

/// The registers the card has: `program.wgsl`'s `prog_regs`.
pub const REGISTERS: usize = 48;
/// The most operands one instruction takes (a colour ramp's stops).
pub const MAX_OPERANDS: usize = 40;
/// No operand, no register.
pub const NONE: u32 = u32::MAX;

/// An operand: bits 0-11 a register or a constant's index in the program's
/// pool, bit 12 set for a constant, bits 13-15 how it is read.
pub const OPERAND_INDEX: u32 = 0xFFF;
pub const OPERAND_CONSTANT: u32 = 1 << 12;
pub const OPERAND_MODE_SHIFT: u32 = 13;
/// Read as it is.
pub const MODE_AS_IS: u32 = 0;
/// A colour read as a number: its luminance, everywhere.
pub const MODE_LUMINANCE: u32 = 1;
/// Lane 0 everywhere; lanes 1-3 are the next three modes.
pub const MODE_LANE0: u32 = 2;

// The instructions: word 0 is the opcode (bits 0-7), the register written
// (8-15), a second one (16-23, 0xFF for none) and the operand count
// (24-31); word 1 the node's settings; then the operands. program.wgsl
// holds the same numbers, which a test reads back.
pub const OP_INPUT: u32 = 1;
pub const OP_MATH: u32 = 2;
pub const OP_VECTOR_MATH: u32 = 3;
pub const OP_MAP_RANGE: u32 = 4;
pub const OP_MIX: u32 = 5;
pub const OP_NOISE: u32 = 6;
pub const OP_VORONOI: u32 = 7;
pub const OP_WHITE_NOISE: u32 = 8;
pub const OP_MAPPING: u32 = 9;
pub const OP_COMBINE_XYZ: u32 = 10;
pub const OP_SEPARATE_COLOR: u32 = 11;
pub const OP_GRADIENT: u32 = 12;
pub const OP_LEGACY: u32 = 13;
pub const OP_LAYER_WEIGHT: u32 = 14;
pub const OP_FRESNEL: u32 = 15;
pub const OP_CLAMP: u32 = 16;
pub const OP_COMBINE_COLOR: u32 = 17;
pub const OP_HSV: u32 = 18;
pub const OP_BRIGHT_CONTRAST: u32 = 19;
pub const OP_GAMMA: u32 = 20;
pub const OP_INVERT_COLOR: u32 = 21;
pub const OP_CHECKER: u32 = 22;
pub const OP_GRADIENT_TEXTURE: u32 = 23;
/// An image texture, its alpha, a Mapping 2D's coordinates, or a normal
/// map laid down by a projection (`textures.wgsl`): the settings word's
/// [`TEXTURE_MODE`] says which.
pub const OP_TEXTURE: u32 = 24;
/// One step of a Tequila procedural (`procedural.wgsl`): a stage of its
/// arithmetic, a fractal of noise, or Worley's cells, by the settings
/// word's [`PROCEDURAL_STEP`].
pub const OP_PROCEDURAL: u32 = 25;
/// The Wave Texture's point, or its value at the point (`procedural.wgsl`'s
/// `cy_wave`): the settings word's [`WAVE_VALUE`].
pub const OP_WAVE: u32 = 26;
/// What the snapshot measured at the mesh's corners, read at the point
/// (`program.wgsl`'s `prog_attribute`): the curvature as a mask, the baked
/// occlusion shaped, the distance to other parts, the vertex colour; the
/// settings word's [`ATTRIBUTE_WHICH`].
pub const OP_ATTRIBUTE: u32 = 27;
/// The Gabor Texture (`procedural.wgsl`'s `cy_gabor`): bit 0 of the
/// settings word for space rather than a plane.
pub const OP_GABOR: u32 = 28;
/// A power correctly rounded (`textures.wgsl`'s `tex_powf`, the call the
/// Math node's powers share), of operand 0 to operand 1: for the walk's
/// albedo of a driven subsurface colour (`walk_albedo_of`).
pub const OP_POWER: u32 = 29;
/// A label printed over the surface (`shade.rs`'s decals): the settings
/// word `OP_TEXTURE`'s with the side it prints on where the wraps are
/// ([`LABEL_SIDE_SHIFT`]) and the pyramid its premultiplied one; its
/// operands an unused place and the mapping's three constants as there,
/// the ink with the opacity, the label's roughness with 1 for foil, then
/// the colour, the metalness, the transmission and the roughness under it.
/// The first register takes the colour with the metalness, the second the
/// transmission and the roughness.
pub const OP_LABEL: u32 = 30;
/// A chain of sums on one number, each step taking the last one's result
/// with a register or a constant: what the Math and Map Range nodes of a
/// pattern come to ([`chained`]), run without putting each result away and
/// taking it up again (`program.wgsl`'s `prog_chain`). The word where the
/// settings are is the first operand; the count is of the steps, each a
/// word: its operand, and what it does ([`STEPS`]) from bit 16.
pub const OP_CHAIN: u32 = 31;

/// A chain's steps on the number so far, `x`, and the step's operand, `y`,
/// by their WGSL names, for the test that holds the two sides to one
/// numbering. Those from [`STEP_ABS`] read no operand.
pub const STEPS: &[(&str, u32)] = &[
    ("STEP_ADD", STEP_ADD),
    ("STEP_SUB", STEP_SUB),
    ("STEP_FROM", STEP_FROM),
    ("STEP_MUL", STEP_MUL),
    ("STEP_DIV", STEP_DIV),
    ("STEP_UNDER", STEP_UNDER),
    ("STEP_MIN", STEP_MIN),
    ("STEP_MAX", STEP_MAX),
    ("STEP_LESS", STEP_LESS),
    ("STEP_GREATER", STEP_GREATER),
    ("STEP_ABS", STEP_ABS),
    ("STEP_FRACT", STEP_FRACT),
    ("STEP_FLOOR", STEP_FLOOR),
    ("STEP_SQRT", STEP_SQRT),
    ("STEP_UNIT", STEP_UNIT),
];
const STEP_ADD: u32 = 0;
const STEP_SUB: u32 = 1;
/// `y - x`.
const STEP_FROM: u32 = 2;
const STEP_MUL: u32 = 3;
const STEP_DIV: u32 = 4;
/// `y / x`.
const STEP_UNDER: u32 = 5;
const STEP_MIN: u32 = 6;
const STEP_MAX: u32 = 7;
const STEP_LESS: u32 = 8;
const STEP_GREATER: u32 = 9;
const STEP_ABS: u32 = 10;
const STEP_FRACT: u32 = 11;
const STEP_FLOOR: u32 = 12;
const STEP_SQRT: u32 = 13;
/// Clamped to [0, 1], a node's own clamp.
const STEP_UNIT: u32 = 14;
/// The longest chain: its count's top bit is the kernel's unknown nought.
const CHAIN_MOST: usize = 100;

/// The write-back's slots past the floats a parameter is written to: the
/// subsurface colour, and the walk's albedo made from it.
pub const WRITE_SUBSURFACE_COLOUR: u32 = 0x200;
pub const WRITE_SUBSURFACE_ALBEDO: u32 = 0x400;

/// Every opcode by its WGSL name, for the test that holds the two sides to
/// one numbering.
pub const OPCODES: &[(&str, u32)] = &[
    ("OP_INPUT", OP_INPUT),
    ("OP_MATH", OP_MATH),
    ("OP_VECTOR_MATH", OP_VECTOR_MATH),
    ("OP_MAP_RANGE", OP_MAP_RANGE),
    ("OP_MIX", OP_MIX),
    ("OP_NOISE", OP_NOISE),
    ("OP_VORONOI", OP_VORONOI),
    ("OP_WHITE_NOISE", OP_WHITE_NOISE),
    ("OP_MAPPING", OP_MAPPING),
    ("OP_COMBINE_XYZ", OP_COMBINE_XYZ),
    ("OP_SEPARATE_COLOR", OP_SEPARATE_COLOR),
    ("OP_GRADIENT", OP_GRADIENT),
    ("OP_LEGACY", OP_LEGACY),
    ("OP_LAYER_WEIGHT", OP_LAYER_WEIGHT),
    ("OP_FRESNEL", OP_FRESNEL),
    ("OP_CLAMP", OP_CLAMP),
    ("OP_COMBINE_COLOR", OP_COMBINE_COLOR),
    ("OP_HSV", OP_HSV),
    ("OP_BRIGHT_CONTRAST", OP_BRIGHT_CONTRAST),
    ("OP_GAMMA", OP_GAMMA),
    ("OP_INVERT_COLOR", OP_INVERT_COLOR),
    ("OP_CHECKER", OP_CHECKER),
    ("OP_GRADIENT_TEXTURE", OP_GRADIENT_TEXTURE),
    ("OP_TEXTURE", OP_TEXTURE),
    ("OP_PROCEDURAL", OP_PROCEDURAL),
    ("OP_WAVE", OP_WAVE),
    ("OP_ATTRIBUTE", OP_ATTRIBUTE),
    ("OP_GABOR", OP_GABOR),
    ("OP_POWER", OP_POWER),
    ("OP_LABEL", OP_LABEL),
    ("OP_CHAIN", OP_CHAIN),
];

/// The Gabor Texture's normalization, six of its deviations, worked out as
/// `textures.rs`'s `gabor` works it out.
pub fn gabor_normalization(kind: GaborKind) -> f32 {
    const IMPULSES: f32 = 8.0;
    let deviation = match kind {
        GaborKind::Plane => (IMPULSES * 0.5 * 0.25).sqrt(),
        GaborKind::Space => (IMPULSES * 0.5 * (1.0 / (4.0 * std::f32::consts::SQRT_2))).sqrt(),
    };
    6.0 * deviation
}

/// `OP_ATTRIBUTE`'s settings word: bits 0-1 which, bits 2-3 the curvature's
/// mode (convex, concave, both).
pub const ATTRIBUTE_WHICH: u32 = 3;
pub const ATTRIBUTE_CURVATURE: u32 = 0;
pub const ATTRIBUTE_OCCLUSION: u32 = 1;
pub const ATTRIBUTE_DISTANCE: u32 = 2;
pub const ATTRIBUTE_VERTEX_COLOR: u32 = 3;

/// Whether `program` reads what the snapshot measured at the mesh's
/// corners (the curvature, the baked occlusion, the closeness of other
/// parts, the vertex colours), which the card then uploads. Edge Wear on
/// the part itself reads the curvature too (`WearOps::convexity`); through
/// a mapping it reads a flat face, and nothing.
pub fn reads_attributes(program: &CompiledGraph) -> bool {
    let reads = |instructions: &[Instruction]| {
        instructions.iter().any(|i| {
            matches!(i, Instruction::Curvature { .. } | Instruction::Occlusion { .. } | Instruction::Distance { .. } | Instruction::VertexColor { .. })
                || matches!(i, Instruction::Evaluate { procedural, mapping: None, .. } if matches!(**procedural, tequila_texture::procedural::Procedural::EdgeWear(_)))
        })
    };
    reads(&program.instructions) || program.layer.as_ref().is_some_and(|l| reads_attributes(&l.factor) || reads_attributes(&l.shader))
}

/// `OP_WAVE`'s settings word: rings (bit 0) or bands, the direction (bits
/// 1-2), the profile (3-4), and the value at the point rather than the point.
pub const WAVE_RINGS: u32 = 1;
pub const WAVE_VALUE: u32 = 1 << 5;

/// `OP_PROCEDURAL`'s settings word: bits 0-1 the step - a stage of a
/// pattern (its pattern in bits 2-6, which stage in 7-9, the axis in 10-11,
/// [`PROCEDURAL_MAPPED`]), a fractal (its kind in bits 2-3, the value basis
/// bit 4, [`FRACTAL_UNIT`], the octaves from bit 8) or Worley's cells (the
/// metric in bits 2-3).
pub const PROCEDURAL_STEP: u32 = 3;
pub const PROCEDURAL_STAGE: u32 = 0;
pub const PROCEDURAL_FRACTAL: u32 = 1;
pub const PROCEDURAL_WORLEY: u32 = 2;
/// A stage whose point is a mapping's (u, v), not the part's own.
pub const PROCEDURAL_MAPPED: u32 = 1 << 12;
/// A fractal's answer brought from [-1, 1] to [0, 1] (`* 0.5 + 0.5`).
pub const FRACTAL_UNIT: u32 = 1 << 5;
/// The patterns the card runs, by `procedural.wgsl`'s numbers.
pub const PATTERN_SCRATCHES: u32 = 0;
pub const PATTERN_BRUSHED_RADIAL: u32 = 1;
pub const PATTERN_LEATHER: u32 = 2;
/// A solid pattern's point, scaled (and for Camouflage moved).
pub const PATTERN_POINT: u32 = 3;
pub const PATTERN_CELLULAR: u32 = 4;
pub const PATTERN_MARBLE: u32 = 5;
pub const PATTERN_WOOD: u32 = 6;
pub const PATTERN_BRUSHED: u32 = 7;
pub const PATTERN_NOISE_TEXTURE: u32 = 8;
pub const PATTERN_GRANITE: u32 = 9;
pub const PATTERN_SPOTS: u32 = 10;
pub const PATTERN_CAMOUFLAGE: u32 = 11;
pub const PATTERN_CONTOUR: u32 = 12;
pub const PATTERN_WEAVE: u32 = 13;
pub const PATTERN_MESH: u32 = 14;
/// The wear patterns' scratches (`wear.wgsl`'s `wr_scratches`), in the
/// kernel's own code; the stage the direction.
pub const PATTERN_WEAR_SCRATCHES: u32 = 15;
/// The most octaves a fractal's settings word holds.
pub const MAX_OCTAVES: u32 = (1 << 24) - 1;

/// `OP_TEXTURE`'s settings word: bits 0-1 what it gives back - a colour
/// (`Instruction::Sample`), a number (`SampleAlpha`), the coordinates
/// (`Project`) or a normal (`BumpSource::NormalMap` through a
/// projection); bits 2-4 the projection, 5-6 its axis, 7-8 and 9-10 the
/// wraps across and up; the flags; and from bit 18 the pyramid
/// (`crate::textures`).
pub const TEXTURE_MODE: u32 = 3;
pub const TEXTURE_COLOUR: u32 = 0;
pub const TEXTURE_ALPHA: u32 = 1;
pub const TEXTURE_PROJECT: u32 = 2;
pub const TEXTURE_NORMAL: u32 = 3;
pub const TEXTURE_FLIP_U: u32 = 1 << 11;
pub const TEXTURE_FLIP_V: u32 = 1 << 12;
pub const TEXTURE_REAL_WORLD: u32 = 1 << 13;
pub const TEXTURE_RIGID: u32 = 1 << 14;
/// The mapping turns (`rotation != 0`).
pub const TEXTURE_ROTATES: u32 = 1 << 15;
/// At a place the graph worked out (`Instruction::Sample`'s `at`), its
/// register the first operand.
pub const TEXTURE_AT: u32 = 1 << 16;
/// A colour to bring from linear sRGB into the rendering space
/// (`shade.rs`'s `colour_of`).
pub const TEXTURE_MANAGED: u32 = 1 << 17;
pub const TEXTURE_PYRAMID_SHIFT: u32 = 18;
/// Where `OP_LABEL`'s settings word says which faces it prints on: every
/// one (0), those along its axis (1) or against it (2). A label's artwork
/// neither repeats nor clamps, so the wraps have nothing to say.
pub const LABEL_SIDE_SHIFT: u32 = 7;
/// And that it is printed on a see-through part, so that its side is its
/// face's own, seen from inside too (`shade.rs`'s `printed_face`): in the
/// place of a wrap, which a label's artwork never does.
pub const LABEL_ON_GLASS: u32 = 0x200;

/// `textures.wgsl`'s code for a projection.
pub fn projection_code(projection: Projection) -> u32 {
    match projection {
        Projection::Uv => 0,
        Projection::Planar => 1,
        Projection::Cylindrical => 2,
        Projection::Spherical => 3,
        Projection::TriPlanar => 4,
    }
}

fn axis_code(axis: Axis) -> u32 {
    match axis {
        Axis::X => 0,
        Axis::Y => 1,
        Axis::Z => 2,
    }
}

fn wrap_code(wrap: Wrap) -> u32 {
    match wrap {
        Wrap::Repeat => 0,
        Wrap::Clamp => 1,
        Wrap::Mirror => 2,
    }
}

/// The three constants a lookup through `mapping` reads, worked out as the
/// processor works them out each time (`Mapping::finish_anisotropic`,
/// `spin`, `tri_planar`), so the card has the processor's bits: the scale
/// as repeats and the offset; the turn's cosine and sine and the pivot; the
/// tri-planar blend's exponent.
pub fn mapping_constants(mapping: &Mapping) -> [[f32; 4]; 3] {
    let (su, sv) = mapping.repeats();
    let (sin, cos) = (mapping.rotation * std::f32::consts::TAU).sin_cos();
    [
        [su, sv, mapping.offset.x, mapping.offset.y],
        [cos, sin, mapping.pivot.x, mapping.pivot.y],
        [mapping.blend_sharpness.max(1.0), 0.0, 0.0, 0.0],
    ]
}

/// `OP_LEGACY`'s settings word: which of Tequila's own nodes.
pub const LEGACY_MIX: u32 = 0;
pub const LEGACY_MULTIPLY: u32 = 1;
pub const LEGACY_ADD: u32 = 2;
pub const LEGACY_INVERT: u32 = 3;
pub const LEGACY_REMAP: u32 = 4;
pub const LEGACY_CLAMP: u32 = 5;
pub const LEGACY_CHANNEL: u32 = 6;
pub const LEGACY_BUMP: u32 = 7;

/// The code `program.wgsl`'s point inputs know a `PointInput` by.
/// An input the card's programs read that no node asks for: the ray's
/// footprint in scene units (`shade::wear_point`'s), for the wear patterns.
/// Past `point_input_code`'s, which end at 18.
pub const INPUT_FOOTPRINT: u32 = 19;

pub fn point_input_code(input: PointInput) -> u32 {
    use PointInput::*;
    match input {
        Object => 0,
        Generated => 1,
        Uv => 2,
        ObjectNormal => 3,
        Reflection => 4,
        Position => 5,
        Normal => 6,
        TrueNormal => 7,
        Incoming => 8,
        Backfacing => 9,
        ObjectLocation => 10,
        ObjectRandom => 11,
        ObjectColor => 12,
        ObjectNumber => 13,
        IsCameraRay => 14,
        IsShadowRay => 15,
        IsDiffuseRay => 16,
        IsGlossyRay => 17,
        IsTransmissionRay => 18,
    }
}

fn index_of<T: PartialEq>(all: &[T], value: &T) -> u32 {
    all.iter().position(|v| v == value).expect("every value is in its ALL") as u32
}

pub fn math_code(op: MathOp) -> u32 {
    index_of(MathOp::ALL, &op)
}
pub fn vector_math_code(op: VectorMathOp) -> u32 {
    index_of(VectorMathOp::ALL, &op)
}
pub fn blend_code(blend: BlendMode) -> u32 {
    index_of(BlendMode::ALL, &blend)
}
pub fn map_range_code(kind: MapRangeKind) -> u32 {
    index_of(&MapRangeKind::ALL, &kind)
}
pub fn mapping_code(kind: MappingKind) -> u32 {
    index_of(&MappingKind::ALL, &kind)
}
/// fBM 0, multifractal 1, hybrid multifractal 2, ridged multifractal 3,
/// hetero terrain 4: `FractalKind::ALL`'s order.
pub fn fractal_code(kind: FractalKind) -> u32 {
    index_of(&FractalKind::ALL, &kind)
}
pub fn feature_code(feature: VoronoiFeature) -> u32 {
    index_of(&VoronoiFeature::ALL, &feature)
}
pub fn metric_code(metric: VoronoiMetric) -> u32 {
    index_of(&VoronoiMetric::ALL, &metric)
}
pub fn model_code(model: ColorModel) -> u32 {
    index_of(&ColorModel::ALL, &model)
}
pub fn gradient_kind_code(kind: GradientKind) -> u32 {
    index_of(&GradientKind::ALL, &kind)
}
pub fn mix_data_code(data: MixData) -> u32 {
    match data {
        MixData::Float => 0,
        MixData::Vector => 1,
        MixData::Color => 2,
    }
}

/// The settings words of the nodes with settings, as `program.wgsl` reads
/// them: shared by the lowering and the per-node tests.
pub mod settings {
    use super::*;

    pub fn math(op: MathOp, clamp: bool) -> u32 {
        math_code(op) | (clamp as u32) << 8
    }
    pub fn map_range(kind: MapRangeKind, clamp: bool) -> u32 {
        map_range_code(kind) | (clamp as u32) << 4
    }
    pub fn mix(data: MixData, blend: BlendMode, clamp_factor: bool, clamp_result: bool) -> u32 {
        mix_data_code(data) | blend_code(blend) << 2 | (clamp_factor as u32) << 8 | (clamp_result as u32) << 9
    }
    pub fn noise(dims: u8, fractal: FractalKind, normalize: bool, colour: bool) -> u32 {
        dims as u32 | fractal_code(fractal) << 4 | (normalize as u32) << 8 | (colour as u32) << 9
    }
    pub fn voronoi(dims: u8, feature: VoronoiFeature, metric: VoronoiMetric, normalize: bool, colour: bool) -> u32 {
        dims as u32 | feature_code(feature) << 4 | metric_code(metric) << 8 | (normalize as u32) << 12 | (colour as u32) << 13
    }
    pub fn white_noise(dims: u8, colour: bool) -> u32 {
        dims as u32 | (colour as u32) << 4
    }
    /// `OP_TEXTURE`'s: what it gives back, the mapping's projection, axis,
    /// wraps and flags, whether it reads a place the graph worked out,
    /// whether its colour is brought into the rendering space, and the
    /// pyramid.
    pub fn texture(mode: u32, mapping: &Mapping, at: bool, colour_managed: bool, pyramid: u32) -> u32 {
        let flag = |on: bool, bit: u32| if on { bit } else { 0 };
        mode | projection_code(mapping.projection) << 2
            | axis_code(mapping.axis) << 5
            | wrap_code(mapping.wrap_u) << 7
            | wrap_code(mapping.wrap_v) << 9
            | flag(mapping.flip_u, TEXTURE_FLIP_U)
            | flag(mapping.flip_v, TEXTURE_FLIP_V)
            | flag(mapping.real_world_units, TEXTURE_REAL_WORLD)
            | flag(mapping.rigid, TEXTURE_RIGID)
            | flag(mapping.rotation != 0.0, TEXTURE_ROTATES)
            | flag(at, TEXTURE_AT)
            | flag(colour_managed, TEXTURE_MANAGED)
            | pyramid << TEXTURE_PYRAMID_SHIFT
    }
    /// `OP_LABEL`'s.
    pub fn label(label: &Decal, on_glass: bool, colour_managed: bool, pyramid: u32) -> u32 {
        let mapping = Mapping { wrap_u: Wrap::Repeat, wrap_v: Wrap::Repeat, ..label.mapping };
        // Only a planar label keeps to a side (Decal::prints_on).
        let side = match label.side {
            _ if mapping.projection != Projection::Planar => 0,
            DecalSide::Both => 0,
            DecalSide::Positive => 1,
            DecalSide::Negative => 2,
        };
        texture(TEXTURE_COLOUR, &mapping, false, colour_managed, pyramid) | side << LABEL_SIDE_SHIFT | if on_glass { LABEL_ON_GLASS } else { 0 }
    }
    /// `OP_WAVE`'s: the point (`value` false) or the value at it.
    pub fn wave(kind: WaveKind, direction: WaveDirection, profile: WaveProfile, value: bool) -> u32 {
        let d = match direction {
            WaveDirection::X => 0,
            WaveDirection::Y => 1,
            WaveDirection::Z => 2,
            WaveDirection::Diagonal => 3,
        };
        let p = match profile {
            WaveProfile::Sine => 0,
            WaveProfile::Saw => 1,
            WaveProfile::Triangle => 2,
        };
        (kind == WaveKind::Rings) as u32 | d << 1 | p << 3 | if value { WAVE_VALUE } else { 0 }
    }
    /// `OP_PROCEDURAL`'s for a stage of `pattern`.
    pub fn procedural_stage(pattern: u32, stage: u32, axis: Axis, mapped: bool) -> u32 {
        PROCEDURAL_STAGE | pattern << 2 | stage << 7 | axis_code(axis) << 10 | if mapped { PROCEDURAL_MAPPED } else { 0 }
    }
    /// `OP_PROCEDURAL`'s for a fractal: fBm 0, turbulence 1, ridged 2.
    pub fn fractal(kind: u32, basis: Basis, unit: bool, octaves: u32) -> u32 {
        PROCEDURAL_FRACTAL | kind << 2 | ((basis == Basis::Value) as u32) << 4 | if unit { FRACTAL_UNIT } else { 0 } | octaves.clamp(1, MAX_OCTAVES) << 8
    }
    /// `OP_PROCEDURAL`'s for Worley's cells.
    pub fn worley(metric: Metric) -> u32 {
        let code = match metric {
            Metric::Euclidean => 0,
            Metric::Manhattan => 1,
            Metric::Chebyshev => 2,
        };
        PROCEDURAL_WORLEY | code << 2
    }
    pub fn gradient(interpolation: Interpolation, stops: usize) -> u32 {
        let i = match interpolation {
            Interpolation::Linear => 0,
            Interpolation::Ease => 1,
            Interpolation::Constant => 2,
        };
        i | (stops as u32) << 4
    }
}

/// Why the card does not run a material's program, and renders it as its
/// constants instead.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// An instruction of a kind the card has no port of yet.
    Instruction(&'static str),
    /// A node the card has no port of yet.
    Node(&'static str),
    /// A Tequila procedural pattern the card has no port of yet.
    Procedural(&'static str),
    /// A driven parameter the card's stack does not read.
    Param(Param),
    /// More registers live at once than the card has.
    Registers(usize),
    /// An instruction with more operands than the card reads.
    Operands(usize),
    /// A register written twice, which the compiler never does.
    NotSsa,
    /// The scene's pictures take more than the card's buffers hold.
    PicturesTooLarge { bytes: u64, limit: u64 },
    /// More pictures than an instruction can name.
    TooManyPictures,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Instruction(what) => write!(f, "it reads {what}"),
            Refusal::Node(what) => write!(f, "its {what} node is not on the card yet"),
            Refusal::Procedural(what) => write!(f, "its {what} pattern is not on the card yet"),
            Refusal::Param(param) => write!(f, "it drives {}, which the card's surface does not read", param.label()),
            Refusal::Registers(n) => write!(f, "it holds {n} values at once, more than the card's {REGISTERS}"),
            Refusal::Operands(n) => write!(f, "a node of it takes {n} operands, more than the card's {MAX_OPERANDS}"),
            Refusal::NotSsa => write!(f, "a register is written twice"),
            Refusal::PicturesTooLarge { bytes, limit } => write!(
                f,
                "the scene's pictures take {} MB on the card, more than the {} MB it binds",
                bytes.div_ceil(1 << 20),
                limit / (1 << 20)
            ),
            Refusal::TooManyPictures => write!(f, "it reads a picture past the card's {MAX_PYRAMIDS}"),
        }
    }
}

/// A material's program as the card runs it, its offsets its own (the
/// renderer lays every material's after the one before).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardProgram {
    /// The program that drives the parameters.
    pub main: Vec<u32>,
    /// The program restricted to the bump's height, when the material
    /// bumps its surface by one.
    pub bump: Vec<u32>,
    /// The constant pool both read.
    pub constants: Vec<[f32; 4]>,
    /// Pairs: the parameter's place in the material (a float offset in
    /// `GpuMaterial`, and bit 8 set for a colour, three floats), and the
    /// operand its value is in.
    pub writes: Vec<u32>,
    /// The operand the main program leaves the bump's height in.
    pub bump_here: u32,
    /// The operand the bump program leaves it in.
    pub bump_height: u32,
    /// The operand the main program leaves the Tangent in, `NONE` without.
    pub tangent: u32,
    /// The most registers either program holds at once.
    pub registers: usize,
    /// [`PROGRAM_NORMAL_UV`] or [`PROGRAM_NORMAL_PROJECTED`] for a normal
    /// map, its operand `bump_here`; 0 for none.
    pub normal_map: u32,
    /// Where the material is placed on its part
    /// (`CompiledGraph::placement`): the first of four constants, three
    /// rows of `Placement::inverse_rows` with the offset's component in each
    /// one's fourth lane, then the size. `None` where it is not placed.
    pub placement: Option<u32>,
    /// The program restricted to the cutout's opacity, and the operand it
    /// leaves it in, where the material drives one: all a walk crossing the
    /// surface asks of it.
    pub cut: Option<(Vec<u32>, u32)>,
    /// Whether it prints labels.
    pub labels: bool,
    /// The labels of a see-through surface, for a walk to ask what ink lies
    /// where it crosses the glass (`transport.wgsl`'s `crossing_inked`),
    /// which runs no program: the first of their constants, three a label -
    /// the mapping's scale and offset; its turn; its blend's sharpness, the
    /// label's opacity, and the settings word in two, the picture's number
    /// apart, each a number a float holds - and how many labels there are.
    /// `None` for any other surface.
    pub glass_labels: Option<(u32, u32)>,
    /// The surface a Mix or Add Shader mixes this one with.
    pub layer: Option<Box<CardLayer>>,
}

/// A surface's mix with another (`CompiledLayer`): a path sees the one or
/// the other, chosen at each hit (`shade::choose_layer`).
#[derive(Clone, Debug, PartialEq)]
pub struct CardLayer {
    /// The chance a path sees the other surface: the opacity this program
    /// drives, or where there is none, `share`.
    pub factor: Option<CardProgram>,
    pub share: f32,
    /// Added rather than mixed: each seen half the time, counted twice.
    pub add: bool,
    /// The other surface's constants, and its program - with the material's
    /// own bump and labels, which are on whichever surface a path sees -
    /// which may have a layer of its own.
    pub constants: tequila_materials::openpbr::Material,
    pub program: CardProgram,
}

impl CardProgram {
    /// A program that does nothing: a surface that is its constants, mixed
    /// with another.
    fn nothing() -> CardProgram {
        CardProgram { bump_here: NONE, bump_height: NONE, tangent: NONE, ..CardProgram::default() }
    }

    /// Whether it bumps the surface by a height.
    pub fn has_bump(&self) -> bool {
        self.bump_height != NONE
    }

    /// Whether there is anything of it to run.
    pub fn runs(&self) -> bool {
        !self.main.is_empty() || !self.writes.is_empty() || self.has_bump() || self.normal_map != 0 || self.tangent != NONE
    }
}

/// `program.wgsl`'s `GpuProgram`: where a material's program is in the
/// shared buffers. Every offset is absolute; a material with no program
/// has `main_start == main_end` and no bump.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuProgram {
    pub main_start: u32,
    pub main_end: u32,
    pub bump_start: u32,
    pub bump_end: u32,
    /// The first of its constants in the constant buffer.
    pub constants: u32,
    /// Its write-back pairs, in the word buffer.
    pub writes_start: u32,
    pub writes_count: u32,
    pub bump_here: u32,
    pub bump_height: u32,
    pub tangent: u32,
    /// [`PROGRAM_RUNS`], [`PROGRAM_BUMPS`] and the rest.
    pub flags: u32,
    /// The first of the placement's four constants in the constant buffer
    /// ([`CardProgram::placement`]), `NONE` for a material where it was
    /// made.
    pub placement: u32,
    /// The surface it is mixed with ([`CardLayer`]): its entry among the
    /// materials and the programs, after the scene's own
    /// ([`ProgramTable::layers`]); `NONE` for one mixed with nothing.
    pub layer: u32,
    /// The entry of the program whose opacity is the chance a path sees
    /// that surface, `NONE` where it is `share`.
    pub factor: u32,
    pub share: f32,
    /// [`CardProgram::glass_labels`]: the first constant times
    /// [`GLASS_LABELS_MOST`]` + 1`, and the count; `NONE` without.
    pub labels: u32,
    /// [`CardProgram::cut`]: its words, `NONE` without, and after them its
    /// one write-back pair, the opacity's.
    pub cut_start: u32,
    pub cut_end: u32,
}

/// The most labels a see-through material can wear on the card.
pub const GLASS_LABELS_MOST: u32 = 255;

pub const PROGRAM_RUNS: u32 = 1;
pub const PROGRAM_BUMPS: u32 = 2;
/// A normal map through the UVs: its texel in `bump_here`.
pub const PROGRAM_NORMAL_UV: u32 = 4;
/// A normal map laid down by a projection: the normal it gives, in the
/// part's space, in `bump_here`.
pub const PROGRAM_NORMAL_PROJECTED: u32 = 8;
/// It drives what the integrator reads at a hit ahead of the bounce limit:
/// the glow, or the cutout's opacity.
pub const PROGRAM_AT_HIT: u32 = 16;
/// It drives the cutout's opacity, which every ray crossing the surface
/// asks of it (`SceneSnapshot::opacity_of` is `None`).
pub const PROGRAM_CUTS: u32 = 32;
/// It prints labels, which the Labels pass keeps on their own.
pub const PROGRAM_LABELS: u32 = 64;
/// Its layer is added to it (Add Shader) rather than mixed with it.
pub const PROGRAM_ADDS: u32 = 128;
/// It drives the cutout's opacity by instructions a walk runs itself where
/// it crosses the surface ([`CUT_HERE_OPS`], `program.wgsl`'s
/// `prog_run_here`).
pub const PROGRAM_CUTS_HERE: u32 = 256;

/// The instructions a walk runs itself, a bit each: numbers and the point,
/// what the library's grilles, perforated sheets and meshes are drawn by. A
/// cutout drawn by any other - a picture, a noise - is asked of the one place
/// the whole interpreter runs, and the segment that crossed it run again
/// once its opacity is known, which costs ten times as much: every walk that
/// runs an instruction holds its code.
pub const CUT_HERE_OPS: u32 = 1 << OP_INPUT
    | 1 << OP_MATH
    | 1 << OP_VECTOR_MATH
    | 1 << OP_MAP_RANGE
    | 1 << OP_MIX
    | 1 << OP_MAPPING
    | 1 << OP_COMBINE_XYZ
    | 1 << OP_SEPARATE_COLOR
    | 1 << OP_CLAMP
    | 1 << OP_POWER
    | 1 << OP_CHAIN;

/// Whether every instruction of `words` is one of [`CUT_HERE_OPS`].
fn runs_here(words: &[u32]) -> bool {
    let mut pc = 0;
    while pc < words.len() {
        let op = words[pc] & 0xFF;
        if op >= 32 || CUT_HERE_OPS & (1 << op) == 0 {
            return false;
        }
        pc += 2 + (words[pc] >> 24) as usize;
    }
    true
}

/// [`PROGRAM_AT_HIT`] and [`PROGRAM_CUTS`] of a program's write-back pairs.
fn hit_flags(writes: &[u32]) -> u32 {
    use crate::material::GpuMaterial as M;
    use std::mem::offset_of;
    let glow = (offset_of!(M, emission_color) / 4) as u32;
    let opacity = (offset_of!(M, geometry_opacity) / 4) as u32;
    let mut flags = 0;
    for pair in writes.chunks(2) {
        let at = pair[0] & 0xFF;
        if at == opacity {
            flags |= PROGRAM_AT_HIT | PROGRAM_CUTS;
        } else if (glow..glow + 4).contains(&at) {
            flags |= PROGRAM_AT_HIT;
        }
    }
    flags
}

impl GpuProgram {
    /// Whether it drives a cutout's opacity that a walk has to ask for
    /// (`transport.wgsl`'s `cut_wanted`), not work out itself.
    pub fn asks_to_cut(&self) -> bool {
        self.flags & (PROGRAM_CUTS | PROGRAM_CUTS_HERE) == PROGRAM_CUTS
    }

    pub const EMPTY: GpuProgram = GpuProgram {
        main_start: 0,
        main_end: 0,
        bump_start: 0,
        bump_end: 0,
        constants: 0,
        writes_start: 0,
        writes_count: 0,
        bump_here: NONE,
        bump_height: NONE,
        tangent: NONE,
        flags: 0,
        placement: NONE,
        layer: NONE,
        factor: NONE,
        share: 0.0,
        labels: NONE,
        cut_start: NONE,
        cut_end: NONE,
    };
}

/// Every material's program, laid one after another for the card, and after
/// them what mixed materials are mixed with.
#[derive(Clone, Debug, Default)]
pub struct ProgramTable {
    pub headers: Vec<GpuProgram>,
    pub words: Vec<u32>,
    pub constants: Vec<[f32; 4]>,
    /// The entries past the materials' own, in the headers' order.
    pub layers: Vec<LayerEntry>,
}

/// An entry of a mixed material's after the scene's materials: another
/// surface, or the program of a mix's factor.
#[derive(Clone, Debug)]
pub struct LayerEntry {
    /// The scene's material it is of.
    pub material: usize,
    /// The surface's constants; `None` for a factor's program.
    pub surface: Option<Box<tequila_materials::openpbr::Material>>,
}

impl ProgramTable {
    /// The table of `programs`, one entry a material; `None` runs nothing.
    pub fn new(programs: &[Option<CardProgram>]) -> ProgramTable {
        let mut table = ProgramTable::default();
        for program in programs {
            let header = program.as_ref().map_or(GpuProgram::EMPTY, |p| table.laid(p));
            table.headers.push(header);
        }
        for (material, program) in programs.iter().enumerate() {
            let mut at = material;
            let mut layer = program.as_ref().and_then(|p| p.layer.as_deref());
            while let Some(l) = layer {
                // A walk's crossing asks a cutout's opacity of the material's
                // own surface alone (`SceneSnapshot::opacity_of`), and a
                // factor is no opacity.
                let cuts = PROGRAM_CUTS | PROGRAM_CUTS_HERE;
                let surface = table.entry(LayerEntry { material, surface: Some(Box::new(l.constants.clone())) }, &l.program, cuts);
                let factor = l.factor.as_ref().map(|f| table.entry(LayerEntry { material, surface: None }, f, cuts | PROGRAM_AT_HIT));
                let header = &mut table.headers[at];
                header.layer = surface;
                header.factor = factor.unwrap_or(NONE);
                header.share = l.share;
                if l.add {
                    header.flags |= PROGRAM_ADDS;
                }
                at = surface as usize;
                layer = l.program.layer.as_deref();
            }
        }
        // A buffer may not be empty.
        if table.headers.is_empty() {
            table.headers.push(GpuProgram::EMPTY);
        }
        if table.words.is_empty() {
            table.words.push(0);
        }
        if table.constants.is_empty() {
            table.constants.push([0.0; 4]);
        }
        table
    }

    /// `p`'s words and constants laid after those there are, and where.
    fn laid(&mut self, p: &CardProgram) -> GpuProgram {
        let constants = self.constants.len() as u32;
        self.constants.extend_from_slice(&p.constants);
        let main_start = self.words.len() as u32;
        self.words.extend_from_slice(&p.main);
        let main_end = self.words.len() as u32;
        let bump_start = self.words.len() as u32;
        self.words.extend_from_slice(&p.bump);
        let bump_end = self.words.len() as u32;
        let writes_start = self.words.len() as u32;
        self.words.extend_from_slice(&p.writes);
        let mut cut = (NONE, NONE);
        let mut here = 0;
        if let Some((words, opacity)) = &p.cut {
            cut.0 = self.words.len() as u32;
            self.words.extend_from_slice(words);
            cut.1 = self.words.len() as u32;
            self.words.extend([(std::mem::offset_of!(crate::material::GpuMaterial, geometry_opacity) / 4) as u32, *opacity]);
            here = if runs_here(words) { PROGRAM_CUTS_HERE } else { 0 };
        }
        GpuProgram {
            main_start,
            main_end,
            bump_start,
            bump_end,
            constants,
            writes_start,
            writes_count: (p.writes.len() / 2) as u32,
            bump_here: p.bump_here,
            bump_height: p.bump_height,
            tangent: p.tangent,
            flags: if p.runs() { PROGRAM_RUNS } else { 0 } | if p.has_bump() { PROGRAM_BUMPS } else { 0 } | p.normal_map | if p.labels { PROGRAM_LABELS } else { 0 } | hit_flags(&p.writes) | here,
            placement: p.placement.map_or(NONE, |at| constants + at),
            labels: p.glass_labels.map_or(NONE, |(first, count)| (constants + first) * (GLASS_LABELS_MOST + 1) + count),
            cut_start: cut.0,
            cut_end: cut.1,
            ..GpuProgram::EMPTY
        }
    }

    /// An entry past the materials', its flags without `never`: its index.
    fn entry(&mut self, layer: LayerEntry, p: &CardProgram, never: u32) -> u32 {
        let mut header = self.laid(p);
        header.flags &= !never;
        self.headers.push(header);
        self.layers.push(layer);
        (self.headers.len() - 1) as u32
    }
}

/// What a value is, as far as reading it goes: a number (or a flag) is held
/// in every lane, a colour and a vector in the first three.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ty {
    Float,
    Color,
    Vector,
}

fn ty_of(socket: SocketType) -> Ty {
    match socket {
        SocketType::Color => Ty::Color,
        SocketType::Vector | SocketType::Normal => Ty::Vector,
        _ => Ty::Float,
    }
}

fn canonical(value: Value) -> ([f32; 4], Ty) {
    match value {
        Value::Float(f) => ([f; 4], Ty::Float),
        Value::Bool(b) => ([if b { 1.0 } else { 0.0 }; 4], Ty::Float),
        Value::Color(c) => ([c.r, c.g, c.b, 0.0], Ty::Color),
        Value::Vector(v) => ([v.x, v.y, v.z, 0.0], Ty::Vector),
    }
}

fn point_ty(input: PointInput) -> Ty {
    use PointInput::*;
    match input {
        Backfacing | ObjectRandom | ObjectNumber | IsCameraRay | IsShadowRay | IsDiffuseRay | IsGlossyRay | IsTransmissionRay => Ty::Float,
        ObjectColor => Ty::Color,
        _ => Ty::Vector,
    }
}

/// Where a value is: a virtual register (an instruction's result) or a
/// constant, and how it is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Source {
    Virtual(usize),
    Constant(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Operand {
    source: Source,
    mode: u32,
}

/// A value: where it is and what it is.
#[derive(Clone, Copy, Debug)]
struct Held {
    operand: Operand,
    ty: Ty,
}

impl Held {
    /// The operand a reader of socket type `wanted` takes: a colour read as
    /// a number is its luminance; anything else reads as it is held.
    fn read_as(&self, wanted: Ty) -> Operand {
        if wanted == Ty::Float && self.ty == Ty::Color && self.operand.mode == MODE_AS_IS {
            Operand { mode: MODE_LUMINANCE, ..self.operand }
        } else {
            self.operand
        }
    }

    /// Lane `k` of it, read as a vector (Separate XYZ, a packed output).
    fn lane(&self, k: u32) -> Operand {
        match self.operand.mode {
            MODE_AS_IS => Operand { mode: MODE_LANE0 + k, ..self.operand },
            // A lane of a number held in every lane is that number.
            _ => self.operand,
        }
    }
}

/// [`wear::Ops`] on the card: each step one instruction of the program, a
/// number held in every lane and a vector in the first three. The first
/// refusal (too many operands) is kept, and the pattern refused with it.
struct WearOps<'b, 'a> {
    b: &'b mut Builder<'a>,
    /// The point the pattern reads: the part's own, or a mapping's.
    point: Operand,
    mapped: bool,
    failed: Option<Refusal>,
    /// The normal, the world's normal, the footprint, nought and the
    /// combined mapped point, each worked out once.
    inputs: [Option<Operand>; 5],
}

impl WearOps<'_, '_> {
    fn op(&mut self, op: u32, settings: u32, operands: Vec<Operand>) -> Operand {
        match self.b.push(op, settings, operands, false) {
            Ok((d, _)) => Operand { source: Source::Virtual(d), mode: MODE_AS_IS },
            Err(why) => {
                self.failed.get_or_insert(why);
                self.b.constant([0.0; 4])
            }
        }
    }

    fn zero(&mut self) -> Operand {
        self.b.constant([0.0; 4])
    }

    fn math(&mut self, op: MathOp, a: Operand, b: Operand, c: Operand) -> Operand {
        self.op(OP_MATH, settings::math(op, false), vec![a, b, c])
    }

    fn vector_math(&mut self, op: VectorMathOp, a: Operand, b: Operand, c: Operand, s: Operand) -> Operand {
        self.op(OP_VECTOR_MATH, vector_math_code(op), vec![a, b, c, s])
    }

    /// Lane `k` of a vector, in every lane.
    fn lane(v: Operand, k: u32) -> Operand {
        match v.mode {
            MODE_AS_IS => Operand { mode: MODE_LANE0 + k, ..v },
            // A number held in every lane is its own lanes.
            _ => v,
        }
    }

    fn input(&mut self, slot: usize, code: u32) -> Operand {
        if let Some(held) = self.inputs[slot] {
            return held;
        }
        let held = self.op(OP_INPUT, code, Vec::new());
        self.inputs[slot] = Some(held);
        held
    }
}

impl wear::Ops for WearOps<'_, '_> {
    type S = Operand;
    type V = Operand;

    fn num(&mut self, x: f32) -> Operand {
        self.b.constant([x; 4])
    }
    fn vector(&mut self, v: tequila_core::math::Vec3) -> Operand {
        self.b.constant([v.x, v.y, v.z, 0.0])
    }

    // Through a mapping the pattern reads a flat face looking up from its u
    // and v, as `Procedural::evaluate` does: no footprint, no curvature.
    fn position(&mut self) -> Operand {
        if !self.mapped {
            return self.point;
        }
        if let Some(held) = self.inputs[4] {
            return held;
        }
        let (u, v, z) = (Self::lane(self.point, 0), Self::lane(self.point, 1), self.zero());
        let held = self.op(OP_COMBINE_XYZ, 0, vec![u, v, z]);
        self.inputs[4] = Some(held);
        held
    }
    fn normal(&mut self) -> Operand {
        if self.mapped {
            return self.b.constant([0.0, 0.0, 1.0, 0.0]);
        }
        self.input(0, point_input_code(PointInput::ObjectNormal))
    }
    fn up(&mut self) -> Operand {
        if self.mapped {
            return self.num(1.0);
        }
        let normal = self.input(1, point_input_code(PointInput::Normal));
        Self::lane(normal, 1)
    }
    fn footprint(&mut self) -> Operand {
        if self.mapped {
            return self.zero();
        }
        self.input(2, INPUT_FOOTPRINT)
    }
    fn convexity(&mut self, radius: f32) -> Operand {
        if self.mapped {
            return self.zero();
        }
        // The Curvature node's Convex mask, its contrast 1.
        let c = self.b.constant([radius.max(0.0), 1.0, 0.0, 0.0]);
        self.op(OP_ATTRIBUTE, ATTRIBUTE_CURVATURE, vec![c])
    }

    fn add(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::Add, a, b, z)
    }
    fn sub(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::Subtract, a, b, z)
    }
    fn mul(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::Multiply, a, b, z)
    }
    fn div(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::Divide, a, b, z)
    }
    fn madd(&mut self, a: Operand, b: Operand, c: Operand) -> Operand {
        self.math(MathOp::MultiplyAdd, a, b, c)
    }
    fn min(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::Minimum, a, b, z)
    }
    fn abs(&mut self, a: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::Absolute, a, z, z)
    }
    fn sqrt(&mut self, a: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::Sqrt, a, z, z)
    }
    fn inv_sqrt(&mut self, a: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::InvSqrt, a, z, z)
    }
    fn sin(&mut self, a: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::Sine, a, z, z)
    }
    fn cos(&mut self, a: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::Cosine, a, z, z)
    }
    fn less(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.math(MathOp::LessThan, a, b, z)
    }
    fn smooth(&mut self, x: Operand, from: Operand, to: Operand, low: Operand, high: Operand) -> Operand {
        let steps = self.num(4.0);
        self.op(OP_MAP_RANGE, settings::map_range(MapRangeKind::Smoothstep, true), vec![x, from, to, low, high, steps])
    }

    fn vadd(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.vector_math(VectorMathOp::Add, a, b, z, z)
    }
    fn vsub(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.vector_math(VectorMathOp::Subtract, a, b, z, z)
    }
    fn vmadd(&mut self, a: Operand, b: Operand, c: Operand) -> Operand {
        let z = self.zero();
        self.vector_math(VectorMathOp::MultiplyAdd, a, b, c, z)
    }
    fn vscale(&mut self, v: Operand, s: Operand) -> Operand {
        let z = self.zero();
        self.vector_math(VectorMathOp::Scale, v, z, z, s)
    }
    fn vfloor(&mut self, v: Operand) -> Operand {
        let z = self.zero();
        self.vector_math(VectorMathOp::Floor, v, z, z, z)
    }
    fn dot(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.vector_math(VectorMathOp::DotProduct, a, b, z, z)
    }
    fn cross(&mut self, a: Operand, b: Operand) -> Operand {
        let z = self.zero();
        self.vector_math(VectorMathOp::CrossProduct, a, b, z, z)
    }
    fn length(&mut self, v: Operand) -> Operand {
        let z = self.zero();
        self.vector_math(VectorMathOp::Length, v, z, z, z)
    }
    fn normalize(&mut self, v: Operand) -> Operand {
        let z = self.zero();
        self.vector_math(VectorMathOp::Normalize, v, z, z, z)
    }
    fn component(&mut self, v: Operand, axis: usize) -> Operand {
        Self::lane(v, axis.min(2) as u32)
    }
    fn combine(&mut self, x: Operand, y: Operand, z: Operand) -> Operand {
        self.op(OP_COMBINE_XYZ, 0, vec![x, y, z])
    }

    // White Noise's Color with its Value in lane 0: Cycles' colour hash
    // starts with the value's hash.
    fn white(&mut self, key: Operand) -> (Operand, Operand) {
        let z = self.zero();
        let colour = self.op(OP_WHITE_NOISE, settings::white_noise(3, true), vec![key, z]);
        (colour, Self::lane(colour, 0))
    }
    // The Noise Texture: 3D fBM, normalized, at scale 1 (the point comes
    // scaled), lacunarity 2, offset 0, gain 1, no distortion.
    fn noise(&mut self, p: Operand, detail: f32, roughness: f32) -> Operand {
        let (z, one) = (self.zero(), self.num(1.0));
        let (detail, roughness, two) = (self.num(detail), self.num(roughness), self.num(2.0));
        self.op(OP_NOISE, settings::noise(3, FractalKind::Fbm, true, false), vec![p, z, one, detail, roughness, two, z, one, z])
    }
    // The Voronoi Texture, F1, Euclidean, at scale 1: the distance in lane
    // 3 of the colour's register, the position in a second.
    fn voronoi(&mut self, p: Operand) -> (Operand, Operand, Operand) {
        let (z, one) = (self.zero(), self.num(1.0));
        let (half, two) = (self.num(0.5), self.num(2.0));
        let operands = vec![p, z, one, z, half, two, one, half, one];
        match self.b.push(OP_VORONOI, settings::voronoi(3, VoronoiFeature::F1, VoronoiMetric::Euclidean, false, true), operands, true) {
            Ok((d, d2)) => {
                let colour = Operand { source: Source::Virtual(d), mode: MODE_AS_IS };
                let position = Operand { source: Source::Virtual(d2.expect("a position register")), mode: MODE_AS_IS };
                (Self::lane(colour, 3), colour, position)
            }
            Err(why) => {
                self.failed.get_or_insert(why);
                let z = self.zero();
                (z, z, z)
            }
        }
    }
}

#[derive(Clone)]
struct Op {
    op: u32,
    settings: u32,
    dst: Option<usize>,
    dst2: Option<usize>,
    operands: Vec<Operand>,
    /// What each step of a chain does ([`STEPS`]), its operands those after
    /// the first; empty for any other instruction.
    steps: Vec<u32>,
}

/// One program's instructions lowered to operations on virtual registers.
struct Builder<'a> {
    constants: &'a mut Vec<[f32; 4]>,
    pooled: &'a mut HashMap<[u32; 4], u32>,
    pictures: Pictures<'a>,
    held: HashMap<u16, Held>,
    ops: Vec<Op>,
    virtuals: usize,
}

impl Builder<'_> {
    fn constant(&mut self, value: [f32; 4]) -> Operand {
        let key = value.map(f32::to_bits);
        let index = *self.pooled.entry(key).or_insert_with(|| {
            self.constants.push(value);
            (self.constants.len() - 1) as u32
        });
        Operand { source: Source::Constant(index), mode: MODE_AS_IS }
    }

    fn fresh(&mut self) -> usize {
        self.virtuals += 1;
        self.virtuals - 1
    }

    fn held(&self, register: Register) -> Result<Held, Refusal> {
        // A register nothing wrote reads Float(0): `Registers::prepare`.
        self.held.get(&register.0).copied().ok_or(Refusal::NotSsa)
    }

    fn define(&mut self, register: Register, held: Held) -> Result<(), Refusal> {
        if self.held.insert(register.0, held).is_some() {
            return Err(Refusal::NotSsa);
        }
        Ok(())
    }

    fn push(&mut self, op: u32, settings: u32, operands: Vec<Operand>, two: bool) -> Result<(usize, Option<usize>), Refusal> {
        if operands.len() > MAX_OPERANDS {
            return Err(Refusal::Operands(operands.len()));
        }
        let dst = self.fresh();
        let dst2 = two.then(|| self.fresh());
        self.ops.push(Op { op, settings, dst: Some(dst), dst2, operands, steps: Vec::new() });
        Ok((dst, dst2))
    }

    /// The instructions so far as the card runs them, `ends` read after
    /// them: work done twice done once, sums in chains, and the registers
    /// given out. Sharing keeps values longer: where that takes more
    /// registers than there are, each does its own.
    fn finish(&mut self, ends: &[Operand]) -> Result<(Vec<u32>, usize, Vec<u32>), Refusal> {
        let ops = std::mem::take(&mut self.ops);
        let (once, same) = shared(&ops, self.virtuals);
        let read: Vec<Operand> = ends.iter().map(|o| renamed(*o, &same)).collect();
        let chains = self.chained(once, &read);
        let made = match encode(&chains, self.virtuals, &read) {
            Ok((words, registers, mut map)) => {
                for v in 0..self.virtuals {
                    map[v] = map[same[v]];
                }
                Ok((words, registers, map))
            }
            Err(Refusal::Registers(_)) => {
                let chains = self.chained(ops, ends);
                encode(&chains, self.virtuals, ends)
            }
            Err(refusal) => Err(refusal),
        };
        made
    }

    /// `ops` with the sums among them in chains ([`OP_CHAIN`]): one whose
    /// result a later sum alone reads goes into that one's chain.
    fn chained(&mut self, ops: Vec<Op>, ends: &[Operand]) -> Vec<Op> {
        let mut uses = vec![0usize; self.virtuals];
        for o in ops.iter().flat_map(|op| &op.operands).chain(ends) {
            if let Source::Virtual(v) = o.source {
                uses[v] += 1;
            }
        }
        let mut out: Vec<Option<Op>> = Vec::with_capacity(ops.len());
        // Where the chain that makes a value is.
        let mut made: HashMap<usize, usize> = HashMap::new();
        for op in ops {
            let Some(ways) = self.sums(&op) else {
                out.push(Some(op));
                continue;
            };
            // Of its two operands, the one the longest chain makes.
            let before = |o: &Operand| match o.source {
                Source::Virtual(v) if uses[v] == 1 => made.get(&v).copied().filter(|at| out[*at].as_ref().is_some_and(|c| c.steps.len() + 8 <= CHAIN_MOST)),
                _ => None,
            };
            let length = |at: Option<usize>| at.and_then(|at| out[at].as_ref()).map_or(0, |c| c.steps.len());
            let (at, (first, steps)) = ways.into_iter().map(|way| (before(&way.0), way)).reduce(|best, next| if length(next.0) > length(best.0) { next } else { best }).expect("a sum has a way");
            let mut chain = match at {
                Some(at) => out[at].take().expect("the chain is there"),
                None => Op { op: OP_CHAIN, settings: 0, dst: None, dst2: None, operands: vec![first], steps: Vec::new() },
            };
            for (step, operand) in steps {
                chain.steps.push(step);
                chain.operands.push(operand);
            }
            chain.dst = op.dst;
            made.insert(op.dst.expect("a sum has a result"), out.len());
            out.push(Some(chain));
        }
        out.into_iter().flatten().collect()
    }

    /// The ways to run `op` as steps of a chain: the operand the chain
    /// starts from, and the steps after it. `None` for what is no sum.
    #[allow(clippy::type_complexity)]
    fn sums(&mut self, op: &Op) -> Option<Vec<(Operand, Vec<(u32, Operand)>)>> {
        // What a step that reads no operand is given.
        let none = Operand { source: Source::Constant(0), mode: MODE_AS_IS };
        if op.operands.iter().any(|o| o.mode == MODE_LUMINANCE) {
            return None;
        }
        if op.op == OP_MAP_RANGE {
            // Linear, between numbers known now, as cy_map_range has it.
            let known = |o: &Operand| match o.source {
                Source::Constant(c) => Some(self.constants[c as usize][o.mode.saturating_sub(MODE_LANE0) as usize]),
                Source::Virtual(_) => None,
            };
            let [value, from_min, from_max, to_min, to_max, _] = op.operands[..] else { return None };
            let (Some(f0), Some(f1), Some(t0), Some(t1)) = (known(&from_min), known(&from_max), known(&to_min), known(&to_max)) else { return None };
            let clamps = match op.settings {
                s if s == settings::map_range(MapRangeKind::Linear, false) => false,
                s if s == settings::map_range(MapRangeKind::Linear, true) => true,
                _ => return None,
            };
            if f1 == f0 || !(f1 - f0).is_normal() || !(t1 - t0).is_finite() {
                return None;
            }
            let mut steps = Vec::new();
            if f0 != 0.0 {
                steps.push((STEP_SUB, from_min));
            }
            if f1 - f0 != 1.0 {
                steps.push((STEP_DIV, self.constant([f1 - f0; 4])));
            }
            if t1 - t0 != 1.0 {
                steps.push((STEP_MUL, self.constant([t1 - t0; 4])));
            }
            if t0 != 0.0 || !clamps {
                steps.push((STEP_ADD, to_min));
            }
            if clamps {
                steps.push((STEP_MAX, self.constant([t0.min(t1); 4])));
                steps.push((STEP_MIN, self.constant([t0.max(t1); 4])));
            }
            return Some(vec![(value, steps)]);
        }
        if op.op != OP_MATH {
            return None;
        }
        let node = op.settings & 0xFF;
        let is = |wanted: MathOp| node == math_code(wanted);
        let (a, b) = (*op.operands.first()?, op.operands.get(1).copied().unwrap_or(none));
        let either = |there: u32, back: u32| vec![(a, vec![(there, b)]), (b, vec![(back, a)])];
        let alone = |step: u32| vec![(a, vec![(step, none)])];
        let mut ways = if is(MathOp::Add) {
            either(STEP_ADD, STEP_ADD)
        } else if is(MathOp::Subtract) {
            either(STEP_SUB, STEP_FROM)
        } else if is(MathOp::Multiply) {
            either(STEP_MUL, STEP_MUL)
        } else if is(MathOp::Divide) {
            either(STEP_DIV, STEP_UNDER)
        } else if is(MathOp::MultiplyAdd) {
            // Its product is rounded before the sum.
            let c = *op.operands.get(2)?;
            vec![(a, vec![(STEP_MUL, b), (STEP_ADD, c)]), (b, vec![(STEP_MUL, a), (STEP_ADD, c)])]
        } else if is(MathOp::Minimum) {
            either(STEP_MIN, STEP_MIN)
        } else if is(MathOp::Maximum) {
            either(STEP_MAX, STEP_MAX)
        } else if is(MathOp::LessThan) {
            either(STEP_LESS, STEP_GREATER)
        } else if is(MathOp::GreaterThan) {
            either(STEP_GREATER, STEP_LESS)
        } else if is(MathOp::Absolute) {
            alone(STEP_ABS)
        } else if is(MathOp::Fraction) {
            alone(STEP_FRACT)
        } else if is(MathOp::Floor) {
            alone(STEP_FLOOR)
        } else if is(MathOp::Sqrt) {
            alone(STEP_SQRT)
        } else {
            return None;
        };
        if op.settings & !0xFF != 0 {
            for (_, steps) in &mut ways {
                steps.push((STEP_UNIT, none));
            }
        }
        Some(ways)
    }

    fn virtual_held(dst: usize, ty: Ty, mode: u32) -> Held {
        Held { operand: Operand { source: Source::Virtual(dst), mode }, ty }
    }

    /// The operands of an Apply's arguments, each read as its socket asks.
    fn arguments(&self, kind: &NodeKind, args: &[Register]) -> Result<Vec<Operand>, Refusal> {
        let sockets = kind.inputs();
        args.iter()
            .enumerate()
            .map(|(i, r)| {
                let wanted = sockets.get(i).map_or(Ty::Float, |(_, ty, _)| ty_of(*ty));
                Ok(self.held(*r)?.read_as(wanted))
            })
            .collect()
    }

    fn lower(&mut self, instructions: &[Instruction]) -> Result<(), Refusal> {
        let mut i = 0;
        while i < instructions.len() {
            match &instructions[i] {
                Instruction::Load { dst, value } => {
                    let (v, ty) = canonical(*value);
                    let operand = self.constant(v);
                    self.define(*dst, Held { operand, ty })?;
                }
                Instruction::Input { dst, input } => {
                    let (d, _) = self.push(OP_INPUT, point_input_code(*input), Vec::new(), false)?;
                    self.define(*dst, Self::virtual_held(d, point_ty(*input), MODE_AS_IS))?;
                }
                Instruction::Apply { kind, args, .. } => {
                    // The compiler applies a node once for each output read,
                    // one after another: one instruction here.
                    let mut group = vec![i];
                    while let Some(Instruction::Apply { kind: k, args: a, .. }) = instructions.get(i + group.len()) {
                        if k == kind && a == args {
                            group.push(i + group.len());
                        } else {
                            break;
                        }
                    }
                    let outputs: Vec<(Register, u8)> = group
                        .iter()
                        .map(|&j| match &instructions[j] {
                            Instruction::Apply { dst, output, .. } => (*dst, *output),
                            _ => unreachable!(),
                        })
                        .collect();
                    self.apply(kind, args, &outputs)?;
                    i += group.len();
                    continue;
                }
                Instruction::Project { dst, mapping } => {
                    // Stage 1's lowering, with no pictures, ran no
                    // projections either.
                    if matches!(self.pictures, Pictures::Unknown) {
                        return Err(Refusal::Instruction("a projection (Mapping 2D)"));
                    }
                    let zero = self.constant([0.0; 4]);
                    let (d, _) = self.texture(TEXTURE_PROJECT, mapping, zero, false, false, 0)?;
                    self.define(*dst, Self::virtual_held(d, Ty::Vector, MODE_AS_IS))?;
                }
                Instruction::Sample { dst, texture, mapping, fallback, at } | Instruction::SampleAlpha { dst, texture, mapping, fallback, at } => {
                    let alpha = matches!(instructions[i], Instruction::SampleAlpha { .. });
                    let pictures = match self.pictures {
                        Pictures::Unknown => return Err(Refusal::Instruction(if alpha { "an image's alpha" } else { "an image texture" })),
                        Pictures::TooLarge { bytes, limit } => return Err(Refusal::PicturesTooLarge { bytes, limit }),
                        Pictures::On(pictures) => pictures,
                    };
                    // A picture not loaded: the value the material had
                    // (shade.rs, the placeholder rule).
                    let Some(card) = pictures.texture(*texture) else {
                        let (v, ty) = canonical(*fallback);
                        let operand = self.constant(v);
                        self.define(*dst, Held { operand, ty })?;
                        i += 1;
                        continue;
                    };
                    let pyramid = match (alpha, card.alpha) {
                        (false, _) => card.colour,
                        (true, Some(levels)) => levels,
                        // No alpha: fully present.
                        (true, None) => {
                            let operand = self.constant([1.0; 4]);
                            self.define(*dst, Held { operand, ty: Ty::Float })?;
                            i += 1;
                            continue;
                        }
                    };
                    let place = match at {
                        Some(r) => self.held(*r)?.operand,
                        None => self.constant([0.0; 4]),
                    };
                    let (mode, ty) = if alpha { (TEXTURE_ALPHA, Ty::Float) } else { (TEXTURE_COLOUR, Ty::Color) };
                    let (d, _) = self.texture(mode, mapping, place, at.is_some(), !alpha && card.colour_managed, pyramid)?;
                    self.define(*dst, Self::virtual_held(d, ty, MODE_AS_IS))?;
                }
                Instruction::Evaluate { dst, procedural, seed, mapping } => {
                    // Stage 1's lowering ran no procedurals.
                    if matches!(self.pictures, Pictures::Unknown) {
                        return Err(Refusal::Instruction("a Tequila procedural"));
                    }
                    // The point: the part's own in scene units, or where the
                    // mapping puts it (its first contribution's u and v, as a
                    // Project instruction has them).
                    let point = match mapping {
                        None => self.push(OP_INPUT, point_input_code(PointInput::Object), Vec::new(), false)?.0,
                        Some(m) => {
                            let zero = self.constant([0.0; 4]);
                            self.texture(TEXTURE_PROJECT, m, zero, false, false, 0)?.0
                        }
                    };
                    let point = Operand { source: Source::Virtual(point), mode: MODE_AS_IS };
                    let held = self.procedural(procedural, *seed, point, mapping.is_some())?;
                    self.define(*dst, held)?;
                }
                Instruction::Curvature { dst, mode, radius, contrast } => {
                    if matches!(self.pictures, Pictures::Unknown) {
                        return Err(Refusal::Instruction("the curvature"));
                    }
                    let mode = match mode {
                        CurvatureMode::Convex => 0,
                        CurvatureMode::Concave => 1,
                        CurvatureMode::Both => 2,
                    };
                    let c = self.constant([radius.max(0.0), *contrast, 0.0, 0.0]);
                    let (d, _) = self.push(OP_ATTRIBUTE, ATTRIBUTE_CURVATURE | mode << 2, vec![c], false)?;
                    self.define(*dst, Self::virtual_held(d, Ty::Float, MODE_AS_IS))?;
                }
                Instruction::Occlusion { dst, contrast } => {
                    if matches!(self.pictures, Pictures::Unknown) {
                        return Err(Refusal::Instruction("the baked occlusion"));
                    }
                    let c = self.constant([0.0, contrast.max(0.05), 0.0, 0.0]);
                    let (d, _) = self.push(OP_ATTRIBUTE, ATTRIBUTE_OCCLUSION, vec![c], false)?;
                    self.define(*dst, Self::virtual_held(d, Ty::Float, MODE_AS_IS))?;
                }
                Instruction::Distance { dst } => {
                    if matches!(self.pictures, Pictures::Unknown) {
                        return Err(Refusal::Instruction("the distance to other parts"));
                    }
                    let c = self.constant([0.0; 4]);
                    let (d, _) = self.push(OP_ATTRIBUTE, ATTRIBUTE_DISTANCE, vec![c], false)?;
                    self.define(*dst, Self::virtual_held(d, Ty::Float, MODE_AS_IS))?;
                }
                Instruction::VertexColor { dst } => {
                    if matches!(self.pictures, Pictures::Unknown) {
                        return Err(Refusal::Instruction("vertex colours"));
                    }
                    let c = self.constant([0.0; 4]);
                    let (d, _) = self.push(OP_ATTRIBUTE, ATTRIBUTE_VERTEX_COLOR, vec![c], false)?;
                    self.define(*dst, Self::virtual_held(d, Ty::Color, MODE_AS_IS))?;
                }
                Instruction::VolumeMap { .. } => return Err(Refusal::Instruction("a volume map")),
            }
            i += 1;
        }
        Ok(())
    }

    /// An `OP_TEXTURE` instruction: `place` its first operand, the
    /// mapping's constants the next three.
    fn texture(&mut self, mode: u32, mapping: &Mapping, place: Operand, at: bool, colour_managed: bool, pyramid: u32) -> Result<(usize, Option<usize>), Refusal> {
        if pyramid as usize >= MAX_PYRAMIDS {
            return Err(Refusal::TooManyPictures);
        }
        let [c1, c2, c3] = mapping_constants(mapping);
        let operands = vec![place, self.constant(c1), self.constant(c2), self.constant(c3)];
        self.push(OP_TEXTURE, settings::texture(mode, mapping, at, colour_managed, pyramid), operands, false)
    }

    /// `labels` printed one over another on what `writes` makes of the
    /// surface, or on its `constants`: the colour, the metalness, the
    /// transmission and the roughness, each written from the last label's.
    fn print(&mut self, labels: &[(&Decal, CardLabel)], on_glass: bool, constants: &tequila_materials::openpbr::Material, writes: &mut Vec<(u32, Operand)>) -> Result<(), Refusal> {
        let mut taken = |param: Param, constant: [f32; 4]| {
            let (offset, colour) = material_slot(param).expect("a label prints over what the card's stack reads");
            let slot = offset | (colour as u32) << 8;
            let under = match writes.iter().position(|(s, _)| *s == slot) {
                Some(at) => writes.swap_remove(at).1,
                None => self.constant(constant),
            };
            (slot, under)
        };
        let c = constants.base_color;
        let mut under = [
            taken(Param::BaseColor, [c.r, c.g, c.b, 0.0]),
            taken(Param::BaseMetalness, [constants.base_metalness; 4]),
            taken(Param::TransmissionWeight, [constants.transmission_weight; 4]),
            taken(Param::SpecularRoughness, [constants.specular_roughness; 4]),
        ];
        for (label, picture) in labels {
            if picture.pyramid as usize >= MAX_PYRAMIDS {
                return Err(Refusal::TooManyPictures);
            }
            let [c1, c2, c3] = mapping_constants(&label.mapping);
            let mut operands = vec![self.constant([0.0; 4]), self.constant(c1), self.constant(c2), self.constant(c3)];
            operands.push(self.constant([label.ink.r, label.ink.g, label.ink.b, label.opacity]));
            operands.push(self.constant([label.roughness, if label.metallic { 1.0 } else { 0.0 }, 0.0, 0.0]));
            operands.extend(under.iter().map(|(_, operand)| *operand));
            let (over, second) = self.push(OP_LABEL, settings::label(label, on_glass, picture.colour_managed, picture.pyramid), operands, true)?;
            let second = second.expect("two registers were asked for");
            let lane = |register: usize, mode: u32| Operand { source: Source::Virtual(register), mode };
            for ((_, operand), made) in under.iter_mut().zip([lane(over, MODE_AS_IS), lane(over, MODE_LANE0 + 3), lane(second, MODE_LANE0), lane(second, MODE_LANE0 + 1)]) {
                *operand = made;
            }
        }
        writes.extend(under);
        Ok(())
    }

    /// The walk's single-scattering albedo of the colour `colour`, channel
    /// by channel, as `openpbr::walk_albedo` makes it: the fourth root as two
    /// square roots, the arctangents and powers correctly rounded, each step
    /// a Math instruction (`OP_POWER` for the powers).
    fn walk_albedo_of(&mut self, colour: Operand, fit: &tequila_materials::openpbr::WalkFit) -> Result<Operand, Refusal> {
        let math = |b: &mut Self, op: MathOp, x: Operand, y: Operand| -> Result<Operand, Refusal> {
            let z = b.constant([0.0; 4]);
            let (d, _) = b.push(OP_MATH, settings::math(op, false), vec![x, y, z], false)?;
            Ok(Operand { source: Source::Virtual(d), mode: MODE_AS_IS })
        };
        let power = |b: &mut Self, x: Operand, k: f32| -> Result<Operand, Refusal> {
            let k = b.constant([k; 4]);
            let (d, _) = b.push(OP_POWER, 0, vec![x, k], false)?;
            Ok(Operand { source: Source::Virtual(d), mode: MODE_AS_IS })
        };
        let num = |b: &mut Self, x: f32| b.constant([x; 4]);
        let mut channels = Vec::new();
        for k in 0..3 {
            let x = match colour.mode {
                MODE_AS_IS => Operand { mode: MODE_LANE0 + k, ..colour },
                _ => colour,
            };
            // clamp(0, 1), as subsurface_medium clamps the colour.
            let (zero, one) = (num(self, 0.0), num(self, 1.0));
            let x = math(self, MathOp::Maximum, x, zero)?;
            let x = math(self, MathOp::Minimum, x, one)?;
            let root = math(self, MathOp::Sqrt, x, zero)?;
            let blend = math(self, MathOp::Sqrt, root, zero)?;
            let near = {
                let b = num(self, fit.b);
                let bx = math(self, MathOp::Multiply, b, x)?;
                let angle = math(self, MathOp::Arctangent, bx, zero)?;
                power(self, angle, fit.c)?
            };
            let far = {
                let e = num(self, fit.e);
                let ex = math(self, MathOp::Multiply, e, x)?;
                let angle = math(self, MathOp::Arctangent, ex, zero)?;
                power(self, angle, fit.f)?
            };
            // (1 - blend) a near + blend d far, in that order.
            let rest = math(self, MathOp::Subtract, one, blend)?;
            let a = num(self, fit.a);
            let first = math(self, MathOp::Multiply, rest, a)?;
            let first = math(self, MathOp::Multiply, first, near)?;
            let d = num(self, fit.d);
            let second = math(self, MathOp::Multiply, blend, d)?;
            let second = math(self, MathOp::Multiply, second, far)?;
            let alpha = math(self, MathOp::Add, first, second)?;
            let top = num(self, 0.999_999);
            let alpha = math(self, MathOp::Maximum, alpha, zero)?;
            channels.push(math(self, MathOp::Minimum, alpha, top)?);
        }
        let (d, _) = self.push(OP_COMBINE_XYZ, 0, channels, false)?;
        Ok(Operand { source: Source::Virtual(d), mode: MODE_AS_IS })
    }

    /// A seed as a constant: its two sixteen-bit halves, each exact as a
    /// number.
    fn seed(&mut self, seed: u32) -> Operand {
        self.constant([(seed & 0xFFFF) as f32, (seed >> 16) as f32, 0.0, 0.0])
    }

    /// A fractal of noise at `point` times `scale` (`noise.rs`'s fbm 0,
    /// turbulence 1, ridged 2), its answer brought to [0, 1] where `unit`.
    fn fractal(&mut self, kind: u32, point: Operand, scale: f32, fractal: Fractal, seed: u32, unit: bool) -> Result<Operand, Refusal> {
        let shape = self.constant([scale, fractal.lacunarity, fractal.gain, 0.0]);
        let seed = self.seed(seed);
        let (d, _) = self.push(OP_PROCEDURAL, settings::fractal(kind, fractal.basis, unit, fractal.octaves), vec![point, shape, seed], false)?;
        Ok(Operand { source: Source::Virtual(d), mode: MODE_AS_IS })
    }

    /// Worley's cells at `point` times `scale`.
    fn worley(&mut self, point: Operand, scale: f32, metric: Metric, seed: u32) -> Result<Operand, Refusal> {
        let s = self.seed(seed);
        let k = self.constant([scale; 4]);
        let (d, _) = self.push(OP_PROCEDURAL, settings::worley(metric), vec![point, s, k], false)?;
        Ok(Operand { source: Source::Virtual(d), mode: MODE_AS_IS })
    }

    /// A solid pattern's point (a mapping's on its plane z = 0) times
    /// `scale`, moved by `offset` where given.
    fn solid_point(&mut self, point: Operand, mapped: bool, scale: f32, offset: Option<[f32; 3]>) -> Result<Operand, Refusal> {
        let [x, y, z] = offset.unwrap_or([0.0; 3]);
        let c = self.constant([scale, x, y, z]);
        let stage = offset.is_some() as u32;
        let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_POINT, stage, Axis::Y, mapped), vec![point, c], false)?;
        Ok(Operand { source: Source::Virtual(d), mode: MODE_AS_IS })
    }

    /// A Tequila procedural at `point` (the part's own, or a mapping's u,
    /// v where `mapped`): its instructions, and its value.
    fn procedural(&mut self, procedural: &Procedural, seed: u32, point: Operand, mapped: bool) -> Result<Held, Refusal> {
        let number = |d: usize| Self::virtual_held(d, Ty::Float, MODE_AS_IS);
        let at = |d: usize| Operand { source: Source::Virtual(d), mode: MODE_AS_IS };
        match *procedural {
            Procedural::Scratches { frequency, width, density, spread } => {
                let c = self.constant([frequency.max(1e-4), width.max(1e-4), density.clamp(0.0, 1.0), spread.clamp(0.0, 0.5)]);
                let s = self.seed(seed);
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_SCRATCHES, 0, Axis::Y, mapped), vec![point, c, s], false)?;
                Ok(number(d))
            }
            Procedural::BrushedRadial { axis, frequency, stretch } => {
                let c = self.constant([frequency.max(1e-4), stretch.max(1e-3), 0.0, 0.0]);
                let (q, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_BRUSHED_RADIAL, 0, axis, mapped), vec![point, c], false)?;
                // Perlin noise: one octave of fBm, bit for bit.
                let one = Fractal { octaves: 1, ..Fractal::default() };
                let n = self.fractal(0, at(q), 1.0, one, seed, true)?;
                Ok(Held { operand: n, ty: Ty::Float })
            }
            Procedural::Leather { frequency, crack_width, wrinkle } => {
                let c = self.constant([frequency.max(1e-4), 0.0, 0.0, 0.0]);
                let (q, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_LEATHER, 0, Axis::Y, mapped), vec![point, c], false)?;
                let cells = self.worley(at(q), 1.0, Metric::Euclidean, seed)?;
                let fine = self.fractal(0, at(q), 6.0, Fractal { octaves: 3, ..Fractal::default() }, seed ^ 0x6a09_e667, true)?;
                let c = self.constant([crack_width, wrinkle.clamp(0.0, 1.0), 0.0, 0.0]);
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_LEATHER, 1, Axis::Y, mapped), vec![point, cells, fine, c], false)?;
                Ok(number(d))
            }
            Procedural::Noise { fractal, frequency } => {
                let q = self.solid_point(point, mapped, frequency.max(1e-4), None)?;
                let n = self.fractal(0, q, 1.0, fractal, seed, true)?;
                Ok(Held { operand: n, ty: Ty::Float })
            }
            // Ridged noise is in [0, 1] already.
            Procedural::Ridged { fractal, frequency } => {
                let q = self.solid_point(point, mapped, frequency.max(1e-4), None)?;
                let n = self.fractal(2, q, 1.0, fractal, seed, false)?;
                Ok(Held { operand: n, ty: Ty::Float })
            }
            Procedural::NoiseTexture { basis, frequency, contrast, bias } => {
                let q = self.solid_point(point, mapped, frequency.max(1e-4), None)?;
                let single = Fractal { octaves: 1, basis, ..Fractal::default() };
                let n = self.fractal(0, q, 1.0, single, seed, true)?;
                let c = self.constant([contrast.max(0.0), bias, 0.0, 0.0]);
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_NOISE_TEXTURE, 0, Axis::Y, mapped), vec![point, n, c], false)?;
                Ok(number(d))
            }
            Procedural::Cellular { metric, output, frequency } => {
                let q = self.solid_point(point, mapped, frequency.max(1e-4), None)?;
                let cells = self.worley(q, 1.0, metric, seed)?;
                let which = match output {
                    CellOutput::Distance => 0,
                    CellOutput::Edges => 1,
                    CellOutput::Id => 2,
                };
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_CELLULAR, which, Axis::Y, mapped), vec![point, cells], false)?;
                Ok(number(d))
            }
            Procedural::Brushed { frequency, stretch } => {
                let c = self.constant([frequency.max(1e-4), stretch.max(1e-3), 0.0, 0.0]);
                let (q, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_BRUSHED, 0, Axis::Y, mapped), vec![point, c], false)?;
                let one = Fractal { octaves: 1, ..Fractal::default() };
                let n = self.fractal(0, at(q), 1.0, one, seed, true)?;
                Ok(Held { operand: n, ty: Ty::Float })
            }
            Procedural::Marble { axis, frequency, distortion, fractal } => {
                let q = self.solid_point(point, mapped, frequency / 3.0, None)?;
                let t = self.fractal(1, q, 1.0, fractal, seed, false)?;
                let c = self.constant([frequency, distortion, 0.0, 0.0]);
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_MARBLE, 0, axis, mapped), vec![point, t, c], false)?;
                Ok(number(d))
            }
            Procedural::Wood { axis, frequency, distortion, grain, fractal } => {
                let q = self.solid_point(point, mapped, frequency / 8.0, None)?;
                let wander = self.fractal(0, q, 1.0, fractal, seed, false)?;
                let c = self.constant([frequency, distortion, grain, 0.0]);
                let (s, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_WOOD, 0, axis, mapped), vec![point, c], false)?;
                let one = Fractal { octaves: 1, ..Fractal::default() };
                let streak = self.fractal(0, at(s), 1.0, one, seed ^ 0x51a4_0f37, true)?;
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_WOOD, 1, axis, mapped), vec![point, c, wander, streak], false)?;
                Ok(number(d))
            }
            Procedural::Spots { frequency, coverage, variance, softness } => {
                let q = self.solid_point(point, mapped, frequency.max(1e-4), None)?;
                let cells = self.worley(q, 1.0, Metric::Euclidean, seed)?;
                let c = self.constant([coverage.clamp(0.0, 1.0) * 0.8, variance.clamp(0.0, 1.0), softness.clamp(0.0, 1.0), 0.0]);
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_SPOTS, 0, Axis::Y, mapped), vec![point, cells, c], false)?;
                Ok(number(d))
            }
            Procedural::Granite { frequency, speckle, fine } => {
                let q = self.solid_point(point, mapped, frequency.max(1e-4), None)?;
                let large = self.worley(q, 1.0, Metric::Euclidean, seed)?;
                let small = self.worley(q, 2.7, Metric::Euclidean, seed ^ 0x3c6e_f372)?;
                let grain = self.fractal(0, q, 9.0, Fractal { octaves: 2, ..Fractal::default() }, seed ^ 0x2545_f491, true)?;
                let flecks = self.worley(q, 5.3, Metric::Euclidean, seed ^ 0x9e37_79b9)?;
                let half = speckle.clamp(0.0, 1.0) * 0.5;
                let c = self.constant([fine.clamp(0.0, 1.0), half, 1.0 - half, 0.0]);
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_GRANITE, 0, Axis::Y, mapped), vec![point, large, small, grain, flecks, c], false)?;
                Ok(number(d))
            }
            Procedural::Camouflage { frequency, layers } => {
                let layers = layers.clamp(2, 5);
                let mut operands = vec![point];
                for layer in 0..layers {
                    let scale = frequency.max(1e-4) * (1.0 + layer as f32 * 0.7);
                    let offset = [layer as f32 * 17.3, 0.0, layer as f32 * 9.1];
                    let q = self.solid_point(point, mapped, scale, Some(offset))?;
                    let n = self.fractal(0, q, 1.0, Fractal { octaves: 3, ..Fractal::default() }, seed.wrapping_add(layer * 0x2f6b), false)?;
                    operands.push(n);
                }
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_CAMOUFLAGE, layers, Axis::Y, mapped), operands, false)?;
                Ok(number(d))
            }
            Procedural::Contour { axis, frequency, width, softness, distortion } => {
                let bend = if distortion != 0.0 {
                    let q = self.solid_point(point, mapped, frequency.max(1e-4), None)?;
                    self.fractal(0, q, 0.3, Fractal { octaves: 3, ..Fractal::default() }, seed, false)?
                } else {
                    self.constant([0.0; 4])
                };
                let half = width.clamp(0.0, 1.0) * 0.5;
                let soft = softness.clamp(0.0, 1.0) * 0.5 + 1e-4;
                let c = self.constant([frequency, distortion, half, half + soft]);
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_CONTOUR, 0, axis, mapped), vec![point, bend, c], false)?;
                Ok(number(d))
            }
            Procedural::Weave { pattern, frequency, width, variance } => {
                let which = match pattern {
                    WeavePattern::Plain => 0,
                    WeavePattern::Twill => 1,
                    WeavePattern::Satin => 2,
                };
                let c = self.constant([frequency.max(1e-4), width.clamp(0.0, 1.0) * 0.5, variance.clamp(0.0, 1.0), 0.0]);
                let (ox, oy) = tequila_texture::procedural::phase(0.0, 0.0, seed);
                let o = self.constant([ox, oy, 0.0, 0.0]);
                let s = self.seed(seed);
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_WEAVE, which, Axis::Y, mapped), vec![point, c, o, s], false)?;
                Ok(number(d))
            }
            Procedural::Mesh { shape, frequency, size, softness } => {
                let which = match shape {
                    HoleShape::Round => 0,
                    HoleShape::Square => 1,
                    HoleShape::Hex => 2,
                };
                let radius = size.clamp(0.0, 1.0) * 0.5;
                let soft = softness.clamp(0.0, 1.0) * 0.25 + 1e-4;
                let c = self.constant([frequency.max(1e-4), radius, soft, 0.0]);
                let (ox, oy) = tequila_texture::procedural::phase(0.0, 0.0, seed);
                let o = self.constant([ox, oy, 0.0, 0.0]);
                let s = self.seed(seed);
                let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_MESH, which, Axis::Y, mapped), vec![point, c, o, s], false)?;
                Ok(number(d))
            }
            ref wear if wear.is_wear() => self.wear(wear, seed, point, mapped),
            ref other => Err(Refusal::Procedural(other.label())),
        }
    }

    /// Scratches (`wear.wgsl`'s `wr_scratches`): the point, its normal and
    /// footprint (a flat face through a mapping: up, none), and the pattern's
    /// numbers clamped as `Scratches` clamps them.
    fn wear_scratches(&mut self, s: &tequila_texture::wear::Scratches, seed: u32, point: Operand, mapped: bool) -> Result<Held, Refusal> {
        use tequila_texture::wear::ScratchDirection;
        let (normal, footprint) = if mapped {
            (self.constant([0.0, 0.0, 1.0, 0.0]), self.constant([0.0; 4]))
        } else {
            let (n, _) = self.push(OP_INPUT, point_input_code(PointInput::ObjectNormal), Vec::new(), false)?;
            let (f, _) = self.push(OP_INPUT, INPUT_FOOTPRINT, Vec::new(), false)?;
            (Operand { source: Source::Virtual(n), mode: MODE_AS_IS }, Operand { source: Source::Virtual(f), mode: MODE_AS_IS })
        };
        let c1 = self.constant([s.frequency.max(1e-4), s.density.clamp(0.0, 1.0), s.half_length(), s.length_variation.clamp(0.0, 1.0)]);
        let c2 = self.constant([s.width.max(1e-5), s.taper.clamp(0.0, 0.95), s.fade.clamp(0.02, 1.0), s.bend.clamp(0.0, 1.0) * 1.6]);
        let c3 = self.constant([s.wobble.clamp(0.0, 1.0), s.spread.clamp(0.0, 1.0), s.depth_variation.clamp(0.0, 1.0), s.layers_drawn() as f32]);
        let [m0, m1, m2] = s.layer_means();
        let means = self.constant([m0, m1, m2, 0.0]);
        let seed = self.seed(seed);
        let direction = match s.direction {
            ScratchDirection::Random => 0,
            ScratchDirection::AlongX => 1,
            ScratchDirection::AlongY => 2,
            ScratchDirection::AlongZ => 3,
            ScratchDirection::Swirl => 4,
        };
        let (d, _) = self.push(OP_PROCEDURAL, settings::procedural_stage(PATTERN_WEAR_SCRATCHES, direction, Axis::Y, mapped), vec![point, normal, footprint, c1, c2, c3, means, seed], false)?;
        Ok(Self::virtual_held(d, Ty::Float, MODE_AS_IS))
    }

    /// A wear pattern (`tequila_texture::wear`): its one formula, built as
    /// the card's own Math, Vector Math, Map Range and noise instructions,
    /// as the Cycles translation builds it as nodes ([`WearOps`]).
    fn wear(&mut self, procedural: &Procedural, seed: u32, point: Operand, mapped: bool) -> Result<Held, Refusal> {
        // Scratches in the kernel's own code (`wear.wgsl`): built of
        // instructions they took some 3,000 words a layer, eight cells of a
        // long formula with nothing skipped, and rendered 5 to 40 times
        // slower on the card than on the processor (docs/07 §2.6, item 4).
        if let Procedural::WearScratches(s) = procedural {
            return self.wear_scratches(s, seed, point, mapped);
        }
        let mut ops = WearOps { b: self, point, mapped, failed: None, inputs: [None; 5] };
        let value = match procedural {
            Procedural::Dust(d) => wear::dust(&mut ops, d, seed),
            Procedural::Fingerprints(f) => wear::fingerprints(&mut ops, f, seed),
            Procedural::Scuffs(s) => wear::scuffs(&mut ops, s, seed),
            Procedural::EdgeWear(e) => wear::edge_wear(&mut ops, e, seed),
            other => return Err(Refusal::Procedural(other.label())),
        };
        match ops.failed {
            Some(why) => Err(why),
            None => Ok(Held { operand: value, ty: Ty::Float }),
        }
    }

    /// One node, for the outputs read of it.
    fn apply(&mut self, kind: &NodeKind, args: &[Register], outputs: &[(Register, u8)]) -> Result<(), Refusal> {
        let operands = self.arguments(kind, args)?;
        let out_ty = |index: u8| kind.output_type_at(index).map_or(Ty::Float, ty_of);
        let wants = |index: u8| outputs.iter().any(|(_, o)| *o == index);
        match kind {
            NodeKind::Node(node) => self.apply_node(node, operands, outputs, &out_ty, &wants),
            NodeKind::Mix | NodeKind::Multiply | NodeKind::Add | NodeKind::Invert | NodeKind::Remap { .. } | NodeKind::Clamp { .. } | NodeKind::Channel { .. } | NodeKind::Bump { .. } => {
                let mut operands = operands;
                let which = match kind {
                    NodeKind::Mix => LEGACY_MIX,
                    NodeKind::Multiply => LEGACY_MULTIPLY,
                    NodeKind::Add => LEGACY_ADD,
                    NodeKind::Invert => LEGACY_INVERT,
                    NodeKind::Remap { from, to } => {
                        operands.truncate(1);
                        let c = self.constant([from.x, from.y, to.x, to.y]);
                        operands.push(c);
                        LEGACY_REMAP
                    }
                    NodeKind::Clamp { low, high } => {
                        operands.truncate(1);
                        let c = self.constant([*low, *high, 0.0, 0.0]);
                        operands.push(c);
                        LEGACY_CLAMP
                    }
                    NodeKind::Channel { channel } => {
                        operands.truncate(1);
                        LEGACY_CHANNEL | (*channel as u32) << 4
                    }
                    NodeKind::Bump { depth } => {
                        operands.truncate(1);
                        let c = self.constant([*depth; 4]);
                        operands.push(c);
                        LEGACY_BUMP
                    }
                    _ => unreachable!(),
                };
                // Every argument the node has, padded as the processor pads
                // a short list: Float(0).
                let wanted = match kind {
                    NodeKind::Mix => 3,
                    NodeKind::Multiply | NodeKind::Add => 2,
                    _ => operands.len(),
                };
                while operands.len() < wanted {
                    let zero = self.constant([0.0; 4]);
                    operands.push(zero);
                }
                let (d, _) = self.push(OP_LEGACY, which, operands, false)?;
                self.define(outputs[0].0, Self::virtual_held(d, out_ty(0), MODE_AS_IS))
            }
            NodeKind::Gradient { gradient } => {
                let mut operands = operands;
                operands.truncate(1);
                for stop in gradient.stops() {
                    let c = self.constant([stop.color.r, stop.color.g, stop.color.b, stop.at]);
                    operands.push(c);
                }
                let (d, _) = self.push(OP_GRADIENT, settings::gradient(gradient.interpolation(), gradient.stops().len()), operands, false)?;
                self.define(outputs[0].0, Self::virtual_held(d, Ty::Color, MODE_AS_IS))
            }
            other => Err(Refusal::Node(other.label())),
        }
    }

    fn apply_node(
        &mut self,
        node: &ShaderNode,
        mut operands: Vec<Operand>,
        outputs: &[(Register, u8)],
        out_ty: &dyn Fn(u8) -> Ty,
        wants: &dyn Fn(u8) -> bool,
    ) -> Result<(), Refusal> {
        // Every input the node has: a short argument list reads Float(0)
        // past its end, as `shade` pads it.
        let count = node.inputs().len();
        while operands.len() < count {
            let zero = self.constant([0.0; 4]);
            operands.push(zero);
        }
        // An instruction writing one register, each output read as it is.
        let single = |b: &mut Self, op: u32, settings: u32, operands: Vec<Operand>| -> Result<(), Refusal> {
            let (d, _) = b.push(op, settings, operands, false)?;
            for (register, output) in outputs {
                b.define(*register, Self::virtual_held(d, out_ty(*output), MODE_AS_IS))?;
            }
            Ok(())
        };
        match *node {
            ShaderNode::Math { op, clamp } => single(self, OP_MATH, settings::math(op, clamp), operands),
            ShaderNode::VectorMath { op } => single(self, OP_VECTOR_MATH, vector_math_code(op), operands),
            ShaderNode::MapRange { kind, clamp } => single(self, OP_MAP_RANGE, settings::map_range(kind, clamp), operands),
            ShaderNode::Mix { data, blend, clamp_factor, clamp_result } => {
                single(self, OP_MIX, settings::mix(data, blend, clamp_factor, clamp_result), operands)
            }
            ShaderNode::Mapping { kind } => single(self, OP_MAPPING, mapping_code(kind), operands),
            ShaderNode::CombineXyz => single(self, OP_COMBINE_XYZ, 0, operands),
            ShaderNode::Clamp { range } => single(self, OP_CLAMP, range as u32, operands),
            ShaderNode::CombineColor { model } => single(self, OP_COMBINE_COLOR, model_code(model), operands),
            ShaderNode::HueSaturationValue => single(self, OP_HSV, 0, operands),
            ShaderNode::BrightContrast => single(self, OP_BRIGHT_CONTRAST, 0, operands),
            ShaderNode::Gamma => single(self, OP_GAMMA, 0, operands),
            ShaderNode::InvertColor => single(self, OP_INVERT_COLOR, 0, operands),
            ShaderNode::Fresnel => single(self, OP_FRESNEL, 0, operands),
            // Fac and Color as one: the Fac in lane 0 of the colour, or in
            // every lane when only it is read.
            ShaderNode::Checker | ShaderNode::GradientTexture { .. } => {
                let (op, s) = match *node {
                    ShaderNode::GradientTexture { kind } => (OP_GRADIENT_TEXTURE, gradient_kind_code(kind)),
                    _ => (OP_CHECKER, 0),
                };
                // Color output 0, Fac output 1: the colour in xyz, the Fac in w.
                let (d, _) = self.push(op, s, operands, false)?;
                for (register, output) in outputs {
                    let held = if *output == 0 { Self::virtual_held(d, Ty::Color, MODE_AS_IS) } else { Self::virtual_held(d, Ty::Float, MODE_LANE0 + 3) };
                    self.define(*register, held)?;
                }
                Ok(())
            }
            ShaderNode::Noise { dims, fractal, normalize } => {
                let colour = wants(1);
                let (d, _) = self.push(OP_NOISE, settings::noise(dims, fractal, normalize, colour), operands, false)?;
                for (register, output) in outputs {
                    let held = match (*output, colour) {
                        (0, true) => Self::virtual_held(d, Ty::Float, MODE_LANE0),
                        (0, false) => Self::virtual_held(d, Ty::Float, MODE_AS_IS),
                        _ => Self::virtual_held(d, Ty::Color, MODE_AS_IS),
                    };
                    self.define(*register, held)?;
                }
                Ok(())
            }
            ShaderNode::WhiteNoise { dims } => {
                let colour = wants(1);
                let (d, _) = self.push(OP_WHITE_NOISE, settings::white_noise(dims, colour), operands, false)?;
                for (register, output) in outputs {
                    let held = match (*output, colour) {
                        (0, true) => Self::virtual_held(d, Ty::Float, MODE_LANE0),
                        (0, false) => Self::virtual_held(d, Ty::Float, MODE_AS_IS),
                        _ => Self::virtual_held(d, Ty::Color, MODE_AS_IS),
                    };
                    self.define(*register, held)?;
                }
                Ok(())
            }
            // The colour and the distance (or radius) in one register, the
            // position and W in a second where they are read.
            ShaderNode::Voronoi { dims, feature, metric, normalize } => {
                let single_output = matches!(feature, VoronoiFeature::DistanceToEdge | VoronoiFeature::NSphereRadius);
                let colour = !single_output && wants(1);
                let position = !single_output && (wants(2) || wants(3));
                let (d, d2) = self.push(OP_VORONOI, settings::voronoi(dims, feature, metric, normalize, colour), operands, position)?;
                for (register, output) in outputs {
                    let held = match (*output, single_output) {
                        (_, true) | (0, false) => Self::virtual_held(d, Ty::Float, MODE_LANE0 + 3),
                        (1, false) => Self::virtual_held(d, Ty::Color, MODE_AS_IS),
                        (2, false) => Self::virtual_held(d2.expect("a position register"), Ty::Vector, MODE_AS_IS),
                        _ => Self::virtual_held(d2.expect("a position register"), Ty::Float, MODE_LANE0 + 3),
                    };
                    self.define(*register, held)?;
                }
                Ok(())
            }
            // Its point, the Noise Texture's 3D fBM there at the detail
            // scale (what its distortion reads), and its value: Color (the
            // value in three lanes) and Fac from one register.
            ShaderNode::Wave { kind, direction, profile } => {
                // Stage 1's lowering ran no Wave.
                if matches!(self.pictures, Pictures::Unknown) {
                    return Err(Refusal::Node(node.label()));
                }
                // The fBm unclamped, where the Noise Texture's clamps its
                // detail to 0-15 and its roughness to no less than 0: a
                // constant outside those is refused rather than read
                // otherwise.
                let outside = |o: &Operand, ok: &dyn Fn(f32) -> bool| match o.source {
                    Source::Constant(c) => !ok(self.constants[c as usize][0]),
                    Source::Virtual(_) => false,
                };
                let undistorted = matches!(operands[2].source, Source::Constant(c) if self.constants[c as usize][0] == 0.0);
                if !undistorted && (outside(&operands[3], &|d| (0.0..=15.0).contains(&d)) || outside(&operands[5], &|r| r >= 0.0)) {
                    return Err(Refusal::Instruction("a Wave Texture's detail outside 0 to 15, or its roughness below 0"));
                }
                let (p, _) = self.push(OP_WAVE, settings::wave(kind, direction, profile, false), vec![operands[0], operands[1]], false)?;
                let at = Operand { source: Source::Virtual(p), mode: MODE_AS_IS };
                let zero = self.constant([0.0; 4]);
                let two = self.constant([2.0; 4]);
                let one = self.constant([1.0; 4]);
                let noise = vec![at, zero, operands[4], operands[3], operands[5], two, zero, one, zero];
                let (n, _) = self.push(OP_NOISE, settings::noise(3, FractalKind::Fbm, true, false), noise, false)?;
                let fbm = Operand { source: Source::Virtual(n), mode: MODE_AS_IS };
                let (d, _) = self.push(OP_WAVE, settings::wave(kind, direction, profile, true), vec![at, fbm, operands[2], operands[6]], false)?;
                for (register, output) in outputs {
                    let ty = if *output == 0 { Ty::Color } else { Ty::Float };
                    self.define(*register, Self::virtual_held(d, ty, MODE_AS_IS))?;
                }
                Ok(())
            }
            // Value, Phase and Intensity in the first three lanes.
            ShaderNode::Gabor { kind } => {
                // Stage 1's lowering ran no Gabor.
                if matches!(self.pictures, Pictures::Unknown) {
                    return Err(Refusal::Node(node.label()));
                }
                let mut operands = operands;
                operands.truncate(6);
                let normalization = self.constant([gabor_normalization(kind); 4]);
                operands.push(normalization);
                let (d, _) = self.push(OP_GABOR, (kind == GaborKind::Space) as u32, operands, false)?;
                for (register, output) in outputs {
                    self.define(*register, Self::virtual_held(d, Ty::Float, MODE_LANE0 + (*output).min(2) as u32))?;
                }
                Ok(())
            }
            ShaderNode::LayerWeight => {
                let (d, _) = self.push(OP_LAYER_WEIGHT, 0, operands, false)?;
                for (register, output) in outputs {
                    self.define(*register, Self::virtual_held(d, Ty::Float, MODE_LANE0 + *output as u32))?;
                }
                Ok(())
            }
            // No instruction: each reader reads its lane of the vector.
            ShaderNode::SeparateXyz | ShaderNode::SeparateColor { model: ColorModel::Rgb } => {
                let source = Held { operand: operands[0], ty: Ty::Vector };
                for (register, output) in outputs {
                    let lane = source.lane((*output).min(2) as u32);
                    self.define(*register, Held { operand: lane, ty: Ty::Float })?;
                }
                Ok(())
            }
            ShaderNode::SeparateColor { model } => {
                let (d, _) = self.push(OP_SEPARATE_COLOR, model_code(model), operands, false)?;
                for (register, output) in outputs {
                    self.define(*register, Self::virtual_held(d, Ty::Float, MODE_LANE0 + (*output).min(2) as u32))?;
                }
                Ok(())
            }
            ref other => Err(Refusal::Node(other.label())),
        }
    }
}

/// Where in `GpuMaterial` a parameter the card's stack reads is, as a float
/// offset, and whether it is a colour (three floats).
pub fn material_slot(param: Param) -> Option<(u32, bool)> {
    use crate::material::GpuMaterial as M;
    use std::mem::offset_of;
    let at = |offset: usize| (offset / 4) as u32;
    Some(match param {
        Param::BaseWeight => (at(offset_of!(M, base_weight)), false),
        Param::BaseColor => (at(offset_of!(M, base_color)), true),
        Param::BaseMetalness => (at(offset_of!(M, base_metalness)), false),
        Param::DiffuseRoughness => (at(offset_of!(M, base_diffuse_roughness)), false),
        Param::SpecularWeight => (at(offset_of!(M, specular_weight)), false),
        Param::SpecularColor => (at(offset_of!(M, specular_color)), true),
        Param::SpecularRoughness => (at(offset_of!(M, specular_roughness)), false),
        Param::SpecularIor => (at(offset_of!(M, specular_ior)), false),
        Param::Anisotropy => (at(offset_of!(M, specular_roughness_anisotropy)), false),
        Param::AnisotropyRotation => (at(offset_of!(M, specular_rotation)), false),
        Param::CoatWeight => (at(offset_of!(M, coat_weight)), false),
        Param::CoatColor => (at(offset_of!(M, coat_color)), true),
        Param::CoatRoughness => (at(offset_of!(M, coat_roughness)), false),
        Param::CoatIor => (at(offset_of!(M, coat_ior)), false),
        Param::CoatDarkening => (at(offset_of!(M, coat_darkening)), false),
        Param::FuzzWeight => (at(offset_of!(M, fuzz_weight)), false),
        Param::FuzzColor => (at(offset_of!(M, fuzz_color)), true),
        Param::FuzzRoughness => (at(offset_of!(M, fuzz_roughness)), false),
        Param::Occlusion => (at(offset_of!(M, geometry_occlusion)), false),
        // The glow, which the integrator reads at a hit: the colour in the
        // first three floats, the luminance in the fourth.
        Param::EmissionColor => (at(offset_of!(M, emission_color)), true),
        Param::EmissionLuminance => (at(offset_of!(M, emission_color)) + 3, false),
        // The cutout's opacity, which the integrator reads at a hit and at
        // every crossing.
        Param::Opacity => (at(offset_of!(M, geometry_opacity)), false),
        // How much of the light the surface lets through, which the stack
        // reads at a hit: the transmission colour's fourth float (the
        // write-back's last). A medium's boundary and the clear glass a
        // shadow ray passes stay the scene's own material's, as the
        // processor keeps them (`is_boundary`, `Pane::of_program`).
        Param::TransmissionWeight => (at(offset_of!(M, transmission_color)) + 3, false),
        _ => return None,
    })
}

/// How a material's surface is bumped, as `BumpSource::of` decides.
enum Bump {
    None,
    /// By the height in this parameter.
    Height(Param),
    /// By a normal map through the UVs: its texel the Bump's register.
    NormalUv,
    /// By a normal map laid down by a projection of its own.
    NormalProjected { pyramid: u32, mapping: Mapping },
}

/// How `program` bumps its surface, as `BumpSource::of` decides: the Bump's
/// height, else a Displacement's with no detail to displace by; but a Bump
/// a picture drives is a normal map where the picture is one, and bumps
/// nothing where it is not loaded.
fn bump_of(program: &CompiledGraph, pictures: Pictures) -> Bump {
    let register = |wanted: Param| program.driven.iter().find(|(p, _)| *p == wanted).map(|(_, r)| *r);
    if let Some(register) = register(Param::Bump) {
        // The last instruction to write the register is what reaches the
        // socket; none, and nothing does.
        let Some(writer) = program.instructions.iter().rev().find(|i| i.destination() == register) else {
            return Bump::None;
        };
        if let (Instruction::Sample { texture, mapping, .. }, Pictures::On(pictures)) = (writer, pictures) {
            match pictures.texture(*texture) {
                Some(card) if card.normal && mapping.projection != Projection::Uv => {
                    return Bump::NormalProjected { pyramid: card.colour, mapping: **mapping };
                }
                Some(card) if card.normal => return Bump::NormalUv,
                Some(_) => {}
                None => return Bump::None,
            }
        }
        Bump::Height(Param::Bump)
    } else if register(Param::Displacement).is_some() && program.constants.displacement_detail <= 0.0 {
        Bump::Height(Param::Displacement)
    } else {
        Bump::None
    }
}

/// Whether a label prints anywhere (`shade.rs`).
pub fn prints(label: &Decal) -> bool {
    label.enabled && label.opacity > 0.0
}

/// `program`'s labels that print, from the bottom up, with their pictures:
/// one whose picture is not loaded is not there (`shade.rs`).
fn labels_of<'a>(program: &'a CompiledGraph, pictures: Pictures) -> Result<Vec<(&'a Decal, CardLabel)>, Refusal> {
    let printed: Vec<&Decal> = program.decals.iter().filter(|label| prints(label)).collect();
    match pictures {
        _ if printed.is_empty() => Ok(Vec::new()),
        Pictures::On(pictures) => Ok(printed.into_iter().filter_map(|label| Some((label, pictures.label(label.texture)?))).collect()),
        Pictures::Unknown => Err(Refusal::Instruction("a label's picture")),
        Pictures::TooLarge { bytes, limit } => Err(Refusal::PicturesTooLarge { bytes, limit }),
    }
}

/// `program` lowered for the card: `Ok(None)` where the processor's `shade`
/// takes its fast path and the material is its constants, `Err` where the
/// card cannot run it. With no pictures to read, as stage 1 lowered it: no
/// image textures, no projections.
pub fn lower(program: &CompiledGraph) -> Result<Option<CardProgram>, Refusal> {
    lower_with(program, Pictures::Unknown)
}

/// [`lower`], reading the scene's `pictures`.
pub fn lower_with(program: &CompiledGraph, pictures: Pictures) -> Result<Option<CardProgram>, Refusal> {
    let own = lower_surface(program, program, pictures)?;
    let Some(layer) = &program.layer else { return Ok(own) };
    let mut card = own.unwrap_or_else(CardProgram::nothing);
    card.layer = Some(Box::new(lower_layer(layer, program, pictures)?));
    Ok(Some(card))
}

/// What `own`, or a surface it is mixed with, is mixed with by `layer`.
fn lower_layer(layer: &CompiledLayer, own: &CompiledGraph, pictures: Pictures) -> Result<CardLayer, Refusal> {
    let factor = if layer.add { None } else { lower_surface(&layer.factor, &layer.factor, pictures)? };
    let mut program = lower_surface(&layer.shader, own, pictures)?.unwrap_or_else(CardProgram::nothing);
    if let Some(next) = &layer.shader.layer {
        program.layer = Some(Box::new(lower_layer(next, own, pictures)?));
    }
    Ok(CardLayer { factor, share: if layer.add { 0.5 } else { layer.factor.constants.geometry_opacity.clamp(0.0, 1.0) }, add: layer.add, constants: layer.shader.constants.clone(), program })
}

/// One surface's program: `program`, bumped by `own`'s height or normal
/// map - `program` itself, or the material's own surface where `program` is
/// one it is mixed with, whichever a path sees being bumped by it
/// (integrator.rs). The material's labels are printed on its own surface
/// alone, but the Labels pass keeps them wherever a path meets the
/// material: a surface it is mixed with reads them, and prints nothing.
fn lower_surface(program: &CompiledGraph, own: &CompiledGraph, pictures: Pictures) -> Result<Option<CardProgram>, Refusal> {
    let mixed_in = !std::ptr::eq(program, own);
    let labels = labels_of(own, pictures)?;
    let shape = bump_of(own, pictures);
    if (program.instructions.is_empty() || program.driven.is_empty()) && labels.is_empty() && (!mixed_in || matches!(shape, Bump::None)) {
        return Ok(None);
    }
    let bump = match shape {
        Bump::Height(param) => Some(param),
        _ => None,
    };
    for (param, _) in &program.driven {
        let read = material_slot(*param).is_some()
            || *param == Param::Tangent
            || Some(*param) == bump
            // A Bump that bumps nothing (its picture not loaded).
            || *param == Param::Bump
            // A displacement with detail moved the geometry when the scene
            // was built, and shades no further; and one of a surface mixed in
            // moves nothing.
            || (*param == Param::Displacement && (mixed_in || program.constants.displacement_detail > 0.0))
            // The subsurface colour, and the walk's albedo made from it.
            || *param == Param::SubsurfaceColor;
        if !read {
            return Err(Refusal::Param(*param));
        }
    }
    let all: Vec<Param> = program.driven.iter().map(|(p, _)| *p).collect();
    let main = program.restricted_to(&all);

    let mut constants = Vec::new();
    // The placement's four first, together where `prog_placed` reads
    // them, outside the pool so nothing else shares them.
    let placement = program.placement.map(|placement| {
        let at = constants.len() as u32;
        let rows = placement.inverse_rows();
        for (row, offset) in rows.iter().zip([placement.offset.x, placement.offset.y, placement.offset.z]) {
            constants.push([row.x, row.y, row.z, offset]);
        }
        constants.push([placement.scale.max(tequila_materials::placement::MIN_SCALE), 0.0, 0.0, 0.0]);
        at
    });
    let mut pooled = HashMap::new();
    let mut builder = Builder { constants: &mut constants, pooled: &mut pooled, pictures, held: HashMap::new(), ops: Vec::new(), virtuals: 0 };
    builder.lower(&main.instructions)?;
    let mut ends: Vec<Operand> = Vec::new();
    let mut writes: Vec<(u32, Operand)> = Vec::new();
    let mut here = None;
    let mut tangent = None;
    for (param, register) in &main.driven {
        let held = builder.held(*register)?;
        if mixed_in && matches!(param, Param::Bump | Param::Displacement) {
            continue;
        }
        if Some(*param) == bump {
            let operand = held.read_as(Ty::Float);
            here = Some(operand);
            ends.push(operand);
        } else if *param == Param::Bump {
            // A normal map's texel, as the colour it is.
            if let Bump::NormalUv = shape {
                here = Some(held.operand);
                ends.push(held.operand);
            }
        } else if *param == Param::Tangent {
            tangent = Some(held.operand);
            ends.push(held.operand);
        } else if *param == Param::SubsurfaceColor {
            let colour = held.read_as(Ty::Color);
            let g = program.constants.subsurface_scatter_anisotropy.clamp(-0.95, 0.95);
            let albedo = builder.walk_albedo_of(colour, &tequila_materials::openpbr::WalkFit::of(g))?;
            writes.push((WRITE_SUBSURFACE_COLOUR, colour));
            writes.push((WRITE_SUBSURFACE_ALBEDO, albedo));
        } else if let Some((offset, colour)) = material_slot(*param) {
            let operand = held.read_as(if colour { Ty::Color } else { Ty::Float });
            writes.push((offset | (colour as u32) << 8, operand));
        }
    }
    // Whether they are on glass is asked of the material's own surface, on
    // which they are printed, for the Labels pass over what it is mixed with.
    let on_glass = tequila_render_core::shade::see_through(own);
    if !labels.is_empty() {
        let mut unprinted = Vec::new();
        builder.print(&labels, on_glass, &program.constants, if mixed_in { &mut unprinted } else { &mut writes })?;
    }
    ends.extend(writes.iter().map(|(_, operand)| *operand));
    // Mixed in, the height here of the material's own surface, or its normal
    // map's texel, worked out after this one's parameters.
    let bumped_by = match shape {
        Bump::Height(param) => Some(param),
        Bump::NormalUv => Some(Param::Bump),
        _ => None,
    };
    if let (true, Some(param)) = (mixed_in, bumped_by) {
        let part = own.restricted_to(&[param]);
        builder.held.clear();
        builder.lower(&part.instructions)?;
        let register = part.driven.iter().find(|(p, _)| *p == param).map(|(_, r)| *r).expect("the bump is driven");
        let held = builder.held(register)?;
        let operand = if bump.is_some() { held.read_as(Ty::Float) } else { held.operand };
        here = Some(operand);
        ends.push(operand);
    }
    // A normal map laid down by a projection: the normal it gives, one more
    // instruction after the program.
    if let Bump::NormalProjected { pyramid, mapping } = &shape {
        let zero = builder.constant([0.0; 4]);
        let (d, _) = builder.texture(TEXTURE_NORMAL, mapping, zero, false, false, *pyramid)?;
        let operand = Operand { source: Source::Virtual(d), mode: MODE_AS_IS };
        here = Some(operand);
        ends.push(operand);
    }
    let (main_words, main_registers, map) = builder.finish(&ends)?;
    let resolve = |o: Operand, map: &[u32]| encode_operand(o, map);

    let mut card = CardProgram {
        main: main_words,
        writes: writes.iter().flat_map(|(slot, o)| [*slot, resolve(*o, &map)]).collect(),
        bump_here: here.map_or(NONE, |o| resolve(o, &map)),
        bump_height: NONE,
        tangent: tangent.map_or(NONE, |o| resolve(o, &map)),
        registers: main_registers,
        normal_map: match shape {
            Bump::NormalUv => PROGRAM_NORMAL_UV,
            Bump::NormalProjected { .. } => PROGRAM_NORMAL_PROJECTED,
            _ => 0,
        },
        placement,
        labels: !labels.is_empty(),
        ..CardProgram::default()
    };

    if let Some(param) = bump {
        let restricted = own.restricted_to(&[param]);
        let mut builder = Builder { constants: &mut constants, pooled: &mut pooled, pictures, held: HashMap::new(), ops: Vec::new(), virtuals: 0 };
        builder.lower(&restricted.instructions)?;
        let register = restricted.driven.iter().find(|(p, _)| *p == param).map(|(_, r)| *r).expect("the bump is driven");
        let height = builder.held(register)?.read_as(Ty::Float);
        let (words, registers, map) = builder.finish(&[height])?;
        card.bump = words;
        card.bump_height = encode_operand(height, &map);
        card.registers = card.registers.max(registers);
    }
    // A mixed-in surface's opacity is no walk's to ask (`ProgramTable::new`).
    if !mixed_in && program.driven.iter().any(|(p, _)| *p == Param::Opacity) {
        let restricted = program.restricted_to(&[Param::Opacity]);
        let mut builder = Builder { constants: &mut constants, pooled: &mut pooled, pictures, held: HashMap::new(), ops: Vec::new(), virtuals: 0 };
        builder.lower(&restricted.instructions)?;
        let register = restricted.driven.iter().find(|(p, _)| *p == Param::Opacity).map(|(_, r)| *r).expect("the opacity is driven");
        let opacity = builder.held(register)?.read_as(Ty::Float);
        let (words, registers, map) = builder.finish(&[opacity])?;
        card.cut = Some((words, encode_operand(opacity, &map)));
        card.registers = card.registers.max(registers);
    }
    if on_glass && !labels.is_empty() {
        if labels.len() > GLASS_LABELS_MOST as usize {
            return Err(Refusal::Instruction("more labels on glass than the card can tell apart"));
        }
        card.glass_labels = Some((constants.len() as u32, labels.len() as u32));
        for (label, picture) in &labels {
            let [scale_offset, turn, [sharpness, ..]] = mapping_constants(&label.mapping);
            let settings = settings::label(label, true, picture.colour_managed, 0);
            constants.extend([scale_offset, turn, [sharpness, label.opacity, settings as f32, picture.pyramid as f32]]);
        }
    }
    card.constants = constants;
    Ok(Some(card))
}

fn encode_operand(o: Operand, map: &[u32]) -> u32 {
    let index = match o.source {
        Source::Virtual(v) => map[v],
        Source::Constant(c) => c | OPERAND_CONSTANT,
    };
    index | o.mode << OPERAND_MODE_SHIFT
}

/// `o` reading the value `same` says is the same.
fn renamed(o: Operand, same: &[usize]) -> Operand {
    match o.source {
        Source::Virtual(v) => Operand { source: Source::Virtual(same[v]), ..o },
        Source::Constant(_) => o,
    }
}

/// `ops` with each that does what one before it did left out, and for every
/// value the one that is the same. A pattern asks for the same distances
/// time and again, laid down plane by plane: over the library, one
/// instruction in six. A label is left alone, which also adds to the Labels
/// pass.
fn shared(ops: &[Op], virtuals: usize) -> (Vec<Op>, Vec<usize>) {
    let mut same: Vec<usize> = (0..virtuals).collect();
    let mut seen: HashMap<(u32, u32, Vec<Operand>), (Option<usize>, Option<usize>)> = HashMap::new();
    let mut once = Vec::with_capacity(ops.len());
    for op in ops {
        let mut op = op.clone();
        for o in &mut op.operands {
            *o = renamed(*o, &same);
        }
        if op.op != OP_LABEL {
            let mut key = (op.op, op.settings, op.operands.clone());
            // A sum, a product, the least and the most of two, whichever way
            // round.
            if op.op == OP_MATH && [MathOp::Add, MathOp::Multiply, MathOp::Minimum, MathOp::Maximum].iter().any(|m| op.settings & 0xFF == math_code(*m)) {
                key.2[..2].sort();
            }
            if let Some((dst, dst2)) = seen.get(&key) {
                for (this, that) in [(op.dst, *dst), (op.dst2, *dst2)] {
                    if let (Some(this), Some(that)) = (this, that) {
                        same[this] = that;
                    }
                }
                continue;
            }
            seen.insert(key, (op.dst, op.dst2));
        }
        once.push(op);
    }
    (once, same)
}

/// The operations with physical registers, allocated by liveness: a
/// register is free once the last operation reading it has read it, which
/// may be the operation writing the next value into it (each reads all its
/// operands before it writes). `ends` are read after the program.
fn encode(ops: &[Op], virtuals: usize, ends: &[Operand]) -> Result<(Vec<u32>, usize, Vec<u32>), Refusal> {
    let mut last = vec![0usize; virtuals];
    for (i, op) in ops.iter().enumerate() {
        for o in &op.operands {
            if let Source::Virtual(v) = o.source {
                last[v] = last[v].max(i);
            }
        }
        for d in op.dst.iter().chain(op.dst2.iter()) {
            // A value never read is free after it is written.
            last[*d] = last[*d].max(i);
        }
    }
    for o in ends {
        if let Source::Virtual(v) = o.source {
            last[v] = usize::MAX;
        }
    }
    let mut map = vec![u32::MAX; virtuals];
    let mut free: Vec<u32> = (0..REGISTERS as u32).rev().collect();
    let mut in_use = 0usize;
    let mut peak = 0usize;
    let mut words = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        // Operands read for the last time here free their registers first.
        let mut freed: Vec<usize> = op
            .operands
            .iter()
            .filter_map(|o| match o.source {
                Source::Virtual(v) if last[v] == i => Some(v),
                _ => None,
            })
            .collect();
        freed.sort();
        freed.dedup();
        for v in freed {
            if map[v] != u32::MAX {
                free.push(map[v]);
                in_use -= 1;
            }
        }
        let mut allocate = |v: usize, free: &mut Vec<u32>, in_use: &mut usize| -> Result<u32, Refusal> {
            let r = free.pop().ok_or(Refusal::Registers(REGISTERS + 1))?;
            map[v] = r;
            *in_use += 1;
            Ok(r)
        };
        let dst = match op.dst {
            Some(v) => allocate(v, &mut free, &mut in_use)?,
            None => 0xFF,
        };
        let dst2 = match op.dst2 {
            Some(v) => allocate(v, &mut free, &mut in_use)?,
            None => 0xFF,
        };
        peak = peak.max(in_use);
        if op.op == OP_CHAIN {
            words.push(op.op | dst << 8 | dst2 << 16 | (op.steps.len() as u32) << 24);
            words.push(encode_operand(op.operands[0], &map));
            for (step, o) in op.steps.iter().zip(&op.operands[1..]) {
                words.push(encode_operand(*o, &map) | step << 16);
            }
        } else {
            words.push(op.op | dst << 8 | dst2 << 16 | (op.operands.len() as u32) << 24);
            words.push(op.settings);
            for o in &op.operands {
                words.push(encode_operand(*o, &map));
            }
        }
        // A value nothing reads is free once written.
        for d in op.dst.iter().chain(op.dst2.iter()) {
            if last[*d] == i {
                free.push(map[*d]);
                in_use -= 1;
            }
        }
    }
    if peak > REGISTERS {
        return Err(Refusal::Registers(peak));
    }
    Ok((words, peak, map))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every parameter a program may write has its case in the write-back,
    /// at the float it is at: one with none would be left as the material
    /// had it.
    #[test]
    fn every_written_parameter_has_its_case() {
        let wgsl = crate::shader::module("program").expect("program.wgsl").replace("\r\n", "\n");
        let body = wgsl.split("fn prog_write_back(").nth(1).and_then(|s| s.split("\n}\n").next()).expect("the write-back");
        let (_, rest) = body.split_once("(slot & 0x100u)").expect("a colour's cases");
        let (colours, numbers) = rest.split_once("} else {").expect("a number's cases");
        let mut written = 0;
        for param in Param::ALL {
            let Some((at, colour)) = material_slot(param) else { continue };
            let case = format!("case {at}u: {{ m.");
            assert!(if colour { colours } else { numbers }.contains(&case), "{param:?}, at float {at}, has no case");
            written += 1;
        }
        assert_eq!(written, colours.matches("case ").count() + numbers.matches("case ").count(), "a case no parameter writes");
    }

    #[test]
    fn opcodes_are_programs_wgsls() {
        let wgsl = crate::shader::module("program").expect("program.wgsl");
        for (name, value) in OPCODES {
            let line = format!("const {name}: u32 = {value}u;");
            assert!(wgsl.contains(&line), "program.wgsl has no `{line}`");
        }
        for (name, value) in STEPS {
            let line = format!("const {name}: u32 = {value}u;");
            assert!(wgsl.contains(&line), "program.wgsl has no `{line}`");
        }
    }

    #[test]
    fn the_procedural_numbers_are_procedural_wgsls() {
        let wgsl = crate::shader::module("procedural").expect("procedural.wgsl");
        for (name, value) in [
            ("TQ_SCRATCHES", PATTERN_SCRATCHES),
            ("TQ_BRUSHED_RADIAL", PATTERN_BRUSHED_RADIAL),
            ("TQ_LEATHER", PATTERN_LEATHER),
            ("TQ_POINT", PATTERN_POINT),
            ("TQ_CELLULAR", PATTERN_CELLULAR),
            ("TQ_MARBLE", PATTERN_MARBLE),
            ("TQ_WOOD", PATTERN_WOOD),
            ("TQ_BRUSHED", PATTERN_BRUSHED),
            ("TQ_NOISE_TEXTURE", PATTERN_NOISE_TEXTURE),
            ("TQ_GRANITE", PATTERN_GRANITE),
            ("TQ_SPOTS", PATTERN_SPOTS),
            ("TQ_CAMOUFLAGE", PATTERN_CAMOUFLAGE),
            ("TQ_CONTOUR", PATTERN_CONTOUR),
            ("TQ_WEAVE", PATTERN_WEAVE),
            ("TQ_MESH", PATTERN_MESH),
            ("TQ_STAGE", PROCEDURAL_STAGE),
            ("TQ_FRACTAL", PROCEDURAL_FRACTAL),
            ("TQ_WORLEY", PROCEDURAL_WORLEY),
        ] {
            let line = format!("const {name}: u32 = {value}u;");
            assert!(wgsl.contains(&line), "procedural.wgsl has no `{line}`");
        }
        let line = format!("const TQ_MAPPED: u32 = 0x{PROCEDURAL_MAPPED:X}u;");
        assert!(wgsl.contains(&line), "procedural.wgsl has no `{line}`");
    }
}

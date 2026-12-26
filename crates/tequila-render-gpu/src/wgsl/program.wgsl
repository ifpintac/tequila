// The material programs (program.rs): one generic loop over every
// material's bytecode, the registers a fixed bank, each node family reached
// from one arm of one switch (docs/07 §7). shade.rs's `shade` is the
// specification: its point inputs, its Apply through nodes.wgsl, its
// write-back into the material.
//#include features
//#include nodes
//#include openpbr
//#include textures
//#include procedural

// Every material's instructions and write-back pairs, their constants, and
// where each material's are (program.rs's GpuProgram). A kernel that runs
// programs binds the first two; the third is the transport's.
@group(0) @binding(11) var<storage, read> program_words: array<u32>;
@group(0) @binding(12) var<storage, read> program_constants: array<vec4<f32>>;

struct GpuProgram {
    main_start: u32,
    main_end: u32,
    bump_start: u32,
    bump_end: u32,
    constants: u32,
    writes_start: u32,
    writes_count: u32,
    bump_here: u32,
    bump_height: u32,
    tangent: u32,
    flags: u32,
    // The first of the material's placement's four constants (program.rs's
    // CardProgram::placement), PROGRAM_NONE where it is not placed.
    placement: u32,
    // The surface it is mixed with, an entry after the scene's materials
    // (program.rs's ProgramTable::layers), PROGRAM_NONE where it is mixed
    // with nothing; the entry of the program whose opacity is the chance a
    // path sees that surface, PROGRAM_NONE where it is `share`.
    layer: u32,
    factor: u32,
    share: f32,
    // Where a see-through surface's labels lie (program.rs's
    // CardProgram::glass_labels): the first constant times 256, and how
    // many labels; PROGRAM_NONE where it wears none.
    labels: u32,
    // The program restricted to the cutout's opacity (program.rs's
    // CardProgram::cut), PROGRAM_NONE without; its one write-back pair after
    // it.
    cut_start: u32,
    cut_end: u32,
};

const PROGRAM_RUNS: u32 = 1u;
const PROGRAM_BUMPS: u32 = 2u;
// A normal map through the UVs, its texel in the register `bump_here`
// names; one laid down by a projection, the normal it gives in the part's
// space there (OP_TEXTURE's normal mode).
const PROGRAM_NORMAL_UV: u32 = 4u;
const PROGRAM_NORMAL_PROJECTED: u32 = 8u;
// It drives what the integrator reads at a hit ahead of the bounce limit
// (the glow, the cutout's opacity); it drives the cutout's opacity.
const PROGRAM_AT_HIT: u32 = 16u;
const PROGRAM_CUTS: u32 = 32u;
// It prints labels.
const PROGRAM_LABELS: u32 = 64u;
// Its layer is added to it rather than mixed with it.
const PROGRAM_ADDS: u32 = 128u;
// It drives the cutout's opacity by instructions prog_run_here has.
const PROGRAM_CUTS_HERE: u32 = 256u;
const PROGRAM_NONE: u32 = 0xFFFFFFFFu;

const OP_INPUT: u32 = 1u;
const OP_MATH: u32 = 2u;
const OP_VECTOR_MATH: u32 = 3u;
const OP_MAP_RANGE: u32 = 4u;
const OP_MIX: u32 = 5u;
const OP_NOISE: u32 = 6u;
const OP_VORONOI: u32 = 7u;
const OP_WHITE_NOISE: u32 = 8u;
const OP_MAPPING: u32 = 9u;
const OP_COMBINE_XYZ: u32 = 10u;
const OP_SEPARATE_COLOR: u32 = 11u;
const OP_GRADIENT: u32 = 12u;
const OP_LEGACY: u32 = 13u;
const OP_LAYER_WEIGHT: u32 = 14u;
const OP_FRESNEL: u32 = 15u;
const OP_CLAMP: u32 = 16u;
const OP_COMBINE_COLOR: u32 = 17u;
const OP_HSV: u32 = 18u;
const OP_BRIGHT_CONTRAST: u32 = 19u;
const OP_GAMMA: u32 = 20u;
const OP_INVERT_COLOR: u32 = 21u;
const OP_CHECKER: u32 = 22u;
const OP_GRADIENT_TEXTURE: u32 = 23u;
const OP_TEXTURE: u32 = 24u;
const OP_PROCEDURAL: u32 = 25u;
const OP_WAVE: u32 = 26u;
const OP_ATTRIBUTE: u32 = 27u;
const OP_GABOR: u32 = 28u;
const OP_POWER: u32 = 29u;
const OP_LABEL: u32 = 30u;
const OP_CHAIN: u32 = 31u;

// What a chain's step does with the number so far, x, and its operand, y
// (program.rs's STEPS): those from STEP_ABS read none.
const STEP_ADD: u32 = 0u;
const STEP_SUB: u32 = 1u;
const STEP_FROM: u32 = 2u;
const STEP_MUL: u32 = 3u;
const STEP_DIV: u32 = 4u;
const STEP_UNDER: u32 = 5u;
const STEP_MIN: u32 = 6u;
const STEP_MAX: u32 = 7u;
const STEP_LESS: u32 = 8u;
const STEP_GREATER: u32 = 9u;
const STEP_ABS: u32 = 10u;
const STEP_FRACT: u32 = 11u;
const STEP_FLOOR: u32 = 12u;
const STEP_SQRT: u32 = 13u;
const STEP_UNIT: u32 = 14u;

// RayKind, as the Light Path node reads it.
const RAY_CAMERA: u32 = 0u;
const RAY_SHADOW: u32 = 1u;
const RAY_DIFFUSE: u32 = 2u;
const RAY_GLOSSY: u32 = 3u;
const RAY_TRANSMISSION: u32 = 4u;

// What the shading point says to the nodes that read it (SurfacePoint and
// its PointWorld): the part's own space, scaled to scene units by `scale`,
// and the world.
struct ProgPoint {
    object: vec3<f32>,
    scale: f32,
    object_normal: vec3<f32>,
    backfacing: f32,
    // Seen from behind the face itself, whichever way the mesh is wound
    // (PointWorld::from_behind).
    from_behind: u32,
    uv: vec2<f32>,
    object_random: f32,
    object_number: f32,
    position: vec3<f32>,
    ray: u32,
    normal: vec3<f32>,
    true_normal: vec3<f32>,
    incoming: vec3<f32>,
    generated: vec3<f32>,
    object_location: vec3<f32>,
    object_color: vec3<f32>,
    // The footprint in the part's own space, and in UV where the surface
    // has UVs to measure it by (SurfacePoint::uv_footprint): what a picture
    // picks its level by.
    footprint: f32,
    uv_footprint: vec2<f32>,
    has_uv_footprint: u32,
    // What the snapshot measured at the mesh's corners, interpolated to the
    // point (SceneSnapshot's curvature_at, occlusion_at, closeness_at,
    // vertex_color_at): the curvature in inverse scene units, the occluded
    // share, the closeness of the nearest other part, the vertex colour in
    // the rendering space.
    curvature: f32,
    occlusion: f32,
    closeness: f32,
    vertex_color: vec3<f32>,
};

// The registers, and the program's first constant.
var<private> prog_regs: array<vec4<f32>, 48>;
var<private> prog_constants: u32;
// The operands of the instruction being run.
var<private> prog_operands: u32;
// The point on the part as it is, wherever its material is placed: what a
// label is printed by (shade.rs).
var<private> prog_part: TexPoint;
// Whether that point is seen from behind its face.
var<private> prog_behind: bool;

fn prog_tex_point(pt: ProgPoint) -> TexPoint {
    return TexPoint(pt.object, pt.object_normal, pt.uv, pt.footprint, pt.scale, pt.uv_footprint, pt.has_uv_footprint != 0u);
}

// Whether a label prints on a face whose normal in the part's space, turned
// to whoever looks, is `normal` (Decal::prints_on; program.rs's
// settings::label): on a see-through part by the face's own (shade.rs's
// printed_face).
fn prog_label_prints(settings: u32, normal: vec3<f32>, behind: bool) -> bool {
    let side = (settings >> 7u) & 3u;
    let turned = behind && (settings & TEX_LABEL_ON_GLASS) != 0u;
    let along = tex_across((settings >> 5u) & 3u, select(normal, -normal, turned)).z;
    return side == 0u || (side == 1u && along > 0.5) || (side == 2u && along < -0.5);
}

// An operand (program.rs): a register or a constant, as it is, one lane in
// every lane, or a colour's luminance in every lane.
fn prog_value(operand: u32) -> vec4<f32> {
    let index = operand & 0xFFFu;
    var v: vec4<f32>;
    if ((operand & 0x1000u) != 0u) {
        v = program_constants[prog_constants + index];
    } else {
        v = prog_regs[index];
    }
    switch (operand >> 13u) & 7u {
        case 1u: { return vec4<f32>(cy_exact(0.2722287 * v.x) + cy_exact(0.6740818 * v.y) + cy_exact(0.0536895 * v.z)); }
        case 2u: { return vec4<f32>(v.x); }
        case 3u: { return vec4<f32>(v.y); }
        case 4u: { return vec4<f32>(v.z); }
        case 5u: { return vec4<f32>(v.w); }
        default: { return v; }
    }
}

// Operand `k` of the instruction being run.
fn prog_arg(k: u32) -> vec4<f32> {
    return prog_value(program_words[prog_operands + k]);
}

// shade.rs's point_input, by program.rs's point_input_code.
fn prog_point_input(code: u32, pt: ProgPoint) -> vec4<f32> {
    switch code {
        case 0u: { return vec4<f32>(pt.object * pt.scale, 0.0); }
        case 1u: { return vec4<f32>(pt.generated, 0.0); }
        case 2u: { return vec4<f32>(pt.uv.x, 1.0 - pt.uv.y, 0.0, 0.0); }
        case 3u: { return vec4<f32>(pt.object_normal, 0.0); }
        case 4u: {
            let n = pt.normal;
            let i = pt.incoming;
            return vec4<f32>(n * (2.0 * cy_dot3(n, i)) - i, 0.0);
        }
        case 5u: { return vec4<f32>(pt.position, 0.0); }
        case 6u: { return vec4<f32>(pt.normal, 0.0); }
        case 7u: { return vec4<f32>(pt.true_normal, 0.0); }
        case 8u: { return vec4<f32>(pt.incoming, 0.0); }
        case 9u: { return vec4<f32>(pt.backfacing); }
        case 10u: { return vec4<f32>(pt.object_location, 0.0); }
        case 11u: { return vec4<f32>(pt.object_random); }
        case 12u: { return vec4<f32>(pt.object_color, 0.0); }
        case 13u: { return vec4<f32>(pt.object_number); }
        // program.rs's INPUT_FOOTPRINT: the footprint in scene units.
        case 19u: { return vec4<f32>(pt.footprint * pt.scale); }
        default: { return vec4<f32>(select(0.0, 1.0, pt.ray == code - 14u)); }
    }
}

// tequila_texture's Gradient::evaluate over the instruction's stops, each
// an operand (colour, position), after the input.
fn prog_gradient(settings: u32, t_in: f32) -> vec3<f32> {
    let count = settings >> 4u;
    let interpolation = settings & 15u;
    let t = select(0.0, clamp(t_in, 0.0, 1.0), abs(t_in) <= CY_F32_MAX);
    if (count == 0u) {
        return vec3<f32>(0.5);
    }
    let first = prog_arg(1u);
    if (count == 1u) {
        return first.xyz;
    }
    if (t <= first.w) {
        return first.xyz;
    }
    let last = prog_arg(count);
    if (t >= last.w) {
        return last.xyz;
    }
    var upper = count - 1u;
    for (var k = 0u; k < count; k++) {
        if (prog_arg(1u + k).w >= t) {
            upper = k;
            break;
        }
    }
    upper = max(upper, 1u);
    let a = prog_arg(upper);
    let b = prog_arg(upper + 1u);
    let span = b.w - a.w;
    if (span <= 0.0) {
        return b.xyz;
    }
    var f = (t - a.w) / span;
    switch interpolation {
        case 2u: { return select(a.xyz, b.xyz, t >= b.w); }
        case 1u: { f = f * f * (3.0 - 2.0 * f); }
        default: {}
    }
    return a.xyz * (1.0 - f) + b.xyz * f;
}

// What the snapshot measured at the mesh's corners, read at the point
// (shade.rs): the curvature as CurvatureMode::mask has it - `c` the radius,
// no less than nought, and the contrast; the baked occlusion as
// occlusion_shape has it - `c.y` the contrast, no less than 0.05, its powf
// correctly rounded, worked out in prog_run (tex_powf's one call site
// there); the distance to other parts, what is left of the closeness; the
// vertex colour.
fn prog_attribute(settings: u32, c: vec4<f32>, pt: ProgPoint) -> vec4<f32> {
    switch settings & 3u {
        case 0u: {
            let scaled = pt.curvature * c.x;
            var value: f32;
            switch (settings >> 2u) & 3u {
                case 0u: { value = clamp(scaled, 0.0, 1.0); }
                case 1u: { value = clamp(-scaled, 0.0, 1.0); }
                default: { value = 0.5 + 0.5 * clamp(scaled, -1.0, 1.0); }
            }
            if (c.y == 1.0) {
                return vec4<f32>(value);
            }
            return vec4<f32>(clamp(cy_exact((value - 0.5) * max(c.y, 0.0)) + 0.5, 0.0, 1.0));
        }
        // The occlusion's powf is worked out in prog_run, once.
        case 1u: { return vec4<f32>(0.0); }
        case 2u: { return vec4<f32>(clamp(1.0 - pt.closeness, 0.0, 1.0)); }
        default: { return vec4<f32>(pt.vertex_color, 0.0); }
    }
}

// Tequila's own nodes (graph.rs's NodeKind::evaluate), on the operands.
fn prog_legacy(settings: u32, a: array<vec4<f32>, 10>) -> vec4<f32> {
    switch settings & 15u {
        case 0u: {
            let t = a[2].x;
            return vec4<f32>(a[0].xyz * (1.0 - t) + a[1].xyz * t, 0.0);
        }
        case 1u: { return vec4<f32>(a[0].xyz * a[1].xyz, 0.0); }
        case 2u: { return vec4<f32>(a[0].xyz + a[1].xyz, 0.0); }
        case 3u: { return vec4<f32>(vec3<f32>(1.0) - a[0].xyz, 0.0); }
        case 4u: {
            let c = a[0].xyz;
            let r = a[1];
            let d = r.y - r.x;
            // f32::signum: 1 for +0.
            let sign = select(1.0, -1.0, d < 0.0 || (d == 0.0 && (bitcast<u32>(d) & 0x80000000u) != 0u));
            let span = max(abs(d), 1e-8) * sign;
            return vec4<f32>(r.z + (c - vec3<f32>(r.x)) / span * (r.w - r.z), 0.0);
        }
        case 5u: {
            let r = a[1];
            return vec4<f32>(min(max(a[0].xyz, vec3<f32>(r.x)), vec3<f32>(r.y)), 0.0);
        }
        case 6u: { return vec4<f32>(a[0][(settings >> 4u) & 3u]); }
        default: { return vec4<f32>(a[0].x * a[1].x); }
    }
}

// Whether the kernel keeps the arm of instruction `op` (features.wgsl's
// FEATURE_OPS): an arm no program of the scene holds is left out.
fn prog_holds(op: u32) -> bool {
    return (FEATURE_OPS & (1u << op)) != 0u;
}

// An operand as a number: a register's or a constant's first lane, or the
// lane it names. Never a colour's luminance, which no chain reads.
fn prog_number(operand: u32) -> f32 {
    let index = operand & 0xFFFu;
    let mode = (operand >> 13u) & 7u;
    let lane = select(0u, mode - 2u, mode >= 2u);
    if ((operand & 0x1000u) != 0u) {
        return program_constants[prog_constants + index][lane];
    }
    return prog_regs[index][lane];
}

// A chain of sums on one number (program.rs's OP_CHAIN), the instruction at
// `pc` whose first word is `head`: its first operand, then each step's
// operand with what the step does above it, each on the last one's result.
// Two thirds of what the library's materials run is such sums; one by one
// through prog_run, each reading its operands from the registers and putting
// its result back, they took twice as long. The sums are cy_math's, each
// rounded before the next, which is another turn of the loop.
fn prog_chain(pc: u32, head: u32) {
    var x = prog_number(program_words[pc + 1u]);
    let count = head >> 24u;
    for (var k = 0u; k < count; k++) {
        let step = program_words[pc + 2u + k];
        let what = step >> 16u;
        var y = 0.0;
        if (what < STEP_ABS) {
            y = prog_number(step & 0xFFFFu);
        }
        switch what {
            case STEP_ADD: { x = x + y; }
            case STEP_SUB: { x = x - y; }
            case STEP_FROM: { x = y - x; }
            case STEP_MUL: { x = x * y; }
            case STEP_DIV: { x = cy_safe_divide(x, y); }
            case STEP_UNDER: { x = cy_safe_divide(y, x); }
            case STEP_MIN: { x = min(x, y); }
            case STEP_MAX: { x = max(x, y); }
            case STEP_LESS: { x = select(0.0, 1.0, x < y); }
            case STEP_GREATER: { x = select(0.0, 1.0, x > y); }
            case STEP_ABS: { x = abs(x); }
            case STEP_FRACT: { x = x - floor(x); }
            case STEP_FLOOR: { x = floor(x); }
            case STEP_SQRT: { x = cy_sqrt(max(x, 0.0)); }
            default: { x = clamp(x, 0.0, 1.0); }
        }
    }
    prog_regs[(head >> 8u) & 0xFFu] = vec4<f32>(x);
}

// Run instructions [start, end) at `pt`, into the registers. An
// instruction's operands are read first, in one place, so every arm reads
// plain values and the node it runs is reached from that arm alone.
fn prog_run(start: u32, end: u32, pt: ProgPoint) {
    var pc = start;
    loop {
        if (pc >= end) {
            break;
        }
        let head = program_words[pc];
        let settings = program_words[pc + 1u];
        prog_operands = pc + 2u;
        // No instruction has 128 operands: zero, which the compiler cannot know.
        cy_zero = head & 0x80000000u;
        if (prog_holds(31u) && (head & 0xFFu) == OP_CHAIN) {
            prog_chain(pc, head);
            pc = pc + 2u + (head >> 24u);
            continue;
        }
        // Ten variables, not an array: the driver keeps an array written by a
        // place found at run time in the thread's memory, not its registers
        // (docs/07 2.6 item 21).
        var a0: vec4<f32>;
        var a1: vec4<f32>;
        var a2: vec4<f32>;
        var a3: vec4<f32>;
        var a4: vec4<f32>;
        var a5: vec4<f32>;
        var a6: vec4<f32>;
        var a7: vec4<f32>;
        var a8: vec4<f32>;
        var a9: vec4<f32>;
        let count = min(head >> 24u, 10u);
        for (var k = 0u; k < count; k++) {
            let v = prog_value(program_words[prog_operands + k]);
            switch k {
                case 0u: { a0 = v; }
                case 1u: { a1 = v; }
                case 2u: { a2 = v; }
                case 3u: { a3 = v; }
                case 4u: { a4 = v; }
                case 5u: { a5 = v; }
                case 6u: { a6 = v; }
                case 7u: { a7 = v; }
                case 8u: { a8 = v; }
                default: { a9 = v; }
            }
        }
        var out = vec4<f32>(0.0);
        var out2 = vec4<f32>(0.0);
        // A power or an arctangent an arm asks for, correctly rounded as the
        // processor's powf and atan2f are all but rarely (textures.wgsl's
        // tex_powf and tex_atan2), each worked out once below the arms.
        var power = vec2<f32>(0.0);
        var wants_power = false;
        var angle = vec2<f32>(0.0);
        var wants_angle = false;
        var clamps = false;
        switch head & 0xFFu {
            case 1u: { if (prog_holds(1u)) { out = prog_point_input(settings, pt); } }
            case 2u: { if (prog_holds(2u)) {
                // The Math node: a power of a number in [0, 1] to at least
                // the first, and the arctangents (the processor's atanf is
                // the arctangent over 1), below; the rest cy_math's.
                let op = settings & 0xFFu;
                let x = a0.x;
                let k = a1.x;
                if (op == 5u && x >= 1.17549435e-38 && x <= 1.0 && k >= 1.0 && k <= 3.4e38) {
                    power = vec2<f32>(x, k);
                    wants_power = true;
                } else if (op == 34u || op == 35u) {
                    angle = vec2<f32>(x, select(1.0, k, op == 35u));
                    wants_angle = true;
                } else {
                    out = vec4<f32>(cy_math(op, x, k, a2.x));
                }
                clamps = (settings & 0x100u) != 0u;
            } }
            case 3u: { if (prog_holds(3u)) { out = cy_vector_math(settings, a0.xyz, a1.xyz, a2.xyz, a3.x); } }
            case 4u: { if (prog_holds(4u)) { out = vec4<f32>(cy_map_range(settings, a0.x, a1.x, a2.x, a3.x, a4.x, a5.x)); } }
            case 5u: { if (prog_holds(5u)) { out = cy_mix_node(settings, a0.x, a1, a2); } }
            case 6u: { if (prog_holds(6u)) {
                out = cy_noise_node(settings, a0.xyz, a1.x, a2.x, a3.x, a4.x, a5.x, a6.x, a7.x, a8.x);
            } }
            case 7u: { if (prog_holds(7u)) {
                let cells = cy_voronoi_node(settings, a0.xyz, a1.x, a2.x, a3.x, a4.x, a5.x, a6.x, a7.x, a8.x);
                out = cells.a;
                out2 = cells.b;
            } }
            case 8u: { if (prog_holds(8u)) { out = cy_white_noise_node(settings, a0.xyz, a1.x); } }
            case 9u: { if (prog_holds(9u)) { out = vec4<f32>(cy_mapping_node(settings, a0.xyz, a1.xyz, a2.xyz, a3.xyz), 0.0); } }
            case 10u: { if (prog_holds(10u)) { out = vec4<f32>(a0.x, a1.x, a2.x, 0.0); } }
            case 11u: { if (prog_holds(11u)) { out = vec4<f32>(cy_separate_color(settings, a0.xyz), 0.0); } }
            case 12u: { if (prog_holds(12u)) { out = vec4<f32>(prog_gradient(settings, a0.x), 0.0); } }
            case 13u: { if (prog_holds(13u)) { out = prog_legacy(settings, array<vec4<f32>, 10>(a0, a1, a2, a3, a4, a5, a6, a7, a8, a9)); } }
            case 14u: { if (prog_holds(14u)) {
                let lw = cy_layer_weight(a0.x, a1.xyz, a2.xyz, a3.x > 0.5);
                out = vec4<f32>(lw, 0.0, 0.0);
            } }
            case 15u: { if (prog_holds(15u)) { out = vec4<f32>(cy_fresnel(a0.x, a1.xyz, a2.xyz, a3.x > 0.5)); } }
            case 16u: { if (prog_holds(16u)) { out = vec4<f32>(cy_clamp_node(settings != 0u, a0.x, a1.x, a2.x)); } }
            case 17u: { if (prog_holds(17u)) { out = vec4<f32>(cy_combine_color(settings, vec3<f32>(a0.x, a1.x, a2.x)), 0.0); } }
            case 18u: { if (prog_holds(18u)) { out = vec4<f32>(cy_hsv_node(a4.xyz, a0.x, a1.x, a2.x, a3.x), 0.0); } }
            case 19u: { if (prog_holds(19u)) {
                let contrast = a2.x;
                let m = 1.0 + contrast;
                let b = a1.x - contrast * 0.5;
                out = vec4<f32>(max(m * a0.xyz + vec3<f32>(b), vec3<f32>(0.0)), 0.0);
            } }
            case 20u: { if (prog_holds(20u)) { out = vec4<f32>(cy_gamma_node(a0.xyz, a1.x), 0.0); } }
            case 21u: { if (prog_holds(21u)) {
                let fac = a0.x;
                let c = a1.xyz;
                out = vec4<f32>(fac * (vec3<f32>(1.0) - c) + (1.0 - fac) * c, 0.0);
            } }
            case 22u: { if (prog_holds(22u)) {
                let fac = cy_checker(a0.xyz * a3.x);
                out = vec4<f32>(select(a2.xyz, a1.xyz, fac == 1.0), fac);
            } }
            case 23u: { if (prog_holds(23u)) {
                let fac = cy_gradient_texture(settings, a0.xyz);
                out = vec4<f32>(vec3<f32>(fac), fac);
            } }
            // A picture; or a label printed over what is under it, the one
            // call for both.
            case 24u, 30u: { if (prog_holds(24u) || prog_holds(30u)) {
                let label = prog_holds(30u) && (!prog_holds(24u) || (head & 0xFFu) == 30u);
                var tp = prog_tex_point(pt);
                if (label) {
                    tp = prog_part;
                }
                if (!label || prog_label_prints(settings, tp.normal, prog_behind)) {
                    out = tex_instruction(settings, label, a0, a1, a2, a3, tp);
                }
                if (label) {
                    let ink = cy_exact3(cy_exact3(out.xyz * a4.xyz) * a4.w);
                    let alpha = cy_exact(out.w * a4.w);
                    let left = 1.0 - alpha;
//#aov                     prog_labels = vec4<f32>(cy_exact3(prog_labels.xyz * left) + ink, cy_exact(prog_labels.w * left) + alpha);
                    out = vec4<f32>(cy_exact3(a6.xyz * left) + ink, cy_exact(a7.x * left) + select(0.0, alpha, a5.y > 0.5));
                    out2 = vec4<f32>(a8.x * left, cy_exact(a9.x * left) + cy_exact(a5.x * alpha), 0.0, 0.0);
                }
            } }
            case 25u: { if (prog_holds(25u)) { out = tq_instruction(settings, array<vec4<f32>, 10>(a0, a1, a2, a3, a4, a5, a6, a7, a8, a9)); } }
            case 26u: { if (prog_holds(26u)) { out = cy_wave(settings, a0.xyz, a1.x, a2.x, a3.x); } }
            case 27u: { if (prog_holds(27u)) {
                if ((settings & 3u) == 1u) {
                    // The baked occlusion's contrast, as occlusion_shape has it.
                    power = vec2<f32>(clamp(pt.occlusion, 0.0, 1.0), a0.y);
                    wants_power = true;
                } else {
                    out = prog_attribute(settings, a0, pt);
                }
            } }
            case 28u: { if (prog_holds(28u)) { out = cy_gabor(settings, a0.xyz, a1.x, a2.x, a3.x, a4.x, a5.xyz, a6.x); } }
            // A power, correctly rounded, through the one call below.
            case 29u: { if (prog_holds(29u)) {
                power = vec2<f32>(a0.x, a1.x);
                wants_power = true;
            } }
            default: {}
        }
        if (wants_power) {
            out = vec4<f32>(tex_powf(power.x, power.y));
        }
        if (wants_angle) {
            out = vec4<f32>(select(tex_atan2(angle.x, angle.y), 0.0, angle.x == 0.0 && angle.y == 0.0));
        }
        if (clamps) {
            out = clamp(out, vec4<f32>(0.0), vec4<f32>(1.0));
        }
        prog_regs[(head >> 8u) & 0xFFu] = out;
        let second = (head >> 16u) & 0xFFu;
        if (second != 0xFFu) {
            prog_regs[second] = out2;
        }
        pc = pc + 2u + (head >> 24u);
    }
}

// prog_run for a walk, of the few instructions program.rs's CUT_HERE_OPS
// names: numbers and the point. Apart from it because each walk holds what
// it runs.
fn prog_run_here(start: u32, end: u32, pt: ProgPoint) {
    var pc = start;
    loop {
        if (pc >= end) {
            break;
        }
        let head = program_words[pc];
        let settings = program_words[pc + 1u];
        prog_operands = pc + 2u;
        // As in prog_run.
        cy_zero = head & 0x80000000u;
        let op = head & 0xFFu;
        let count = head >> 24u;
        if (prog_holds(31u) && op == OP_CHAIN) {
            prog_chain(pc, head);
            pc = pc + 2u + count;
            continue;
        }
        var a0: vec4<f32>;
        var a1: vec4<f32>;
        var a2: vec4<f32>;
        var a3: vec4<f32>;
        var a4: vec4<f32>;
        var a5: vec4<f32>;
        for (var k = 0u; k < min(count, 6u); k++) {
            let v = prog_value(program_words[prog_operands + k]);
            switch k {
                case 0u: { a0 = v; }
                case 1u: { a1 = v; }
                case 2u: { a2 = v; }
                case 3u: { a3 = v; }
                case 4u: { a4 = v; }
                default: { a5 = v; }
            }
        }
        var out = vec4<f32>(0.0);
        var power = vec2<f32>(0.0);
        var wants_power = false;
        var angle = vec2<f32>(0.0);
        var wants_angle = false;
        var clamps = false;
        switch op {
            case 1u: { if (prog_holds(1u)) { out = prog_point_input(settings, pt); } }
            case 2u: { if (prog_holds(2u)) {
                let node = settings & 0xFFu;
                let x = a0.x;
                let k = a1.x;
                if (node == 5u && x >= 1.17549435e-38 && x <= 1.0 && k >= 1.0 && k <= 3.4e38) {
                    power = vec2<f32>(x, k);
                    wants_power = true;
                } else if (node == 34u || node == 35u) {
                    angle = vec2<f32>(x, select(1.0, k, node == 35u));
                    wants_angle = true;
                } else {
                    out = vec4<f32>(cy_math(node, x, k, a2.x));
                }
                clamps = (settings & 0x100u) != 0u;
            } }
            case 3u: { if (prog_holds(3u)) { out = cy_vector_math(settings, a0.xyz, a1.xyz, a2.xyz, a3.x); } }
            case 4u: { if (prog_holds(4u)) { out = vec4<f32>(cy_map_range(settings, a0.x, a1.x, a2.x, a3.x, a4.x, a5.x)); } }
            case 5u: { if (prog_holds(5u)) { out = cy_mix_node(settings, a0.x, a1, a2); } }
            case 9u: { if (prog_holds(9u)) { out = vec4<f32>(cy_mapping_node(settings, a0.xyz, a1.xyz, a2.xyz, a3.xyz), 0.0); } }
            case 10u: { if (prog_holds(10u)) { out = vec4<f32>(a0.x, a1.x, a2.x, 0.0); } }
            case 11u: { if (prog_holds(11u)) { out = vec4<f32>(cy_separate_color(settings, a0.xyz), 0.0); } }
            case 16u: { if (prog_holds(16u)) { out = vec4<f32>(cy_clamp_node(settings != 0u, a0.x, a1.x, a2.x)); } }
            case 29u: { if (prog_holds(29u)) {
                power = vec2<f32>(a0.x, a1.x);
                wants_power = true;
            } }
            default: {}
        }
        if (wants_power) {
            out = vec4<f32>(tex_powf(power.x, power.y));
        }
        if (wants_angle) {
            out = vec4<f32>(select(tex_atan2(angle.x, angle.y), 0.0, angle.x == 0.0 && angle.y == 0.0));
        }
        if (clamps) {
            out = clamp(out, vec4<f32>(0.0), vec4<f32>(1.0));
        }
        prog_regs[(head >> 8u) & 0xFFu] = out;
        pc = pc + 2u + count;
    }
}

// The cutout's opacity `p` drives at `pt`, worked out in a walk.
fn prog_cut_here(p: GpuProgram, pt: ProgPoint) -> f32 {
    prog_constants = p.constants;
    var at = pt;
    if (p.placement != PROGRAM_NONE) {
        at = prog_placed(at, p.placement);
    }
    prog_run_here(p.cut_start, p.cut_end, at);
    return prog_value(program_words[p.cut_end + 1u]).x;
}

// The material as floats, GpuMaterial's members in order up to the
// transmission's colour and weight: how the tests hand a material over and
// read one back.
fn prog_material_floats(m: GpuMaterial) -> array<f32, 48> {
    return array<f32, 48>(
        m.base_color.x, m.base_color.y, m.base_color.z, m.base_color.w,
        m.metal_n.x, m.metal_n.y, m.metal_n.z, m.metal_n.w,
        m.metal_k.x, m.metal_k.y, m.metal_k.z, m.metal_k.w,
        m.specular_color.x, m.specular_color.y, m.specular_color.z, m.specular_color.w,
        m.coat_color.x, m.coat_color.y, m.coat_color.z, m.coat_color.w,
        m.fuzz_color.x, m.fuzz_color.y, m.fuzz_color.z, m.fuzz_color.w,
        m.base_weight, m.base_metalness, m.base_diffuse_roughness, m.specular_weight,
        m.specular_roughness, m.specular_roughness_anisotropy, m.specular_ior, m.coat_weight,
        m.coat_roughness, m.coat_ior, m.coat_darkening, m.fuzz_weight,
        m.fuzz_roughness, m.geometry_occlusion, m.specular_rotation, m.geometry_opacity,
        m.emission_color.x, m.emission_color.y, m.emission_color.z, m.emission_color.w,
        m.transmission_color.x, m.transmission_color.y, m.transmission_color.z, m.transmission_color.w,
    );
}

// The floats back into a material; the glass after them, which no program
// writes, as `base` has it (a label's ink over it takes its flags: prog_shade).
fn prog_material_from(f: array<f32, 48>, base: GpuMaterial) -> GpuMaterial {
    return GpuMaterial(
        vec4<f32>(f[0], f[1], f[2], f[3]),
        vec4<f32>(f[4], f[5], f[6], f[7]),
        vec4<f32>(f[8], f[9], f[10], f[11]),
        vec4<f32>(f[12], f[13], f[14], f[15]),
        vec4<f32>(f[16], f[17], f[18], f[19]),
        vec4<f32>(f[20], f[21], f[22], f[23]),
        f[24], f[25], f[26], f[27], f[28], f[29], f[30], f[31], f[32], f[33], f[34], f[35], f[36], f[37], f[38], f[39],
        vec4<f32>(f[40], f[41], f[42], f[43]),
        vec4<f32>(f[44], f[45], f[46], f[47]), base.transmission_tint, base.volume_density, base.medium_priority, base.base_ior, base.glass,
        base.pane_weight, base.pane_opacity, base.pane_ior, base.pane_coat, base.pane_coat_ior, base.pane_depth, base.edge_radius, base.edge_samples,
        base.volume_glow, base.flake_color, base.flake, base.flake_normal, base.film, base.volume_extinction, base.volume_albedo,
        base.subsurface_color, base.subsurface_extinction, base.subsurface_albedo,
    );
}

// write_param for every driven parameter of `p`: a colour as a colour, a
// number as a number (a colour's luminance), over `base`.
fn prog_write_back(p: GpuProgram, base: GpuMaterial) -> GpuMaterial {
    // Each member by its name, not an array of the material's floats, which
    // the driver keeps in the thread's memory (docs/07 2.6 item 21).
    // program.rs's material_slot says which there are.
    var m = base;
    for (var k = 0u; k < p.writes_count; k++) {
        let slot = program_words[p.writes_start + 2u * k];
        let v = prog_value(program_words[p.writes_start + 2u * k + 1u]);
        if ((slot & 0x200u) != 0u) {
            // program.rs's WRITE_SUBSURFACE_COLOUR and WRITE_SUBSURFACE_ALBEDO.
            m.subsurface_color = vec4<f32>(v.xyz, m.subsurface_color.w);
        } else if ((slot & 0x400u) != 0u) {
            m.subsurface_albedo = vec4<f32>(v.xyz, m.subsurface_albedo.w);
        } else if ((slot & 0x100u) != 0u) {
            switch slot & 0xFFu {
                case 0u: { m.base_color = vec4<f32>(v.xyz, m.base_color.w); }
                case 12u: { m.specular_color = vec4<f32>(v.xyz, m.specular_color.w); }
                case 16u: { m.coat_color = vec4<f32>(v.xyz, m.coat_color.w); }
                case 20u: { m.fuzz_color = vec4<f32>(v.xyz, m.fuzz_color.w); }
                case 40u: { m.emission_color = vec4<f32>(v.xyz, m.emission_color.w); }
                default: {}
            }
        } else {
            switch slot & 0xFFu {
                case 24u: { m.base_weight = v.x; }
                case 25u: { m.base_metalness = v.x; }
                case 26u: { m.base_diffuse_roughness = v.x; }
                case 27u: { m.specular_weight = v.x; }
                case 28u: { m.specular_roughness = v.x; }
                case 29u: { m.specular_roughness_anisotropy = v.x; }
                case 30u: { m.specular_ior = v.x; }
                case 31u: { m.coat_weight = v.x; }
                case 32u: { m.coat_roughness = v.x; }
                case 33u: { m.coat_ior = v.x; }
                case 34u: { m.coat_darkening = v.x; }
                case 35u: { m.fuzz_weight = v.x; }
                case 36u: { m.fuzz_roughness = v.x; }
                case 37u: { m.geometry_occlusion = v.x; }
                case 38u: { m.specular_rotation = v.x; }
                case 39u: { m.geometry_opacity = v.x; }
                case 43u: { m.emission_color.w = v.x; }
                case 47u: { m.transmission_color.w = v.x; }
                default: {}
            }
        }
    }
    return m;
}

// Vec3 / f32 as tequila-core has it: times the reciprocal, correctly
// rounded.
fn prog_over(v: vec3<f32>, s: f32) -> vec3<f32> {
    return v * cy_quot(1.0, s);
}

// try_normalize, or `fallback`.
fn prog_normalized(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let l2 = cy_dot3(v, v);
    return select(fallback, v * (1.0 / sqrt(l2)), l2 > 0.0 && l2 <= 3.4e38);
}

// try_normalize, or `fallback`, rounded as the processor rounds it.
fn prog_unit(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let l2 = cy_dot3x(v, v);
    return select(fallback, prog_over(v, cy_sqrt(l2)), l2 > 0.0 && l2 <= 3.4e38);
}

// The change in UV that moves a point by `offset` (surface_bump.rs
// uv_offset): least squares on the UV derivatives.
fn prog_uv_offset(dpdu: vec3<f32>, dpdv: vec3<f32>, offset: vec3<f32>) -> vec2<f32> {
    let a = cy_dot3x(dpdu, dpdu);
    let b = cy_dot3x(dpdu, dpdv);
    let c = cy_dot3x(dpdv, dpdv);
    let det = cy_exact(a * c) - cy_exact(b * b);
    if (abs(det) < 1e-20) {
        return vec2<f32>(0.0);
    }
    let pu = cy_dot3x(dpdu, offset);
    let pv = cy_dot3x(dpdv, offset);
    return vec2<f32>(cy_quot(cy_exact(c * pu) - cy_exact(b * pv), det), cy_quot(cy_exact(a * pv) - cy_exact(b * pu), det));
}

// TangentFrame::from_normal's tangent: square to the normal and to Z, or
// to X for a normal near Z.
fn prog_normal_tangent(normal: vec3<f32>) -> vec3<f32> {
    let n = prog_over(normal, cy_sqrt(cy_dot3x(normal, normal)));
    let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(n.z) < 0.9);
    // Across a unit axis each component is one product of a unit, exact.
    let t = cross(up, n);
    return prog_over(t, cy_sqrt(cy_dot3x(t, t)));
}

// What the bump needs of the surface beyond the shading point: the normals,
// the footprint, the UV derivatives (world space) and the part's place.
struct ProgSurface {
    normal: vec3<f32>,
    geometric: vec3<f32>,
    footprint: f32,
    has_derivatives: bool,
    dpdu: vec3<f32>,
    dpdv: vec3<f32>,
    object_to_world: array<vec4<f32>, 3>,
    world_to_object: array<vec4<f32>, 3>,
    // The mesh's own tangent (world space) and its handedness, nought for
    // a mesh with none: what a normal map through the UVs is decoded by.
    mesh_tangent: vec4<f32>,
};

// What a material's program makes of a point: its parameters, the shading
// normal its bump leaves, and the Tangent it draws in world space (zero
// where it draws none); and the height it found here, for the tests.
struct ProgShaded {
    material: GpuMaterial,
    normal: vec3<f32>,
    drawn: vec3<f32>,
    here: f32,
    heights: vec2<f32>,
};

// The material program `p` at `pt`, written over `base` (shade), then with
// a height bump the bump's program run twice more a step along the surface,
// forward differences against the height found here (surface_bump.rs
// bumped_normal: the step a thousandth of the footprint, as #188 has it,
// but never under PRECISION_STEP of the point's distance from its part's
// origin, nor 1e-8; only the position and the UVs move; a normal turned
// from the geometry is not taken). The three runs are one loop round one
// call of the interpreter, which a kernel then holds once.
fn prog_shade(p: GpuProgram, pt: ProgPoint, base: GpuMaterial, s: ProgSurface) -> ProgShaded {
    var shaded = ProgShaded(base, s.normal, vec3<f32>(0.0), 0.0, vec2<f32>(0.0));
    if ((p.flags & PROGRAM_RUNS) == 0u) {
        return shaded;
    }
    let n = s.normal;
    var tangent = prog_normal_tangent(n);
    if (s.has_derivatives) {
        let t = s.dpdu - cy_exact3(n * cy_dot3x(n, s.dpdu));
        let l2 = cy_dot3x(t, t);
        if (l2 > 0.0 && l2 <= 3.4e38) {
            tangent = prog_over(t, cy_sqrt(l2));
        }
    }
    let bitangent = cross(n, tangent);
    // Each product rounded as the processor rounds it: Vec3::length's sum of
    // squares, then the scales.
    let o = pt.object;
    let from_origin = cy_sqrt(cy_exact(cy_exact(o.x * o.x) + cy_exact(o.y * o.y)) + cy_exact(o.z * o.z));
    let finest = cy_exact(cy_exact(from_origin * pt.scale) * 8e-6);
    let step = max(max(cy_exact(cy_exact(s.footprint * pt.scale) * 0.001), finest), 1e-8);
    let bumps = FEATURE_BUMPS && (p.flags & PROGRAM_BUMPS) != 0u;
    let runs = select(1u, 3u, bumps);
    prog_constants = p.constants;
    if (prog_holds(30u)) {
        prog_part = prog_tex_point(pt);
        prog_behind = pt.from_behind != 0u;
//#aov         prog_labels = vec4<f32>(0.0);
    }
    var heights = vec2<f32>(0.0);
    for (var run = 0u; run < runs; run++) {
        var at = pt;
        var start = p.main_start;
        var end = p.main_end;
        if (run > 0u) {
            var offset = tangent * step;
            if (run == 2u) {
                offset = bitangent * step;
            }
            at.object = pt.object + prog_inv_vector(s.world_to_object, offset);
            if (s.has_derivatives) {
                at.uv = pt.uv + prog_uv_offset(s.dpdu, s.dpdv, offset);
            }
            start = p.bump_start;
            end = p.bump_end;
        }
        // Where the material's placement puts the point, the step along
        // the surface taken first (shade.rs's `here`, surface_bump.rs's
        // `moved` read through it).
        if (p.placement != PROGRAM_NONE) {
            at = prog_placed(at, p.placement);
        }
        prog_run(start, end, at);
        if (run == 0u) {
            shaded.material = prog_write_back(p, base);
            // Pane::bare: no clear glass where a label's ink lies over it.
            if (FEATURE_PANES && (base.glass & GLASS_LABELLED) != 0u && !(shaded.material.transmission_color.w >= base.transmission_color.w * (1.0 - INK_SHOWS))) {
                shaded.material.glass = base.glass & ~(GLASS_PANE | GLASS_PLAIN);
            }
            if (p.bump_here != PROGRAM_NONE) {
                shaded.here = prog_value(p.bump_here).x;
            }
            if (p.tangent != PROGRAM_NONE) {
                shaded.drawn = prog_rows_vector(s.object_to_world, prog_value(p.tangent).xyz);
            }
        } else {
            let h = prog_value(p.bump_height).x;
            if (run == 1u) {
                heights.x = h;
            } else {
                heights.y = h;
            }
        }
    }
    shaded.heights = heights;
    if (FEATURE_TEXTURES && (p.flags & (PROGRAM_NORMAL_UV | PROGRAM_NORMAL_PROJECTED)) != 0u) {
        let v = prog_value(p.bump_here);
        var bumped = n;
        if ((p.flags & PROGRAM_NORMAL_UV) != 0u) {
            bumped = tex_uv_normal(v.xyz, n, s.has_derivatives, s.dpdu, s.dpdv, s.mesh_tangent);
        } else if (v.w != 0.0) {
            // Decoded in the material's frame where it is placed: turned
            // back onto the part, by the rows' transpose (the turn, its
            // size divided out by the normalizing below).
            var local = v.xyz;
            if (p.placement != PROGRAM_NONE) {
                let r0 = program_constants[p.placement].xyz;
                let r1 = program_constants[p.placement + 1u].xyz;
                let r2 = program_constants[p.placement + 2u].xyz;
                local = r0 * local.x + r1 * local.y + r2 * local.z;
            }
            // Transform::normal: through the inverse's transpose.
            let w = s.world_to_object;
            let world = cy_exact3(cy_exact3(w[0].xyz * local.x) + cy_exact3(w[1].xyz * local.y)) + cy_exact3(w[2].xyz * local.z);
            let unit = tex_normalized(world);
            bumped = select(n, unit.xyz, unit.w != 0.0);
        }
        if (tex_dot(bumped, s.geometric) <= 1e-4) {
            bumped = n;
        }
        shaded.normal = bumped;
    }
    if (bumps) {
        let along_t = cy_quot(heights.x - shaded.here, step);
        let along_b = cy_quot(heights.y - shaded.here, step);
        var bumped = prog_unit(n - cy_exact3(tangent * along_t) - cy_exact3(bitangent * along_b), n);
        if (cy_dot3x(bumped, s.geometric) <= 1e-4) {
            bumped = n;
        }
        shaded.normal = bumped;
    }
    return shaded;
}

// The point as a placed material reads it (tequila_materials::placement's
// Placement::place, each product and quotient rounded as the processor
// rounds it): the place taken into scene units, the offset (each row's
// fourth lane) taken off, the rows applied and the mesh's units put back;
// the normal through the same rows, made a unit again; the footprint
// divided by the size (the fourth constant).
fn prog_placed(pt: ProgPoint, at: u32) -> ProgPoint {
    let r0 = program_constants[at];
    let r1 = program_constants[at + 1u];
    let r2 = program_constants[at + 2u];
    let size = program_constants[at + 3u].x;
    var out = pt;
    let units = select(1.0, pt.scale, pt.scale > 0.0 && pt.scale <= 3.4e38);
    let q = cy_exact3(pt.object * units) - vec3<f32>(r0.w, r1.w, r2.w);
    out.object = prog_over(vec3<f32>(cy_dot3x(r0.xyz, q), cy_dot3x(r1.xyz, q), cy_dot3x(r2.xyz, q)), units);
    let n = pt.object_normal;
    out.object_normal = prog_unit(vec3<f32>(cy_dot3x(r0.xyz, n), cy_dot3x(r1.xyz, n), cy_dot3x(r2.xyz, n)), n);
    out.footprint = cy_quot(pt.footprint, size);
    return out;
}

// Row-major 3 x 4 times a vector (scene.wgsl's rows_vector).
fn prog_rows_vector(m: array<vec4<f32>, 3>, v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(dot(m[0].xyz, v), dot(m[1].xyz, v), dot(m[2].xyz, v));
}

// Transform::inv_vector, each row's products rounded and summed in its
// order, as Mat4::transform_vector has them: the bump's step along the
// surface is some sixty units in the last place of the point, and an ulp
// where the moved point rounds moves its slope by a hundredth (#188).
fn prog_inv_vector(m: array<vec4<f32>, 3>, v: vec3<f32>) -> vec3<f32> {
    var out = vec3<f32>(0.0);
    out.x = cy_exact(cy_exact(m[0].x * v.x) + cy_exact(m[0].y * v.y)) + cy_exact(m[0].z * v.z);
    out.y = cy_exact(cy_exact(m[1].x * v.x) + cy_exact(m[1].y * v.y)) + cy_exact(m[1].z * v.z);
    out.z = cy_exact(cy_exact(m[2].x * v.x) + cy_exact(m[2].y * v.y)) + cy_exact(m[2].z * v.z);
    return out;
}

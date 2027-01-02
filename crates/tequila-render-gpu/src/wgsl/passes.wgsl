// A render's passes and its light groups (docs/07 R4, docs/01 12): added to
// the kernel only where a render asks for them (shader.rs's passes_source),
// with the lines of transport.wgsl that begin //#aov. The kernel without
// them is the text it was.
//
// The light a path brings is told apart as the processor tells it
// (integrator.rs's PathAovs): the light path expressions are stepped as the
// path scatters, all of them together as one state of a table made on the
// processor (lpe.rs's LpeTable), and each light goes to the passes whose
// expressions match the path ended there. What a sample brings is gathered
// apart and added to its pixel once the path is done, since a stretch of a
// path may be thrown away and run again (transport.wgsl's keep_cut).

// The passes' words: a header (PASS_AT_*), the table, each lamp's group,
// and from the first pixel's on, each pixel's sums, PASS_AT_STRIDE words of
// floats' bits: the light passes', three a pass; where PASS_DATA is asked
// for, the depth, the place, the part and the material first met, each one
// more than its number, and the direct light with nothing in its way and as
// it came; where PASS_OCCLUSION is, the occlusion; where PASS_LABELS are, the
// labels' colour and their coverage; and where PASS_MATTES
// are, PASS_SLOTS parts and as many materials, each one more than its
// number, with the samples that met it.
@group(3) @binding(3) var<storage, read_write> passes: array<u32>;

const PASS_AT_PIXELS: u32 = 0u;
const PASS_AT_STRIDE: u32 = 1u;
const PASS_AT_COUNT: u32 = 2u;
const PASS_AT_WANTED: u32 = 3u;
const PASS_AT_RADIUS: u32 = 4u;
const PASS_AT_BEGUN: u32 = 5u;
const PASS_AT_AFTER: u32 = 6u;
const PASS_AT_ENDS: u32 = 7u;
const PASS_AT_LAMPS: u32 = 8u;

const PASS_DATA: u32 = 1u;
const PASS_OCCLUSION: u32 = 2u;
const PASS_MATTES: u32 = 4u;
const PASS_LABELS: u32 = 8u;

// aov.rs's MAX_LIGHT_PATH_PASSES, and lpe.rs's SCATTERS and GROUPS with the
// groups that are no lamp's: ENVIRONMENT and EMISSIVE.
const PASS_MOST: u32 = 20u;
const PASS_SCATTERS: u32 = 6u;
const PASS_GROUPS: u32 = 10u;
const PASS_SKY: u32 = 8u;
const PASS_GLOW: u32 = 9u;
const PASS_SLOTS: u32 = 8u;

struct SamplePasses {
    // Where the path is in the table; and whether the path traced is not the
    // camera's own - a floor's reflection, the light a floor takes from the
    // product - whose light the floor hands on as its own.
    state: u32,
    off: bool,
    // What the camera's ray met first (PathResult's depth, position,
    // magnitude, object_id and material_id).
    object: u32,
    material: u32,
    depth: f32,
    position: vec3<f32>,
    facing: vec3<f32>,
    magnitude: f32,
    // The labels of the last part met there that has any (PathResult's
    // labels and labels_alpha).
    labels: vec4<f32>,
    // PathResult's direct_unshadowed and direct_visible.
    unshadowed: vec3<f32>,
    visible: vec3<f32>,
    light: array<vec3<f32>, 20>,
};

// The labels alone at the point a program was last run at, over nothing
// (shade.rs's labels_at): program.wgsl's OP_LABEL.
var<private> prog_labels: vec4<f32>;

var<private> pass_now: SamplePasses;
// As the path's state is kept where a stretch may be run again (start_st,
// seg_st, hit_st).
var<private> pass_start: SamplePasses;
var<private> pass_seg: SamplePasses;
var<private> pass_hit: SamplePasses;
// The path's state at the vertex being shaded, before the vertex.
var<private> pass_before: u32;

// What one light sample brings of each source (integrator.rs's Lit): the
// surface's whole value, its diffuse lobes' alone, and what scales both.
struct PassLit {
    any: bool,
    through: bool,
    group: u32,
    value: vec3<f32>,
    diffuse: vec3<f32>,
    scale: vec3<f32>,
};
var<private> pass_lit: array<PassLit, 3>;
// The sample's occlusion, once its path is done.
var<private> pass_blocked: f32;

fn pass_begin() {
    var fresh: SamplePasses;
    fresh.state = passes[PASS_AT_BEGUN];
    fresh.object = NO_INSTANCE;
    pass_now = fresh;
}

fn pass_after(state: u32, event: u32) -> u32 {
    return passes[passes[PASS_AT_AFTER] + state * PASS_SCATTERS + event];
}

// The path scattered: LpeTable::scatter's event.
fn pass_scatter(event: u32) {
    if (!pass_now.off) {
        pass_now.state = pass_after(pass_now.state, event);
    }
}

// A lamp's group: its light layer.
fn pass_lamp(light: u32) -> u32 {
    return passes[passes[PASS_AT_LAMPS] + light];
}

// The group of light met along a way: the sky's, a glowing part's, or a
// lamp's.
fn pass_met_group(is_sky: bool, glowing: bool, light: u32) -> u32 {
    if (is_sky) {
        return select(PASS_SKY, PASS_GLOW, glowing);
    }
    return pass_lamp(light);
}

// A glowing surface's: its lamp's where it is a lamp's stand-in.
fn pass_glow_group(light: u32) -> u32 {
    if (light != NO_LIGHT) {
        return pass_lamp(light);
    }
    return PASS_GLOW;
}

fn pass_ended(state: u32, light: vec3<f32>, group: u32) {
    if (!is_finite3(light) || all(light == vec3<f32>(0.0))) {
        return;
    }
    var mask = passes[passes[PASS_AT_ENDS] + state * PASS_GROUPS + group];
    for (var i = 0u; i < PASS_MOST; i++) {
        if (mask == 0u) {
            break;
        }
        if ((mask & 1u) != 0u) {
            pass_now.light[i] += light;
        }
        mask = mask >> 1u;
    }
}

// PathAovs::contribute: light the path ends at as it stands.
fn pass_light(light: vec3<f32>, group: u32) {
    if (!pass_now.off) {
        pass_ended(pass_now.state, light, group);
    }
}

// What a shadow-catching floor shows of what is behind it, its shadow and
// what is seen in it with it (ic:1523): the environment's, at the state the
// camera's path reached the floor in.
fn pass_floor(light: vec3<f32>) {
    pass_now.off = false;
    pass_light(light, PASS_SKY);
}

// What of `c` a ceiling leaves (clamp_light's share).
fn pass_share(c: vec3<f32>, ceiling: f32) -> f32 {
    let sum = abs(c.x) + abs(c.y) + abs(c.z);
    if (!(ceiling > 0.0) || !(sum > ceiling)) {
        return 1.0;
    }
    return ceiling / sum;
}

// A surface's light sample (PathAovs::contribute_lit): each source's light
// to its own group, its diffuse part and its glossy one each as the path
// would stand had it scattered off this vertex that way. `hero`: through
// the surface, the hero wavelength's alone; `share` what the ceiling left
// of the whole.
fn pass_direct(throughput: vec3<f32>, tp4: vec4<f32>, hero: bool, share: f32) {
    if (pass_now.off) {
        return;
    }
    for (var source = 0u; source < 3u; source++) {
        let lit = pass_lit[source];
        if (!lit.any) {
            continue;
        }
        for (var part = 0u; part < 2u; part++) {
            let light = select(lit.value - lit.diffuse, lit.diffuse, part == 0u) * lit.scale;
            var carried = throughput * light;
            if (FEATURE_SPECTRAL && spectral_on) {
                var by = tp4;
                if (hero && lit.through) {
                    by = spectral_hero_alone(tp4);
                }
                carried = spectral_rgb(by * spectral_of(light, true));
            }
            let event = select(0u, 3u, lit.through) + select(2u, 0u, part == 0u);
            pass_ended(pass_after(pass_before, event), carried * share, lit.group);
        }
    }
}

// What the photons brought to a surface (ic:2624-2637): light that came by
// way of one that focuses it, off this one diffusely or glossily.
fn pass_caustic(throughput: vec3<f32>, tp4: vec4<f32>, whole: vec3<f32>, diffuse: vec3<f32>) {
    if (pass_now.off) {
        return;
    }
    for (var part = 0u; part < 2u; part++) {
        let light = select(whole - diffuse, diffuse, part == 0u);
        var carried = throughput * light;
        if (FEATURE_SPECTRAL && spectral_on) {
            carried = spectral_rgb(tp4 * spectral_of(light, true));
        }
        // Reflected here, and passed on, mirror-smooth, before that.
        pass_ended(pass_after(pass_after(pass_before, select(2u, 0u, part == 0u)), 4u), carried, PASS_SKY);
    }
}

// The light a sample would bring with nothing in its way, for the shadow
// pass (ic:4618, 4774, 4912): by the sample's own weight against the
// surface's, before any glass on the way shares it out otherwise.
fn pass_unshadowed(throughput: vec3<f32>, tp4: vec4<f32>, value: vec3<f32>, draw: LightDraw, cosine: f32, bsdf_pdf: f32, p_select: f32) -> vec3<f32> {
    var by = throughput;
    if (FEATURE_SPECTRAL && spectral_on) {
        by = spectral_rgb(tp4);
    }
    let density = select(draw.pdf * p_select, p_select, draw.is_delta);
    let weight = select(mis_power(density, bsdf_pdf), 1.0, draw.is_delta);
    let open = by * value * (draw.radiance * (abs(cosine) * weight / density));
    if (pass_now.off || !is_finite3(open)) {
        return vec3<f32>(0.0);
    }
    pass_now.unshadowed += open;
    return open;
}

// What of it came.
fn pass_visible(light: vec3<f32>) {
    pass_now.visible += light;
}

// What the camera's ray meets, as it meets it: the last before its first
// turn is the pixel's.
fn pass_met(depth: f32, position: vec3<f32>, facing: vec3<f32>, magnitude: f32, object: u32, material: u32) {
    pass_now.depth = depth;
    pass_now.position = position;
    pass_now.facing = facing;
    pass_now.magnitude = magnitude;
    pass_now.object = object;
    pass_now.material = material;
}

// Whether some part that casts a shadow lies along a ray
// (Intersector::occluded): a cutout as solid, and past the cutters where
// there are any, as walk_ray asks.
fn pass_occluded(origin: vec3<f32>, direction: vec3<f32>, reach: f32) -> bool {
    if (!(is_finite3(origin) && is_finite3(direction) && reach >= 0.0)) {
        return false;
    }
    let cutting = FEATURE_CUTAWAYS && frame.cutters != 0u;
    let flags = select(RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_TERMINATE_ON_FIRST_HIT, RAY_FLAG_FORCE_OPAQUE, cutting);
    var t_min = 0.0;
    //#query
    var rq: ray_query;
    //#query end
    for (var i = 0u; i < CUT_MAX_STEPS; i++) {
        //#query
        rayQueryInitialize(&rq, scene_tlas, RayDesc(flags, MASK_SHADOW | MASK_FLOOR, min(t_min, reach), reach, origin, direction));
        rayQueryProceed(&rq);
        var hit = rayQueryGetCommittedIntersection(&rq);
        //#tree         var hit = tree_walk(flags, MASK_SHADOW | MASK_FLOOR, min(t_min, reach), reach, origin, direction);
        //#query end
        if (!cutting) {
            return hit.kind != RAY_QUERY_INTERSECTION_NONE;
        }
        if (t_min > reach) {
            return false;
        }
        let judged = cut_judge(hit, origin, direction, t_min, reach);
        if (!judged.again) {
            return judged.hit.kind != RAY_QUERY_INTERSECTION_NONE;
        }
        t_min = judged.t_min;
    }
    return false;
}

// A sample whose path is done, added to its pixel (AovBuffers::accumulate).
fn pass_keep(pixel: u32) {
    let wanted = passes[PASS_AT_WANTED];
    let count = passes[PASS_AT_COUNT];
    var at = passes[PASS_AT_PIXELS] + pixel * passes[PASS_AT_STRIDE];
    for (var i = 0u; i < min(count, PASS_MOST); i++) {
        pass_add3(at, pass_now.light[i]);
        at += 3u;
    }
    let met = pass_now.object != NO_INSTANCE;
    if ((wanted & PASS_DATA) != 0u) {
        if (met) {
            pass_add(at, pass_now.depth);
            pass_add3(at + 1u, pass_now.position);
            // An identity, not a quantity: the first sample that met
            // something answers for the pixel.
            if (passes[at + 4u] == 0u) {
                passes[at + 4u] = pass_now.object + 1u;
                passes[at + 5u] = pass_now.material + 1u;
            }
        }
        pass_add3(at + 6u, pass_now.unshadowed);
        pass_add3(at + 9u, pass_now.visible);
        at += 12u;
    }
    if ((wanted & PASS_OCCLUSION) != 0u) {
        pass_add(at, pass_blocked);
        at += 1u;
    }
    if ((wanted & PASS_LABELS) != 0u) {
        pass_add3(at, pass_now.labels.xyz);
        pass_add(at + 3u, pass_now.labels.w);
        at += 4u;
    }
    if ((wanted & PASS_MATTES) != 0u && met) {
        pass_matte(at, pass_now.object + 1u);
        pass_matte(at + 2u * PASS_SLOTS, pass_now.material + 1u);
    }
}

// A sample's ambient occlusion (renderer.rs's ambient_occlusion), from the
// normal its path handed on, on the light-sample dimensions its sampler is
// left at: 1 where something near stands in the way of one direction off
// what the camera's ray met.
fn pass_occlusion(s: ptr<function, Sampler>) -> f32 {
    let normal = pass_now.facing;
    if ((passes[PASS_AT_WANTED] & PASS_OCCLUSION) == 0u || pass_now.object == NO_INSTANCE || !(dot(normal, normal) >= 1e-6)) {
        return 0.0;
    }
    let n = normalize(normal);
    let direction = occlusion_direction(n, s);
    let reach = max(bitcast<f32>(passes[PASS_AT_RADIUS]), 1e-4);
    let position = pass_now.position;
    let ray = shadow_ray(offset_at(position, n, pass_now.magnitude), n, position + direction * reach, -direction);
    return select(0.0, 1.0, pass_occluded(ray.origin, ray.direction, ray.reach));
}

fn pass_add(at: u32, value: f32) {
    if (is_finite(value)) {
        passes[at] = bitcast<u32>(bitcast<f32>(passes[at]) + value);
    }
}

fn pass_add3(at: u32, value: vec3<f32>) {
    pass_add(at, value.x);
    pass_add(at + 1u, value.y);
    pass_add(at + 2u, value.z);
}

// One more sample for `id` in a pixel's matte. A pixel that meets more
// things than it has slots keeps those it met first; six are written
// (cryptomatte.rs's RANKS).
fn pass_matte(at: u32, id: u32) {
    for (var slot = 0u; slot < PASS_SLOTS; slot++) {
        let held = passes[at + 2u * slot];
        if (held == id || held == 0u) {
            passes[at + 2u * slot] = id;
            passes[at + 2u * slot + 1u] += 1u;
            return;
        }
    }
}

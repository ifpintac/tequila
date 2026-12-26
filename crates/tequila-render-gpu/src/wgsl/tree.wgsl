// The walk of tree.rs's trees, for a card that cannot trace rays in hardware
// (docs/07 R5.1): what shader.rs puts in the place of the ray query. Its
// twin on the processor is tree.rs's `meet`, step for step.

// What a ray meets, member for member what a ray query hands back.
struct TreeHit {
    kind: u32,
    t: f32,
    instance_custom_data: u32,
    instance_index: u32,
    sbt_record_offset: u32,
    geometry_index: u32,
    primitive_index: u32,
    barycentrics: vec2<f32>,
    front_face: bool,
    object_to_world: mat4x3<f32>,
    world_to_object: mat4x3<f32>,
};

const TREE_NOTHING: u32 = 0u;
const TREE_TRIANGLE: u32 = 1u;
const TREE_FLAG_FORCE_OPAQUE: u32 = 1u;
const TREE_FLAG_TERMINATE_ON_FIRST_HIT: u32 = 4u;
// tree.rs's STACK: what a walk may set aside.
const TREE_STACK: u32 = 32u;
// The bits of a group below its nodes'.
const TREE_LEAVES: u32 = 0x00FFFFFFu;
const TREE_ROOT: vec2<u32> = vec2<u32>(0u, 0x80000000u);

// A ray as the walk uses it: its start, its way, one over each part of its
// way, which of a node's eight places it asks first, and for its triangles
// the axis it goes along the most and what slides the other two and that one
// until it goes straight along it, a length at a time.
struct TreeWay {
    origin: vec3<f32>,
    inverse: vec3<f32>,
    octant: u32,
    axis: u32,
    slide: vec3<f32>,
};

// A vector's parts in turn until its `axis` is the last.
fn tree_turned(v: vec3<f32>, axis: u32) -> vec3<f32> {
    return select(select(v.zxy, v.yzx, axis == 0u), v, axis == 2u);
}

// A product rounded on its own, not fused into what it is taken from: `zero`
// is nought, where the compiler cannot see it is.
fn tree_rounded(v: vec3<f32>, zero: u32) -> vec3<f32> {
    return bitcast<vec3<f32>>(bitcast<vec3<u32>>(v) | vec3<u32>(zero));
}

fn tree_way(origin: vec3<f32>, direction: vec3<f32>) -> TreeWay {
    // A part of the way that is nought, or as good as: 2^64 for its inverse.
    let flat = abs(direction) < vec3<f32>(5.421010862427522e-20);
    let sound = select(direction, select(vec3<f32>(5.421010862427522e-20), vec3<f32>(-5.421010862427522e-20), direction < vec3<f32>(0.0)), flat);
    let inverse = 1.0 / sound;
    let back = select(vec3<u32>(0u), vec3<u32>(4u, 2u, 1u), inverse < vec3<f32>(0.0));
    let along = abs(direction);
    let axis = select(select(1u, 0u, along.x >= along.y), 2u, along.z >= along.x && along.z >= along.y);
    let turned = tree_turned(direction, axis);
    return TreeWay(origin, inverse, 7u - (back.x + back.y + back.z), axis, vec3<f32>(turned.xy, 1.0) / turned.z);
}

// A node the ray looked into: its first child node and first primitive, which
// children are nodes, and those the ray meets - a bit each for the nodes,
// from 24 by the place it asks them in, and for the leaves' primitives below.
struct TreeNode {
    first_node: u32,
    first_primitive: u32,
    nodes: u32,
    hits: u32,
};

fn tree_bytes(word: u32) -> vec4<u32> {
    return vec4<u32>(word & 0xFFu, (word >> 8u) & 0xFFu, (word >> 16u) & 0xFFu, word >> 24u);
}

// Four of a node's children: the sides the ray meets first and last along
// each axis, and what each child is.
fn tree_four(near: vec3<u32>, far: vec3<u32>, kinds: u32, step: vec3<f32>, start: vec3<f32>, octant: u32, t_min: f32, t_max: f32) -> u32 {
    let first = max(
        max(vec4<f32>(tree_bytes(near.x)) * step.x + start.x, vec4<f32>(tree_bytes(near.y)) * step.y + start.y),
        max(vec4<f32>(tree_bytes(near.z)) * step.z + start.z, vec4<f32>(t_min)),
    );
    let last = min(
        min(vec4<f32>(tree_bytes(far.x)) * step.x + start.x, vec4<f32>(tree_bytes(far.y)) * step.y + start.y),
        min(vec4<f32>(tree_bytes(far.z)) * step.z + start.z, vec4<f32>(t_max)),
    );
    let kind = tree_bytes(kinds);
    let place = kind & vec4<u32>(31u);
    let bit = select(place, place ^ vec4<u32>(octant), place >= vec4<u32>(24u));
    let met = select(vec4<u32>(0u), (kind >> vec4<u32>(5u)) << bit, first <= last * 1.000001);
    return met.x | met.y | met.z | met.w;
}

fn tree_node(at: u32, way: TreeWay, t_min: f32, t_max: f32) -> TreeNode {
    let n0 = scene_tree[at];
    let n1 = scene_tree[at + 1u];
    let n2 = scene_tree[at + 2u];
    let n3 = scene_tree[at + 3u];
    let n4 = scene_tree[at + 4u];
    let scale = bitcast<vec3<f32>>(vec3<u32>(n0.w & 0xFFu, (n0.w >> 8u) & 0xFFu, (n0.w >> 16u) & 0xFFu) << vec3<u32>(23u));
    let step = scale * way.inverse;
    let start = (bitcast<vec3<f32>>(n0.xyz) - way.origin) * way.inverse;
    let back = way.inverse < vec3<f32>(0.0);
    let low_a = vec3<u32>(n2.x, n2.z, n3.x);
    let low_b = vec3<u32>(n2.y, n2.w, n3.y);
    let high_a = vec3<u32>(n3.z, n4.x, n4.z);
    let high_b = vec3<u32>(n3.w, n4.y, n4.w);
    let hits = tree_four(select(low_a, high_a, back), select(high_a, low_a, back), n1.z, step, start, way.octant, t_min, t_max)
        | tree_four(select(low_b, high_b, back), select(high_b, low_b, back), n1.w, step, start, way.octant, t_min, t_max);
    return TreeNode(n1.x, n1.y, n0.w >> 24u, hits);
}

// Where the ray meets a triangle, and the shares of its second and third
// corners. The corners are seen from the ray, going straight at the eye; each
// edge's side is two products' difference, each product rounded on its own,
// so its sign is never wrong, only nought, which counts as met from both
// sides: no ray slips between two triangles that share an edge or a corner
// (Woop, Benthin and Wald, "Watertight Ray/Triangle Intersection", 2013).
struct TreeMet {
    ok: bool,
    t: f32,
    at: vec2<f32>,
};

fn tree_corner(way: TreeWay, p: vec3<f32>, zero: u32) -> vec3<f32> {
    let q = tree_turned(p - way.origin, way.axis);
    let slid = tree_rounded(way.slide * q.z, zero);
    return vec3<f32>(q.xy - slid.xy, slid.z);
}

fn tree_triangle(way: TreeWay, p0: vec3<f32>, p1: vec3<f32>, p2: vec3<f32>, zero: u32) -> TreeMet {
    let a = tree_corner(way, p0, zero);
    let b = tree_corner(way, p1, zero);
    let c = tree_corner(way, p2, zero);
    let sides = tree_rounded(vec3<f32>(c.x, a.x, b.x) * vec3<f32>(b.y, c.y, a.y), zero)
        - tree_rounded(vec3<f32>(c.y, a.y, b.y) * vec3<f32>(b.x, c.x, a.x), zero);
    let sum = sides.x + sides.y + sides.z;
    if ((min(min(sides.x, sides.y), sides.z) < 0.0 && max(max(sides.x, sides.y), sides.z) > 0.0) || sum == 0.0) {
        return TreeMet(false, 0.0, vec2<f32>(0.0));
    }
    return TreeMet(true, dot(sides, vec3<f32>(a.z, b.z, c.z)) / sum, sides.yz / sum);
}

// What a walk sets aside, `held` of it. The thread's own, and not the
// walk's: a walk's would be cleared for every ray, which took a fifth of the
// Headphones' time.
var<private> tree_stack: array<vec2<u32>, TREE_STACK>;

// The nearest triangle between `t_min` and `t_max` of the instances in
// `mask`, or where `flags` ask for any, the first found.
fn tree_walk(flags: u32, mask: u32, t_min: f32, t_max: f32, origin: vec3<f32>, direction: vec3<f32>) -> TreeHit {
    var hit: TreeHit;
    hit.kind = TREE_NOTHING;
    hit.t = t_max;
    if (mask == 0u) {
        return hit;
    }
    let first_found = (flags & TREE_FLAG_TERMINATE_ON_FIRST_HIT) != 0u;
    let world = tree_way(origin, direction);
    let records = scene_tree[0].x;
    let zero = scene_tree[0].w;
    var way = world;
    var nodes_at = 1u;
    var leaves_at = records;
    var held = 0u;
    // In an instance's own tree, and what was set aside when it was entered.
    var inside = false;
    var below = 0u;
    var slot = 0u;
    // The nodes still to visit under one node, and its leaves' primitives.
    var group = TREE_ROOT;
    var leaves = vec2<u32>(0u);
    loop {
        if (group.y > TREE_LEAVES) {
            let bit = firstLeadingBit(group.y);
            group.y &= ~(1u << bit);
            if (group.y > TREE_LEAVES) {
                tree_stack[held] = group;
                held += 1u;
            }
            let place = (bit - 24u) ^ way.octant;
            let child = group.x + countOneBits(group.y & ~(0xFFFFFFFFu << place));
            let node = tree_node(nodes_at + 5u * child, way, t_min, hit.t);
            group = vec2<u32>(node.first_node, (node.hits & ~TREE_LEAVES) | node.nodes);
            leaves = vec2<u32>(node.first_primitive, node.hits & TREE_LEAVES);
        } else {
            group = vec2<u32>(0u);
        }
        while (leaves.y != 0u) {
            let bit = firstTrailingBit(leaves.y);
            leaves.y &= leaves.y - 1u;
            if (inside) {
                let at = leaves_at + 3u * (leaves.x + bit);
                let p0 = scene_tree[at];
                let met = tree_triangle(way, bitcast<vec3<f32>>(p0.xyz), bitcast<vec3<f32>>(scene_tree[at + 1u].xyz), bitcast<vec3<f32>>(scene_tree[at + 2u].xyz), zero);
                if (met.ok && met.t > t_min && met.t < hit.t) {
                    hit.kind = TREE_TRIANGLE;
                    hit.t = met.t;
                    hit.instance_custom_data = slot;
                    hit.instance_index = slot;
                    hit.primitive_index = p0.w;
                    hit.barycentrics = met.at;
                    if (first_found) {
                        return hit;
                    }
                }
            } else {
                let record = scene_tree[leaves_at + leaves.x + bit];
                if ((record.y & mask) == 0u) {
                    continue;
                }
                if (leaves.y != 0u) {
                    tree_stack[held] = leaves;
                    held += 1u;
                }
                if (group.y > TREE_LEAVES) {
                    tree_stack[held] = group;
                    held += 1u;
                }
                inside = true;
                below = held;
                slot = record.x;
                let m = scene_instances[slot].world_to_object;
                way = tree_way(rows_point(m, origin), rows_vector(m, direction));
                nodes_at = record.z;
                leaves_at = record.w;
                group = TREE_ROOT;
                leaves = vec2<u32>(0u);
            }
        }
        if (group.y <= TREE_LEAVES) {
            if (inside && held == below) {
                inside = false;
                way = world;
                nodes_at = 1u;
                leaves_at = records;
            }
            if (held == 0u) {
                break;
            }
            held -= 1u;
            let next = tree_stack[held];
            if (next.y > TREE_LEAVES) {
                group = next;
            } else {
                leaves = next;
            }
        }
    }
    return hit;
}

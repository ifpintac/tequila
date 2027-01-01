// A pass's photons put in the order of the cells they landed in
// (photon_map.wgsl): each bucket of cells counted, given a stretch of the
// order, and its photons copied there. Which bucket comes before which, and
// a bucket's own photons among themselves, are in whatever order the card
// got to them: a reading sums all of a bucket's.

// transport.rs's PhotonGrid: the same places FrameParams has.
struct PhotonGrid {
    raw: u32,
    sorted: u32,
    starts: u32,
    total: u32,
    buckets: u32,
    cell: f32,
    pad0: u32,
    pad1: u32,
};

@group(0) @binding(0) var<uniform> grid: PhotonGrid;
@group(0) @binding(1) var<storage, read_write> photons: array<vec4<f32>>;
// Each bucket's count; each bucket's next free place; and, last, how many
// places have been given out.
@group(0) @binding(2) var<storage, read_write> counts: array<atomic<u32>>;

// photon_map.wgsl's photon_bucket of a photon's place.
fn bucket_of(position: vec3<f32>) -> u32 {
    let u = vec3<u32>(vec3<i32>(floor(position / grid.cell)));
    return ((u.x * 73856093u) ^ (u.y * 19349663u) ^ (u.z * 83492791u)) & (grid.buckets - 1u);
}

@compute @workgroup_size(256)
fn count_main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= grid.total || photons[grid.raw + 3u * id.x + 2u].x < 0.0) {
        return;
    }
    atomicAdd(&counts[bucket_of(photons[grid.raw + 3u * id.x].xyz)], 1u);
}

@compute @workgroup_size(256)
fn place_main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= grid.buckets) {
        return;
    }
    let held = atomicLoad(&counts[id.x]);
    var first = 0u;
    if (held > 0u) {
        first = atomicAdd(&counts[2u * grid.buckets], held);
    }
    atomicStore(&counts[grid.buckets + id.x], first);
    let run = vec2<f32>(f32(first), f32(held));
    let at = grid.starts + id.x / 2u;
    if ((id.x & 1u) == 0u) {
        photons[at].x = run.x;
        photons[at].y = run.y;
    } else {
        photons[at].z = run.x;
        photons[at].w = run.y;
    }
}

@compute @workgroup_size(256)
fn sort_main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= grid.total) {
        return;
    }
    let from_here = grid.raw + 3u * id.x;
    let third = photons[from_here + 2u];
    if (third.x < 0.0) {
        return;
    }
    let first = photons[from_here];
    let at = grid.sorted + atomicAdd(&counts[grid.buckets + bucket_of(first.xyz)], 1u);
    photons[at] = first;
    photons[at + grid.total] = photons[from_here + 1u];
    photons[at + 2u * grid.total] = third;
}

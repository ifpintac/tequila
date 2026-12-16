// Which pixels have settled, on the card (docs/07 R4, adaptive sampling):
// Framebuffer::update_adaptive_retirement's rule over the sums the card
// adds up, each pixel's answer written into its own sums (albedo.w), which
// the transport reads (frame.wgsl's next_sample). The list of the pixels
// still sampling, which the transport draws from (MODE_LISTED), so that
// settled pixels take no room in its dispatches. And how many pixels still
// sampling hold fewer samples than the pass has brought the rest to - woken
// by a noisy neighbour, or left behind by the processor - which the
// transport then catches up, a few samples a dispatch.

// frame.wgsl's PixelSums (transport.rs's), whose albedo.w is the flag.
struct PixelSums {
    sum: vec4<f32>,
    background: vec4<f32>,
    squares_high: f32,
    squares_low: f32,
    samples: u32,
    first_instance: u32,
    albedo: vec4<f32>,
    normal: vec4<f32>,
};

// transport.rs's SettleParams.
struct SettleParams {
    width: u32,
    height: u32,
    // update_adaptive_retirement's threshold and warm-up.
    threshold: f32,
    warmup: u32,
    // The count the pass has brought every pixel still sampling to.
    level: u32,
    // Where in list those to catch up go, after the frame's every pixel;
    // and where each 8 x 8 block's place in the list of those still
    // sampling goes, after them, and how many blocks.
    lag_base: u32,
    block_base: u32,
    blocks: u32,
};

@group(0) @binding(0) var<uniform> settle: SettleParams;
@group(0) @binding(1) var<storage, read_write> pixels: array<PixelSums>;
// [0] pixels to catch up, [1] pixels settled, [2] pixels still sampling.
@group(0) @binding(2) var<storage, read_write> lagging: array<atomic<u32>, 4>;
// The pixels still sampling (frame.wgsl's frame_list), as list_main finds
// them: the frame's 8 x 8 blocks in order, as the transport draws rows, so
// that the workgroups the card runs at once trace neighbouring pixels -
// in the order their workgroups happened to run, it took a third longer
// a sample. Then those to catch up, from lag_base; then each block's
// place, from block_base.
@group(0) @binding(3) var<storage, read_write> list: array<u32>;

// A workgroup's settled pixels, added to lagging[1] once; its pixels still
// sampling.
var<workgroup> settled_here: atomic<u32>;
var<workgroup> live_here: atomic<u32>;

// The 8 x 8 block of the frame a workgroup of 8 x 8 takes.
fn block_of(id: vec3<u32>) -> u32 {
    return (id.y / 8u) * ((settle.width + 7u) / 8u) + id.x / 8u;
}

fn still_sampling(id: vec3<u32>) -> bool {
    return id.x < settle.width && id.y < settle.height && pixels[id.y * settle.width + id.x].albedo.w == 0.0;
}

// Pixel::relative_error, read from the sums at `i`: field by field, so that
// a pixel's neighbours never read the flag it writes.
fn relative_error(i: u32) -> f32 {
    let samples = pixels[i].samples;
    if (samples < 2u) {
        return 3.0e38;
    }
    let n = f32(samples);
    let c = pixels[i].sum.xyz / n;
    // Spectrum::luminance, of Pixel::mean.
    let mean = 0.2722287 * c.x + 0.6740818 * c.y + 0.0536895 * c.z;
    // Kahan's compensation is what the sum is over by
    // (Pixel::luminance_std_dev's sum_squared_luminance).
    let squares = pixels[i].squares_high - pixels[i].squares_low;
    let deviation = sqrt(max(squares / n - mean * mean, 0.0));
    return deviation / (sqrt(n) * max(mean, 1e-4));
}

// A pixel has settled where it has had its warm-up and its relative error
// is under the threshold, and no neighbour that has had its warm-up is
// four times over it: an edge pixel can look settled for a while only
// because it has not yet met the bright side. And how many have settled.
@compute @workgroup_size(8, 8)
fn settle_main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) local: u32) {
    if (id.x < settle.width && id.y < settle.height) {
        settle_pixel(id.x, id.y);
    }
    workgroupBarrier();
    if (local == 0u) {
        let here = atomicLoad(&settled_here);
        if (here > 0u) {
            atomicAdd(&lagging[1], here);
        }
    }
}

fn settle_pixel(px: u32, py: u32) {
    let id = vec2<u32>(px, py);
    let i = id.y * settle.width + id.x;
    var settled = pixels[i].samples >= settle.warmup && relative_error(i) < settle.threshold;
    if (settled) {
        for (var dy = -1; dy <= 1; dy++) {
            for (var dx = -1; dx <= 1; dx++) {
                let x = i32(id.x) + dx;
                let y = i32(id.y) + dy;
                if (x < 0 || y < 0 || x >= i32(settle.width) || y >= i32(settle.height)) {
                    continue;
                }
                let n = u32(y) * settle.width + u32(x);
                if (pixels[n].samples >= settle.warmup && relative_error(n) > settle.threshold * 4.0) {
                    settled = false;
                }
            }
        }
    }
    pixels[i].albedo.w = select(0.0, 1.0, settled);
    if (settled) {
        atomicAdd(&settled_here, 1u);
    }
}

// How many pixels of each block still sample, at block_base.
@compute @workgroup_size(8, 8)
fn count_main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) local: u32) {
    if (still_sampling(id)) {
        atomicAdd(&live_here, 1u);
    }
    workgroupBarrier();
    if (local == 0u) {
        list[settle.block_base + block_of(id)] = atomicLoad(&live_here);
    }
}

// Each block's count turned into its place in the list, the blocks in
// order, and how many pixels still sample (lagging[2]): one workgroup, each
// invocation a run of blocks.
var<workgroup> runs: array<u32, 256>;

@compute @workgroup_size(256)
fn place_main(@builtin(local_invocation_index) local: u32) {
    let run = (settle.blocks + 255u) / 256u;
    let first = min(local * run, settle.blocks);
    let last = min(first + run, settle.blocks);
    var sum = 0u;
    for (var b = first; b < last; b++) {
        sum += list[settle.block_base + b];
    }
    runs[local] = sum;
    workgroupBarrier();
    if (local == 0u) {
        var at = 0u;
        for (var r = 0u; r < 256u; r++) {
            let n = runs[r];
            runs[r] = at;
            at += n;
        }
        atomicStore(&lagging[2], at);
    }
    workgroupBarrier();
    var at = runs[local];
    for (var b = first; b < last; b++) {
        let n = list[settle.block_base + b];
        list[settle.block_base + b] = at;
        at += n;
    }
}

// The pixels still sampling written into the list, each block's at its
// place, in the block's rows: the card's 32 lanes, where all of a block
// still samples, take its first four rows and then its last, as they take
// a frame's rows.
var<workgroup> live_in_block: array<u32, 64>;

@compute @workgroup_size(8, 8)
fn list_main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) local: u32) {
    let live = still_sampling(id);
    live_in_block[local] = select(0u, 1u, live);
    workgroupBarrier();
    if (live) {
        var rank = 0u;
        for (var j = 0u; j < local; j++) {
            rank += live_in_block[j];
        }
        list[list[settle.block_base + block_of(id)] + rank] = id.y * settle.width + id.x;
    }
}

// The list of the pixels still sampling that hold fewer samples than the
// pass has brought the rest to, from lag_base in list, and how many
// (lagging[0]): among those list_main listed, lagging[2] of them.
var<workgroup> lag_here: atomic<u32>;
var<workgroup> lag_at: u32;

// Its workgroups in rows of 65,535, a dimension's most, where there are
// more (transport.rs's GpuRenderer::settle): the k-th of the list each.
@compute @workgroup_size(64)
fn lag_main(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) local: u32) {
    let k = (group.y * 65535u + group.x) * 64u + local;
    var pixel = 0u;
    var behind = false;
    var rank = 0u;
    if (k < atomicLoad(&lagging[2])) {
        pixel = list[k];
        behind = pixels[pixel].samples < settle.level;
    }
    if (behind) {
        rank = atomicAdd(&lag_here, 1u);
    }
    workgroupBarrier();
    if (local == 0u) {
        lag_at = atomicAdd(&lagging[0], atomicLoad(&lag_here));
    }
    workgroupBarrier();
    if (behind) {
        list[settle.lag_base + lag_at + rank] = pixel;
    }
}

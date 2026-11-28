// The split's lanes set out (docs/07 D5, lanes.rs).
//
// The lanes' words as transport.wgsl reads them: counts[0] the lanes'
// capacity, the step from one of a lane's words to the next; [2] the
// dispatch's pixels, [3] the next pixel no lane has taken, [4] the lanes
// set out, [5] the lanes still going. A lane's k-th word is at
// k * capacity + the lane: its header - its pixel, its sample, its flags,
// the pipeline it waits for - then what it carries, then its mailbox.

struct Lanes {
    counts: array<atomic<u32>, 32>,
    words: array<u32>,
};

@group(0) @binding(0) var<storage, read_write> lanes: Lanes;

// Every lane of a dispatch set out at the first sample of a pixel of its
// own, the first pixels in order, waiting for the trace.
@compute @workgroup_size(64)
fn seed(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= atomicLoad(&lanes.counts[4])) {
        return;
    }
    let step = atomicLoad(&lanes.counts[0]);
    lanes.words[id.x] = id.x;
    lanes.words[step + id.x] = 0u;
    lanes.words[2u * step + id.x] = 1u;
    lanes.words[3u * step + id.x] = 1u;
}

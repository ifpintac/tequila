// The light the product sends onto the floor, traced by the workgroup
// together (docs/07 2.6 item 33): the kernel shader.rs's `gathered` makes,
// for a scene whose floor shows that light, on a card it has been measured
// to help (crate::device::gathers).
//
// Where a path ends on such a floor, one direction from there may meet the
// product, and the light coming back along it is a path of its own
// (transport.wgsl's PH_FLOOR). A few lanes of a warp find one and the rest
// wait for them: seen through frosted glass that was half the frame's time.
// Here a lane sets the path down instead (`gathered`) and goes on with its
// own; once enough are down, or the lanes have drawn what they may keep
// back, the workgroup takes them up, a full warp at a time, whoever set
// them down; and each lane then adds to its samples what their floors were
// sent, in the order they were drawn, before the pixel sees them. So a pixel
// is given whole samples, its firefly check and its guides included, as the
// kernel without this gives them.

// A path set down: where from, which way, its bounces, whether it is part of
// a reflection, and its sampler. Taken up, what it brought is in `origin`.
struct Gathered {
    origin: vec3<f32>,
    max_bounces: u32,
    direction: vec3<f32>,
    reflected: u32,
    s: Sampler,
};

// A floor awaiting that light: the path that brings it, and what
// transport.wgsl's FloorSeen has of the floor itself; what its reflection
// showed and the reflection's guide, by `share` (below nought for none); and
// where the path that ended here is the reflection split off the camera's
// first glass, `split_share` of what it `carried` there (nought for the
// camera's own).
struct Owed {
    path: u32,
    open: f32,
    caught: vec3<f32>,
    share: f32,
    behind: vec3<f32>,
    ceiling: f32,
    throughput: vec3<f32>,
    bounce: u32,
    radiance: vec3<f32>,
    split_share: f32,
    seen: vec3<f32>,
    seen_albedo: vec3<f32>,
    carried: vec3<f32>,
};

// A sample kept back until what its floors await is there: what its path
// brought and the reflection split off it, not yet one; its place among the
// dispatch's; and how many `owed` there are up to its last.
struct KeptBack {
    out: PathOut,
    light: vec3<f32>,
    split: vec3<f32>,
    i: u32,
    owed_to: u32,
};

// The most a sample's floors await: the camera's path ends on one, and so
// may the reflection split off its first glass.
const OWED_A_SAMPLE: u32 = 2u;
// The samples a lane keeps back at once - a dispatch draws sixteen at the
// most, and of 1, 2, 4, 8 and 16 kept back eight was the quickest - and the
// floors of theirs that await their light.
const KEPT_BACK: u32 = 8u;
const OWED_ROOM: u32 = KEPT_BACK + OWED_A_SAMPLE;
// The paths there is room for. A lane draws another sample only while there
// is room for what every lane may still set down, so one always finds a
// place: 64 lanes, two each.
const GATHER_ROOM: u32 = 192u;
const GATHER_ENOUGH: u32 = GATHER_ROOM - 64u * OWED_A_SAMPLE;
const NOT_GATHERED: u32 = 0xffffffffu;

var<workgroup> gathered: array<Gathered, GATHER_ROOM>;
var<workgroup> gathered_count: atomic<u32>;
var<workgroup> gathered_taken: atomic<u32>;
var<workgroup> gathered_more: atomic<u32>;

// The path set down this lane is tracing, NOT_GATHERED where it draws its
// own sample.
var<private> gathered_at: u32 = NOT_GATHERED;
var<private> owed: array<Owed, OWED_ROOM>;
var<private> owed_count: u32;
var<private> kept_back: array<KeptBack, KEPT_BACK>;
// What the sample just drawn holds, before the two are one (KeptBack).
var<private> path_light: vec3<f32>;
var<private> path_split: vec3<f32>;

// A kept back sample with what its floors were sent, `owed` from `first` to
// its own last: worked out as path() does where the light is there already,
// step by step, so that the sum is the same to the bit.
fn paid(k: u32, first: u32) -> PathOut {
    var out = kept_back[k].out;
    var light = kept_back[k].light;
    var split_light = kept_back[k].split;
    for (var o = first; o < kept_back[k].owed_to; o++) {
        let floor = owed[o];
        var radiance = floor.caught;
        radiance += floor.behind * (gathered[floor.path].origin * cy_div(PI, floor.open));
        let caught = reflected_in(radiance, floor.seen, floor.share);
        let shown = clamp_light(floor.throughput * caught, floor.ceiling);
        let result = floor.radiance + shown;
        if (floor.split_share > 0.0) {
            split_light += floor.carried * finished(result) * floor.split_share;
        } else {
            light = result;
            if (floor.bounce == 0u) {
                out.albedo = reflected_in(radiance, floor.seen_albedo, floor.share);
            }
        }
    }
    out.radiance = finished(light + split_light);
    return out;
}

fn reflected_in(shown: vec3<f32>, seen: vec3<f32>, share: f32) -> vec3<f32> {
    if (share < 0.0) {
        return shown;
    }
    return lerp3(shown, seen, share);
}

// transport_main with the floors' light gathered. No lane leaves before the
// others: one with no pixel to draw takes up what they set down.
@compute @workgroup_size(8, 8)
fn gather_main(@builtin(global_invocation_id) global: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    var id = global;
    var drawing = true;
    if ((frame.mode & MODE_LISTED) != 0u) {
        let item = ((global.y / 8u) * ((frame.width + 7u) / 8u) + global.x / 8u) * 64u + (global.y % 8u) * 8u + global.x % 8u;
        if (item < frame.list_count) {
            let at = item_pixel(item);
            id = vec3<u32>(at.x, at.y, 0u);
        } else {
            drawing = false;
        }
    } else {
        id.y = frame.row_base + global.y * frame.row_stride;
    }
    let y = id.y;
    if (id.x >= frame.width || y >= frame.height) {
        drawing = false;
    }
    let pixel = y * frame.width + id.x;
    let pixels = frame.width * frame.height;
    var i = 0u;
    loop {
        var kept = 0u;
        owed_count = 0u;
        // The lanes' own samples, then the paths they set down: one place
        // for both, as the kernel is a path many times over.
        for (var turn = 0u; turn < 2u; turn++) {
            loop {
                var sample = 0u;
                if (turn == 0u) {
                    gathered_at = NOT_GATHERED;
                    if (!drawing || kept == KEPT_BACK || owed_count + OWED_A_SAMPLE > OWED_ROOM || atomicLoad(&gathered_count) > GATHER_ENOUGH) {
                        break;
                    }
                    sample = next_sample(pixel, i, kept);
                    if (sample == NO_SAMPLE) {
                        drawing = false;
                        break;
                    }
                } else {
                    gathered_at = atomicAdd(&gathered_taken, 1u);
                    if (gathered_at >= atomicLoad(&gathered_count)) {
                        break;
                    }
                }
                let out = path(frame.window_x + id.x, frame.window_y + y, sample);
                if (turn == 1u) {
                    gathered[gathered_at].origin = out.radiance;
                } else {
                    if (kept == 0u && owed_count == 0u) {
                        sample_out(pixel, pixels, i, out);
                    } else {
                        kept_back[kept] = KeptBack(out, path_light, path_split, i, owed_count);
                        kept += 1u;
                    }
                    i += 1u;
                }
            }
            workgroupBarrier();
        }
        var first = 0u;
        for (var k = 0u; k < kept; k++) {
            sample_out(pixel, pixels, kept_back[k].i, paid(k, first));
            first = kept_back[k].owed_to;
        }
        if (drawing) {
            atomicStore(&gathered_more, 1u);
        }
        if (workgroupUniformLoad(&gathered_more) == 0u) {
            break;
        }
        if (lane == 0u) {
            atomicStore(&gathered_count, 0u);
            atomicStore(&gathered_taken, 0u);
            atomicStore(&gathered_more, 0u);
        }
        workgroupBarrier();
    }
}

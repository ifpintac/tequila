// A pass's caustic photons, where the paths read them: caustics.rs's
// CausticMap, its photons grouped by the cell of space they landed in.
//
// They lie past the samples in frame_samples (frame.photon_base on), a
// buffer the kernel binds already: a Mac gives a pipeline no other. First
// what they are traced from and the open sky (photons.wgsl, transport.rs's
// PhotonPlan), then each photon as it was traced (frame.photon_raw on,
// three vec4s, nothing where it landed nowhere), then the same again in the
// order of their cells (frame.photon_sorted on: every place, then every
// second vec4, then every third), then where each bucket of cells begins and
// how many it holds (frame.photon_starts on, two buckets a vec4). Whole
// numbers are kept as the floats they are exactly: below 2^24 each.

// How finely a reading's width is chosen, and how many photons it wants
// (caustics.rs's RINGS and ENOUGH).
const PHOTON_RINGS: u32 = 64u;
const PHOTON_ENOUGH: f32 = 8.0;

// caustics.rs's cell_of and hash: the bucket the cell `c` is in.
fn photon_bucket(c: vec3<i32>) -> u32 {
    let u = vec3<u32>(c);
    return ((u.x * 73856093u) ^ (u.y * 19349663u) ^ (u.z * 83492791u)) & (frame.photon_buckets - 1u);
}

// The buckets a reading of reach `reach` about `position` asks, each once:
// two cells can hash alike, and there are at most two a side, a cell being
// twice as wide as the widest reading.
struct PhotonBuckets {
    count: u32,
    at: array<u32, 8>,
};

fn photon_buckets(position: vec3<f32>, reach: f32) -> PhotonBuckets {
    let low = vec3<i32>(floor((position - vec3<f32>(reach)) / frame.photon_cell));
    let high = vec3<i32>(floor((position + vec3<f32>(reach)) / frame.photon_cell));
    var found: PhotonBuckets;
    found.count = 0u;
    for (var i = 0u; i < 8u; i++) {
        let c = low + vec3<i32>(i32(i >> 2u), i32((i >> 1u) & 1u), i32(i & 1u));
        if (any(c > high)) {
            continue;
        }
        let bucket = photon_bucket(c);
        var asked = false;
        for (var k = 0u; k < found.count; k++) {
            asked = asked || found.at[k] == bucket;
        }
        if (!asked) {
            found.at[found.count] = bucket;
            found.count += 1u;
        }
    }
    return found;
}

// A bucket's photons: the first, and one past the last.
fn photon_run(bucket: u32) -> vec2<u32> {
    let pair = frame_samples[frame.photon_starts + bucket / 2u];
    let run = select(pair.xy, pair.zw, (bucket & 1u) == 1u);
    return vec2<u32>(u32(run.x), u32(run.x) + u32(run.y));
}

// Whether the photon `i` is within the reach of `position` on the side
// `normal` faces, and how far, squared; below nought where it is not
// (CausticMap::near).
fn photon_near(i: u32, position: vec3<f32>, normal: vec3<f32>, reach_squared: f32) -> f32 {
    let place = frame_samples[frame.photon_sorted + i];
    let away = place.xyz - position;
    let distance = dot(away, away);
    if (distance > reach_squared) {
        return -1.0;
    }
    let more = frame_samples[frame.photon_sorted + frame.photon_total + i];
    if (dot(vec3<f32>(place.w, more.xy), normal) < 0.7) {
        return -1.0;
    }
    return distance;
}

// How wide a reading at `position` is, squared: as wide as it takes to hold
// PHOTON_ENOUGH photons, by how close they lie at each step in
// (CausticMap::estimate); below nought where the whole reach holds none.
fn photon_reach(position: vec3<f32>, normal: vec3<f32>) -> f32 {
    let widest = frame.photon_radius * frame.photon_radius;
    let cells = photon_buckets(position, frame.photon_radius);
    var within: array<u32, 64>;
    var any_found = false;
    for (var b = 0u; b < cells.count; b++) {
        let run = photon_run(cells.at[b]);
        for (var i = run.x; i < run.y; i++) {
            let distance = photon_near(i, position, normal, widest);
            if (distance >= 0.0) {
                within[min(u32(distance / widest * f32(PHOTON_RINGS)), PHOTON_RINGS - 1u)] += 1u;
                any_found = true;
            }
        }
    }
    if (!any_found) {
        return -1.0;
    }
    for (var ring = 1u; ring < PHOTON_RINGS; ring++) {
        within[ring] += within[ring - 1u];
    }
    var rings = PHOTON_RINGS;
    loop {
        let found = f32(within[rings - 1u]);
        let wanted = u32(max(ceil(f32(rings) * PHOTON_ENOUGH / max(found, 1.0)), 1.0));
        if (wanted >= rings) {
            break;
        }
        rings = wanted;
    }
    return widest * f32(rings) / f32(PHOTON_RINGS);
}

// The light the photons bring to a surface at `position`, on the side
// `normal` faces, each weighed by the stack `b` in the frame `f`, seen from
// `wo` (CausticMap::estimate with the surface's BSDF).
fn photons_read(position: vec3<f32>, normal: vec3<f32>, b: OpenPbr, f: Frame, wo: vec3<f32>, transmissive: bool) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    let reach = photon_reach(position, normal);
    if (reach < 0.0) {
        return sum;
    }
    let cells = photon_buckets(position, sqrt(reach));
    for (var k = 0u; k < cells.count; k++) {
        let run = photon_run(cells.at[k]);
        for (var i = run.x; i < run.y; i++) {
            if (photon_near(i, position, normal, reach) < 0.0) {
                continue;
            }
            let second = frame_samples[frame.photon_sorted + frame.photon_total + i];
            let third = frame_samples[frame.photon_sorted + 2u * frame.photon_total + i];
            let wi = to_local(f, vec3<f32>(second.zw, third.w));
            if (wi.z > 0.0 || transmissive) {
                sum += openpbr_eval(b, wo, wi) * third.xyz;
            }
        }
    }
    return sum * (1.0 / (PI * reach));
}

// photons_read of the stack's diffuse lobes alone, for a render's passes.
fn photons_read_diffuse(position: vec3<f32>, normal: vec3<f32>, b: OpenPbr, f: Frame, wo: vec3<f32>, transmissive: bool) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    let reach = photon_reach(position, normal);
    if (reach < 0.0) {
        return sum;
    }
    let cells = photon_buckets(position, sqrt(reach));
    for (var k = 0u; k < cells.count; k++) {
        let run = photon_run(cells.at[k]);
        for (var i = run.x; i < run.y; i++) {
            if (photon_near(i, position, normal, reach) < 0.0) {
                continue;
            }
            let second = frame_samples[frame.photon_sorted + frame.photon_total + i];
            let third = frame_samples[frame.photon_sorted + 2u * frame.photon_total + i];
            let wi = to_local(f, vec3<f32>(second.zw, third.w));
            if (wi.z > 0.0 || transmissive) {
                sum += openpbr_eval_selective(b, wo, wi, true, false) * third.xyz;
            }
        }
    }
    return sum * (1.0 / (PI * reach));
}

// The same with nothing to weigh it by: the light that lands there, which a
// shadow catcher measures against what it would get in the open.
fn photons_landed(position: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    let reach = photon_reach(position, normal);
    if (reach < 0.0) {
        return sum;
    }
    let cells = photon_buckets(position, sqrt(reach));
    for (var k = 0u; k < cells.count; k++) {
        let run = photon_run(cells.at[k]);
        for (var i = run.x; i < run.y; i++) {
            if (photon_near(i, position, normal, reach) >= 0.0) {
                sum += frame_samples[frame.photon_sorted + 2u * frame.photon_total + i].xyz;
            }
        }
    }
    return sum * (1.0 / (PI * reach));
}

// CausticMap::open_sky: what the environment and the lamps would bring to a
// point facing `normal` with nothing in the way.
fn photons_open_sky(position: vec3<f32>, normal: vec3<f32>) -> f32 {
    var total = 0.0;
    for (var i = 0u; i < frame.photon_sky; i++) {
        let sky = frame_samples[frame.photon_base + frame.photon_sources + frame.photon_targets + i];
        total += max(dot(sky.xyz, normal), 0.0) * sky.w;
    }
    for (var i = 0u; i < frame.light_count; i++) {
        let draw = lamp_sample(scene_lights[i], position, vec2<f32>(0.5, 0.5));
        let density = select(draw.pdf, 1.0, draw.is_delta);
        if (draw.ok && density > 0.0) {
            total += luminance(draw.radiance) * max(dot(draw.direction, normal), 0.0) / density;
        }
    }
    return total;
}

// caustics.rs's caustic_surface: whether a surface focuses light, all its
// lobes a reflection or a refraction, smooth or nearly so.
fn focuses_light(m: GpuMaterial, b: OpenPbr) -> bool {
    if (pure_delta(b)) {
        return true;
    }
    return !openpbr_has(b, LOBE_DIFFUSE) && !openpbr_has(b, LOBE_SUBSURFACE) && m.specular_roughness <= 0.3;
}

// Whether what the light a floor is shown comes from focuses it instead, by
// its own numbers (integrator.rs's light_from_the_product).
fn throws_light(m: GpuMaterial) -> bool {
    return m.specular_roughness <= 0.3 && (m.transmission_color.w > 0.5 || m.base_metalness > 0.5);
}

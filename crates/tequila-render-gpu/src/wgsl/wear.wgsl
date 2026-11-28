// Scratches (tequila-texture's wear.rs, `scratches`), in the kernel's own
// code. The other wear patterns are built of the program's instructions
// (program.rs's WearOps); scratches are eight cells of a long formula each,
// most of them nothing at a given point, and as instructions the card ran
// every step everywhere and came out 5 to 40 times slower than the
// processor (docs/07 §2.6, item 4). Here, as the processor's Eval does, a
// cell is left the moment its weight is nought.
//
// Every step is the node the instructions would run, with the same code:
// cy_math, cy_vector_math, cy_map_range and cy_white_noise_node at their
// opcodes, so a scratch is the processor's to the bit as the other wear
// patterns are. A product goes through cy_exact before anything adds it,
// as the interpreter's registers round it.
//#include nodes

fn wr_add(a: f32, b: f32) -> f32 { return cy_math(0u, a, b, 0.0); }
fn wr_sub(a: f32, b: f32) -> f32 { return cy_math(1u, a, b, 0.0); }
fn wr_mul(a: f32, b: f32) -> f32 { return cy_exact(cy_math(2u, a, b, 0.0)); }
fn wr_div(a: f32, b: f32) -> f32 { return cy_math(3u, a, b, 0.0); }
fn wr_madd(a: f32, b: f32, c: f32) -> f32 { return cy_math(4u, a, b, c); }
fn wr_sqrt(a: f32) -> f32 { return cy_math(7u, a, 0.0, 0.0); }
fn wr_inv_sqrt(a: f32) -> f32 { return cy_math(8u, a, 0.0, 0.0); }
fn wr_abs(a: f32) -> f32 { return cy_math(9u, a, 0.0, 0.0); }
fn wr_min(a: f32, b: f32) -> f32 { return cy_math(11u, a, b, 0.0); }
fn wr_less(a: f32, b: f32) -> f32 { return cy_math(13u, a, b, 0.0); }
fn wr_sin(a: f32) -> f32 { return cy_math(29u, a, 0.0, 0.0); }
fn wr_cos(a: f32) -> f32 { return cy_math(30u, a, 0.0, 0.0); }
// Map Range's smooth step, clamped, as wear.rs's `smooth`.
fn wr_smooth(x: f32, lo: f32, hi: f32, low: f32, high: f32) -> f32 { return cy_map_range(2u | 16u, x, lo, hi, low, high, 4.0); }
// `a * k + c` and `a + (b - a) * t`.
fn wr_affine(a: f32, k: f32, c: f32) -> f32 { return wr_madd(a, k, c); }
fn wr_mix(a: f32, b: f32, t: f32) -> f32 { return wr_madd(wr_sub(b, a), t, a); }

fn wr_vadd(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> { return cy_vector_math(0u, a, b, vec3<f32>(0.0), 0.0).xyz; }
fn wr_vsub(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> { return cy_vector_math(1u, a, b, vec3<f32>(0.0), 0.0).xyz; }
fn wr_vmadd(a: vec3<f32>, b: vec3<f32>, c: vec3<f32>) -> vec3<f32> { return cy_vector_math(4u, a, b, c, 0.0).xyz; }
fn wr_cross(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> { return cy_vector_math(5u, a, b, vec3<f32>(0.0), 0.0).xyz; }
fn wr_dot(a: vec3<f32>, b: vec3<f32>) -> f32 { return cy_vector_math(10u, a, b, vec3<f32>(0.0), 0.0).x; }
fn wr_length(a: vec3<f32>) -> f32 { return cy_vector_math(12u, a, vec3<f32>(0.0), vec3<f32>(0.0), 0.0).x; }
fn wr_vscale(a: vec3<f32>, s: f32) -> vec3<f32> { return cy_exact3(cy_vector_math(13u, a, vec3<f32>(0.0), vec3<f32>(0.0), s).xyz); }
fn wr_normalize(a: vec3<f32>) -> vec3<f32> { return cy_vector_math(14u, a, vec3<f32>(0.0), vec3<f32>(0.0), 0.0).xyz; }
fn wr_vfloor(a: vec3<f32>) -> vec3<f32> { return cy_vector_math(20u, a, vec3<f32>(0.0), vec3<f32>(0.0), 0.0).xyz; }
// White Noise's Color, its Value in x (Cycles' colour hash starts with it).
fn wr_white(key: vec3<f32>) -> vec3<f32> { return cy_white_noise_node(3u | 16u, key, 0.0).xyz; }

// wear.rs's `whole` and `key`: whole cells from the seed, hashed in whole
// numbers, and a fraction of the use's own.
fn wr_whole(seed: u32, role: u32, axis: u32) -> f32 {
    var h = (seed * 0x9e3779b9u) ^ (role * 0x85ebca6bu) ^ (axis * 0xc2b2ae35u);
    h = h ^ (h >> 15u);
    h = h * 0x2c1b3c6du;
    h = h ^ (h >> 12u);
    h = h * 0x297a2d39u;
    h = h ^ (h >> 15u);
    return f32(h % 2048u);
}

fn wr_key(seed: u32, role: u32, fraction: f32) -> vec3<f32> {
    return vec3<f32>(wr_whole(seed, role, 0u) + fraction, wr_whole(seed, role, 1u) + fraction, wr_whole(seed, role, 2u) + fraction);
}

// wear.rs's `scratches` at the point `p` (scene units), its normal as it
// arrives and its footprint. program.rs's lowering hands over:
// - c1: the frequency, density, longest half-length and its variation,
// - c2: the width, taper, fade and the bend (times 1.6),
// - c3: the wobble, spread, depth variation and the number of layers,
// - means: each layer's average, which it fades into far off,
// clamped as Scratches has them; `direction` is ScratchDirection's order
// (any way, along X, Y or Z, swirls).
fn wr_scratches(p: vec3<f32>, raw_normal: vec3<f32>, footprint: f32, c1: vec4<f32>, c2: vec4<f32>, c3: vec4<f32>, means: vec4<f32>, seed: u32, direction: u32) -> f32 {
    let n = wr_normalize(raw_normal);
    let frequency = c1.x;
    let density = c1.y;
    let half_max = c1.z;
    let length_variation = c1.w;
    let width = c2.x;
    let taper = c2.y;
    let fade = c2.z;
    let bend = c2.w;
    let wobble = c3.x;
    let spread = c3.y;
    let depth_variation = c3.z;
    let layers = u32(c3.w);
    var total = 0.0;
    if (density <= 0.0) {
        return total;
    }
    // The numbers each scratch is drawn by that are the pattern's own,
    // worked out as wear.rs works them out, in f32.
    let pi = f32(3.14159265358979323846);
    let tau = f32(6.28318530717958647692);
    let shorter = cy_exact(-length_variation * half_max);
    let turn_by = cy_exact(spread * pi);
    let turn_from = cy_exact(cy_exact(-0.5 * spread) * pi);
    let wave_k = cy_div(cy_exact(tau * 0.9), half_max);
    let wave_amount = cy_exact(cy_exact(wobble * 0.05) * half_max);
    let swell_k = cy_div(cy_exact(tau * 2.3), half_max);
    let swell_by = cy_exact(wobble * 0.35);
    let curl_by = cy_exact(2.0 * bend);
    let along_k = cy_exact(spread * 1.5) + 0.02;
    for (var index = 0u; index < layers; index++) {
        var scale = 1.0;
        var narrower = 1.0;
        var strength = 1.0;
        if (index == 1u) {
            scale = 2.5;
            narrower = 0.75;
            strength = 0.45;
        } else if (index == 2u) {
            scale = 6.25;
            narrower = 0.55;
            strength = 0.22;
        }
        let f = cy_exact(frequency * scale);
        let layer_width = cy_exact(width * narrower);
        let role = 0x5c7a0000u + index * 16u;
        let at = wr_vscale(p, f);
        let shifted = wr_vadd(at, vec3<f32>(-0.5));
        let base = wr_vfloor(shifted);
        // The footprint in cells, and what a line is widened by for it.
        let reach = wr_mul(footprint, f);
        var widen = wr_mul(reach, 0.7);
        widen = wr_madd(widen, widen, 1e-12);
        let half_wide = cy_exact(0.5 * layer_width);
        var sum = 0.0;
        // The two cells nearest along each axis hold every scratch that can
        // reach the point.
        for (var corner = 0u; corner < 8u; corner++) {
            let step = vec3<f32>(f32(corner & 1u), f32((corner >> 1u) & 1u), f32(corner >> 2u));
            let cell = wr_vadd(base, step);
            // Where its middle is, and where its wobble starts;
            let jitter = wr_white(wr_vadd(cell, wr_key(seed, role, 0.5)));
            let phase = jitter.x;
            let middle = wr_vadd(cell, jitter);
            let q = wr_vsub(at, middle);
            let distance = wr_length(q);
            let held = wr_smooth(distance, 0.45, 0.5, 1.0, 0.0);
            if (held == 0.0) {
                continue;
            }
            // whether it is there, how long it is, how it bends and how deep;
            let chance = wr_white(wr_vadd(cell, wr_key(seed, role + 1u, 0.75)));
            let deep = chance.x;
            let present = wr_less(chance.x, density);
            if (present == 0.0) {
                continue;
            }
            // drawn where the surface passes near the middle.
            let off = wr_dot(q, n);
            let near = wr_smooth(wr_abs(off), 0.15, 0.25, 1.0, 0.0);
            if (near == 0.0) {
                continue;
            }
            let h = wr_affine(chance.y, shorter, half_max);
            var a: f32;
            var b: f32;
            var curve: f32;
            var swell_phase: f32;
            if (direction == 4u) {
                // Arcs about the place a pad went round, one per block of
                // three cells each way.
                let block = wr_vfloor(wr_vscale(cell, 1.0 / 3.0));
                let pad_white = wr_white(wr_vadd(block, wr_key(seed, role + 3u, 0.125)));
                swell_phase = pad_white.x;
                let pad = wr_vscale(wr_vadd(block, pad_white), 3.0);
                let from_pad = wr_vsub(middle, pad);
                let up = wr_dot(n, from_pad);
                let square = wr_dot(from_pad, from_pad);
                let radius = wr_sqrt(wr_sub(square, wr_mul(up, up)));
                let round = wr_dot(n, wr_cross(from_pad, q));
                let straight = wr_dot(q, from_pad);
                let inward = wr_sub(wr_mul(off, up), straight);
                let a0 = wr_div(round, radius);
                let b0 = wr_div(inward, radius);
                let angle = wr_affine(chance.z, turn_by, turn_from);
                let c = wr_cos(angle);
                let si = wr_sin(angle);
                a = wr_madd(a0, c, wr_mul(b0, si));
                b = wr_sub(wr_mul(b0, c), wr_mul(a0, si));
                curve = wr_min(wr_div(1.0, radius), wr_div(2.0, h));
            } else {
                let turn = wr_white(wr_vadd(cell, wr_key(seed, role + 2u, 0.25)));
                swell_phase = turn.x;
                var d: vec3<f32>;
                if (direction == 0u) {
                    d = wr_vmadd(turn, vec3<f32>(2.0), vec3<f32>(-1.0));
                } else {
                    // The axis, pushed off it by the spread.
                    var axis = vec3<f32>(0.0);
                    axis[direction - 1u] = 1.0;
                    d = wr_vmadd(turn, vec3<f32>(cy_exact(2.0 * along_k)), axis - vec3<f32>(along_k));
                }
                let dn = wr_dot(d, n);
                let dd = wr_dot(d, d);
                let qd = wr_dot(q, d);
                let across = wr_dot(n, wr_cross(d, q));
                let length = wr_sqrt(wr_sub(dd, wr_mul(dn, dn)));
                let along = wr_sub(qd, wr_mul(off, dn));
                a = wr_div(along, length);
                b = wr_div(across, length);
                curve = wr_div(wr_affine(chance.z, curl_by, -bend), h);
            }
            let t = wr_div(a, h);
            // Bent: a parabola through the middle.
            let slope = wr_mul(curve, a);
            let sag = wr_mul(slope, a);
            b = wr_madd(sag, -0.5, b);
            // Wobble: the line wanders, and its width comes and goes.
            let wave = wr_sin(wr_madd(a, wave_k, wr_mul(phase, tau)));
            b = wr_madd(wave, wave_amount, b);
            let swell = wr_affine(wr_sin(wr_madd(a, swell_k, wr_mul(swell_phase, tau))), swell_by, 1.0);
            // Narrowing to the ends, and deeper scratches wider.
            let narrowing = wr_affine(wr_mul(t, t), -taper, 1.0);
            let depth = wr_affine(deep, -depth_variation, 1.0);
            let wider = wr_affine(depth, half_wide, half_wide);
            let w = wr_mul(wr_mul(narrowing, swell), wider);
            // Widened to the footprint, dimmed by as much.
            let widened = wr_sqrt(wr_madd(w, w, widen));
            let dim = wr_div(w, widened);
            // How far across, square to the bent line, in widths.
            let lean = wr_inv_sqrt(wr_madd(slope, slope, 1.0));
            let across_w = wr_div(wr_mul(wr_abs(b), lean), widened);
            let groove = wr_smooth(across_w, 0.0, 1.0, 1.0, 0.0);
            let ends = wr_smooth(wr_abs(t), 1.0 - fade, 1.0, 1.0, 0.0);
            var value = wr_mul(groove, ends);
            value = wr_mul(value, held);
            value = wr_mul(value, near);
            value = wr_mul(value, present);
            value = wr_mul(value, dim);
            value = wr_mul(value, depth);
            sum = wr_add(sum, value);
        }
        sum = wr_mul(wr_min(sum, 1.0), strength);
        // Far off, a layer is the share of the surface it covers.
        let far = wr_smooth(reach, 0.08, 0.3, 0.0, 1.0);
        total = wr_add(total, wr_mix(sum, means[index], far));
    }
    return wr_min(total, 1.0);
}

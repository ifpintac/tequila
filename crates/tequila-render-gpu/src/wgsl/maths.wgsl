// The kernel's own sines, arcs, powers and logarithms under the names
// shader.rs's with_own_maths gives them in the place of WGSL's, for a card
// whose own nobody has held to the processor's: Vulkan lets a sine be 2^-11
// out, and an arc 4096 units in the last place. On Intel's built-in chip
// they are 1% of the time, and what is left apart of the noisiest wall goes
// from 61 pixels to 55 (NVIDIA's own: 50; docs/07 2.6, item 22).

fn own_sin(t: f32) -> f32 {
    return md_sincos(t).x;
}

fn own_cos(t: f32) -> f32 {
    return md_sincos(t).y;
}

fn own_acos(x: f32) -> f32 {
    return 2.0 * tex_atan2(sqrt(max(1.0 - x, 0.0)), sqrt(max(1.0 + x, 0.0)));
}

fn own_asin(x: f32) -> f32 {
    return tex_atan2(x, sqrt(max((1.0 - x) * (1.0 + x), 0.0)));
}

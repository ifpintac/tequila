// Caustic photons traced on the card (docs/01 6.5): caustics.rs's
// trace_photons, photon for photon. Each leaves a lamp or the sky towards
// what focuses light, goes through what does, and is kept where it first
// lands on anything else. Joined to the transport (shader.rs's
// photons_source), whose rays, media, materials and lamps it uses; a
// pipeline of its own, built for the scenes whose render asks for photons.

// A photon as it sets out; not `ok` where its draw carries nothing.
struct PhotonStart {
    ok: bool,
    origin: vec3<f32>,
    direction: vec3<f32>,
    power: vec3<f32>,
    // The lamp it is from, NO_LIGHT for the sky.
    lamp: u32,
};

fn photon_draw2(s: ptr<function, Sampler>) -> vec2<f32> {
    let a = sampler_next_unstructured(s);
    let b = sampler_next_unstructured(s);
    return vec2<f32>(a, b);
}

// caustics.rs's on_disc: a point on a disc of radius `radius` about
// `centre`, facing `normal`.
fn photon_on_disc(centre: vec3<f32>, normal: vec3<f32>, radius: f32, u: vec2<f32>) -> vec3<f32> {
    let f = frame_of(normal);
    let offset = vec2<f32>(2.0 * u.x - 1.0, 2.0 * u.y - 1.0);
    var d = vec2<f32>(0.0);
    if (offset.x != 0.0 || offset.y != 0.0) {
        var r = offset.y;
        var theta = PI / 2.0 - (PI / 4.0) * (offset.x / offset.y);
        if (abs(offset.x) > abs(offset.y)) {
            r = offset.x;
            theta = (PI / 4.0) * (offset.y / offset.x);
        }
        d = vec2<f32>(r * cos(theta), r * sin(theta));
    }
    return centre + f.t * (d.x * radius) + f.b * (d.y * radius);
}

// caustics.rs's Target::met_by.
fn photon_meets(target_sphere: vec4<f32>, origin: vec3<f32>, direction: vec3<f32>) -> bool {
    let to = target_sphere.xyz - origin;
    let along = dot(to, direction);
    let squared = target_sphere.w * target_sphere.w;
    let away = dot(to, to);
    return away <= squared || (along > 0.0 && away - along * along <= squared);
}

// caustics.rs's aimed: a photon on its way from the lamp `l` to the sphere
// at `centre`, and its power were it the only one.
fn photon_aimed(l: GpuLight, centre: vec3<f32>, radius: f32, first: vec2<f32>, second: vec2<f32>, third: vec2<f32>) -> PhotonStart {
    var start: PhotonStart;
    start.ok = false;
    let to_lamp = l.position.xyz - centre;
    if (l.kind == LIGHT_SPOT) {
        let d = sqrt(dot(to_lamp, to_lamp));
        let wide = photon_wide_at(d, false, radius);
        let cone = LT_TAU * (1.0 - l.cos_a);
        if (cone * d * d < PI * wide * wide) {
            let c = 1.0 - second.x * (1.0 - l.cos_a);
            let s = sqrt(max(1.0 - c * c, 0.0));
            let phi = LT_TAU * second.y;
            start.origin = l.position.xyz;
            start.direction = to_world(frame_of(l.normal.xyz), vec3<f32>(s * cos(phi), s * sin(phi), c));
            start.power = l.radiance.xyz * (spot_falloff(l, c) * cone);
            start.ok = light_has(l, LF_ENABLED) && any(start.power != vec3<f32>(0.0));
            return start;
        }
    }
    let seen = lamp_sample(l, centre, first);
    var way = seen.direction;
    var d = seen.distance;
    var endless = seen.infinite;
    if (!seen.ok) {
        if (l.kind != LIGHT_AREA && l.kind != LIGHT_SPOT && l.kind != LIGHT_IES) {
            return start;
        }
        d = sqrt(dot(to_lamp, to_lamp));
        if (!(d > 0.0)) {
            return start;
        }
        way = to_lamp * (1.0 / d);
        endless = false;
    }
    let wide = photon_wide_at(d, endless, radius);
    let at = photon_on_disc(centre, way, wide, second);
    let draw = lamp_sample(l, at, third);
    if (!draw.ok) {
        return start;
    }
    let density = select(draw.pdf, 1.0, draw.is_delta);
    if (density <= 0.0 || all(draw.radiance == vec3<f32>(0.0))) {
        return start;
    }
    let toward = abs(dot(draw.direction, way));
    start.power = draw.radiance * (toward * (PI * wide * wide) / density);
    start.origin = at + draw.direction * select(draw.distance * (1.0 - 1e-4), frame.photon_far, draw.infinite);
    start.direction = -draw.direction;
    start.ok = true;
    return start;
}

// How wide the sphere of radius `radius` is as seen from `d` away.
fn photon_wide_at(d: f32, endless: bool, radius: f32) -> f32 {
    if (endless) {
        return radius;
    }
    if (d > radius * 1.001) {
        return radius * d / sqrt(d * d - radius * radius);
    }
    return radius * 4.0;
}

// trace_photons for one photon: its source by the sources' shares, and its
// way from there.
fn photon_start(s: ptr<function, Sampler>) -> PhotonStart {
    var start: PhotonStart;
    start.ok = false;
    let u = sampler_next_unstructured(s);
    var chosen = frame.photon_sources - 1u;
    for (var i = 0u; i < frame.photon_sources; i++) {
        if (u < frame_samples[frame.photon_base + i].z) {
            chosen = i;
            break;
        }
    }
    // The lamp, or below nought for the sky; the target; the running share;
    // its own.
    let source = frame_samples[frame.photon_base + chosen];
    let aimed_at = u32(source.y);
    let sphere = frame_samples[frame.photon_base + frame.photon_sources + aimed_at];
    let centre = sphere.xyz;
    let radius = sphere.w;
    let emitted = f32(frame.photon_total) * source.w;
    if (source.x < 0.0) {
        let e = env_sample_sky(vec3<f32>(0.0), photon_draw2(s));
        if (!e.ok) {
            return start;
        }
        var towards = e.direction;
        var pdf = e.pdf;
        var back = frame.photon_far;
        if (dome_finite()) {
            let seen = dome_from_centre(centre, e.direction);
            if (!seen.ok) {
                return start;
            }
            towards = seen.direction;
            pdf = e.pdf * seen.jacobian;
            back = min(seen.distance * 0.999, frame.photon_far);
        }
        if (!(pdf > 0.0) || all(e.radiance == vec3<f32>(0.0))) {
            return start;
        }
        let at = photon_on_disc(centre, towards, radius, photon_draw2(s));
        start.origin = at + towards * back;
        start.direction = -towards;
        start.power = e.radiance * (PI * radius * radius / (pdf * emitted));
        start.lamp = NO_LIGHT;
    } else {
        let lamp = u32(source.x);
        let first = photon_draw2(s);
        let second = photon_draw2(s);
        let third = photon_draw2(s);
        start = photon_aimed(scene_lights[lamp], centre, radius, first, second, third);
        if (!start.ok) {
            return start;
        }
        start.power = start.power * (1.0 / emitted);
        start.lamp = lamp;
    }
    start.ok = false;
    if (!is_finite3(start.power) || all(start.power == vec3<f32>(0.0))) {
        return start;
    }
    // CausticPlan::sends: of all the targets it passes, the first's alone.
    for (var i = 0u; i < frame.photon_targets; i++) {
        if (photon_meets(frame_samples[frame.photon_base + frame.photon_sources + i], start.origin, start.direction)) {
            start.ok = i == aimed_at;
            return start;
        }
    }
    return start;
}

fn photon_strongest(c: vec3<f32>) -> f32 {
    return max(c.x, max(c.y, c.z));
}

// Where photon `index` landed, written down; nothing of it elsewhere.
fn photon_keep(index: u32, position: vec3<f32>, normal: vec3<f32>, direction: vec3<f32>, power: vec3<f32>) {
    let at = frame.photon_raw + 3u * index;
    let way_back = -direction;
    frame_samples[at] = vec4<f32>(position, normal.x);
    frame_samples[at + 1u] = vec4<f32>(normal.yz, way_back.xy);
    frame_samples[at + 2u] = vec4<f32>(power, way_back.z);
}

// trace_photon: one photon through what focuses light to where it lands.
fn photon_trace(index: u32, set_out: PhotonStart, s: ptr<function, Sampler>) {
    var origin = set_out.origin;
    var direction = set_out.direction;
    var power = set_out.power;
    let strongest = photon_strongest(power);
    let most = max(frame.max_transmission_bounces, 4u) + 4u;
    var media: Media;
    var focused = 0u;
    var crossings = 0u;
    var wavelength = 0.0;
    var lamp: GpuLight;
    let from_lamp = set_out.lamp != NO_LIGHT;
    if (from_lamp) {
        lamp = scene_lights[set_out.lamp];
    }
    while (focused <= most) {
        let hit = walk_ray(walk_new(WALK_FIRST, origin, direction, 3.0e38)).hit;
        if (hit.kind == RAY_QUERY_INTERSECTION_NONE) {
            return;
        }
        let inst = scene_instances[hit.instance_custom_data];
        var surf = surface_of(hit);
        if (dot(direction, surf.geometric) > 0.0) {
            surf.geometric = -surf.geometric;
            surf.shading = -surf.shading;
            surf.backfacing = true;
        }
        let beyond = offset_at(surf.position, -surf.geometric, surf.magnitude);
        // A lamp's stand-in is not there for light, and what casts none of
        // its light's shadow is passed.
        let open = (inst.flags & INSTANCE_CASTS_SHADOWS) == 0u || (FEATURE_SHADOW_LINKS && from_lamp && !lamp_casts(lamp, inst.instance));
        if ((inst.flags & INSTANCE_STAND_IN) != 0u || open) {
            if (crossings >= MAX_CUTOUT_CROSSINGS) {
                return;
            }
            crossings += 1u;
            origin = beyond;
            continue;
        }
        let lit = !from_lamp || lamp_lights(lamp, inst.instance);
        // What absorbs on the way; a medium that scatters ends it.
        let top = media_top(media, NO_MEDIUM);
        if (FEATURE_GLASS && top != NO_MEDIUM) {
            let inside = media_at(media, top);
            let medium = scene_materials[inside.material];
            if ((medium.glass & GLASS_VOLUME) != 0u) {
                power = power * transmittance_over(medium, hit.t);
            }
            if (medium_scatters(inside)) {
                return;
            }
        }
        if (FEATURE_FLOOR && inst.catcher != NO_CATCHER && frame.ground_illumination == 0u) {
            if (focused > 0u && lit && scene_catchers[inst.catcher].shadows != 0u) {
                photon_keep(index, surf.position, surf.geometric, direction, power);
            }
            return;
        }
        let of_material = hit_material(hit);
        let base = scene_materials[of_material];
        var boundary = FEATURE_GLASS && (base.glass & GLASS_BOUNDARY) != 0u;
        let solid = select(inst.instance, inst.solid, boundary);
        if (boundary && crossings < MAX_CUTOUT_CROSSINGS && media_beyond(media, solid, base.medium_priority) == media_solid(media, top)) {
            crossings += 1u;
            var by_hole = false;
            if (FEATURE_CUTOUTS && (frame.glass_flags & SCENE_CUTOUTS) != 0u && media_position(media, solid) == NO_MEDIUM) {
                let opacity = opacity_all_over(of_material);
                by_hole = opacity < 0.999 && sampler_next_unstructured(s) >= opacity;
            }
            media_cross(&media, solid, select(base.medium_priority, HOLLOW, by_hole), base.base_ior, of_material);
            origin = beyond;
            continue;
        }
        if (dot(surf.shading, surf.geometric) <= 0.0) {
            surf.shading = surf.geometric;
        }
        var material = base;
        var normal = surf.shading;
        if (FEATURE_PROGRAMS && (scene_programs[of_material].flags & PROGRAM_RUNS) != 0u) {
            let shaded = material_at(of_material, hit, surf, direction, RAY_CAMERA, frame.pixel_spread, surf.shading);
            material = shaded.material;
            normal = shaded.normal;
        }
        let hollow = FEATURE_CUTOUTS && media_hollow_in(media, solid);
        if (FEATURE_CUTOUTS && (frame.glass_flags & SCENE_CUTOUTS) != 0u && material.geometry_opacity < 0.999) {
            if (crossings < MAX_CUTOUT_CROSSINGS && sampler_next_unstructured(s) >= material.geometry_opacity) {
                let waxy = material.subsurface_color.w > 1e-4 && (material.glass & GLASS_THIN) == 0u;
                if (boundary || waxy || hollow) {
                    media_cross(&media, solid, HOLLOW, 1.0, 0u);
                }
                crossings += 1u;
                origin = beyond;
                continue;
            }
        }
        // Met from inside by what came in by a hole, a skin (integrator.rs's
        // skin).
        if (hollow) {
            boundary = false;
            if ((material.glass & GLASS_THIN) == 0u && material.transmission_tint.w > 0.0) {
                material.transmission_color = vec4<f32>(1.0, 1.0, 1.0, material.transmission_color.w);
            }
            material.glass = (material.glass | GLASS_THIN) & ~GLASS_BOUNDARY;
        }
        if (FEATURE_DISPERSION && material.transmission_color.w > 0.0 && material.film.w > 0.0) {
            if (wavelength <= 0.0) {
                wavelength = dispersion_sample(sampler_next_unstructured(s));
                power = power * dispersion_weight(wavelength);
            }
            material.specular_ior = dispersion_ior_at(material.specular_ior, material.film.w, wavelength);
        }
        var from_inside = false;
        var relative = material.specular_ior;
        if (boundary) {
            let n_here = media_ior_of(media, media_solid(media, top), 1.0);
            let n_there = media_ior_of(media, media_beyond(media, solid, base.medium_priority), material.specular_ior);
            if (n_there >= n_here) {
                relative = cy_div(n_there, n_here);
            } else {
                from_inside = true;
                relative = cy_div(n_here, n_there);
            }
        }
        var lobes = material;
        if (abs(relative - material.specular_ior) > 1e-6) {
            lobes.specular_ior = relative;
        }
        let bsdf = openpbr_build(lobes, 0.0, false, from_inside);
        if (!focuses_light(lobes, bsdf)) {
            if (focused > 0u && lit) {
                photon_keep(index, surf.position, surf.geometric, direction, power);
            }
            return;
        }
        let f = frame_of(normal);
        let wo = to_local(f, -direction);
        if (wo.z <= 0.0) {
            return;
        }
        let u = photon_draw2(s);
        let way = openpbr_sample(bsdf, wo, u, sampler_next_unstructured(s));
        if (!way.ok || way.pdf <= 0.0 || all(way.f == vec3<f32>(0.0))) {
            return;
        }
        let onward = to_world(f, way.wi);
        if (!way.is_transmission && dot(onward, surf.geometric) <= 0.0) {
            return;
        }
        // Flux, not radiance: a photon's power does not change with the
        // solid angle it is squeezed into.
        var weight = way.f * (abs(way.wi.z) / way.pdf);
        if (way.is_transmission) {
            weight = weight * (way.eta * way.eta);
            if (boundary || hollow) {
                media_cross(&media, solid, material.medium_priority, material.specular_ior, of_material);
            }
        }
        power = power * weight;
        focused += 1u;
        if (!is_finite3(power) || all(power == vec3<f32>(0.0))) {
            return;
        }
        let carried = photon_strongest(power) / max(strongest, 1e-12);
        if (carried < 0.1) {
            if (sampler_next_unstructured(s) >= carried) {
                return;
            }
            power = power * (1.0 / carried);
        }
        origin = offset_at(surf.position, select(surf.geometric, -surf.geometric, way.is_transmission), surf.magnitude);
        direction = onward;
    }
}

@compute @workgroup_size(64)
fn photon_main(@builtin(global_invocation_id) id: vec3<u32>) {
    let index = frame.photon_from + id.x;
    if (index >= frame.photon_to) {
        return;
    }
    cy_zero = frame.mode & 0x80000000u;
    // None, until it lands.
    frame_samples[frame.photon_raw + 3u * index + 2u] = vec4<f32>(-1.0, 0.0, 0.0, 0.0);
    // A stream of its own, apart from every pixel's (trace_photons).
    var s = sampler_new(index % 4096u, 1000000u + index / 4096u, frame.photon_pass, frame.scene_seed ^ 0x9e3779b9u);
    let set_out = photon_start(&s);
    if (set_out.ok) {
        photon_trace(index, set_out, &s);
    }
}

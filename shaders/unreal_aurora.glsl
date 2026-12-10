// IncredibleEarth80K Aurora V2 volumetric raymarcher (standalone, zero live
// OVATION sync and zero tiling_noise VRAM dependency). Uses analytical inner/
// outer shell intersection [98..321 km], hoisted rotations, day-side early-out,
// crisp sparse folded curtains with high-frequency vertical ray flutes, and
// physical N2+ pink-magenta / 557.7 nm emerald / 630 nm crimson emission.
#ifndef UNREAL_AURORA_GLSL
#define UNREAL_AURORA_GLSL

const float UNREAL_AURORA_BOT_R = surface_radius * (1.0 + UP_AURORA_BOTTOM_KM / 6378.137);
const float UNREAL_AURORA_TOP_R = surface_radius * (1.0 + (UP_AURORA_BOTTOM_KM + UP_AURORA_HEIGHT_KM) / 6378.137);

float unreal_aurora_hash(vec2 p) {
    p = fract(p * vec2(0.1031, 0.1030));
    p += dot(p, p.yx + 33.33);
    return fract((p.x + p.y) * p.x);
}

float unreal_aurora_vnoise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = p - i;
    f = f * f * (3.0 - 2.0 * f);
    float a = unreal_aurora_hash(i);
    float b = unreal_aurora_hash(i + vec2(1.0, 0.0));
    float c = unreal_aurora_hash(i + vec2(0.0, 1.0));
    float d = unreal_aurora_hash(i + vec2(1.0, 1.0));
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

// Sparse, razor-thin folded auroral curtains striated with fine field-aligned
// vertical ray pillars (100% procedural — frees 21.3 MiB tiling-noise VRAM).
float unreal_aurora_curtains(
    vec3 n, float time_s, mat2 rot1, mat2 rot2, float u_alt, float footprint_km
) {
    float hemi = n.z >= 0.0 ? 1.0 : -1.0;
    vec2 pr1 = rot1 * (n.xy * 2.85) + vec2(0.35 * hemi, -0.22 * hemi);
    vec2 pr2 = rot2 * (n.xy * 4.60) + vec2(-0.41 * hemi, 0.57 * hemi);

    // Sinuous domain warp producing folded ISS-like auroral arcs.
    float w1 = unreal_aurora_vnoise(pr1 * 1.45 + vec2(0.0, time_s * 0.010));
    float w2 = unreal_aurora_vnoise(pr1 * 2.85 - vec2(time_s * 0.009, 0.0) + 4.7);
    vec2 warp = vec2(w1 - 0.5, w2 - 0.5) * 1.30;

    float f1 = unreal_aurora_vnoise(pr1 * 2.35 + warp);
    float f2 = unreal_aurora_vnoise(pr2 * 1.75 - warp * 0.65 + 11.3);
    // Sharp narrow ribbon folds (leaving dark starry sky between curtains like UE5).
    float r1 = 1.0 - abs(2.0 * f1 - 1.0);
    float r2 = 1.0 - abs(2.0 * f2 - 1.0);
    float r1_4 = r1 * r1; r1_4 *= r1_4;
    float r2_4 = r2 * r2; r2_4 *= r2_4;
    float ribbon1 = r1_4 * r1_4 * r1_4; // r1^12 — crisp luminous curtain sheet
    float ribbon2 = r2_4 * r2_4 * r2_4 * r2_4; // r2^16 — secondary fine arc
    float patch_mask = smoothstep(0.24, 0.70, unreal_aurora_vnoise(pr1 * 1.15 - vec2(time_s * 0.005, 2.3)));
    float ribbons = smoothstep(0.08, 0.60, max(ribbon1, 0.85 * ribbon2)) * patch_mask;
    if (ribbons <= 0.001) return 0.0;

    // Fine magnetic-field-aligned vertical ray pillars (strictly independent of
    // altitude r, faded cleanly with footprint_km to prevent globe aliasing).
    float fine_w = 1.0 - smoothstep(10.0, 95.0, footprint_km);
    float ultra_w = 1.0 - smoothstep(4.0, 40.0, footprint_km);
    vec2 ray_p1 = pr1 * 32.0 + warp * 5.0 + vec2(time_s * 0.04, 0.0);
    vec2 ray_p2 = pr2 * 56.0 - warp * 4.0 + vec2(0.0, time_s * 0.06);
    float p1 = unreal_aurora_vnoise(ray_p1);
    float p2 = unreal_aurora_vnoise(ray_p2);
    float flutes = mix(1.0, 0.14 + 1.85 * p1 * p1 * sqrt(p1), fine_w)
                 * mix(1.0, 0.40 + 1.35 * p2 * p2, ultra_w);
    float contrast = mix(1.10, 1.42, u_alt);
    return pow(clamp(ribbons * flutes, 0.0, 1.85), contrast);
}

// Subtle emerald bounce tint for polar night clouds directly beneath the auroral oval.
vec3 unreal_aurora_cloud_bounce(vec3 n, vec3 sun, float sun_irradiance) {
    if (abs(n.z) < 0.82) return vec3(0.0);
    float night_vis = 1.0 - smoothstep(-0.14, -0.02, dot(n, sun));
    if (night_vis <= 0.0) return vec3(0.0);
    float pole_sin = length(n.xy);
    if (pole_sin >= UP_AURORA_OUTER_SIN) return vec3(0.0);
    float outer = clamp(1.0 - pole_sin / UP_AURORA_OUTER_SIN, 0.0, 1.0);
    float inner = clamp(1.0 - pole_sin / UP_AURORA_INNER_SIN, 0.0, 1.0);
    float oval = max(outer * outer * outer - inner * inner * inner, 0.0);
    return vec3(0.08, 1.0, 0.30) * (oval * night_vis * (PI / UP_SUN_LUX) * sun_irradiance * 0.9);
}

void unreal_aurora_march_segment(
    vec3 camera, vec3 ray, vec3 sun, float seg_t0, float seg_t1, int steps,
    float jitter, float pixel_angle, float time_s, mat2 rot1, mat2 rot2,
    inout vec3 accum
) {
    if (seg_t1 <= seg_t0 || steps <= 0) return;
    float dt = (seg_t1 - seg_t0) / float(steps);
    float step_km = dt * KM_PER_UNIT;
    for (int i = 0; i < steps; ++i) {
        float ts = seg_t0 + (float(i) + jitter) * dt;
        vec3 p = camera + ray * ts;
        float r = length(p);
        vec3 n = p / r;
        float pole_sin = length(n.xy);
        if (pole_sin >= UP_AURORA_OUTER_SIN) continue;

        float outer = clamp(1.0 - pole_sin / UP_AURORA_OUTER_SIN, 0.0, 1.0);
        float inner = clamp(1.0 - pole_sin / UP_AURORA_INNER_SIN, 0.0, 1.0);
        float oval = max(outer * outer * outer - inner * inner * inner, 0.0);
        if (oval < 0.005) continue;

        float night_vis = 1.0 - smoothstep(-0.14, -0.02, dot(n, sun));
        if (night_vis <= 0.0) continue;

        float h = (r - surface_radius) * KM_PER_UNIT;
        float u = clamp((h - UP_AURORA_BOTTOM_KM) / UP_AURORA_HEIGHT_KM, 0.0, 1.0);
        float footprint_km = max(ts * pixel_angle * KM_PER_UNIT, step_km * 0.25);
        float density = unreal_aurora_curtains(n, time_s, rot1, rot2, u, footprint_km);
        if (density < 0.001) continue;

        // Physical emission spectrum: crisp lower N2+ pink/magenta fringe (98-112 km)
        // on bright curtain edges -> electric 557.7 nm emerald core -> 630 nm ruby tips.
        float lower_boost = mix(1.95, 1.0, smoothstep(0.08, 0.24, u));
        float pink_fringe = (1.0 - smoothstep(0.02, 0.11, u)) * smoothstep(0.35, 1.0, density);
        vec3 base_col = mix(vec3(0.02, 5.4, 0.20), vec3(2.9, 0.30, 0.95), pink_fringe * 0.48);
        vec3 mid_col = mix(base_col, vec3(2.2, 1.8, 0.22), smoothstep(0.32, 0.68, u));
        vec3 col = mix(mid_col, vec3(2.8, 0.24, 0.52), smoothstep(0.65, 1.0, u)) * lower_boost;
        float v_alpha = smoothstep(0.0, 0.055, u) * pow(max(1.0 - u, 0.0), 0.92);

        accum += col * (density * oval * v_alpha * night_vis * (step_km / UP_AURORA_HEIGHT_KM));
    }
}

// Volumetric march strictly within the [98..321 km] auroral shell (zero wasted steps
// inside the empty 0..98 km inner cavity).
vec3 unreal_aurora_emission(vec3 camera, vec3 ray, vec3 sun, float surface_hit, float sun_irradiance) {
    float b = dot(camera, ray);
    float cam2 = dot(camera, camera);
    float disc_top = b * b - (cam2 - UNREAL_AURORA_TOP_R * UNREAL_AURORA_TOP_R);
    if (disc_top <= 0.0) return vec3(0.0);
    float root_top = sqrt(disc_top);
    float t0 = max(-b - root_top, 0.0);
    float t1 = -b + root_top;
    if (surface_hit > 0.0) t1 = min(t1, surface_hit);
    if (t1 <= t0) return vec3(0.0);

    // Fast latitude + day-side early-out (skips 100% of mid-latitudes AND sunlit poles).
    vec3 p0 = normalize(camera + ray * t0);
    vec3 p1 = normalize(camera + ray * t1);
    vec3 pm = normalize(camera + ray * (0.5 * (t0 + t1)));
    if (max(max(abs(p0.z), abs(p1.z)), abs(pm.z)) < 0.72) return vec3(0.0);
    if (min(min(dot(p0, sun), dot(p1, sun)), dot(pm, sun)) > 0.04) return vec3(0.0);

    // Intersect the inner 98 km shell so every march step lands inside [98..321 km].
    float disc_bot = b * b - (cam2 - UNREAL_AURORA_BOT_R * UNREAL_AURORA_BOT_R);
    float seg1_a = t0, seg1_b = t1;
    float seg2_a = 0.0, seg2_b = 0.0;
    if (disc_bot > 0.0) {
        float root_bot = sqrt(disc_bot);
        float tb0 = -b - root_bot;
        float tb1 = -b + root_bot;
        if (surface_hit > 0.0) {
            seg1_b = min(t1, max(tb0, t0));
        } else {
            seg1_b = min(t1, max(tb0, t0));
            seg2_a = max(t0, tb1);
            seg2_b = t1;
        }
    }
    float len1 = max(seg1_b - seg1_a, 0.0);
    float len2 = max(seg2_b - seg2_a, 0.0);
    float total_km = (len1 + len2) * KM_PER_UNIT;
    if (total_km <= 0.5) return vec3(0.0);

    // Hoist frame-uniform curtain rotations once per pixel (instead of per step).
    float time_s = frame.celestial_state.w;
    float t1a = time_s * 0.007;
    float t2a = time_s * -0.0045;
    float c1 = cos(t1a), s1 = sin(t1a);
    float c2 = cos(t2a), s2 = sin(t2a);
    mat2 rot1 = mat2(c1, -s1, s1, c1);
    mat2 rot2 = mat2(c2, -s2, s2, c2);

    vec2 quad = floor(gl_FragCoord.xy * 0.5);
    vec2 corner = gl_FragCoord.xy - 2.0 * quad - 0.5;
    float jitter = fract(52.9829189 * fract(dot(quad, vec2(0.06711056, 0.00583715)))
        + 0.5 * corner.x + 0.25 * corner.y);
    float pixel_angle = 2.0 * frame.projection_tangents.y / frame.canvas_rect.w;

    int total_steps = int(clamp(ceil(total_km / 30.0), 8.0, 20.0));
    int steps1 = len2 > 0.0 ? max(int(round(float(total_steps) * (len1 / (len1 + len2)))), 4) : total_steps;
    int steps2 = len2 > 0.0 ? max(total_steps - steps1, 4) : 0;

    vec3 accum = vec3(0.0);
    unreal_aurora_march_segment(camera, ray, sun, seg1_a, seg1_b, steps1, jitter, pixel_angle, time_s, rot1, rot2, accum);
    if (steps2 > 0) {
        unreal_aurora_march_segment(camera, ray, sun, seg2_a, seg2_b, steps2, jitter, pixel_angle, time_s, rot1, rot2, accum);
    }
    vec3 rad = accum * (UP_AURORA_BRIGHTNESS * 0.34 * (PI / UP_SUN_LUX) * sun_irradiance);
    float rad_y = dot(rad, vec3(0.2126, 0.7152, 0.0722));
    return rad / (1.0 + 0.18 * rad_y);
}

#endif

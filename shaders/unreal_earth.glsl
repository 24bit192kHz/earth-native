// IncredibleEarth80K max-realism Earth ground, tiled 32K clouds (with planar
// polar cap projection), night city glow + cloud underglow, and atmosphere rim.
// Included by shaders/earth_textured.frag when CLOUD_LOOK == 1.
#ifndef UNREAL_EARTH_GLSL
#define UNREAL_EARTH_GLSL

const float UNREAL_TEXEL_KM = 40075.0 / 32768.0;
const float UNREAL_CLOUD_RELIEF = 3.6;
const float UNREAL_CLOUD_GAIN = 1.0;

bool unreal_cloud_vt_enabled() {
    return (uint(frame.material_state.x) & 2048u) != 0u;
}

float unreal_pow15(float x) {
    float c = max(x, 0.0);
    return c * sqrt(c);
}

// Half-texel clamped reads into the vertically split `unreal-aux.bgra` atlas
// (top half: 4 formation masks; bottom half: desert/land/city-glow/city-core)
// preventing any bilinear bleed across the v = 0.5 seam near poles.
vec4 unreal_masks_sample(vec2 muv) {
    float half_v = 0.5 / float(textureSize(cloud_props_map, 0).y);
    return textureLod(cloud_props_map, vec2(muv.x, clamp(0.5 * muv.y, half_v, 0.5 - half_v)), 0.0);
}

vec4 unreal_aux_sample(vec2 muv) {
    float half_v = 0.5 / float(textureSize(cloud_props_map, 0).y);
    return textureLod(cloud_props_map, vec2(muv.x, clamp(0.5 + 0.5 * muv.y, 0.5 + half_v, 1.0 - half_v)), 0.0);
}

vec2 unreal_lamp_powers(float x) {
    if (x <= 0.0) return UP_LAMP_ZERO;
    float f = clamp((log2(x) + 5.5) * 2.0, 0.0, 19.0);
    int i = min(int(f), 18);
    float t = f - float(i);
    return vec2(mix(UP_LAMP_L125[i], UP_LAMP_L125[i + 1], t),
                mix(UP_LAMP_L4[i], UP_LAMP_L4[i + 1], t));
}

float unreal_street_e3(float mip) {
    float f = clamp(mip, 0.0, 10.0);
    int i = min(int(f), 9);
    return mix(UP_STREET_E3[i], UP_STREET_E3[i + 1], f - float(i));
}

bool unreal_cloud_tile_coords(vec2 uv, int mip, uint cols, out vec2 origin_px, out vec2 local_px) {
    uvec2 dims = uvec2(128u >> uint(mip), 64u >> uint(mip));
    vec2 wuv = fract(uv);
    vec2 grid = wuv * vec2(dims);
    uvec2 page = min(uvec2(grid), dims - 1u);
    uint slot = texelFetch(unreal_cloud_page_table, ivec3(ivec2(page), mip), 0).r;
    if (slot == 0xffffffffu) return false;
    origin_px = vec2(float(slot % cols), float(slot / cols)) * 264.0;
    local_px = fract(grid) * 256.0 + 4.0;
    return true;
}

float unreal_cloud_vt_level(vec2 uv, int mip, uint cols, vec2 inv_atlas) {
    for (int m = mip; m < 2; ++m) {
        vec2 origin, local;
        if (unreal_cloud_tile_coords(uv, m, cols, origin, local)) {
            return textureLod(unreal_cloud_atlas, (origin + local) * inv_atlas, 0.0).r;
        }
    }
    return textureLod(clouds_ba, uv, 0.0).r;
}

// 4-tap cubic B-spline inside a 264x264 wrapped BC4 tile (or full resident mip 0).
// Engaged only under true magnification (lod < -0.5) so native 1:1 views stay
// razor-sharp with a single hardware bilinear tap.
float unreal_cloud_bspline(sampler2D tex, vec2 origin_px, vec2 local_px, vec2 inv_size) {
    vec2 p = local_px - 0.5;
    vec2 i = floor(p);
    vec2 f = p - i;
    vec2 f2 = f * f;
    vec2 f3 = f2 * f;
    vec2 w0 = (1.0 - 3.0 * f + 3.0 * f2 - f3) * (1.0 / 6.0);
    vec2 w1 = (4.0 - 6.0 * f2 + 3.0 * f3) * (1.0 / 6.0);
    vec2 w2 = (1.0 + 3.0 * f + 3.0 * f2 - 3.0 * f3) * (1.0 / 6.0);
    vec2 w3 = f3 * (1.0 / 6.0);
    vec2 g0 = w0 + w1;
    vec2 g1 = w2 + w3;
    vec2 uv0 = (origin_px + i + 0.5 - 1.0 + w1 / g0) * inv_size;
    vec2 uv1 = (origin_px + i + 0.5 + 1.0 + w3 / g1) * inv_size;
    return g0.y * (g0.x * textureLod(tex, vec2(uv0.x, uv0.y), 0.0).r
                 + g1.x * textureLod(tex, vec2(uv1.x, uv0.y), 0.0).r)
         + g1.y * (g0.x * textureLod(tex, vec2(uv0.x, uv1.y), 0.0).r
                 + g1.x * textureLod(tex, vec2(uv1.x, uv1.y), 0.0).r);
}

// 32K tiled BC4 cache + 8x anisotropic 8K tail (1 tap at native ISS scale;
// cubic B-spline only when magnified >1.4x; single rounded-mip tap for shadows/slope).
float unreal_cloud_tap_grad(vec2 uv, vec2 dx, vec2 dy, float lod, bool high_quality) {
    if (unreal_cloud_vt_enabled()) {
        if (lod >= 2.0) {
            return textureGrad(clouds_ba, uv, dx, dy).r;
        }
        ivec2 atlas_sz = textureSize(unreal_cloud_atlas, 0);
        uint cols = max(uint(atlas_sz.x) / 264u, 1u);
        vec2 inv_atlas = 1.0 / vec2(atlas_sz);
        if (!high_quality) {
            int m = clamp(int(floor(lod + 0.5)), 0, 2);
            return m >= 2 ? textureLod(clouds_ba, uv, 0.0).r
                          : unreal_cloud_vt_level(uv, m, cols, inv_atlas);
        }
        if (lod < -0.5) {
            vec2 origin, local;
            if (unreal_cloud_tile_coords(uv, 0, cols, origin, local)) {
                return unreal_cloud_bspline(unreal_cloud_atlas, origin, local, inv_atlas);
            }
            return unreal_cloud_vt_level(uv, 1, cols, inv_atlas);
        }
        if (lod <= 0.10) {
            return unreal_cloud_vt_level(uv, 0, cols, inv_atlas);
        }
        int first = int(floor(lod));
        float blend = lod - float(first);
        float c0 = unreal_cloud_vt_level(uv, first, cols, inv_atlas);
        if (blend < 0.08) return c0;
        float c1 = first == 0 ? unreal_cloud_vt_level(uv, 1, cols, inv_atlas)
                              : textureLod(clouds_ba, uv, 0.0).r;
        return mix(c0, c1, blend);
    }
    if (!high_quality || lod >= -0.5) {
        return textureGrad(clouds_ba, uv, dx, dy).r;
    }
    vec2 size = vec2(textureSize(clouds_ba, 0));
    return unreal_cloud_bspline(clouds_ba, vec2(0.0), uv * size, 1.0 / size);
}

float unreal_cloud_tap(vec2 uv, float lod, bool high_quality) {
    vec2 iso = vec2(exp2(max(lod, 0.0)) / 32768.0, 0.0);
    return unreal_cloud_tap_grad(uv, iso, vec2(0.0, iso.x * 2.0), lod, high_quality);
}

// Singularity-free planar polar projection (matches M_Clouds ProjectedPoleClouds).
float unreal_pole_field(vec3 n, float footprint_km, vec2 shift, bool high_quality) {
    float hemi = n.z >= 0.0 ? 0.0 : 1.0;
    vec2 p = n.xy * 1.15 + shift * 0.5;
    vec2 p2 = vec2(0.60 * p.x - 0.80 * p.y, 0.80 * p.x + 0.60 * p.y);
    vec2 uv1 = fract(p * 0.85 + vec2(0.17 + 0.43 * hemi, 0.31 + 0.37 * hemi));
    vec2 uv2 = fract(p2 * 1.25 + vec2(0.61 - 0.29 * hemi, 0.73 - 0.41 * hemi));
    float lod = max(log2(max(footprint_km / (UNREAL_TEXEL_KM * 0.65), 1.0e-4)), 0.0);
    float c1 = pow(clamp(unreal_cloud_tap(uv1, lod, high_quality), 0.0, 1.0), 1.45);
    float c2 = pow(clamp(unreal_cloud_tap(uv2, lod + 0.5, false), 0.0, 1.0), 1.55);
    return clamp(max(1.25 * c1, 0.95 * c2), 0.0, 1.0);
}

// Evaluate M_Clouds' 3-layer combined field at (uv, n), blending in planar polar clouds.
float unreal_field_sample(
    vec2 uv, vec2 dx, vec2 dy, vec3 n, float footprint_km, vec2 shift,
    bool high_quality, out vec4 masks_out, out vec4 aux_out
) {
    float pole_w = smoothstep(UP_POLE_LAT_START, UP_POLE_LAT_END, abs(n.z));
    vec2 muv = vec2(fract(uv.x + shift.x / UP_TILING.x), clamp(uv.y + shift.y / UP_TILING.x, 0.0, 1.0));
    masks_out = unreal_masks_sample(muv);
    aux_out = unreal_aux_sample(muv);
    float desert = aux_out.r;
    float eq = 0.0;
    if (pole_w < 0.999 && desert > 0.001) {
        float base_lod = log2(max(footprint_km / UNREAL_TEXEL_KM, 1.0e-4));
        float lod1 = base_lod + log2(UP_TILING.x);
        float lod2 = base_lod + log2(UP_TILING.y);
        float c1 = masks_out.r > 0.001
            ? unreal_pow15(unreal_cloud_tap_grad(fract(UP_TILING.x * uv + UP_OFFSET1 + shift), dx * UP_TILING.x, dy * UP_TILING.x, lod1, high_quality))
            : 0.0;
        float c2 = masks_out.g > 0.001
            ? unreal_pow15(unreal_cloud_tap_grad(fract(UP_TILING.y * uv + UP_OFFSET2 + shift), dx * UP_TILING.y, dy * UP_TILING.y, lod2, high_quality))
            : 0.0;
        float l1 = UP_FORMATION.x * masks_out.r * c1;
        float l12 = l1 + UP_FORMATION.y * masks_out.g * (max(c2, l1) - l1);
        eq = desert * (l12 + masks_out.a * (max(masks_out.b, l12) - l12));
    }
    if (pole_w > 0.001) {
        float polar = unreal_pole_field(n, footprint_km, shift, high_quality);
        return mix(eq, polar, pole_w);
    }
    return eq;
}

// Fast 1-direction neighbor tap reusing centre masks & desert (zero atan/asin,
// samples >= mip 1 for smooth, L2-friendly relief gradient).
float unreal_field_neighbor(vec2 uv, vec3 n, float footprint_km, vec4 masks, float desert) {
    float pole_w = smoothstep(UP_POLE_LAT_START, UP_POLE_LAT_END, abs(n.z));
    if (pole_w > 0.5) {
        return unreal_pole_field(n, max(footprint_km, 2.5), vec2(0.0), false);
    }
    if (desert <= 0.001) return 0.0;
    float base_lod = max(log2(max(footprint_km / UNREAL_TEXEL_KM, 1.0e-4)), 0.5);
    float lod1 = base_lod + log2(UP_TILING.x);
    float lod2 = base_lod + log2(UP_TILING.y);
    float c1 = masks.r > 0.001 ? unreal_pow15(unreal_cloud_tap(fract(UP_TILING.x * uv + UP_OFFSET1), lod1, false)) : 0.0;
    float c2 = masks.g > 0.001 ? unreal_pow15(unreal_cloud_tap(fract(UP_TILING.y * uv + UP_OFFSET2), lod2, false)) : 0.0;
    float l1 = UP_FORMATION.x * masks.r * c1;
    float l12 = l1 + UP_FORMATION.y * masks.g * (max(c2, l1) - l1);
    return desert * (l12 + masks.a * (max(masks.b, l12) - l12));
}

float unreal_opacity(float m, float sun_mu, float view_mu) {
    float day = sun_mu / UP_DAY_LINE + UP_DAY_REACH;
    float veil = clamp(day, 0.0, 0.4);
    float m106 = (clamp(day, 0.0, 1.0) + 0.31) * pow(max(m, 0.0), 1.3);
    float o = veil + mix(m106, m, UP_TOP_DENSITY);
    return clamp(pow(max(o * UP_MASTER_OPACITY, 0.0), UP_MASTER_OPACITY), 0.0, 1.0)
         * max(1.0 - UP_HORIZON_EDGE * pow(1.0 - clamp(view_mu, 0.0, 1.0), UP_HORIZON_CONTRAST), 0.0);
}

// UE5 BRDF.ush GGX / Smith / Schlick specular with exact F90 = saturate(50 * F0).
vec3 unreal_ground_specular(vec3 normal, vec3 sun, vec3 ray, vec3 sun_beam, float water, float unreal_shadow) {
    float view_cos = max(dot(normal, -ray), 0.0);
    float r52 = mix(UP_GROUND_REFLECTION, 1.0, water);
    float r69 = -UP_GROUND_REFLECTION + r52 * (1.0 + UP_GROUND_REFLECTION) / 0.7;
    float smooth_ = UP_WATER_SPREAD * mix(r52, r69, UP_RIVER_LAKES);
    float ocean_shadow = unreal_shadow * UP_SHADOW_OCEAN;
    float rough = clamp(1.0 - (smooth_ - ocean_shadow * ocean_shadow * ocean_shadow), UP_SPEC_SIZE, 1.0);
    float f0 = 0.08 * clamp(smooth_ - ocean_shadow, 0.0, 1.0);
    vec3 h = normalize(sun - ray);
    float nh = max(dot(normal, h), 0.0);
    float nl = max(dot(normal, sun), 0.0);
    float nv = max(view_cos, 1.0e-3);
    float r2 = rough * rough;
    float a2 = r2 * r2;
    float denom = nh * nh * (a2 - 1.0) + 1.0;
    float d = a2 / (PI * denom * denom);
    float k = r2 * 0.5;
    float vis = 0.25 / ((nl * (1.0 - k) + k) * (nv * (1.0 - k) + k));
    float f90 = clamp(50.0 * f0, 0.0, 1.0);
    float fc = pow(1.0 - max(dot(sun, h), 0.0), 5.0);
    return sun_beam * (PI * d * vis * (f0 + (f90 - f0) * fc) * nl);
}

// M_EarthGround80K night city lights + subtle regional lamp variation (reuses shared uaux).
vec3 unreal_ground_night_emissive(
    vec2 map_uv, vec2 map_dx, vec2 map_dy, vec3 normal, vec3 shading_normal,
    vec3 sun, float water, vec4 uaux, float cloud_field, float sun_irradiance
) {
    float ud = dot(normal, sun);
    float ushift = ud - dot(normal, UP_GLOW_SHIFT);
    float uon = pow(clamp(1.0 - (ud + 0.08 + UP_CITY_TURN_ON), 0.0, 1.0), UP_LAMP_EXP);
    uon = uon > 1.0e-4 ? uon : 0.0;
    float uappear = -(ushift + UP_CLOUD_GLOW_APPEAR);
    if (uon <= 0.0 && uappear <= 0.0) return vec3(0.0);
    vec3 ulamps = vec3(0.0);
    if (uon > 0.0) {
        float raw_l = nasa_lights(sample_static(static_night_atlas, night_emission, map_uv, map_dx, map_dy).r);
        vec2 lp = unreal_lamp_powers(raw_l);
        float s3 = unreal_street_e3(log2(max(max(length(map_dx), length(map_dy)) * UP_STREET_SCALE * 1024.0, 1.0)));
        // Subtle regional sodium/LED variation + warm-white megacity core lift.
        vec2 shares = textureLod(lamp_mix, map_uv, 0.0).rg;
        vec3 city_tint = mix(UP_CITY_COLOR, vec3(1.0, 0.84, 0.58), clamp(shares.y * 0.35 + smoothstep(0.70, 0.95, lp.y) * 0.25, 0.0, 0.5));
        vec3 unmasked = UP_UNMASKED * clamp(lp.x - water, 0.0, 1.0) * UP_UNMASKED_COLOR;
        vec3 masked = lp.y * UP_CITY_BRIGHTNESS * city_tint * (clamp(s3 - 0.1 * water, 0.0, 1.0) * 500.0);
        ulamps = max(unmasked, masked) + clamp((1.0 - ushift) / 5.0 * min(uaux.b, 0.45) * UP_NIGHT_GLOW_COLOR, 0.0, 1.0) * UP_NIGHT_GLOW;
    }
    vec3 ucloud = vec3(0.0);
    if (uappear > 0.0 && uaux.b > 0.0 && cloud_field > 0.01) {
        ucloud = min(uappear, 0.3) * pow(uaux.b * 6.0, 3.0) * unreal_pow15(UP_MASTER_OPACITY * cloud_field)
               * UP_CLOUD_CITY_GLOW * UP_CLOUD_CITY_GLOW_COLOR;
    }
    float umountain = pow(mix(UP_NIGHT_MOUNTAIN, 1.0, clamp(dot(shading_normal, normal), 0.0, 1.0)), 15.0);
    vec3 uemissive = (ulamps * uon * UP_TOTAL_CITY_GLOW + uaux.r * ucloud) * umountain
        + uaux.r * ucloud * UP_CLOUD_GLOW_ON_MOUNTAINS
        + uon * UP_CITY_CENTER_GLOW * uaux.a * uaux.g * UP_CITY_CENTER_COLOR;
    return max(uemissive * (PI / UP_SUN_LUX) * sun_irradiance, 0.0);
}

// Single-pass M_Clouds shading with smooth 1-tap sunward relief, atmospheric
// terminator reddening, and subtle tight megacity underglow (returns shared uaux).
vec4 unreal_cloud_layer_eval(
    vec3 cloud_normal, vec2 cloud_uv, vec2 udx, vec2 udy, float view_mu, float cloud_mu,
    vec3 sun, vec3 moon, vec3 aurora_bounce, float sun_irradiance,
    out float cloud_field_out, out vec4 aux_out
) {
    float ucl = sqrt(max(1.0 - cloud_normal.z * cloud_normal.z, 0.0));
    float ukm = max(length(vec2(udx.x * 40075.0 * ucl, udx.y * 20037.5)),
                    length(vec2(udy.x * 40075.0 * ucl, udy.y * 20037.5)));
    vec4 masks;
    float um = clamp(unreal_field_sample(cloud_uv, udx, udy, cloud_normal, ukm, vec2(0.0), true, masks, aux_out), 0.0, 1.0);
    cloud_field_out = um;
    float opacity = unreal_opacity(um, cloud_mu, view_mu);
    if (opacity <= 1.0e-4) {
        return vec4(0.0);
    }

    float ud = clamp(cloud_mu / UP_DAY_LINE + UP_DAY_REACH, 0.0, 0.4);
    vec3 uc = UP_DAY_CLOUDS_RAW * (UP_DAY_BRIGHTNESS - cloud_mu / UP_DAY_LINE * 0.5);
    vec3 us = clamp(vec3(1.0, 0.420223, 0.0) * 1500.0
        * (clamp(cloud_mu + UP_SUNSET_REACH_NIGHT, 0.0, 1.0) * 0.25)
        * max((cloud_mu + UP_SUNSET_REACH_DAY) * -0.25, 0.0), 0.0, 1.0);
    vec3 usun = max(us - UP_SUNSET_LOW_CUT, vec3(0.0)) / (1.0 - UP_SUNSET_LOW_CUT) * um * UP_SUNSET_COLOR;
    vec3 udc = um * ud * uc;
    vec3 ubase = (clamp((usun + udc) * (UP_SUNSET_HIGHLIGHT * clamp(cloud_mu, 0.0, 1.0)), 0.0, 1.0) + udc) * 0.5;
    float moon_lift = 0.28 + 0.72 * clamp(dot(cloud_normal, moon) + 0.15, 0.0, 1.0);
    float night_weight = unreal_night_weight(cloud_mu);
    vec3 uemis = (UP_DAY_CLOUDS_RAW * um * ud
            + 0.3 * sqrt(um) * UP_NIGHT_CLOUDS * UP_NIGHT_CLOUDS_COLOR * moon_lift * (1.0 - night_weight))
        * UP_SHADOW_TINT_BRIGHTNESS * UP_SHADOW_TINT;

    // Smoothly ramped 1-direction analytic slope relief toward the light (zero edge
    // contour on thin wisps, zero atan/asin, and L2-friendly mip >= 1 neighbor
    // lookup): toward the Sun, or the Moon once the Sun has set on the cloud tops.
    float moon_mu = dot(cloud_normal, moon);
    bool by_moon = cloud_mu < -0.065;
    vec3 key = by_moon ? moon : sun;
    float key_mu = by_moon ? moon_mu : cloud_mu;
    float key_dot = key_mu;
    float self_shadow = 1.0;
    float relief_w = smoothstep(0.03, 0.22, um);
    if (by_moon) relief_w *= (1.0 - smoothstep(-0.13, -0.065, cloud_mu)) * smoothstep(0.0, 0.01, unreal_moon_share());
    if (relief_w > 0.0 && key_mu > -0.05) {
        vec3 s_tan = key - cloud_normal * key_mu;
        float s_len = length(s_tan);
        if (s_len > 1.0e-4) {
            s_tan /= s_len;
            float ustep = max(ukm, 1.8);
            vec3 n_step = normalize(cloud_normal + s_tan * (ustep / 6378.137));
            float inv_c = 1.0 / max(ucl, 1.0e-3);
            vec3 eu = vec3(cloud_normal.y, -cloud_normal.x, 0.0) * inv_c;
            vec3 ev = cross(cloud_normal, eu);
            vec2 duv = vec2(dot(s_tan, eu) * inv_c * (ustep / 40075.0), dot(s_tan, ev) * (ustep / 20037.5));
            float u_ahead = clamp(unreal_field_neighbor(cloud_uv + duv, n_step, ukm, masks, aux_out.r), 0.0, 1.0);
            float slope_s = clamp(UNREAL_CLOUD_RELIEF * (u_ahead - um), -0.55, 0.55) * relief_w;
            vec3 unormal = normalize(cloud_normal - s_tan * slope_s);
            key_dot = dot(unormal, key);
            float low_key = 1.0 - smoothstep(0.05, 0.45, key_mu);
            self_shadow = 1.0 - 0.28 * relief_w * low_key * smoothstep(0.06, 0.45, u_ahead - um);
        }
    }
    float sun_dot = by_moon ? cloud_mu : key_dot;
    float sun_shadow = by_moon ? 1.0 : self_shadow;
    vec3 cloud_trans = cloud_mu > -0.065
        ? mix(vec3(1.0), light_transmittance(R_GROUND + UP_CLOUD_KM, cloud_mu, SUN_ANGULAR_RADIUS), smoothstep(0.35, -0.02, cloud_mu))
        : vec3(0.0);
    vec3 ulight = cloud_trans * (max(0.25 + 0.5 * sun_dot, 0.0) * sun_shadow)
        + UP_MOONLIGHT * max(0.25 + 0.5 * dot(cloud_normal, moon), 0.0);

    vec3 colour = (ubase * ulight + uemis * (PI / UP_SUN_LUX)) * sun_irradiance * UNREAL_CLOUD_GAIN
        + aurora_bounce * (0.03 * um);
    if (night_weight > 0.0) {
        // Thick tops scatter some of a low Moon's light up, as the Sun's.
        float moon_dot = by_moon ? key_dot : moon_mu;
        float moon_shadow = by_moon ? self_shadow : 1.0;
        const float r_cloud = R_GROUND + UP_CLOUD_KM;
        // Like the sunbeam on these clouds, dimmed by the air only when low.
        float moon_beam = mix(1.0, unreal_moon_beam(r_cloud, moon_mu), smoothstep(0.35, -0.02, moon_mu));
        float flat_light = max(0.15 + 0.85 * moon_mu, 0.0) * moon_beam;
        vec3 night = unreal_night_light(moon_beam,
            max(0.15 + 0.85 * moon_dot, 0.0) * moon_shadow, 0.6 * sky_irradiance_at(r_cloud, moon_mu).g);
        colour += night * (night_weight * UNREAL_NIGHT_CLOUD_ALBEDO * sqrt(um) * unreal_night_gain(flat_light));
    }
    return vec4(colour, opacity);
}

// M_Atmosphere translucent rim shell around the planet limb (exact UE5 match).
vec3 unreal_atmosphere_rim(vec3 camera, vec3 ray, vec3 sun, float earth_distance, float sun_irradiance) {
    float rim_r = surface_radius * (1.0 + UP_RIM_KM / 6378.137);
    float rim_t = sphere_intersection(camera, ray, rim_r);
    if (rim_t <= 0.0 || (earth_distance > 0.0 && rim_t >= earth_distance)) return vec3(0.0);
    vec3 rn = normalize(camera + ray * rim_t);
    float nv = clamp(dot(rn, -ray), 0.0, 1.0);
    float nl = dot(rn, sun);
    float f_grad = clamp(pow(1.0 - nv, UP_RIM_EXP) * UP_RIM_FRESNEL, 0.0, 1.0);
    float f_edge = clamp(pow(1.0 - nv, UP_RIM_EXP_EDGE) * UP_RIM_FRESNEL_EDGE, 0.0, 1.0);
    float mask = clamp(nl / max(UP_RIM_CONTRAST, 1.0e-4) + UP_RIM_LINE, UP_RIM_OPACITY, 1.0);
    vec3 rim = (UP_RIM_GRADIENT_COLOR * UP_RIM_BRIGHTNESS * f_grad
              + UP_RIM_EDGE_COLOR * UP_RIM_BRIGHTNESS_EDGE * f_edge) * mask;
    return rim * (PI / UP_SUN_LUX) * sun_irradiance;
}

#endif

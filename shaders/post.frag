#version 460
#extension GL_GOOGLE_include_directive : require
#include "unreal_profile.glsl"

// Camera stage: lens glare, exposure, sensor response and quantisation. The
// scene passes wrote scene-linear, pre-exposed radiance (white Lambertian
// under a zenith Sun = 1 x pre-exposure) with a full box-filtered mip chain.
//
// The model follows a wide-angle lens on a full-frame sensor behind the ISS
// Cupola window, as in the Earth Observation photo archive:
//  - glare: the lens point-spread function has a long power-law tail
//    (scatter from glass, coatings and the window); near field comes from the
//    mip pyramid, the far field from the bright sources analytically so it
//    stays continuous across monitors;
//  - natural vignetting (cos^4, partly corrected as a camera profile does);
//  - a filmic response, channel mixing and dithered 8 or 10-bit output with
//    exposure-dependent sensor noise.

layout(location = 0) noperspective in vec2 in_uv;
layout(location = 0) out vec4 out_color;

// Specialised at pipeline creation (constant_id = 2) so the Unreal camera stage
// dead-code-eliminates all Live glare/Sen/tone-curve branches.
layout(constant_id = 2) const int CLOUD_LOOK = 0;

layout(set = 0, binding = 0) uniform sampler2D scene;
layout(set = 0, binding = 1) uniform sampler2D bloom_map;

layout(push_constant) uniform PostFrame {
    vec4 tone;        // x contrast, y grade strength, z seed, w noise
    vec4 projection;  // tan half-fov x/y, optical centre x/y (canvas units)
    vec4 canvas;
    vec4 viewport;
    vec4 sun;         // camera-space direction, w angular radius
    vec4 sun_light;   // visible irradiance (pre-exposed), w in front
    vec4 moon;
    vec4 moon_light;
    vec4 earth;       // camera-space direction to the centre, w angular radius
    vec4 finish;      // x 1: store display-encoded, y one step of the display, z sharpening of a still
} post;

const float PI = 3.14159265;

// The Sen look: the picture profile of Sen's live 4K camera on the ISS
// (youtu.be/fO9e9jnhYK8), which the wallpaper is compared against 1:1. It
// renders the open sea deep navy (its red reaches 0 over the sea, where a raw
// camera and EPIC keep the haze's red), the limb and cloud shadows a
// saturated blue and the clouds a cool white: a black point per channel,
// saturation about luma and a white balance, in the display encoding. Fitted
// to class colours (sea by height in the frame, clouds, limb) of registered
// frames (sen-loop fit_look3.py on 08:59 and 09:33 UTC 07 Nov, high and low
// Sun, with Sen's exposure: no day lift; saturation held to 1.5 so land stays
// plausible; red and green share black point and gain, so land keeps its
// hue: fitted freely they turned deserts salmon). Daytime only: it fades out
// over the first half of the night series, since its black point crushed
// the dim lamps of a twilight frame. EARTH_NATIVE_LOOK=physical turns it off.
const vec3 SEN_BLACK = vec3(0.080, 0.080, 0.113);
const float SEN_SATURATION = 1.5;
const vec3 SEN_GAIN = vec3(0.976, 0.976, 1.162);

// Film-like response: a short toe, linear mid-tones and a long shoulder that
// reaches white only asymptotically (clouds keep texture, lights bloom to
// white instead of clipping to a flat colour).
vec3 camera_curve(vec3 x) {
    // Clamped and written as x * (x / (x + c)) so very bright sources cannot
    // overflow to inf/NaN (which printed coloured specks on the Moon).
    x = clamp(x, vec3(0.0), vec3(1.0e4));
    x = x * (x / (x + 0.004));
    const float knee = 0.55;
    vec3 shoulder = knee + (1.0 - knee) * (1.0 - exp(-(x - knee) / (1.0 - knee)));
    return mix(x, shoulder, step(knee, x));
}

// Unreal IncredibleEarth80K ACES filmic tonemapper + ColorCorrection PostProcessVolume:
// Pre-multiplied 2-matrix AP1 + BlueCorrection (0.6) + compile-time film constants.
const vec3 AP1_Y = vec3(0.2722287, 0.6740818, 0.0536895);

vec3 unreal_grade(vec3 linear_srgb) {
    vec3 c = UNREAL_IN_AP1 * (max(linear_srgb, vec3(0.0)) * UP_WHITE_BALANCE);
    c = max(pow(max(c, vec3(1.0e-7)) * (1.0 / 0.18), vec3(UP_COLOR_CONTRAST)) * 0.18, vec3(0.0));
    c = mix(vec3(dot(c, AP1_Y)), c, 0.96);
    vec3 lc = log2(max(c, vec3(1.0e-7))) * 0.301029996;
    vec3 straight = UP_FILM_SLOPE * (lc + UNREAL_STRAIGHT_MATCH);
    vec3 toe_c = (2.0 * UNREAL_TOE_SCALE) / (1.0 + exp((-2.0 * UP_FILM_SLOPE / UNREAL_TOE_SCALE) * (lc - UNREAL_TOE_MATCH)));
    vec3 sh_c = (1.0 + UP_FILM_WHITE_CLIP) - (2.0 * UNREAL_SH_SCALE) / (1.0 + exp((2.0 * UP_FILM_SLOPE / UNREAL_SH_SCALE) * (lc - UNREAL_SH_MATCH)));
    toe_c = mix(straight, toe_c, vec3(lessThan(lc, vec3(UNREAL_TOE_MATCH))));
    sh_c = mix(straight, sh_c, vec3(greaterThan(lc, vec3(UNREAL_SH_MATCH))));
    vec3 t = clamp((lc - UNREAL_TOE_MATCH) * (1.0 / (UNREAL_SH_MATCH - UNREAL_TOE_MATCH)), 0.0, 1.0);
    // UNREAL_SH_MATCH (-0.714) < UNREAL_TOE_MATCH (-0.346), so invert t compile-time.
    t = 1.0 - t;
    t = (3.0 - 2.0 * t) * t * t;
    vec3 tone = mix(toe_c, sh_c, t);
    tone = mix(vec3(dot(tone, AP1_Y)), tone, 0.93);
    return clamp(UNREAL_OUT_SRGB * max(tone, vec3(0.0)), 0.0, 1.0);
}

float hash13(vec3 p) {
    p = fract(p * 0.1031);
    p += dot(p, p.zyx + 31.32);
    return fract((p.x + p.y) * p.z);
}

// The finished colour as the attachment wants it: an sRGB format encodes by
// itself, so it is handed linear light.
vec3 stored(vec3 srgb) {
    return post.finish.x > 0.5 ? srgb : mix(srgb / 12.92, pow((srgb + 0.055) / 1.055, vec3(2.4)), step(0.04045, srgb));
}

// A still's finest detail, raised by what the frames made from it lose of it
// (between.frag reads it between its pixels): a five-point sharpening in
// about the display's encoding. It weakens where a neighbour is much
// brighter than another, so lamps and stars get no dark ring.
vec3 sharpened(vec3 colour, vec2 uv, float amount) {
    vec2 texel = 1.0 / vec2(textureSize(scene, 0));
    vec3 left = sqrt(textureLod(scene, uv - vec2(texel.x, 0.0), 0.0).rgb);
    vec3 right = sqrt(textureLod(scene, uv + vec2(texel.x, 0.0), 0.0).rgb);
    vec3 above = sqrt(textureLod(scene, uv - vec2(0.0, texel.y), 0.0).rgb);
    vec3 below = sqrt(textureLod(scene, uv + vec2(0.0, texel.y), 0.0).rgb);
    vec3 centre = sqrt(colour);
    vec3 low = min(centre, min(min(left, right), min(above, below)));
    vec3 high = max(max(left, right), max(above, below));
    vec3 room = 0.25 * low / max(high, vec3(1.0e-4));
    float lobe = min(amount, min(room.r, min(room.g, room.b)));
    centre = (centre - lobe * (left + right + above + below)) / (1.0 - 4.0 * lobe);
    return centre * centre;
}

// Far-field glare and diffraction of one compact source whose visible
// irradiance (pre-exposed, sunlight units x sr) is `light.rgb`.
vec3 source_glare(vec3 ray, vec2 pixel_ndc, vec4 source, vec4 light, float starburst, float px_per_rad) {
    if (light.w < 0.5) return vec3(0.0);
    vec3 energy = light.rgb;
    if (max(energy.r, max(energy.g, energy.b)) <= 0.0) return vec3(0.0);
    float angle = 2.0 * asin(clamp(0.5 * length(ray - source.xyz), 0.0, 1.0));
    // The lens barrel (and the window frame around it) takes in no light
    // from sources more than ~75 degrees off the optical axis.
    float acceptance = smoothstep(0.26, 0.64, source.z);
    if (acceptance <= 0.0) return vec3(0.0);
    energy *= acceptance;
    // Veiling glare: two normalised power-law lobes (each integrates to its
    // fraction of the source energy). The narrow one is the lens's own
    // scatter around the core, the wide one the window and barrel. Keep in
    // sync with lens_glare_psf in vulkan.rs (the exposure cap uses it).
    float x_near = angle / 0.010;
    float x_far = angle / 0.15;
    float psf = 0.004 * 0.6 / (PI * 0.010 * 0.010) * pow(1.0 + x_near * x_near, -1.6)
        + 0.0015 * 1.0 / (PI * 0.15 * 0.15) * pow(1.0 + x_far * x_far, -2.0);
    vec3 glare = energy * psf;

    // Diffraction starburst: 2 x 9 blades = 18 rays. Along a ray the edge
    // diffraction falls as 1/r^2; ~2 % of the energy goes into the rays.
    if (starburst > 0.0 && source.z > 0.0) {
        vec2 source_ndc = source.xy / source.z / post.projection.xy;
        vec2 delta = (pixel_ndc - source_ndc) * post.projection.xy * px_per_rad;
        float r_px = length(delta);
        float phi = atan(delta.y, delta.x);
        const float rays = 18.0;
        const float rotation = 0.21;
        float nearest = abs(fract((phi - rotation) * rays / (2.0 * PI) + 0.5) - 0.5) * (2.0 * PI / rays);
        float across_px = r_px * sin(nearest);
        float width_px = 1.1 + 0.004 * r_px;
        float spike = exp(-0.5 * across_px * across_px / (width_px * width_px)) / (2.5066 * width_px);
        float core_px = max(source.w * px_per_rad, 2.0);
        // Rays alternate in length (odd/even blade edges), as real ones do.
        float ray_index = floor((phi - rotation) * rays / (2.0 * PI) + 0.5);
        float alternate = mod(ray_index, 2.0) < 0.5 ? 1.0 : 0.55;
        // Chromatic: the diffraction angle scales with wavelength, so ray
        // ends turn warm while the base stays white.
        vec3 tint = mix(vec3(1.0), vec3(1.2, 1.0, 0.78), smoothstep(60.0, 700.0, r_px));
        // Real rays fade faster than the ideal edge: finite aperture edges
        // and the partial coherence of the solar disc.
        float along = 0.006 / max(r_px * r_px, core_px * core_px) * exp(-r_px / 900.0);
        glare += energy * px_per_rad * px_per_rad * tint * spike * along * alternate * starburst;
    }
    return glare;
}

void main() {
    vec2 uv = in_uv;
    vec3 colour = min(textureLod(scene, uv, 0.0).rgb, vec3(65000.0));

    // The Earth pass ray-traces the sphere one sample a pixel, so its limb
    // was a hard step: against an aurora or airglow band a staircase, which
    // crawls as the ISS moves. Within a pixel of the limb the pixel takes the
    // ground's analytic coverage of it between its neighbours inside and out.
    vec2 limb_xy = post.viewport.xy + uv * post.viewport.zw;
    vec2 limb_ndc = vec2(2.0 * (limb_xy.x - post.projection.z) / post.canvas.z,
                         2.0 * (post.projection.w - limb_xy.y) / post.canvas.w);
    vec3 limb_ray = normalize(vec3(limb_ndc * post.projection.xy, 1.0));
    float limb_px = (post.earth.w - acos(clamp(dot(limb_ray, post.earth.xyz), -1.0, 1.0)))
        * post.canvas.w * 0.5 / post.projection.y;
    vec2 limb_step = vec2(dFdx(limb_px), dFdy(limb_px));
    if (post.earth.w > 0.0 && abs(limb_px) < 1.0 && dot(limb_step, limb_step) > 1.0e-6) {
        // One texel toward the centre (where limb_px grows) and away.
        vec2 inward = normalize(limb_step) / vec2(textureSize(scene, 0));
        vec3 inside = limb_px > 0.0 ? colour : min(textureLod(scene, uv + inward, 0.0).rgb, vec3(65000.0));
        vec3 outside = limb_px > 0.0 ? min(textureLod(scene, uv - inward, 0.0).rgb, vec3(65000.0)) : colour;
        colour = mix(outside, inside, clamp(0.5 + limb_px, 0.0, 1.0));
    } else if (post.finish.z > 0.0) {
        colour = sharpened(colour, uv, post.finish.z);
    }
    vec3 raw_colour = colour;
    // Reuse limb_ray & limb_ndc everywhere (eliminates duplicate normalize).
    vec2 ndc = limb_ndc;
    vec3 ray = limb_ray;
    float cos_axis = ray.z;
    float cos2 = cos_axis * cos_axis;
    float cos4 = cos2 * cos2;

    if (CLOUD_LOOK != 0 || post.tone.y >= 7.5) {
        vec3 sun_term = vec3(0.0);
        if (post.sun_light.w > 0.5) {
            // As a camera records it from orbit (iss074e0779393 and -0796544):
            // no disc with an edge, but a white core that melts through pale
            // yellow into a warm halo. It is the lens's light, so it lies over
            // the limb too, and has the hue the air left the Sun.
            float ang = degrees(2.0 * asin(clamp(0.5 * length(ray - post.sun.xyz), 0.0, 1.0)));
            vec3 e = post.sun_light.rgb;
            float bright = dot(e, vec3(0.2126, 0.7152, 0.0722));
            float core = ang * ang * (1.0 / (0.85 * 0.85));
            sun_term = min(bright * 4.0, 1.0)
                * (vec3(2.049, 1.305, 0.912) * pow(vec3(sqrt(ang * ang + 0.16)), -vec3(2.436, 2.587, 2.656))
                    + e * vec3(1.0, 0.87, 0.68) * (6.0 / max(bright, 1.0e-4) / (1.0 + core * core * core)));
        }
        if (post.moon_light.w > 0.5 && post.moon_light.g > 0.0) {
            // The Moon's halo in the lens and the eye, at night only: the
            // strength is vulkan.rs's, by the phase.
            vec2 x = (2.0 * asin(clamp(0.5 * length(ray - post.moon.xyz), 0.0, 1.0))) * vec2(1.0 / 0.007, 1.0 / 0.05);
            vec2 lobes = 1.0 / (1.0 + x * x);
            sun_term += post.moon_light.rgb * vec3(1.0, 0.95, 0.86) * dot(lobes * sqrt(lobes), vec2(0.45, 0.035));
        }
        // Highlight-weighted additive optical bloom: preserves 100% native 1:1
        // sharpness on coastlines, mountain ridges, city grids, and stars while
        // giving bright HDR cities, aurora, and sunglint luminous optical halos.
        vec3 bloom_sample = textureLod(bloom_map, uv, 0.0).rgb;
        float bloom_peak = max(bloom_sample.r, max(bloom_sample.g, bloom_sample.b));
        vec3 bloom_add = bloom_sample * (UP_BLOOM_STRENGTH * smoothstep(0.02, 0.25, bloom_peak));
        float u_vignette = mix(1.0, cos4, UP_VIGNETTE);
        vec3 graded = unreal_grade((raw_colour + bloom_add + sun_term) * u_vignette);
        vec3 useed = vec3(gl_FragCoord.xy, post.tone.z);
        vec3 u_srgb = mix(12.92 * graded, 1.055 * pow(graded, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, graded));
        u_srgb = clamp(u_srgb + (hash13(useed + 3.7) + hash13(useed + 9.1) - 1.0) * post.finish.y, 0.0, 1.0);
        out_color = vec4(stored(u_srgb), 1.0);
        return;
    }

    // Local adaptation, as for the Moon's disc: above 0.5 the luminance is
    // compressed toward 1.2 with the hue kept. At a night exposure the
    // twilight arc is 2^7 over white: uncompressed it was a featureless
    // white band; now it keeps its orange, white and blue layers beside
    // the city lights, which stay golden instead of clipping. The meter
    // reads the scene before this.
    float scene_luminance = dot(colour, vec3(0.2126, 0.7152, 0.0722));
    if (scene_luminance > 0.5) {
        float over = scene_luminance - 0.5;
        colour *= (0.5 + over / (1.0 + over / 0.7)) / scene_luminance;
    }

    // Near-field glare: the pyramid mixture, precomputed at half resolution
    // (bloom.frag).
    const float bloom = 0.012;
    colour = mix(colour, textureLod(bloom_map, uv, 0.0).rgb, bloom);

    float px_per_rad = post.canvas.w * 0.5 / post.projection.y;

    // The Sun is a soft glowing disc: no diffraction rays, no ghosts.
    colour += source_glare(ray, ndc, post.sun, post.sun_light, 0.0, px_per_rad);
    colour += source_glare(ray, ndc, post.moon, post.moon_light, 0.0, px_per_rad);

    // Natural vignetting, 60 % corrected (a lens profile's residual).
    colour *= mix(1.0, cos4, 0.4);

    // y of 4 and more: the Sen look is on (vulkan.rs).
    float sen_look = step(3.5, post.tone.y);
    float tone_y = post.tone.y - 4.0 * sen_look;
    float grade = min(tone_y, 1.0);
    // Night frames keep the lamps' own colours: with the daylight channel
    // sharing, sodium light read blue/green 0.61 against 0.29-0.36 in
    // cosma.'s ISS night stills.
    float night_grade = clamp(tone_y - 1.0, 0.0, 1.0);
    float share = grade * (1.0 - night_grade);
    colour = vec3(colour.r + share * (0.05 * (colour.g - colour.r) + 0.05 * (colour.b - colour.r)), mix(colour.g, colour.b, 0.15 * share), mix(colour.b, colour.g, 0.2 * share));

    // Photographic grade: contrast in log space around mid-grey, no extra
    // saturation (the "vivid" 1.3 of processed Earth Observation frames, then
    // 1.1, over-saturated sea and land against raw camera JPEGs once the
    // haze was right), then the film curve.
    float scene_luma = max(dot(colour, vec3(0.2126, 0.7152, 0.0722)), 1.0e-6);
    float contrast = mix(1.0, post.tone.x, grade);
    colour *= pow(min(scene_luma, 1.0e3) / 0.18, contrast - 1.0);
    scene_luma = max(dot(colour, vec3(0.2126, 0.7152, 0.0722)), 1.0e-6);
    // At night city cores run over the film curve's clip: compress them
    // (hue kept). Daylight frames (night_grade 0) are untouched. Held by
    // the brightest channel, not luminance: a sodium core carries 1.6x its
    // luminance in red, which ran past white (8-12 % of the Gulf's lit
    // pixels clipped where cosma.'s "Orbit" clips 1 %).
    float peak = max(max(colour.r, colour.g), colour.b);
    if (night_grade > 0.0 && peak > 0.5) {
        float over = peak - 0.5;
        float held = 0.5 + over / (1.0 + over / 0.7);
        colour *= mix(1.0, held / peak, night_grade);
        scene_luma = max(dot(colour, vec3(0.2126, 0.7152, 0.0722)), 1.0e-6);
    }
    // Past clipping a sensor's channels saturate together: highlights run
    // to white. Without this an overexposed twilight arc kept its hue and
    // printed hard yellow and cyan lines where one channel was absent.
    float saturation = 1.0 - smoothstep(1.0, 6.0, scene_luma);
    colour = max(mix(vec3(scene_luma), colour, saturation), vec3(0.0));
    colour = camera_curve(colour);
    float luma = dot(colour, vec3(0.2126, 0.7152, 0.0722));

    // Sensor noise grows with gain (read + shot noise), then triangular
    // dither to the 8-bit swapchain in the sRGB-encoded domain.
    vec3 srgb = mix(12.92 * colour, 1.055 * pow(colour, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, colour));
    if (sen_look > 0.0 && share > 0.0) {
        vec3 lifted = (srgb - SEN_BLACK) / (1.0 - SEN_BLACK);
        float lifted_luma = dot(lifted, vec3(0.2126, 0.7152, 0.0722));
        vec3 sen = clamp(SEN_GAIN * (lifted_luma + SEN_SATURATION * (lifted - lifted_luma)), 0.0, 1.0);
        // Its red has a toe: dark reds fall to 0 (the open sea, haze over
        // dark land) while bright ones (sand, cloud) keep theirs. On Brazil
        // from its nadir camera (10:31 UTC) the land's dark-to-mid red read
        // 0.03-0.07 against our 0.09-0.12; with the toe, colour error there
        // fell from 3.6-4.6 to 2.4-3.9 (fitted on two ocean frames).
        sen.r *= smoothstep(0.04, 0.15, sen.r);
        srgb = mix(srgb, sen, share * (1.0 - smoothstep(0.0, 0.5, night_grade)));
    }
    vec3 seed = vec3(gl_FragCoord.xy, post.tone.z);
    float n1 = hash13(seed);
    float n2 = hash13(seed + 17.13);
    float grain = (n1 + n2 - 1.0) * post.tone.w * sqrt(max(luma, 0.002));
    srgb += grain;
    srgb += (hash13(seed + 3.7) + hash13(seed + 9.1) - 1.0) * post.finish.y;
    out_color = vec4(stored(clamp(srgb, 0.0, 1.0)), 1.0);
}

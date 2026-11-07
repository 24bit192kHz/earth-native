#version 460

// The zoomed cloud volume's bake (cloud_volume.glsl): per texel of a grid
// laid out as this output's view (plus a margin), the observed cloud's cut
// where the texel's ray meets the BAKE_HEIGHT_KM sphere, and the observed
// top height there. The pre-pass ray-marches it as cumulus columns. Drawn
// only while some pixel of the view is fine enough for the volume.
//
// Below the 2D layer's ~280 m lobes the cut gains two octaves of cells
// (75-700 m and 20-180 m): the turrets of a cumulus top and the lumps of
// its outline, which the 2D layer leaves out (at a pixel or two they shade
// as salt; in the volume they are the cauliflower).

layout(location = 0) noperspective in vec2 in_uv;
layout(location = 0) out vec4 out_bake;

layout(set = 0, binding = 0) uniform sampler2D tiling_noise;
layout(set = 0, binding = 5) uniform sampler2D clouds_ba;
layout(set = 0, binding = 6) uniform sampler2D cloud_props_map;
layout(set = 0, binding = 12) uniform sampler2D cloud_terrain_height;

// The Earth pass's push constants (ShaderFrame), unchanged.
layout(push_constant) uniform FrameData {
    vec4 camera_position_distance;
    vec4 camera_forward;
    vec4 camera_right;
    vec4 camera_up;
    vec4 viewport_rect;
    vec4 canvas_rect;
    vec4 sun_direction;
    vec4 projection_tangents;
    vec4 celestial_distances;
    vec4 moon_body_x;
    vec4 moon_body_y;
    vec4 moon_body_z;
    vec4 celestial_state;
    vec4 celestial_sun_view;
    vec4 celestial_moon_view;
    vec4 material_state;
} frame;

// The Earth pass's constants (earth_textured.frag; a test keeps them equal).
const float surface_radius = 0.78;
const float KM_PER_UNIT = 6378.137 / 0.78;
const float inv_two_pi = 0.15915494309189535;
const float inv_pi = 0.3183098861837907;
const float R_GROUND = 6378.137;

bool live_cloud_props() {
    return (uint(frame.material_state.x) & 64u) != 0u;
}

bool live_cloud_detail() {
    return (uint(frame.material_state.x) & 128u) != 0u;
}

float sphere_intersection(vec3 origin, vec3 direction, float radius) {
    float b = dot(origin, direction);
    float c = dot(origin, origin) - radius * radius;
    float discriminant = b * b - c;
    if (discriminant < 0.0) {
        return -1.0;
    }
    float root = sqrt(discriminant);
    float near_distance = -b - root;
    return near_distance > 0.0 ? near_distance : -b + root;
}

vec2 sphere_uv(vec3 normal) {
    float longitude = atan(normal.y, normal.x);
    return vec2(
        fract(0.5 - longitude * inv_two_pi),
        0.5 - asin(clamp(normal.z, -1.0, 1.0)) * inv_pi);
}

#include "cloud_model.glsl"
#include "cloud_volume.glsl"

void main() {
    vec3 camera = frame.camera_position_distance.xyz;
    vec3 ray = bake_ray(in_uv);
    float t = sphere_intersection(camera, ray, bake_radius);
    vec3 n = normalize(camera + ray * max(t, 0.0));
    vec2 uv = sphere_uv(n);
    vec2 dx = dFdx(uv);
    vec2 dy = dFdy(uv);
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    vec4 props = cloud_props(uv);
    CloudCut cut = live_cloud_cut(uv, n, 0.0, props, dx, dy);
    // The cut keeps the observed cover at the texel's own scale: what the
    // mip has averaged away (cells smaller than a texel) is put back as
    // contrast (the 2D layer spreads it over the pixel as partial cover
    // instead), or the small cumulus vanished from the volume.
    float field = 0.5 + (cut.field.x - 0.5) * (0.15 / clamp(cut.field.y, 0.05, 0.15));
    float excess = cut.clear ? -8.0 : (field - cut.threshold) / 0.15;
    // Turrets: the fine tile's cells and a tile four times finer, turned
    // and offset against every other octave, at this texel's own mip.
    const mat3 turn = mat3(0.8798, 0.3909, -0.2706, -0.2706, 0.8798, 0.3909, 0.3909, -0.2706, 0.8798);
    float texel_km = max(cut.footprint, 0.005);
    float fine_tile = CLOUD_FINE_TILE_KM / noise_scale();
    float lobes = cloud_noise4_lod(turn * (turn * n), fine_tile, vec2(0.61, 0.13),
                                   max(log2(texel_km * 1024.0 / (fine_tile * noise_scale())), 0.0)).g;
    float turrets = cloud_noise4_lod(turn * (turn * (turn * n)), 0.25 * fine_tile, vec2(0.29, 0.83),
                                     max(log2(texel_km * 4096.0 / (fine_tile * noise_scale())), 0.0)).g;
    // They come in with the volume (the bake spans about two pixels a
    // texel): where the pre-pass still blends in the 2D layer, a cut of
    // its own showed both clouds half see-through, grey ghosts on the sea.
    float with_volume = 1.0 - smoothstep(VOLUME_NEAR_KM, VOLUME_FAR_KM, 0.5 * texel_km);
    if (!cut.clear) excess += with_volume * (2.3 * (lobes - 0.5) + 1.3 * (turrets - 0.5));
    // Off the Earth (above the horizon) nothing.
    out_bake = vec4(t > 0.0 ? excess : -8.0, props.x, 0.0, 0.0);
}

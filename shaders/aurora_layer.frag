#version 460
#extension GL_GOOGLE_include_directive : require
#include "unreal_profile.glsl"

// The max look's aurora (unreal_aurora.glsl), drawn before the Earth at half the
// scene's width and height. Location 0 (binding 3 of set 2) is what a ray meets
// up to its lowest point, location 1 (binding 4) what it meets from there on:
// the Earth pass reads both between pixels and leaves the second out where the
// ground hides it, so the limb stays as sharp as the ground.

layout(location = 0) noperspective in vec2 in_uv;
layout(location = 0) out vec4 out_front;
layout(location = 1) out vec4 out_behind;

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
const float PI = 3.14159265358979;

#include "unreal_aurora.glsl"

void main() {
    vec2 global_xy = frame.viewport_rect.xy + in_uv * frame.viewport_rect.zw;
    vec2 canonical_ndc = vec2(
        2.0 * (global_xy.x - frame.projection_tangents.z) / frame.canvas_rect.z,
        2.0 * (frame.projection_tangents.w - global_xy.y) / frame.canvas_rect.w
    );
    vec3 ray = normalize(
        frame.camera_forward.xyz
        + frame.camera_right.xyz * canonical_ndc.x * frame.projection_tangents.x
        + frame.camera_up.xyz * canonical_ndc.y * frame.projection_tangents.y);
    // One pixel here is two of the scene's.
    float pixel_angle = 4.0 * frame.projection_tangents.y / frame.canvas_rect.w;
    vec3 front, behind;
    unreal_aurora_layers(frame.camera_position_distance.xyz, ray, normalize(frame.sun_direction.xyz), pixel_angle, front, behind);
    out_front = vec4(front, 1.0);
    out_behind = vec4(behind, 1.0);
}

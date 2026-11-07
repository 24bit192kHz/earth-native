// The zoomed cloud volume, shared by the bake (cloud_bake.frag) and the
// cloud pre-pass (cloud_layer.frag). Close up a cloud is not a painted
// layer: from an airliner, and through the long lenses of ISS photos, a
// cumulus is a tower with a sunlit and a shaded side, a flat base, and a
// shadow on the sea some way off. Once a pixel spans less than ~150 m the
// pre-pass ray-marches the cloud as a height field over a flat base,
// built from the same cut as the 2D layer.
//
// The bake holds the cut over this output's view and a margin around it
// (shadows fall from clouds out of view), on a grid laid out as the view
// is: bake texel uv is the view point mix(-margin, 1 + margin, uv), so its
// texels are about as fine as the pixels wherever the view looks. A point
// of the volume reads the texel its foot on the BAKE_HEIGHT_KM sphere is
// seen through. x: the cut's excess, in the field's sd (negative outside
// the cloud); y: the observed top height (km).
//
// The including shader declares `frame`, surface_radius, R_GROUND,
// KM_PER_UNIT and sphere_intersection.

const float BAKE_MARGIN = 0.25;
const float BAKE_HEIGHT_KM = 1.0;
const float bake_radius = surface_radius * (1.0 + BAKE_HEIGHT_KM / R_GROUND);
// Pixels finer than this are drawn as the volume, coarser than the far one
// as the 2D layer; between, the two blend.
const float VOLUME_NEAR_KM = 0.10;
const float VOLUME_FAR_KM = 0.13;

// The pre-pass's pipeline with the volume (the bake was drawn this frame)
// or without it: compiled in, the volume's code cost a far view's pre-pass
// 9-17 % more even unused.
layout(constant_id = 0) const int VOLUME_PIPELINE = 0;
bool volume_baked() {
    return VOLUME_PIPELINE == 1;
}

// The view's point at viewport uv as the camera's tangent-plane slopes.
vec2 view_slope(vec2 view_uv) {
    vec2 global_xy = frame.viewport_rect.xy + view_uv * frame.viewport_rect.zw;
    vec2 ndc = vec2(
        2.0 * (global_xy.x - frame.projection_tangents.z) / frame.canvas_rect.z,
        2.0 * (frame.projection_tangents.w - global_xy.y) / frame.canvas_rect.w);
    return ndc * frame.projection_tangents.xy;
}

vec3 slope_ray(vec2 slope) {
    return normalize(frame.camera_forward.xyz + frame.camera_right.xyz * slope.x + frame.camera_up.xyz * slope.y);
}

// The ray through bake texel uv.
vec3 bake_ray(vec2 bake_uv) {
    vec2 view_uv = mix(vec2(-BAKE_MARGIN), vec2(1.0 + BAKE_MARGIN), bake_uv);
    return slope_ray(mix(view_slope(vec2(0.0)), view_slope(vec2(1.0)), view_uv));
}

// The bake texel a point of the volume (scene units) reads.
vec2 bake_uv_of(vec3 p) {
    vec3 d = normalize(p) * bake_radius - frame.camera_position_distance.xyz;
    float z = max(dot(d, frame.camera_forward.xyz), 1.0e-6);
    vec2 slope = vec2(dot(d, frame.camera_right.xyz), dot(d, frame.camera_up.xyz)) / z;
    // (Per frame: the compiler folds these out of the marches' loops.)
    vec2 s0 = view_slope(vec2(0.0));
    vec2 scale = 1.0 / ((view_slope(vec2(1.0)) - s0) * (1.0 + 2.0 * BAKE_MARGIN));
    return (slope - s0) * scale + BAKE_MARGIN / (1.0 + 2.0 * BAKE_MARGIN);
}

// The point of the bake sphere bake texel uv sees.
vec3 bake_point(vec2 bake_uv) {
    vec3 camera = frame.camera_position_distance.xyz;
    vec3 ray = bake_ray(bake_uv);
    return camera + ray * max(sphere_intersection(camera, ray, bake_radius), 0.0);
}

// Base and top (km) of the cloud column from a bake texel. The base is
// flat, at the condensation level (~40 % of the top for fair-weather
// cumulus, 0.4-2 km). The column rises with the field over the cut, 0.45 km
// per sd (the field climbs an sd over ~0.4 km of a cell: a cumulus about as
// tall as it is wide), easing to the observed top and at most 2 km deep;
// a deck's interior keeps a lumpy top. (Risen to the top within a fifth of
// an sd, every small cell stood as a needle in oblique views.) Outside the
// cut the "top" lies under the base: no cloud.
vec2 cumulus_column(vec2 baked) {
    float top = clamp(baked.y, 0.8, 7.0);
    float base = clamp(0.4 * top, 0.4, 2.0);
    float depth = min(top - base, 2.0);
    float rise = baked.x > 0.0 ? depth * (1.0 - exp(-0.45 * baked.x / depth)) : 0.45 * baked.x;
    return vec2(base, base + rise);
}

float volume_height_km(vec3 p) {
    return (length(p) - surface_radius) * KM_PER_UNIT;
}

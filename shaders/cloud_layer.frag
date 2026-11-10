#version 460

// Cloud pre-pass. It runs before the Earth pass, with a register budget of
// its own, and works out per scene pixel what the Earth pass needs from the
// clouds. Location 0 (binding 0 of set 2), the observed cloud the ray meets:
// opacity, albedo, the key light's directional factor / 2 (what multiplies
// the light at the cloud: for the Sun its cosine on the cloud's relief and
// the cloud's shadow on itself; the Moon's once the Sun is down at the
// cloud) and the sky light's factor. Location 1 (binding 1), the shadows:
//   R  the cloud shadow on the pixel's ground point (0 sunlit, 1 under a
//      cloud of full opacity);
//   G  the share of the sunlight scattered by the air under the cloud tops,
//      along the pixel's ray, that the clouds block.
// The Earth pass reads them at its own pixel (texelFetch of gl_FragCoord),
// so this pass draws the same full-screen triangle with the same viewport
// and scissor: its screen-space derivatives are the Earth pass's. Over the
// sea the air under the tops is most of what the camera sees (the water is
// dark): a cumulus shadow that dimmed only the water was a ~10 % dip, where
// ISS photos show it about a fifth darker.
//
// Up close (cloud_volume.glsl) the cloud is ray-marched as cumulus columns
// from the bake at binding 2 of set 2; coarser, it is the 2D layer the
// Earth pass drew itself before (cloud_model.glsl, shared with the meter's
// draws). Without the observed clouds the NASA cloud map casts the shadows
// and the Earth pass draws those clouds itself.

layout(location = 0) noperspective in vec2 in_uv;
layout(location = 0) out vec4 out_cloud;
layout(location = 1) out vec4 out_shadow;

layout(set = 0, binding = 0) uniform sampler2D tiling_noise;
layout(set = 0, binding = 4) uniform sampler2D clouds_a;
layout(set = 0, binding = 5) uniform sampler2D clouds_ba;
layout(set = 0, binding = 6) uniform sampler2D cloud_props_map;
layout(set = 0, binding = 12) uniform sampler2D cloud_terrain_height;
// The zoomed volume's bake (cloud_bake.frag), valid with volume_baked().
layout(set = 2, binding = 2) uniform sampler2D cloud_bake;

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
const float cloud_radius = surface_radius * (1.0 + 5.5 / 6378.137);
const float inv_two_pi = 0.15915494309189535;
const float inv_pi = 0.3183098861837907;
const float PI = 3.14159265358979;
const float R_GROUND = 6378.137;
const vec3 RAYLEIGH_SCATTERING = vec3(6.767600e-3, 1.307020e-2, 3.160150e-2);
const vec3 AEROSOL_EXTINCTION = vec3(5.562149e-2, 6.027460e-2, 6.708204e-2);
const float AEROSOL_ALBEDO = 0.94;
const float AEROSOL_SCALE = 3.0;
const float AEROSOL_G = 0.68;

bool live_clouds() {
    return (uint(frame.material_state.x) & 4u) != 0u;
}

bool clouds_off() {
    return (uint(frame.material_state.x) & 32u) != 0u;
}

bool live_aerosol() {
    return (uint(frame.material_state.x) & 8u) != 0u;
}

bool live_cloud_props() {
    return (uint(frame.material_state.x) & 64u) != 0u;
}

bool live_cloud_detail() {
    return (uint(frame.material_state.x) & 128u) != 0u;
}

vec3 moon_direction() {
    return normalize(vec3(frame.camera_forward.w, frame.camera_right.w, frame.camera_up.w));
}

// Dither for the 8-bit layers: +-half a step, so smooth gradients do not
// band.
float dither(vec2 p) {
    return (fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715)))) - 0.5) / 255.0;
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

float rayleigh_phase(float c) {
    return 0.0596831 * (1.0 + c * c);
}

float aerosol_phase(float c) {
    const float g = AEROSOL_G;
    const float k = 3.0 / (8.0 * PI) * (1.0 - g * g) / (2.0 + g * g);
    return k * (1.0 + c * c) / pow(1.0 + g * g - 2.0 * g * c, 1.5);
}

// As the Earth pass's (the green channel: the load at 550 nm).
float aerosol_extinction_at(vec3 unit) {
    if (!live_aerosol()) return AEROSOL_EXTINCTION.g;
    vec4 packed = textureLod(cloud_terrain_height, sphere_uv(unit), 3.0);
    float optical_depth = 4.0 * packed.a * packed.a;
    float angstrom = 3.0 * packed.b - 0.5;
    return optical_depth / AEROSOL_SCALE * pow(545.0 / 550.0, -angstrom);
}

#include "cloud_model.glsl"
#include "cloud_volume.glsl"

// Thick cloud tops scatter strongly back toward the light and stay bright
// at grazing light (not Lambertian): the Earth pass's cloud_lambert.
float cloud_lambert(float mu) {
    return 0.12 * smoothstep(-0.02, 0.05, mu) + 0.88 * max(mu, 0.0);
}

// --- The zoomed volume --------------------------------------------------
// Cloud in the column under p (scene units): 1 inside, easing to 0 over
// `soft` km at the top and the base.
float volume_inside(vec3 p, float soft) {
    vec2 column = cumulus_column(textureLod(cloud_bake, bake_uv_of(p), 0.0).xy);
    float h = volume_height_km(p);
    return clamp((column.y - h) / soft, 0.0, 1.0) * clamp((h - column.x) / soft, 0.0, 1.0);
}

// Under the top of a column that holds cloud: the march's test. A sample
// under the base still counts, so a step that jumps through a cloud thinner
// than itself (most small cumulus: tens of metres at their edges) is not
// lost; halving back to the top finds where the ray met it.
bool volume_under_top(vec3 p) {
    vec2 column = cumulus_column(textureLod(cloud_bake, bake_uv_of(p), 0.0).xy);
    return column.y > column.x && volume_height_km(p) < column.y;
}

// Transmittance toward a light from p: what of the volume the beam crosses
// on its way out of the slab (to `slab_km`), 60 m of cloud to 1/e. A
// shaded side and the cloud's shadow on its neighbours.
float volume_light(vec3 p, vec3 light, float slab_km) {
    float mu = dot(normalize(p), light);
    float reach = min((slab_km - volume_height_km(p)) / max(mu, 0.08), 15.0);
    if (reach <= 0.0) return 1.0;
    float inside = 0.0;
    float previous = 0.0;
    for (int i = 1; i <= 6; ++i) {
        float d = reach * (float(i) / 6.0) * (float(i) / 6.0);
        inside += (d - previous) * volume_inside(p + light * ((0.5 * (d + previous)) / KM_PER_UNIT), 0.02);
        previous = d;
    }
    return exp(-inside / 0.06);
}

// The column's surface normal at p, from the bake's slopes about it.
vec3 volume_normal(vec3 p) {
    vec2 uv = bake_uv_of(p);
    vec2 texel = 1.0 / vec2(textureSize(cloud_bake, 0));
    vec2 ex = vec2(texel.x, 0.0);
    vec2 ey = vec2(0.0, texel.y);
    float dx = cumulus_column(textureLod(cloud_bake, uv + ex, 0.0).xy).y - cumulus_column(textureLod(cloud_bake, uv - ex, 0.0).xy).y;
    float dy = cumulus_column(textureLod(cloud_bake, uv + ey, 0.0).xy).y - cumulus_column(textureLod(cloud_bake, uv - ey, 0.0).xy).y;
    vec3 up = normalize(p);
    vec3 ax = (bake_point(uv + ex) - bake_point(uv - ex)) * KM_PER_UNIT;
    vec3 ay = (bake_point(uv + ey) - bake_point(uv - ey)) * KM_PER_UNIT;
    ax -= up * dot(ax, up);
    ay -= up * dot(ay, up);
    float gxx = dot(ax, ax);
    float gxy = dot(ax, ay);
    float gyy = dot(ay, ay);
    float det = gxx * gyy - gxy * gxy;
    vec3 gradient = det > 1.0e-12 ? ((gyy * dx - gxy * dy) * ax + (gxx * dy - gxy * dx) * ay) / det : vec3(0.0);
    gradient *= min(1.0, 6.0 / max(length(gradient), 1.0e-6));
    return normalize(up - gradient);
}

// The volume along a ray: x opacity, y albedo, z the key light's factor,
// w the sky's. `slab_km` is the tallest top about; `pixel_km` the pixel's
// footprint (thin cloud a pixel deep is half see-through, so an outline is
// antialiased as the 2D cut's is).
vec4 volume_cloud(vec3 camera, vec3 ray, float earth_distance, vec3 key, float slab_km, float pixel_km) {
    float t0 = sphere_intersection(camera, ray, surface_radius * (1.0 + slab_km / R_GROUND));
    float t1 = sphere_intersection(camera, ray, surface_radius * (1.0 + 0.35 / R_GROUND));
    if (t1 <= 0.0) t1 = earth_distance;
    t0 = max(t0, 0.0);
    if (t1 <= t0) return vec4(0.0, 0.62, 0.0, 1.0);
    // March to the first sample inside a column, then halve the step back
    // to the surface. A sample per bake texel the ray crosses (and some
    // through the slab's depth): a near-vertical ray crosses a few. Four
    // samples are read before each test. (40 fixed steps read one at a
    // time: 9.8 ms for the zoomed pre-pass at 3440x1440; this, 5.7 ms.)
    vec2 crossing = (bake_uv_of(camera + ray * t1) - bake_uv_of(camera + ray * t0)) * vec2(textureSize(cloud_bake, 0));
    int steps = 4 * clamp(int(ceil((1.25 * length(crossing) + 6.0) / 4.0)), 2, 8);
    float dt = (t1 - t0) / float(steps);
    float t_hit = -1.0;
    float t_prev = t0;
    for (int i = 0; i < steps; i += 4) {
        vec4 t = t0 + dt * (float(i) + vec4(1.0, 2.0, 3.0, 4.0));
        bvec4 under = bvec4(volume_under_top(camera + ray * t.x), volume_under_top(camera + ray * t.y),
                            volume_under_top(camera + ray * t.z), volume_under_top(camera + ray * t.w));
        if (any(under)) {
            t_hit = under.x ? t.x : under.y ? t.y : under.z ? t.z : t.w;
            t_prev = t_hit - dt;
            break;
        }
    }
    if (t_hit < 0.0) return vec4(0.0, 0.62, 0.0, 1.0);
    for (int i = 0; i < 6; ++i) {
        float t = 0.5 * (t_prev + t_hit);
        if (volume_under_top(camera + ray * t)) t_hit = t; else t_prev = t;
    }
    vec3 surface = camera + ray * t_hit;
    // Depth of cloud the ray crosses beyond its surface, over a pixel's
    // depth of cloud: thin fringes stay translucent.
    float probe_km = max(1.5 * pixel_km, 0.06);
    float inside = 0.5 * (volume_inside(surface + ray * (0.25 * probe_km / KM_PER_UNIT), 1.0e-3)
                        + volume_inside(surface + ray * (0.75 * probe_km / KM_PER_UNIT), 1.0e-3));
    float opacity = 1.0 - exp(-inside * probe_km / max(0.5 * pixel_km, 0.02));
    vec3 normal = volume_normal(surface);
    vec3 up = normalize(surface);
    float flat_mu = dot(up, key);
    float lit = volume_light(surface + normal * (0.01 / KM_PER_UNIT), key, slab_km);
    // Light diffuses through a cumulus: a side turned from the light, or in
    // the shadow of a tower, still glows with ~30 % of what a flat top in
    // the open would get.
    float floor_light = 0.3 * cloud_lambert(flat_mu);
    float factor = floor_light + lit * max(cloud_lambert(dot(normal, key)) - floor_light, 0.0);
    // The sky: a top sees all of it, a side half (and the dark sea), the
    // lower flanks less.
    vec2 baked = textureLod(cloud_bake, bake_uv_of(surface), 0.0).xy;
    vec2 column = cumulus_column(baked);
    float height = clamp((volume_height_km(surface) - column.x) / max(column.y - column.x, 0.05), 0.0, 1.0);
    float sky = mix(0.55, 1.0, height) * (0.6 + 0.4 * max(dot(normal, up), 0.0));
    // Cores white, thin fringes grey (the 2D layer's albedo).
    float albedo = mix(0.62, 0.93, smoothstep(0.0, 1.1, baked.x));
    return vec4(opacity, albedo, factor, sky);
}

// The ground shadow under the volume: the beam's crossing of the columns
// toward the Sun from the ground point, 60 m of cloud to 1/e. (From the
// ground itself: started at the slab's floor, 0.35 km up, the beam met each
// base 0.35 km / tan(elevation) too close and the shadows hid under their
// clouds.)
float volume_ground_shadow(vec3 point, vec3 sun, float slab_km) {
    return 1.0 - volume_light(point + normalize(point) * (0.002 / KM_PER_UNIT), sun, slab_km);
}

// The cloud's opacity at a point of its layer: the observed model, or
// without it the NASA map (its resident tail: the Earth pass's static
// virtual-texture pages are not bound here, and a shadow needs no more).
float cloud_opacity_at(vec3 n, vec4 props) {
    vec2 uv = sphere_uv(n);
    if (live_clouds()) return live_cloud(uv, n, 0.0, props).x;
    vec2 dx = dFdx(uv);
    vec2 dy = dFdy(uv);
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    return smoothstep(0.12, 0.72, textureGrad(clouds_a, uv, dx, dy).r);
}

// The opacity of the cloud the sunbeam meets on its way to `start` (scene
// units, on the sphere of height `height_km`), and that cloud's top height.
// A point above the top is not in its shadow. As the Earth pass's ground
// shadow: the leg is cut at the mean 5.5 km shell, then re-cut at the top
// observed there; without observed heights it starts 4.1 km up (the single
// shell's old offset) and the shell is the cloud.
vec2 shadow_at(vec3 start, vec3 sun, float height_km) {
    vec3 up = normalize(start);
    vec3 lifted = start + up * (live_cloud_props() ? 1.0e-6 : 0.0005);
    float sun_leg = max(sphere_intersection(lifted, sun, cloud_radius), 0.0);
    vec3 shadow_normal = normalize(lifted + sun * sun_leg);
    vec4 props = cloud_props(sphere_uv(shadow_normal));
    if (live_cloud_props()) {
        float leg = sphere_intersection(lifted, sun, surface_radius * (1.0 + props.x / R_GROUND));
        if (leg > 0.0) shadow_normal = normalize(lifted + sun * leg);
    }
    float opacity = clamp(cloud_opacity_at(shadow_normal, props), 0.0, 1.0);
    return vec2(height_km < props.x ? opacity : 0.0, props.x);
}

// The top height (km) that carries a ray from the mean shell to its layer:
// the observed top, averaged along the ray's track over the ground. A km of
// height moves the lookup cot(elevation) km along that track, and the height
// map's texels are 20 km: on a near-horizontal ray (cot ~ 11) a fall in the
// tops cancelled the ray's own advance, so whole rows of pixels read one strip
// of cloud (vertical curtains, cloud seen as through ribbed glass, until
// 2026-11-08). Averaged over 24 km x cot, a 12 km step shifts the lookup at
// most half as fast as the ray advances, so it cannot stall or fold. Looking
// down the window shrinks to a point and this is the observed top itself.
float parallax_top_km(vec3 shell_normal, vec3 ray) {
    vec3 along = ray - shell_normal * dot(ray, shell_normal);
    float sine = length(along);
    float window_km = 24.0 * sine / max(-dot(ray, shell_normal), 0.05);
    if (window_km < 4.0) return cloud_props(sphere_uv(shell_normal)).x;
    along /= max(sine, 1.0e-6);
    float sum = 0.0;
    for (int i = 0; i < 8; ++i) {
        float offset_km = ((float(i) + 0.5) / 8.0 - 0.5) * window_km;
        sum += cloud_props(sphere_uv(normalize(shell_normal + along * (offset_km / R_GROUND)))).x;
    }
    return sum / 8.0;
}

// Single scattering of the air between heights a and b km, per km of
// path at unit air mass (Rayleigh as the troposphere's 9.3 km scale height,
// aerosol 3 km), for this ray's phase angles.
float scatter_between(float a, float b, float rayleigh, float aerosol) {
    return rayleigh * 9.3 * (exp(-a / 9.3) - exp(-b / 9.3))
         + aerosol * AEROSOL_SCALE * (exp(-a / AEROSOL_SCALE) - exp(-b / AEROSOL_SCALE));
}

void main() {
    // Texture review (EARTH_NATIVE_NO_CLOUDS): no clouds (uniform branch).
    if (clouds_off()) {
        out_cloud = vec4(0.0);
        out_shadow = vec4(0.0);
        return;
    }
    vec2 global_xy = frame.viewport_rect.xy + in_uv * frame.viewport_rect.zw;
    vec2 canonical_ndc = vec2(
        2.0 * (global_xy.x - frame.projection_tangents.z) / frame.canvas_rect.z,
        2.0 * (frame.projection_tangents.w - global_xy.y) / frame.canvas_rect.w
    );
    vec3 ray = normalize(
        frame.camera_forward.xyz
        + frame.camera_right.xyz * canonical_ndc.x * frame.projection_tangents.x
        + frame.camera_up.xyz * canonical_ndc.y * frame.projection_tangents.y);
    vec3 camera = frame.camera_position_distance.xyz;
    vec3 sun = normalize(frame.sun_direction.xyz);
    float earth_distance = sphere_intersection(camera, ray, surface_radius);
    out_cloud = vec4(0.0);
    out_shadow = vec4(0.0);
    // Off the Earth there is nothing to find. (The lookups below run in the
    // same per-pixel branches as they did in the Earth pass, so their
    // screen-space derivatives behave as they did there.)
    if (earth_distance <= 0.0) return;
    vec3 point = camera + ray * earth_distance;
    vec3 normal = normalize(point);
    float mu_sun = dot(normal, sun);

    // The cloud the ray meets, as the Earth pass's cloud block found it:
    // at the mean 5.5 km shell, carried on to the observed top height.
    float t_cloud = sphere_intersection(camera, ray, cloud_radius);
    vec3 cloud_normal = normalize(camera + ray * max(t_cloud, 0.0));
    vec4 props = cloud_props(sphere_uv(cloud_normal));
    bool through_cloud = t_cloud > 0.0 && t_cloud < earth_distance;
    vec3 moon = moon_direction();
    // Up close, water cloud is the volume (ice cloud stays the 2D layer:
    // cirrus is no column); the pixel's footprint on the bake sphere.
    vec3 bake_hit = camera + ray * max(sphere_intersection(camera, ray, bake_radius), 0.0);
    float pixel_km = KM_PER_UNIT * max(length(dFdx(bake_hit)), length(dFdy(bake_hit)));
    float volume = volume_baked() && live_clouds()
        ? (1.0 - smoothstep(VOLUME_NEAR_KM, VOLUME_FAR_KM, pixel_km)) * (1.0 - smoothstep(0.3, 0.6, props.z))
        : 0.0;
    float slab_km = clamp(1.15 * props.x + 0.3, 1.2, 7.5);
    // Its opacity, for the shadow it puts on the air just under it.
    float view_cloud = 0.0;
    vec4 flat_cloud = vec4(0.0, 0.62, 0.0, 1.0);
    if (through_cloud && live_clouds() && volume < 1.0) {
        if (live_cloud_props()) {
            float t_layer = sphere_intersection(camera, ray, surface_radius * (1.0 + parallax_top_km(cloud_normal, ray) / R_GROUND));
            if (t_layer > 0.0 && t_layer < earth_distance) cloud_normal = normalize(camera + ray * t_layer);
        }
        vec2 cloud_uv = sphere_uv(cloud_normal);
        float view_mu = max(dot(cloud_normal, -ray), 0.05);
        float slant = min(sqrt(1.0 - view_mu * view_mu) / view_mu, 12.0);
        vec3 cloud_sample = live_cloud(cloud_uv, cloud_normal, slant, props);
        // The cloud tops' relief is read from the field itself, at the cloud
        // and one step toward the light (world-anchored: it moves with the
        // cloud). Until 2026-11-10 the tops' slope came from screen-space
        // differences between the two pixels of a quad, which re-formed
        // with every fraction of a pixel the cloud moved: between two
        // frames 1/20 s apart the fine detail changed by 3.5-5.2 of 255
        // (Sen's live video: 1.3), a shimmer over every cloud field.
        float sun_mu = dot(cloud_normal, sun);
        float shell_pixel_km = R_GROUND * max(length(dFdx(cloud_normal)), length(dFdy(cloud_normal)));
        float cloud_mu = sun_mu;
        float moon_mu = dot(cloud_normal, moon);
        // The key light, as the Earth pass picks it: the Sun's below -0.06
        // (its own term is gone there) is the Moon's.
        bool sun_key = cloud_mu > -0.06;
        vec3 key_light = sun_key ? sun : moon;
        float key_mu = sun_key ? cloud_mu : moon_mu;
        vec3 toward = key_light - cloud_normal * key_mu;
        float toward_length = length(toward);
        float self_shadow = 0.0;
        float relief_light = 1.0;
        if (cloud_sample.x > 0.02 && toward_length > 1.0e-3 && shell_pixel_km < 9.0) {
            toward /= toward_length;
            float broken = 1.0 - smoothstep(0.15, 0.6, cloud_sample.x);
            float here = cloud_field(cloud_normal, broken, props.z, shell_pixel_km).z;
            // Steep relief (5 km a unit) only where a pixel resolves the
            // cells (zoomed in); from the ISS's ~0.5-2 km pixels, 1.5.
            float relief_km = mix(5.0, 1.5, smoothstep(0.12, 0.5, shell_pixel_km));
            // A step of a pixel or two, at least 300 m (a cumulus lobe).
            float step_km = max(1.5 * shell_pixel_km, 0.3);
            float ahead = cloud_field(normalize(cloud_normal + toward * (step_km / R_GROUND)), broken, props.z, shell_pixel_km).z;
            // Height is relief_km times live_cloud's relief, which moves
            // by live_cloud_relief_gain for a unit of the noise's.
            float rise = relief_km * live_cloud_relief_gain * (ahead - here) / step_km;
            rise = clamp(rise, -1.2, 1.2);
            // A facet rising toward the light faces away from it. Light
            // diffuses inside a cloud, so the shading wraps: a face turned
            // from the light is dimmed, not black.
            float facing = (key_mu - rise * toward_length) * inversesqrt(1.0 + rise * rise);
            relief_light = clamp(1.0 + 0.75 * (facing - key_mu) / max(key_mu, 0.12), 0.35, 1.6);
            // Low Sun: a cumulus top shades the cloud behind it. Where the
            // relief one step toward the Sun rises above the sunbeam (0.4 km
            // over the step), the direct light is cut; some still diffuses
            // through the tower. The relief is the noise's (the field's
            // smooth part, ~0.6 km per standard deviation), faded out as
            // the noise is once a pixel spans kilometres.
            if (sun_mu > 0.02 && sun_mu < 0.5 && shell_pixel_km < 6.0) {
                float tan_e = sun_mu * inversesqrt(1.0 - sun_mu * sun_mu);
                float shadow_km = min(0.4 / tan_e, 6.0);
                float sunward = cloud_field(normalize(cloud_normal + toward * (shadow_km / R_GROUND)), broken, props.z, shell_pixel_km).z;
                self_shadow = (1.0 - smoothstep(1.5, 6.0, shell_pixel_km))
                    * smoothstep(0.0, 0.25, (sunward - here) / 0.15 * 0.6 - shadow_km * tan_e);
            }
        }
        float key = sun_key
            ? cloud_lambert(cloud_mu) * (1.0 - 0.7 * self_shadow) * relief_light
            : max(moon_mu, 0.0) * relief_light;
        flat_cloud = vec4(cloud_sample.x, cloud_sample.y, key, 1.0);
    } else if (through_cloud && !live_clouds()) {
        view_cloud = cloud_opacity_at(cloud_normal, props);
    }
    vec4 cloud = flat_cloud;
    if (through_cloud && volume > 0.0) {
        // The key light, as the Earth pass picks it (at the shell point).
        vec3 key = dot(cloud_normal, sun) > -0.06 ? sun : moon;
        cloud = mix(flat_cloud, volume_cloud(camera, ray, earth_distance, key, slab_km, pixel_km), volume);
    }
    if (through_cloud && live_clouds()) {
        float d = dither(gl_FragCoord.xy);
        out_cloud = vec4(cloud.x, cloud.y + d, 0.5 * cloud.z + d, cloud.w + d);
        view_cloud = cloud.x;
    }

    // Shadows, by day, of what the ray sees through the cloud: the ground
    // point's, as the Earth pass shades it.
    if (mu_sun <= -0.02 || view_cloud > 0.995) return;
    vec2 ground = volume < 1.0 ? shadow_at(point, sun, 0.0) : vec2(0.0, props.x);
    if (volume > 0.0) ground.x = mix(ground.x, volume_ground_shadow(point, sun, slab_km), volume);
    float top = max(ground.y, 0.1);
    // The air under the tops: its lower half takes the ground's shadow,
    // its upper half the cloud the ray meets (just under a cloud the
    // sunbeam's cloud is that one). A finite cloud shades a slice of the
    // column about its width times tan(elevation) deep, about half of it
    // for a cumulus. (It costs no lookup of its own; two more of the
    // column, at a third and two thirds of the top, were tried first.)
    // Thick cloud blocks ~90 % of the beam (the Earth pass's sun_shadow).
    vec2 blocked = 0.9 * pow(vec2(ground.x, view_cloud), vec2(1.6));
    float view_sun = dot(ray, sun);
    float rayleigh = RAYLEIGH_SCATTERING.g * rayleigh_phase(view_sun);
    float aerosol = aerosol_extinction_at(normal) * AEROSOL_ALBEDO * aerosol_phase(view_sun);
    // The Earth pass's under-cloud air runs from the 5.5 km shell down.
    float total = scatter_between(0.0, 5.5, rayleigh, aerosol);
    float shaded = blocked.x * scatter_between(0.0, 0.5 * top, rayleigh, aerosol)
                 + blocked.y * scatter_between(0.5 * top, top, rayleigh, aerosol);
    // Single scattering only: the multiply scattered light of the sunlit
    // air around reaches the shadow too (~a fifth of the air's light).
    out_shadow = vec4(ground.x, 0.8 * shaded / max(total, 1.0e-9), 0.0, 0.0);
}

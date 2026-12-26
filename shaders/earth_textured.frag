#version 460
#extension GL_GOOGLE_include_directive : require
#include "unreal_profile.glsl"

// Earth: surface, clouds, atmosphere, airglow and aurora, in scene-linear
// radiance. Unit: a white Lambertian surface under a zenith Sun at 1 AU is
// 1.0 (so solar irradiance is pi); every output is multiplied by the camera
// pre-exposure carried in camera_position_distance.w. The camera stage
// (post.frag) applies lens glare, the tone curve and quantisation.
//
// Output uses dual-source blending: location 0 index 0 is premultiplied
// radiance, index 1 the per-channel transmittance of what lies behind (the
// air reddens the Sun and stars seen through the limb).

layout(location = 0) noperspective in vec2 in_uv;
layout(location = 0, index = 0) out vec4 out_color;
layout(location = 0, index = 1) out vec4 out_transmittance;

// Bindings one through three are optional fixed-resolution source previews.
// Production EarthVT atlases replace this stage-three bridge.
layout(set = 0, binding = 0) uniform sampler2D tiling_noise;
layout(set = 0, binding = 1) uniform sampler2D day_color_east;
#ifdef WEB
#define day_color_west day_color_east
#define dFdxFine dFdx
#define dFdyFine dFdy
#else
layout(set = 0, binding = 2) uniform sampler2D day_color_west;
#endif
layout(set = 0, binding = 3) uniform sampler2D night_emission;
layout(set = 0, binding = 4) uniform sampler2D clouds_a;
// Observed sub-8 km cloud structure (pipeline/cloud_detail.py) when bit 128
// of material_state.x is set; otherwise an unused authored layer.
layout(set = 0, binding = 5) uniform sampler2D clouds_ba;
// What the observed clouds are (pipeline cloud_properties), with them.
layout(set = 0, binding = 6) uniform sampler2D cloud_props_map;
layout(set = 0, binding = 7) uniform sampler2D terrain_height;
layout(set = 0, binding = 8) uniform sampler2D surface_normal_east;
layout(set = 0, binding = 9) uniform sampler2D surface_normal_west;
layout(set = 0, binding = 10) uniform sampler2D atmosphere_column;
layout(set = 0, binding = 11) uniform sampler2D weather_fields;
layout(set = 0, binding = 12) uniform sampler2D cloud_terrain_height;
// Sodium share of street lighting per country (tools/lamp-map-bake).
layout(set = 0, binding = 13) uniform sampler2D lamp_mix;
// Today's snow on land (R) and ice on lakes and seas (G): NOAA IMS 1 km
// (pipeline/snow_cover.py), read only when live_snow().
layout(set = 0, binding = 14) uniform sampler2D snow_cover;
// Atmosphere tables baked by src/sky.rs (keep the constants below in sync).
#ifdef WEB
// WebGL lets a shader read 16 textures. The web wallpaper (web/) lays the
// three tables side by side (src/webgl.rs SKY_PLACES), the two halves of the
// day map and the two layers of the aurora in one texture each, and the page
// tables of the three virtual textures in the layers of one.
layout(set = 0, binding = 17) uniform sampler2D sky_tables;
const vec2 SKY_TABLES = vec2(356.0, 130.0);
vec4 sky_table(vec2 uv, vec3 place) { return textureLod(sky_tables, (uv * place.yz + vec2(place.x, 0.0)) / SKY_TABLES, 0.0); }
#define sky_transmittance vec3(0.0, 256.0, 130.0)
#define sky_multiscatter vec3(257.0, 32.0, 66.0)
#define sky_irradiance vec3(290.0, 64.0, 34.0)
#define sky_lookup(table, uv) sky_table(uv, table)
#else
layout(set = 0, binding = 17) uniform sampler2D sky_transmittance;
layout(set = 0, binding = 18) uniform sampler2D sky_multiscatter;
layout(set = 0, binding = 19) uniform sampler2D sky_irradiance;
#define sky_lookup(table, uv) textureLod(table, uv, 0.0)
#endif
// GEBCO 2026 relief as unit-normal east/north components (0.5 + 0.5 n),
// flat over water; a 1x1 flat texture when not installed.
layout(set = 0, binding = 20) uniform sampler2D relief_normals;

layout(set = 1, binding = 0) uniform sampler2D vt_day_atlas;
layout(set = 1, binding = 1) uniform usampler2DArray vt_page_table;
layout(set = 1, binding = 2, std140) uniform VtParams {
    uvec4 base_dimensions_mip_count_enabled;
    uvec4 page_table_dimensions_slots_tile_size;
} vt;
// Static virtual texture (earth-static.earthvt): the 500 m night lights,
// the 1 km NASA cloud map and the GEBCO relief normals stream their three
// finest levels through one page table; the rest (and anything not yet
// resident) comes from the resident tails bound as night_emission,
// clouds_a and relief_normals.
#ifdef WEB
const int STATIC_PAGES = 12;
const int CLOUD_PAGES = 20;
#define static_page_table vt_page_table
#define unreal_cloud_page_table vt_page_table
#else
const int STATIC_PAGES = 0;
const int CLOUD_PAGES = 0;
layout(set = 1, binding = 3) uniform usampler2DArray static_page_table;
#endif
layout(set = 1, binding = 4, std140) uniform StaticVtParams {
    uvec4 base_dimensions_mip_count_enabled;
    uvec4 page_table_dimensions_slots_tile_size;
} svt;
layout(set = 1, binding = 5) uniform sampler2D static_night_atlas;
layout(set = 1, binding = 6) uniform sampler2D static_clouds_atlas;
layout(set = 1, binding = 7) uniform sampler2D static_relief_atlas;
// Dedicated packed 2D BC4 tile cache + page table for 32K/16K IncredibleEarth80K clouds.
layout(set = 1, binding = 8) uniform sampler2D unreal_cloud_atlas;
#ifndef WEB
layout(set = 1, binding = 9) uniform usampler2DArray unreal_cloud_page_table;
#endif

layout(push_constant) uniform FrameData {
    vec4 camera_position_distance;  // xyz camera, w pre-exposure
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
    // Precomputed camera-relative celestial geometry (see ShaderFrame). The
    // Earth material path does not read these; they keep the push-constant
    // block identical across every pipeline sharing this layout.
    vec4 celestial_sun_view;
    vec4 celestial_moon_view;
    vec4 material_state;
} frame;

const float surface_radius = 0.78;
const float KM_PER_UNIT = 6378.137 / 0.78;
// Global mean cloud-top height (ISCCP ~500-600 hPa). At 12 km every cloud's
// shadow landed twice as far out, reading as a doubled cloud field.
const float cloud_radius = surface_radius * (1.0 + 5.5 / 6378.137);
const float atmosphere_radius = surface_radius * (1.0 + 100.0 / 6378.137);
const float inv_two_pi = 0.15915494309189535;
const float inv_pi = 0.3183098861837907;
const float PI = 3.14159265358979;
// Blue Marble NG is a contrast-enhanced mosaic; measured against DSCOVR/EPIC
// true colour its land is ~1.4x too saturated. Pull the albedo toward its
// own luminance by that calibrated amount.
const float surface_saturation = 1.0;

// --- Atmosphere (src/sky.rs) ---------------------------------------------
const float R_GROUND = 6378.137;
const float R_TOP = 6478.137;
const vec3 RAYLEIGH_SCATTERING = vec3(6.767600e-3, 1.307020e-2, 3.160150e-2);
// Air stacked as the US Standard Atmosphere 1976 (src/sky.rs air_density):
// scale height 9.3 km to 11 km, 6.4 km to 47 km, 7.9 km above.
float air_density(float h) {
    return exp(-(h * (1.0 / 9.3) + max(h - 11.0, 0.0) * (1.0 / 6.4 - 1.0 / 9.3) + max(h - 47.0, 0.0) * (1.0 / 7.9 - 1.0 / 6.4)));
}
const float AIR_COLUMN = 8.413026;
// Column above a height below 47 km (cloud tops), km of sea-level air.
float air_column_above(float h) {
    float d = air_density(h);
    return h < 11.0 ? 9.3 * (d - 0.306421) + 1.962741 : 6.4 * (d - 0.001105126) + 0.00871985;
}
const vec3 OZONE_ABSORPTION = vec3(2.785000e-3, 1.779000e-3, 0.000000e0);
// Aerosol optical depth 0.18 at 550 nm, Angstrom 0.5, scale height 3.0 km:
// boundary-layer haze plus the free troposphere's. With all of it under a
// 1.8 km scale height, the limb's lower half above ~5 km was pure Rayleigh
// blue (R/G 0.1-0.3 at 50-80 % of its peak, footage 0.2-0.8): ISS footage
// shows it pale, a white haze layer under the blue.
const vec3 AEROSOL_EXTINCTION = vec3(5.562149e-2, 6.027460e-2, 6.708204e-2);
const float AEROSOL_ALBEDO = 0.94;
const float AEROSOL_SCALE = 3.0;
const float AEROSOL_G = 0.68;
// The ground albedo the multiple-scattering table was baked with (src/sky.rs).
const float GROUND_HAZE_ALBEDO = 0.12;
const float SUN_ANGULAR_RADIUS = 0.004654;
const float MOON_ANGULAR_RADIUS = 0.004516;

float preexposure() {
    return frame.camera_position_distance.w;
}

// 0: the camera's image. 1 and 2: the exposure meter's two small draws
// (post.rs read_meter), in scene luminance with no exposure applied: the
// night side at its own brightness (1) and without it (2). Their ratio is
// how far a texel is sunlit, which no exposure changes. The meter once read
// the camera's image and undid each texel's gain by a lit/night flag; a
// texel holding both twilight and night light read up to 8 stops wrong,
// and the flag itself moved with the exposure: at dusk the camera opened
// until the twilight outshone the airglow, the key jumped 7 stops, the
// camera shut and the flag fell back, a 5-frame cycle between EV 7.6 and
// 10 (nadir dusk replay, 20 N 60 E, 2026-10-16).
layout(constant_id = 0) const int METER_MODE = 0;

// The cloud pre-pass (cloud_layer.frag) at this pixel. Binding 0: the
// observed cloud the ray meets (opacity, albedo, the key light's relief
// factor / 2, the sky's). Binding 1: R the ground point's cloud shadow, G
// the share of the under-cloud air's sunlight the clouds block. The scene
// draw always has them (render binds set 2 with every textured Earth
// draw); the meter's small draws, at another size, look the clouds up
// themselves.
layout(set = 2, binding = 0) uniform sampler2D cloud_layer;
layout(set = 2, binding = 1) uniform sampler2D cloud_shadow_layer;
// The max look's aurora (aurora_layer.frag), when bit 4096 of material_state.x
// says it was drawn: in front of the ray's lowest point, and behind it.
layout(set = 2, binding = 3) uniform sampler2D aurora_front;
layout(set = 2, binding = 4) uniform sampler2D aurora_behind;
// Standalone IncredibleEarth80K max-realism look specialized at pipeline creation
// (constant_id = 2) so unreachable Live/Unreal code is completely dead-code-eliminated.
layout(constant_id = 2) const int CLOUD_LOOK = 0;
#ifdef WEB
// The web wallpaper has the max look alone, without the live weather. As
// constants, not functions, so that the compiler drops all that hangs on them.
#define unreal_clouds() true
#define cloud_layer_valid() false
#define live_aerosol() false
#define live_sea_ice() false
#define live_cloud_props() false
#define live_cloud_detail() false
#define live_clouds() false
#define clouds_off() false
#else
bool unreal_clouds() {
    return CLOUD_LOOK != 0;
}

bool cloud_layer_valid() {
    return METER_MODE == 0 && !unreal_clouds();
}
#endif

// Pre-exposure of the night series, EV 16 (post.rs holds the same number for
// the meter, and a test keeps the two equal).
const float NIGHT_SERIES_PREEXPOSURE = 65536.0;

// The night side's display gain over the camera's exposure, computed per
// frame on the CPU (vulkan.rs night_lane; there as a formula, here one
// fetch); its sign is the weather flag.

bool weather_valid() {
    return frame.material_state.y > 0.0;
}

// 1: the night lights are log2 VIIRS-like radiance (tools/night-viirs-bake),
// 0: the sRGB-coded Black Marble 2016 product. A pipeline constant: both
// decodes at run time cost 8 registers.
layout(constant_id = 1) const int NIGHT_ENCODING = 0;

// The night side has an exposure of its own, as the adapted eye (or a
// composited film) shows it: whatever the camera's exposure, city lights,
// moonlit ground and cloud, lightning and aurora are drawn as a night
// series records them (vulkan.rs night_lane), half a stop under the
// camera's own exposure as cosma.'s "Orbit" shows its night side. They stay
// visible beside the daylit Earth and under a sunrise. The meter's draws
// see the night side at its own brightness (1) or not at all (0).
float night_gain() {
    if (METER_MODE != 0) {
        return METER_MODE == 1 ? 1.0 : 0.0;
    }
    return abs(frame.material_state.y);
}

// The same gain eased in through twilight (in stops, so it has no edge):
// none where the Sun is up, all of it once the Sun is 14 degrees down.
float night_gain(float mu_sun) {
    if (METER_MODE != 0) {
        return night_gain();
    }
    return pow(night_gain(), 1.0 - smoothstep(-0.25, -0.03, mu_sun));
}

// The stars' daylight gate (stars_textured.frag), for the limb airglow: it
// is recorded only at a night exposure, once the Sun is more than 5 degrees
// below the camera's nadir horizon (full from 20 degrees down). Over a
// twilit limb seen from the sunlit ISS the footage shows none.
float night_sky_gate(vec3 camera, vec3 sun) {
    float t = clamp((dot(normalize(camera), sun) + 0.0872) / -0.2548, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// Moonlight is sunlight reflected by a reddish Moon (B-V 0.92 against the
// Sun's 0.65): 1.10 : 1 : 0.78 of sunlight's R : G : B, here at the
// luminance of the eye's blue (Purkinje) tint used before, (0.80, 0.92,
// 1.12). A daylight-balanced camera records it so: in cosma.'s "Orbit"
// moonlit Arabia is warm brown, and the brightest moonlit surfaces render
// sRGB (0.243, 0.224, 0.188) against the footage's (0.243, 0.208, 0.188)
// (blue tint: 0.224, 0.231, 0.231). "The Blue Pearl III" grades its moonlit
// sequences blue instead; the user chose this colour on 2026-11-06.
const vec3 NIGHT_TINT = vec3(0.99, 0.90, 0.71);

// The discriminant as r^2 less the squared miss distance (direction is a
// unit vector): exact to far beyond the Moon, where b^2 - c lost the Earth
// to rounding (two squares of ~1e9 for an 0.6 difference; flights).
float sphere_intersection(vec3 origin, vec3 direction, float radius, out float discriminant) {
    float b = dot(origin, direction);
    vec3 miss = origin - direction * b;
    discriminant = radius * radius - dot(miss, miss);
    if (discriminant < 0.0) {
        return -1.0;
    }
    float root = sqrt(discriminant);
    float near_distance = -b - root;
    return near_distance > 0.0 ? near_distance : -b + root;
}

float sphere_intersection(vec3 origin, vec3 direction, float radius) {
    float discriminant;
    return sphere_intersection(origin, direction, radius, discriminant);
}

// Near and far roots (either may be negative); false when missed.
bool sphere_span(vec3 origin, vec3 direction, float radius, out float t0, out float t1) {
    float b = dot(origin, direction);
    vec3 miss = origin - direction * b;
    float discriminant = radius * radius - dot(miss, miss);
    if (discriminant < 0.0) {
        t0 = -1.0;
        t1 = -1.0;
        return false;
    }
    float root = sqrt(discriminant);
    t0 = -b - root;
    t1 = -b + root;
    return true;
}

float r_top() {
    return unreal_clouds() ? R_TOP_UNREAL : R_TOP;
}

float lut_v(float v, float height) {
    return (v * height + (unreal_clouds() ? height + 2.0 : 0.0)) / (2.0 * height + 2.0);
}

const float H_TOP_PHYS = sqrt(R_TOP * R_TOP - R_GROUND * R_GROUND);
const float H_TOP_UNREAL = sqrt(R_TOP_UNREAL * R_TOP_UNREAL - R_GROUND * R_GROUND);

vec2 transmittance_uv(float r, float mu) {
    float top = r_top();
    float h = unreal_clouds() ? H_TOP_UNREAL : H_TOP_PHYS;
    float rho = sqrt(max(r * r - R_GROUND * R_GROUND, 0.0));
    float d = max(-r * mu + sqrt(max(r * r * (mu * mu - 1.0) + top * top, 0.0)), 0.0);
    float d_min = top - r;
    float d_max = rho + h;
    float x_mu = clamp((d - d_min) / max(d_max - d_min, 1.0e-3), 0.0, 1.0);
    float x_r = clamp(rho / h, 0.0, 1.0);
    return vec2(0.5 / 256.0 + x_mu * (255.0 / 256.0), lut_v(0.5 / 64.0 + x_r * (63.0 / 64.0), 64.0));
}

// Transmittance from radius r toward a light at zenith cosine mu, with the
// Earth's shadow softened over the light's angular radius (penumbra).
vec3 light_transmittance(float r, float mu, float angular_radius) {
    float sin_horizon = R_GROUND / max(r, R_GROUND);
    float cos_horizon = -sqrt(max(1.0 - sin_horizon * sin_horizon, 0.0));
    float visible = smoothstep(-angular_radius, angular_radius, mu - cos_horizon);
    if (visible <= 0.0) return vec3(0.0);
    return sky_lookup(sky_transmittance, transmittance_uv(r, max(mu, cos_horizon + 2.0e-4))).rgb * visible;
}

vec3 multiscatter(float r, float mu) {
    vec2 uv = vec2(0.5 / 32.0 + (0.5 + 0.5 * mu) * (31.0 / 32.0),
        lut_v(0.5 / 32.0 + clamp((r - R_GROUND) / (r_top() - R_GROUND), 0.0, 1.0) * (31.0 / 32.0), 32.0));
    return sky_lookup(sky_multiscatter, uv).rgb;
}

// Clear-sky diffuse irradiance on a horizontal surface, relative to unit
// top-of-atmosphere solar irradiance.
vec3 sky_irradiance_at(float r, float mu) {
    vec2 uv = vec2(0.5 / 64.0 + (0.5 + 0.5 * mu) * (63.0 / 64.0),
        lut_v(0.5 / 16.0 + clamp((r - R_GROUND) / 16.0, 0.0, 1.0) * (15.0 / 16.0), 16.0));
    return sky_lookup(sky_irradiance, uv).rgb;
}

float rayleigh_phase(float c) {
    return 0.0596831 * (1.0 + c * c);
}

float aerosol_phase(float c) {
    const float g = AEROSOL_G;
    const float k = 3.0 / (8.0 * PI) * (1.0 - g * g) / (2.0 + g * g);
    return k * (1.0 + c * c) / pow(1.0 + g * g - 2.0 * g * c, 1.5);
}

struct Light {
    vec3 direction;
    vec3 irradiance;   // relative to the Sun at 1 AU (Sun: 1/au^2)
    float angular_radius;
    float rayleigh;    // phase values for this view ray
    float aerosol;
};

vec2 sphere_uv(vec3 normal);

#ifndef WEB
// Live NOAA GEFS-Aerosols analysis packed with the observed clouds.
bool live_aerosol() {
    return (uint(frame.material_state.x) & 8u) != 0u;
}

// Live EUMETSAT OSI SAF sea-ice concentration in G of binding 12.
bool live_sea_ice() {
    return (uint(frame.material_state.x) & 16u) != 0u;
}

// Observed cloud properties at binding 6 (top height, thickness, ice).
bool live_cloud_props() {
    return (uint(frame.material_state.x) & 64u) != 0u && !unreal_clouds();
}

bool live_cloud_detail() {
    return (uint(frame.material_state.x) & 128u) != 0u;
}
#endif

bool live_snow() {
    return (uint(frame.material_state.x) & 256u) != 0u;
}

bool night_log_radiance() {
    return NIGHT_ENCODING == 1;
}

// Texture review (EARTH_NATIVE_NO_CLOUDS): no cloud layer, no cloud shadows.
#ifndef WEB
bool clouds_off() {
    return (uint(frame.material_state.x) & 32u) != 0u;
}
#endif

// Aerosol extinction at the ground (km^-1 at 650/550/450 nm) below `unit`:
// the analysed 550 nm optical depth over the aerosol scale height, spread
// spectrally by the analysed 440-645 nm Angstrom exponent (dust ~0.2,
// smoke/pollution ~1.5). Else the climatological constant the tables use.
vec3 aerosol_extinction_at(vec3 unit) {
    if (!live_aerosol()) return AEROSOL_EXTINCTION;
    vec4 packed = textureLod(cloud_terrain_height, sphere_uv(unit), 3.0);
    float optical_depth = 4.0 * packed.a * packed.a;
    float angstrom = 3.0 * packed.b - 0.5;
    return optical_depth / AEROSOL_SCALE * pow(vec3(640.0, 545.0, 440.0) / 550.0, vec3(-angstrom));
}

// Single + multiple scattering of Sun (and Moon) light and the extinction
// along [t0, t1] km of the ray origin + t * direction (both in km). Samples
// crowd toward `dense` (clamped into the segment), where the air is densest:
// the ground end of a downward ray or the tangent point of a limb ray. The
// aerosol load is taken at that point, where the ray meets the haze layer.
// The multiple-scattering table assumes a 0.12 ground (src/sky.rs). Over a
// bright deck the air is lit from below too: baked at albedo 0.7 the term is
// 1.3-2.9x (more with a high Sun, more in red/green), which this fits
// (1 + a mu^1.3 (albedo - 0.12) / 0.58). Sen's limb over the Southern Ocean
// decks is that much brighter than ours (blue 0.55 vs 0.39-0.42).
vec3 multiscatter_gain(float mu_sun, float albedo_below) {
    if (unreal_clouds()) return vec3(1.0);
    return 1.0 + vec3(2.5, 2.1, 1.5) * pow(max(mu_sun, 0.0), 1.3) * ((albedo_below - GROUND_HAZE_ALBEDO) / 0.58);
}

void march(vec3 origin, vec3 direction, float t0, float t1, float dense, int steps,
    Light sun, Light moon, bool with_moon, float albedo_below, inout vec3 radiance, inout vec3 transmittance) {
    if (t1 <= t0) return;
    if (unreal_clouds() && t0 <= 0.0) t1 = min(t1, t0 + 566.0);
    // Pure night-umbra fast path in Unreal mode: when both segment endpoints
    // lie well inside Earth's shadow (below the top-of-atmosphere horizon cosine
    // -0.201), sunlight and multiscatter vanish along the entire chord — replace
    // the 12-16 step march with a single analytic transmittance ratio lookup.
    if (unreal_clouds() && !with_moon) {
        vec3 p_a = origin + direction * t0 - UNREAL_ATM_CENTER_KM;
        vec3 p_b = origin + direction * t1 - UNREAL_ATM_CENTER_KM;
        float ra = length(p_a);
        float rb = length(p_b);
        if (dot(p_a, sun.direction) < -0.22 * ra && dot(p_b, sun.direction) < -0.22 * rb) {
            float mu_a = dot(p_a, -direction) / ra;
            float mu_b = dot(p_b, -direction) / rb;
            if (mu_a >= 0.0 && mu_b < 0.0 && min(ra, rb) >= R_TOP_UNREAL - 1.0) {
                // Past the limb, from space to space: twice the way from the
                // closest approach up (the chord cannot see the Sun between
                // two ends 12 degrees under its horizon).
                vec3 p_c = origin + direction * dense - UNREAL_ATM_CENTER_KM;
                vec3 half_way = sky_lookup(sky_transmittance, transmittance_uv(length(p_c), 0.0)).rgb;
                transmittance *= half_way * half_way;
                return;
            }
            if (mu_a >= 0.0 && mu_b >= 0.0) {
                vec3 ta = sky_lookup(sky_transmittance, transmittance_uv(ra, mu_a)).rgb;
                vec3 tb = sky_lookup(sky_transmittance, transmittance_uv(rb, mu_b)).rgb;
                transmittance *= clamp(tb / max(ta, vec3(1.0e-4)), vec3(0.0), vec3(1.0));
                return;
            }
        }
    }
    dense = clamp(dense, t0, t1);
    vec3 aerosol_extinction = unreal_clouds() ? AEROSOL_EXTINCTION : aerosol_extinction_at(normalize(origin + direction * dense));
    float split = (dense - t0) / (t1 - t0);
    float previous = t0;
    for (int i = 1; i <= steps; ++i) {
        float u = float(i) / float(steps);
        float t;
        if (u <= split) {
            float v = 1.0 - u / max(split, 1.0e-6);
            t = dense - (dense - t0) * v * v;
        } else {
            float v = (u - split) / max(1.0 - split, 1.0e-6);
            t = dense + (t1 - dense) * v * v;
        }
        float dt = t - previous;
        vec3 p = origin + direction * (previous + 0.5 * dt);
        previous = t;
        vec3 pa = unreal_clouds() ? p - UNREAL_ATM_CENTER_KM : p;
        float r = length(pa);
        float h = r - R_GROUND;
        vec3 rayleigh;
        vec3 aerosol;
        vec3 extinction;
        if (unreal_clouds()) {
            float hu = max(h + UNREAL_GROUND_OFFSET_KM, 0.0);
            float dm = exp(-hu / UNREAL_MIE_KM);
            rayleigh = UNREAL_RAYLEIGH * exp(-hu / UNREAL_RAYLEIGH_KM);
            aerosol = vec3(UNREAL_MIE_SCATTERING * dm);
            extinction = rayleigh + aerosol + UNREAL_MIE_ABSORPTION * dm
                + UNREAL_OZONE * max(1.0 - abs(hu - UNREAL_OZONE_TIP_KM) / UNREAL_OZONE_WIDTH_KM, 0.0);
        } else {
            float rayleigh_density = air_density(max(h, 0.0));
            float aerosol_density = exp(-max(h, 0.0) / AEROSOL_SCALE);
            float ozone_density = max(1.0 - abs(h - 25.0) / 15.0, 0.0);
            rayleigh = RAYLEIGH_SCATTERING * rayleigh_density;
            aerosol = aerosol_extinction * AEROSOL_ALBEDO * aerosol_density;
            extinction = rayleigh + aerosol_extinction * aerosol_density + OZONE_ABSORPTION * ozone_density;
        }
        vec3 n = pa / r;
        float mu_sun = dot(n, sun.direction);
        vec3 source = sun.irradiance * (light_transmittance(r, mu_sun, sun.angular_radius)
                * (rayleigh * sun.rayleigh + aerosol * sun.aerosol)
            + multiscatter(r, mu_sun) * multiscatter_gain(mu_sun, albedo_below) * (rayleigh + aerosol));
        if (with_moon) {
            float mu_moon = dot(n, moon.direction);
            source += moon.irradiance * (light_transmittance(r, mu_moon, moon.angular_radius)
                    * (rayleigh * moon.rayleigh + aerosol * moon.aerosol)
                + multiscatter(r, mu_moon) * (rayleigh + aerosol));
        }
        vec3 step_transmittance = exp(-extinction * dt);
        radiance += transmittance * source * (1.0 - step_transmittance) / max(extinction, vec3(1.0e-9));
        transmittance *= step_transmittance;
    }
}

// The way up from the ground to a height, at `view_cos` to the vertical.
float unreal_way_up(float view_cos, float height) {
    float up = R_GROUND * view_cos;
    float grown = height * (2.0 * R_GROUND + height);
    return grown / (up + sqrt(up * up + grown));
}

// One layer of the max look's air: its density summed exactly, its light as at
// one height in it. `slant` is the way through it per km of height.
void unreal_air_layer(float low, float high, float light_km, float slant, float view_cos,
    float mu_ground, float view_sun, Light sun, inout vec3 radiance, inout vec3 transmittance) {
    float rayleigh_km = UNREAL_RAYLEIGH_KM * (exp(-(low + UNREAL_GROUND_OFFSET_KM) / UNREAL_RAYLEIGH_KM)
        - exp(-(high + UNREAL_GROUND_OFFSET_KM) / UNREAL_RAYLEIGH_KM));
    float mie_km = UNREAL_MIE_KM * (exp(-(low + UNREAL_GROUND_OFFSET_KM) / UNREAL_MIE_KM)
        - exp(-(high + UNREAL_GROUND_OFFSET_KM) / UNREAL_MIE_KM));
    vec3 rayleigh = UNREAL_RAYLEIGH * rayleigh_km;
    float mie = UNREAL_MIE_SCATTERING * mie_km;
    vec3 depth = rayleigh + mie + UNREAL_MIE_ABSORPTION * mie_km;
    vec3 through = exp(-depth * slant);
    if (mu_ground > -0.21) {
        float r = R_GROUND + light_km;
        float mu_sun = (mu_ground * R_GROUND - unreal_way_up(view_cos, light_km) * view_sun) / r;
        vec3 source = light_transmittance(r, mu_sun, sun.angular_radius) * (rayleigh * sun.rayleigh + mie * sun.aerosol)
            + multiscatter(r, mu_sun) * (rayleigh + mie);
        radiance += transmittance * sun.irradiance * source / depth * (1.0 - through);
    }
    transmittance *= through;
}

// The sunlit air between space and ground seen from above the air and not near
// the horizon, in three layers. Their heights are fitted to a 600-step march
// over all heights of the Sun: 1.8 % off on average, where six even steps were
// 3.6 % off and cost three times as much.
void unreal_ground_air(float view_cos, float mu_ground, float view_sun, Light sun,
    inout vec3 radiance, inout vec3 transmittance) {
    const float LOW = 8.697;
    const float HIGH = 28.028;
    const float TOP = R_TOP_UNREAL - R_GROUND;
    float along = 1.0 - view_cos * view_cos;
    float to_low = unreal_way_up(view_cos, LOW);
    float to_high = unreal_way_up(view_cos, HIGH);
    // Half the ozone's tent lies in this air, all of it above the rest.
    const float ozone_ratio = R_GROUND / (R_GROUND + 95.0);
    const float top_ratio = R_GROUND / (R_GROUND + 38.804);
    transmittance *= exp(-UNREAL_OZONE * (0.5 * UNREAL_OZONE_WIDTH_KM * inversesqrt(1.0 - ozone_ratio * ozone_ratio * along)));
    unreal_air_layer(HIGH, TOP, 38.804, inversesqrt(1.0 - top_ratio * top_ratio * along),
        view_cos, mu_ground, view_sun, sun, radiance, transmittance);
    unreal_air_layer(LOW, HIGH, 15.980, (to_high - to_low) / (HIGH - LOW), view_cos, mu_ground, view_sun, sun, radiance, transmittance);
    unreal_air_layer(0.0, LOW, 3.170, to_low / LOW, view_cos, mu_ground, view_sun, sun, radiance, transmittance);
}

// Moonlight: Allen's phase law, 10^(-0.4(0.026a + 4e-9 a^4)) with a in
// degrees, scaled by distance; full Moon at its mean distance gives ~2.5e-6
// of sunlight. The camera's exposure, not a gain here, makes it visible.
vec3 moon_direction() {
    return normalize(vec3(frame.camera_forward.w, frame.camera_right.w, frame.camera_up.w));
}

float moonlight_scale() {
    float a = degrees(frame.celestial_state.z);
    float phase_law = pow(10.0, -0.4 * (0.026 * a + 4.0e-9 * a * a * a * a));
    float distance_ratio = 60.27 / max(frame.celestial_distances.y, 1.0);
    return 2.5e-6 * phase_law * distance_ratio * distance_ratio;
}

// Starlight, zodiacal light and airglow illuminate the moonless night ground
// at ~2e-3 lux, ~2e-8 of sunlight.
const float NIGHT_SKY_IRRADIANCE = 2.0e-8;

// Fraction of the solar disc visible from scene point p, with the Moon at its
// ephemeris position and both apparent radii exact (area overlap of two
// discs, no limb darkening). Only near new Moon can this be below one; the
// early-out is per-frame uniform, so other frames pay one dot product.
// The Sun's height the city lights act on. Streetlights run on light sensors,
// so they come on when it gets dark, whether the Sun has set or the Moon has
// covered it. Sensors switch at 10-50 lux and full sun is about 100 000 lux,
// so only the last 0.2 % of the disc counts: totality and just beside it. An
// annular eclipse never gets that dark.
float lamp_mu(float mu_sun, float sun_visible) {
    return mix(mu_sun, min(mu_sun, -0.3), 1.0 - smoothstep(0.0002, 0.002, sun_visible));
}

float solar_visibility(vec3 p) {
    vec3 sun_dir = normalize(frame.sun_direction.xyz);
    vec3 moon_dir = moon_direction();
    if (dot(sun_dir, moon_dir) < 0.9994) return 1.0; // > ~2 degrees apart
    vec3 to_sun = sun_dir * frame.celestial_distances.x * surface_radius - p;
    vec3 to_moon = moon_dir * frame.celestial_distances.y * surface_radius - p;
    float sun_distance = length(to_sun);
    float moon_distance = length(to_moon);
    float a = frame.celestial_distances.z * surface_radius / sun_distance;
    float b = frame.celestial_distances.w * surface_radius / moon_distance;
    // Chord form keeps the sub-degree separation precise in float32.
    float d = 2.0 * asin(0.5 * length(to_sun / sun_distance - to_moon / moon_distance));
    if (d >= a + b) return 1.0;
    float covered;
    if (d <= abs(a - b)) {
        covered = min(a, b) * min(a, b);
    } else {
        float alpha = acos(clamp((d * d + a * a - b * b) / (2.0 * d * a), -1.0, 1.0));
        float beta = acos(clamp((d * d + b * b - a * a) / (2.0 * d * b), -1.0, 1.0));
        float kite = sqrt(max((-d + a + b) * (d + a - b) * (d - a + b) * (d + a + b), 0.0));
        covered = (a * a * alpha + b * b * beta - 0.5 * kite) / 3.14159265;
    }
    return clamp(1.0 - covered / (a * a), 0.0, 1.0);
}

// Cox and Munk (1954): the sea's slopes spread as 0.003 + 0.00512 x the wind
// speed (m/s), so a calm sea mirrors the Sun small and bright and a rough
// one wide and dim.
float cox_munk_glint(vec3 normal, vec3 light, vec3 ray, float slope_variance) {
    vec3 h = normalize(light - ray);
    float nh = max(dot(normal, h), 1.0e-3);
    float nh2 = nh * nh;
    float facets = exp(-(1.0 - nh2) / (nh2 * slope_variance))
        / (3.14159265 * slope_variance * nh2 * nh2);
    // Schlick water Fresnel: ((1.333 - 1) / (1.333 + 1))^2.
    float fresnel = 0.02037 + 0.97963 * pow(1.0 - max(dot(h, light), 0.0), 5.0);
    float nv = max(dot(normal, -ray), 0.05);
    // The glint fades as the Sun sets on the water (waves shadow each
    // other); a step here drew the terminator as a straight cut.
    return 3.14159265 * fresnel * facets / (4.0 * nv) * smoothstep(0.0, 0.08, dot(normal, light));
}

vec2 sphere_uv(vec3 normal) {
    // Equirectangular map coordinates shared by every Earth layer: U grows
    // westward from the antimeridian mirror convention, V southward.
    float longitude = atan(normal.y, normal.x);
    return vec2(
        fract(0.5 - longitude * inv_two_pi),
        0.5 - asin(clamp(normal.z, -1.0, 1.0)) * inv_pi);
}

vec2 half_map_uv(vec2 uv, vec2 size, vec2 dx, vec2 dy) {
    // Keep both trilinear levels inside this longitude half. REPEAT would
    // blend its opposite edge instead of the adjacent half in another map/channel.
    float footprint = max(length(dx * size), length(dy * size));
    float mip = ceil(max(log2(max(footprint, 1.0)), 0.0));
    float inset = min(0.5 * exp2(mip) / size.x, 0.5);
    return vec2(clamp(uv.x, inset, 1.0 - inset), uv.y);
}

#ifdef WEB
const vec2 DAY_HALF = vec2(0.5, 1.0);
#else
const vec2 DAY_HALF = vec2(1.0);
#endif
vec4 sample_day_preview(vec2 mesh_uv0, vec2 dx, vec2 dy) {
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    dx.x *= 2.0;
    dy.x *= 2.0;
    vec2 preview_uv = mesh_uv0.x > 0.5
        ? vec2(mesh_uv0.x * 2.0 - 1.0, mesh_uv0.y)
        : vec2(mesh_uv0.x * 2.0, mesh_uv0.y);
    preview_uv = half_map_uv(preview_uv, vec2(textureSize(day_color_west, 0)) * DAY_HALF, dx, dy);
#ifdef WEB
    // (The halves in one texture, the west's on the left; half_map_uv keeps
    // each read inside its own.)
    dx.x *= 0.5;
    dy.x *= 0.5;
    preview_uv.x = 0.5 * preview_uv.x + (mesh_uv0.x > 0.5 ? 0.5 : 0.0);
#endif
    // MF_MakeMask returns one precisely when its U gradient exceeds 0.5.
    if (mesh_uv0.x > 0.5) {
        return textureGrad(day_color_east, preview_uv, dx, dy);
    }
    return textureGrad(day_color_west, preview_uv, dx, dy);
}

uint vt_page(uint x, uint y, uint mip) {
    uvec2 dims = max(vt.page_table_dimensions_slots_tile_size.xy >> mip, uvec2(1));
    x = x % dims.x;
    y = min(y, dims.y - 1u);
    return texelFetch(vt_page_table, ivec3(ivec2(x, y), int(mip)), 0).r;
}

// Sample a 264x264 tile from a packed 2D VT atlas (zero 2D-array slice padding).
vec4 sample_packed_vt(sampler2D atlas, uint slot, vec2 local) {
    ivec2 sz = textureSize(atlas, 0);
    uint cols = max(uint(sz.x) / 264u, 1u);
    vec2 origin = vec2(float(slot % cols), float(slot / cols)) * 264.0;
    return textureLod(atlas, (origin + local * 256.0 + 4.0) / vec2(sz), 0.0);
}

// Must equal `vt_feedback::VT_MIP_BIAS`: shared mip bias, 0.0 = exact match.
const float VT_MIP_BIAS = 0.0;
vec4 sample_day_vt(vec2 uv, vec2 dx, vec2 dy, out bool hit) {
    hit = false;
    if (vt.base_dimensions_mip_count_enabled.w == 0u) {
        return vec4(0.0);
    }
    uint mip_count = vt.base_dimensions_mip_count_enabled.z;
    float base_width = float(vt.base_dimensions_mip_count_enabled.x);
    float base_height = float(vt.base_dimensions_mip_count_enabled.y);
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    vec2 dimensions = vec2(base_width, base_height);
    float texels_per_pixel = max(max(length(dx * dimensions), length(dy * dimensions)), 1.0e-5);
    int requested_mip = clamp(int(floor(log2(texels_per_pixel) + VT_MIP_BIAS)), 0, int(mip_count) - 1);
    for (int mip = requested_mip; mip < int(mip_count); ++mip) {
        uvec2 dims = max(vt.page_table_dimensions_slots_tile_size.xy >> uint(mip), uvec2(1));
        vec2 wrapped_uv = vec2(fract(uv.x), clamp(uv.y, 0.0, 1.0));
        uvec2 page = min(uvec2(wrapped_uv * vec2(dims)), dims - 1u);
        uint slot = vt_page(page.x, page.y, uint(mip));
        if (slot != 0xffffffffu && slot < vt.page_table_dimensions_slots_tile_size.z) {
            vec2 local = fract(wrapped_uv * vec2(dims));
            hit = true;
            return sample_packed_vt(vt_day_atlas, slot, local);
        }
    }
    return vec4(0.0);
}

// The day map read along the pixel's own footprint. Toward the horizon a pixel
// covers ground many times longer than wide; one read as coarse as its length
// smeared the far coasts and mountains sideways. Up to GROUND_READS reads stand
// along the long axis, each as fine as the rest of the footprint allows.
// Must match `footprint_mip` in src/vt_feedback.rs, which asks for the tiles.
const float GROUND_READS = 4.0;
// The day map at `mip`, or the next coarser level that is loaded there.
bool vt_day_read(vec2 at, int mip, out vec4 texel) {
    at = vec2(fract(at.x), clamp(at.y, 0.0, 1.0));
    int mip_count = int(vt.base_dimensions_mip_count_enabled.z);
    for (int level = mip; level < mip_count; ++level) {
        uvec2 dims = max(vt.page_table_dimensions_slots_tile_size.xy >> uint(level), uvec2(1));
        uvec2 page = min(uvec2(at * vec2(dims)), dims - 1u);
        uint slot = vt_page(page.x, page.y, uint(level));
        if (slot < vt.page_table_dimensions_slots_tile_size.z) {
            texel = sample_packed_vt(vt_day_atlas, slot, fract(at * vec2(dims)));
            return true;
        }
    }
    texel = vec4(0.0);
    return false;
}

vec4 sample_day_vt_along(vec2 uv, vec2 dx, vec2 dy, out bool hit) {
    hit = false;
    if (vt.base_dimensions_mip_count_enabled.w == 0u) {
        return vec4(0.0);
    }
    int mip_count = int(vt.base_dimensions_mip_count_enabled.z);
    vec2 size = vec2(vt.base_dimensions_mip_count_enabled.xy);
    vec2 a = dx * size;
    vec2 b = dy * size;
    vec2 square = a * a + b * b;
    float across = a.x * a.y + b.x * b.y;
    float mean = 0.5 * (square.x + square.y);
    float spread = sqrt(max(0.25 * (square.x - square.y) * (square.x - square.y) + across * across, 0.0));
    float major = sqrt(mean + spread);
    float minor = sqrt(max(mean - spread, 0.0));
    float reads = clamp(ceil(major / max(minor, 1.0) - 0.5), 1.0, GROUND_READS);
    int mip = clamp(int(floor(log2(max(max(minor, major / reads), 1.0)))), 0, mip_count - 1);
    vec2 axis = square.x > square.y ? vec2(mean + spread - square.y, across) : vec2(across, mean + spread - square.x);
    vec2 stride = reads > 1.0 ? axis * (major / (reads * max(length(axis), 1.0e-9))) / size : vec2(0.0);
    vec4 sum = vec4(0.0);
    for (float i = 0.0; i < reads; i += 1.0) {
        vec4 texel;
        if (!vt_day_read(uv + stride * (i + 0.5 - 0.5 * reads), mip, texel)) return vec4(0.0);
        sum += texel;
    }
    hit = true;
    return sum / reads;
}

// The open sea's colour in the preview, and what the 0.3 km map fills it with.
const vec3 PREVIEW_SEA = vec3(0.0155, 0.0540, 0.1600);
const vec3 GROUND_MAP_SEA = vec3(0.0005, 0.0018, 0.0057);
// The level (9.8 km) whose hue the deserts take. Must match
// `GROUND_HUE_LEVEL` in src/vt_feedback.rs, which keeps its tiles loaded.
const int GROUND_HUE_LEVEL = 5;

// The 0.3 km map's land without its two flaws. Its deserts carry a false hue
// at the edges of dark rock, maroon on one side and yellow-green on the other
// (the Messak and Tibesti in Libya): there only its brightness is taken, with
// the hue it has 10 km around. And it holds cloud its year of images never got
// rid of, white specks over the forests of Tasmania, Borneo and the Congo:
// white where the coarse map, which has no cloud, shows a dark forest.
// `land` is premultiplied by the land's share.
const vec3 GROUND_Y = vec3(0.2126, 0.7152, 0.0722);
vec3 clean_ground(vec3 land, float share, vec4 preview, vec4 around) {
    float light = dot(land, GROUND_Y);
    float tone = light / share;
    if (tone > 0.05 && around.a < 0.9) {
        vec3 region = max(around.rgb - around.a * GROUND_MAP_SEA, vec3(0.0));
        float region_light = dot(region, GROUND_Y);
        float leaves = smoothstep(0.0, 0.10, (land.g - land.r) / max(land.g + land.r, 1.0e-4)) * (1.0 - smoothstep(0.12, 0.25, tone));
        float desert = smoothstep(0.10, 0.20, region_light / (1.0 - around.a)) * smoothstep(1.05, 1.25, region.r / max(region.g, 1.0e-4))
            * smoothstep(0.05, 0.08, tone);
        land = mix(land, region * (light / max(region_light, 1.0e-4)), 0.9 * desert * (1.0 - leaves));
    }
    float forest = dot(preview.rgb, GROUND_Y);
    float cloud = smoothstep(0.70, 0.90, land.b / max(land.r, 1.0e-4))
        * smoothstep(1.8, 3.6, tone / max(forest, 0.012))
        * (1.0 - smoothstep(0.04, 0.09, forest)) * (1.0 - smoothstep(0.1, 0.5, preview.a));
    return mix(land, preview.rgb * share, cloud);
}

// The max look's ground. Coast, colour and detail all from the 0.3 km map. The
// preview's water mask is swollen by its 4x4 blocks: it glinted a strip of land
// 5-20 km wide along every coast (an orange rim) and whole lowlands, the Mekong
// delta among them. It gives only the open sea's hue, and everything until the
// map's tiles are in. `around` is the map 10 km around (alpha 1: not known),
// read for bright land and where `want_around`; `land` is the land's own colour.
vec4 unreal_day_material(vec2 uv, vec2 dx, vec2 dy, bool want_around, out vec4 around, out vec3 land) {
    vec4 preview = sample_day_preview(uv, dx, dy);
    around = vec4(0.0, 0.0, 0.0, 1.0);
    land = preview.rgb;
    bool hit;
    vec4 ground = sample_day_vt_along(uv, dx, dy, hit);
    if (!hit) {
        return preview;
    }
    // Where the preview is not blue it holds coast, not sea.
    float open_sea = smoothstep(1.3, 2.4, preview.b / max(max(preview.r, preview.g), 1.0e-4));
    vec3 sea = mix(PREVIEW_SEA, preview.rgb, 0.35 * open_sea);
    vec3 part = max(ground.rgb - ground.a * GROUND_MAP_SEA, vec3(0.0));
    float share = 1.0 - ground.a;
    if (ground.a < 0.98) {
        if (want_around || dot(part, GROUND_Y) > 0.05 * share) {
            if (!vt_day_read(uv, GROUND_HUE_LEVEL, around)) around = vec4(0.0, 0.0, 0.0, 1.0);
        }
        part = clean_ground(part, share, preview, around);
    }
    land = part / max(share, 0.02);
    return vec4(part + ground.a * sea, ground.a);
}

vec4 sample_day_material(vec2 mesh_uv0, vec2 dx, vec2 dy) {
    // EarthVT uses the canonical equirectangular coordinates directly. The
    // 5x5 block remap belongs only to the diagnostic fallback preview.
    bool hit;
    vec4 vt_colour = sample_day_vt(mesh_uv0, dx, dy, hit);
    return hit ? vt_colour : sample_day_preview(mesh_uv0, dx, dy);
}

vec3 sample_surface_normal(vec2 mesh_uv0, vec2 dx, vec2 dy) {
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    // Two longitude halves (east/west maps); fold U into the half.
    vec2 uv = vec2(fract(mesh_uv0.x * 2.0), mesh_uv0.y);
    vec2 n_dx = vec2(dx.x * 2.0, dx.y);
    vec2 n_dy = vec2(dy.x * 2.0, dy.y);
    float inset = 0.5 / float(textureSize(surface_normal_west, 0).x);
    uv.x = clamp(uv.x, inset, 1.0 - inset);
    return mesh_uv0.x > 0.5
        ? textureGrad(surface_normal_east, uv, n_dx, n_dy).rgb
        : textureGrad(surface_normal_west, uv, n_dx, n_dy).rgb;
}

float sample_packed_height(vec2 map_uv, vec2 dx, vec2 dy) {
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    return textureGrad(terrain_height, map_uv, dx, dy).r;
}

vec3 perturb_surface_normal(vec3 geometric_normal, vec2 map_uv, vec2 map_dx, vec2 map_dy, vec3 sun, float water_amount) {
    vec2 encoded_xy = sample_surface_normal(map_uv, map_dx, map_dy).xy * 2.0 - 1.0;
    float encoded_z = sqrt(max(1.0 - dot(encoded_xy, encoded_xy), 0.0));
    vec3 raw_normal = vec3(encoded_xy, encoded_z);
     // Relief normals are flattened over low terrain and under a high Sun
     // (where shading would over-emphasise the derived slopes), then applied
     // at half strength. Ocean roughness is statistical (Cox-Munk glint).
    float first_flatten = clamp(3.0 * sample_packed_height(map_uv, map_dx, map_dy), 0.88, 0.95)
        - clamp(dot(geometric_normal, sun), 0.0, 1.0) / 5.0;
    vec3 height_flattened = normalize(mix(
        raw_normal,
        vec3(0.0, 0.0, 1.0),
        clamp(first_flatten, 0.0, 1.0)));
    vec3 tangent_normal = normalize(mix(
        height_flattened,
        vec3(0.0, 0.0, 1.0),
        0.5));
    float equatorial_length = length(geometric_normal.xy);
    if (equatorial_length < 1.0e-4) {
        return geometric_normal;
    }
    // U increases westward and V increases southward in the map coordinates.
    vec3 tangent_u = vec3(geometric_normal.y, -geometric_normal.x, 0.0)
        / equatorial_length;
    vec3 tangent_v = normalize(cross(geometric_normal, tangent_u));
    return normalize(
        tangent_u * tangent_normal.x
        + tangent_v * tangent_normal.y
        + geometric_normal * tangent_normal.z);
}

bool static_vt() {
    return svt.base_dimensions_mip_count_enabled.w != 0u;
}

// log2 of full-resolution texels per pixel (the static layers' mip).
float static_lod(vec2 dx, vec2 dy) {
    vec2 dimensions = vec2(svt.base_dimensions_mip_count_enabled.xy);
    return log2(max(max(length(dx * dimensions), length(dy * dimensions)), 1.0e-5));
}

// The resident page of a static layer's `mip`, or the nearest coarser
// resident one: its slot, and the place in it (0..1).
bool static_page(vec2 uv, int mip, out uint slot, out vec2 local) {
    int mips = int(svt.base_dimensions_mip_count_enabled.z);
    vec2 wrapped_uv = vec2(fract(uv.x), clamp(uv.y, 0.0, 1.0));
    for (int level = mip; level < mips; ++level) {
        uvec2 dims = max(svt.page_table_dimensions_slots_tile_size.xy >> uint(level), uvec2(1));
        uvec2 page = min(uvec2(wrapped_uv * vec2(dims)), dims - 1u);
        slot = texelFetch(static_page_table, ivec3(ivec2(page), STATIC_PAGES + level), 0).r;
        if (slot != 0xffffffffu && slot < svt.page_table_dimensions_slots_tile_size.z) {
            local = fract(wrapped_uv * vec2(dims));
            return true;
        }
    }
    return false;
}

// One level of a static layer: its resident page, or the tail.
vec4 static_level(sampler2D atlas, sampler2D tail, vec2 uv, int mip) {
    uint slot;
    vec2 local;
    return static_page(uv, mip, slot, local) ? sample_packed_vt(atlas, slot, local) : textureLod(tail, uv, 0.0);
}

// A static layer with trilinear blending between its two nearest levels;
// coarser than the streamed levels it is the tail with the hardware's
// anisotropic filtering. Without the static VT the tail is the full map.
vec4 sample_static(sampler2D atlas, sampler2D tail, vec2 uv, vec2 dx, vec2 dy) {
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    if (!static_vt()) return textureGrad(tail, uv, dx, dy);
    float lod = static_lod(dx, dy);
    float mips = float(svt.base_dimensions_mip_count_enabled.z);
    if (lod >= mips) return textureGrad(tail, uv, dx, dy);
    float level = max(lod, 0.0);
    int first = int(floor(level));
    float blend = level - float(first);
    vec4 fine = static_level(atlas, tail, uv, first);
    if (blend < 1.0 / 256.0) return fine;
    vec4 coarse = first + 1 < int(mips) ? static_level(atlas, tail, uv, first + 1) : textureLod(tail, uv, 0.0);
    return mix(fine, coarse, blend);
}

// The mip of the relief's resident tail that a footprint asks for.
float relief_tail_lod(vec2 uv, vec2 dx, vec2 dy) {
#ifdef WEB
    vec2 size = vec2(textureSize(relief_normals, 0));
    return 0.5 * log2(max(max(dot(dx * size, dx * size), dot(dy * size, dy * size)), 1.0e-12));
#else
    return textureQueryLod(relief_normals, uv).y;
#endif
}

// Terrain normal from the GEBCO slopes, in the renderer's frame (east =
// n x z is geographic east in the longitude-mirrored scene).
vec3 relief_normal(vec3 n, vec2 map_uv, vec2 dx, vec2 dy) {
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    vec2 stored = sample_static(static_relief_atlas, relief_normals, map_uv, dx, dy).rg * 2.0 - 1.0;
    vec3 east = cross(n, vec3(0.0, 0.0, 1.0));
    float east_length = length(east);
    if (east_length < 1.0e-4) return n;
    east /= east_length;
    vec3 north = cross(east, n);
    // Gradients from 1.2 km mean heights are gentle, and mips average them
    // further, but a pixel of real terrain still holds lit and shaded
    // slopes: exaggerate (as shaded-relief maps do), more for coarser mips.
    // Levels counted from the 32768-wide map the exaggeration was tuned on
    // (the static texture is 65536 wide with the VIIRS night layer, its
    // finest relief level upsampled).
    float lod = max(static_vt()
        ? static_lod(dx, dy) - log2(float(svt.base_dimensions_mip_count_enabled.x) / 32768.0)
        : relief_tail_lod(map_uv, dx, dy), 0.0);
    float exaggeration = 2.5 * pow(1.3, lod);
    vec2 gradient = stored / max(sqrt(max(1.0 - dot(stored, stored), 0.0)), 0.2) * exaggeration;
    return normalize(east * gradient.x + north * gradient.y + n);
}

// The NASA cloud map (static VT or its tail). Derivatives are taken before
// any wrap, with the sphere's longitude discontinuity repaired.
vec4 sample_nasa_clouds(vec2 map_uv) {
#ifdef WEB
    return vec4(0.0);
#endif
    return sample_static(static_clouds_atlas, clouds_a, map_uv, dFdx(map_uv), dFdy(map_uv));
}

// NASA Blue Marble cloud map: BC4 display-encoded
// cloud brightness. Reflectance saturates with optical depth, so anything
// displayed moderately bright is an optically thick deck and must be opaque;
// a literal brightness inversion left bright cumulus ~40% transparent, which
// showed each cloud's own offset shadow through it as a dark "double".
// Faint values stay translucent haze and thin cirrus.
float nasa_cloud_opacity(vec2 map_uv) {
    float brightness = sample_nasa_clouds(map_uv).r;
    return smoothstep(0.12, 0.72, brightness);
}

// Thin cloud is optically thin in albedo too: scale the lit cloud top from
// grey (thin) to white (thick deck) so tops keep texture instead of flat white.
float nasa_cloud_albedo(vec2 map_uv) {
    float brightness = sample_nasa_clouds(map_uv).r;
    return mix(0.62, 0.9, smoothstep(0.25, 0.8, brightness));
}

// Observed clouds (NOAA GMGSI visible by day, 10.7 um infrared by night,
// GFS low cloud and polar fill), ~10 km cover in R of binding 12.
#ifndef WEB
bool live_clouds() {
    return (uint(frame.material_state.x) & 4u) != 0u;
}
#endif

#include "cloud_model.glsl"
#include "moon_body.glsl"

float sample_cloud_density(vec2 mesh_uv0, vec3 cloud_normal, vec4 props) {
    if (clouds_off()) return 0.0;
    return live_clouds() ? live_cloud(mesh_uv0, cloud_normal, 0.0, props).x : nasa_cloud_opacity(mesh_uv0);
}


float hash21(vec2 value) {
    value = fract(value * vec2(123.34, 456.21));
    value += dot(value, value + 45.32);
    return fract(value.x * value.y);
}

float storm_random(vec2 cell, uint phase) {
    // PCG RXS-M-XS hash preserves entropy at every UTC second. Multiplying
    // a large float time by the old hash constants erased fractional bits.
    uint state = (uint(cell.x) * 1973u ^ uint(cell.y) * 9277u ^ phase * 26699u)
        * 747796405u + 2891336453u;
    uint word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return float((word >> 22u) ^ word) * (1.0 / 4294967296.0);
}

// Four independent numbers for one (cell, phase): the same hash chained.
vec4 storm_random4(vec2 cell, uint phase) {
    uint word = uint(cell.x) * 1973u ^ uint(cell.y) * 9277u ^ phase * 26699u;
    vec4 value;
    for (int i = 0; i < 4; ++i) {
        uint state = (word + uint(i) * 2654435761u) * 747796405u + 2891336453u;
        word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
        value[i] = float((word >> 22u) ^ word) * (1.0 / 4294967296.0);
    }
    return value;
}

// City-light radiance in units of CITY_RADIANCE (sunlight units).
const float CITY_RADIANCE = 1.5e-5;
// VIIRS-like (tools/night-viirs-bake): log2 radiance over 11 stops from
// 0.5 nW cm^-2 sr^-1, 0 dark; mips averaged in radiance before encoding.
// One unit is 25 nW, where Black Marble saturates: suburbs and towns keep
// the brightness they were calibrated with on ISS footage, and cores,
// airports and industry now rise 4-16x above them as VIIRS measures.
float viirs_lights(float encoded) {
    return encoded > 0.5 / 255.0 ? exp2(11.0 * encoded) * (0.5 / 25.0) : 0.0;
}
// Black Marble 2016 is an 8-bit display product (sRGB-coded BC4) that
// saturates at ~20-30 nW: every city's urban area was one plateau at 1, and
// through a long lens a flat blob (Chicago at 12 degrees). Its stretch is
// gentler than sRGB at the faint end: decoded with 2.2, the lights of
// villages and roads fell into the camera's toe and northern India showed a
// third of the lit ground of 2024-26 ISS footage.
float nasa_lights(float encoded) {
    return night_log_radiance() ? viirs_lights(encoded) : pow(encoded, 1.6);
}

// The glows (halo over a city, light diffused by cloud) sample blurred mips,
// where Black Marble's gentler decode would lift wide faint areas 4x into a
// grey fog: they keep the 2.2 decode they were calibrated with. The VIIRS
// mips are true means already.
float nasa_glow(float encoded) {
    return night_log_radiance() ? viirs_lights(encoded) : pow(encoded, 2.2);
}

// City-light radiance at a map position (linear, from the sRGB-coded BC4).
float city_signal_at(vec2 map_uv, vec2 offset) {
    vec2 uv = map_uv + offset;
    return nasa_glow(sample_static(static_night_atlas, night_emission, uv, dFdx(uv), dFdy(uv)).r);
}

float city_glow_at(vec2 map_uv, float lod) {
    return nasa_glow(textureLod(night_emission, map_uv, lod).r);
}

// Lamp mix per country, for the era of the ISS night photographs the look
// follows (cosma.'s "The Blue Pearl III" and "Orbit", 2016-2020): x is the
// share of city light from high-pressure sodium (orange: the Gulf 0.9,
// Greece and Turkey 0.35), y from cool green-cyan lamps (mercury vapour,
// cool-daylight fluorescent and cool LED: India 0.65 with sodium 0.06, Japan
// 0.45 with sodium 0.5), the rest white LED. Measured from that footage by
// chapter where it shows the country, estimated elsewhere
// (tools/lamp-map-bake); one global share (0.15) drew every city cream.
vec2 lamp_shares(vec2 map_uv) {
    return textureLod(lamp_mix, map_uv, 0.0).rg;
}
// Street lighting changes by district, not by pixel: a city is a patchwork
// of sodium, cool and LED neighbourhoods (the footage's lit pixels are
// individually saturated 0.24-0.25 while their mean is near white). Each
// ~4.9 km district draws one lamp type with the country's shares as its
// odds, so the country's mean colour stays as measured; neighbouring
// districts blend over their width. Once a pixel spans a district the mean
// shares are drawn, so the globe does not shimmer. The district map is
// invented (no lamp survey exists); only its mean is measured.
// Integer hash of a district (float hashes lose their bits at these indices).
float district_random(vec2 cell) {
    uvec2 q = uvec2(ivec2(cell) + ivec2(65536));
    uint h = q.x * 1973u ^ q.y * 9277u ^ 0x9e3779b9u;
    h = (h ^ (h >> 16u)) * 0x7feb352du;
    h = (h ^ (h >> 15u)) * 0x846ca68bu;
    h ^= h >> 16u;
    return float(h) * (1.0 / 4294967296.0);
}

// (sodium, cool) weights of one district: 1 for its lamp type, else 0.
vec2 district_lamp(vec2 cell, vec2 share) {
    float u = district_random(cell);
    float sodium = step(u, share.x);
    return vec2(sodium, step(u, share.x + share.y) - sodium);
}

// One level of districts: `cells` per map unit, each drawing a lamp type
// with the odds `share`, blended over a district's width.
vec2 district_level(vec2 uv, vec2 cells, vec2 share) {
    vec2 p = uv * cells - 0.5;
    vec2 c = floor(p);
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    vec2 lower = mix(district_lamp(c, share), district_lamp(c + vec2(1.0, 0.0), share), f.x);
    vec2 upper = mix(district_lamp(c + vec2(0.0, 1.0), share), district_lamp(c + vec2(1.0, 1.0), share), f.x);
    return mix(lower, upper, f.y);
}

// Through a long lens a city's lamps change street by street, not in 4.9 km
// patches (Chicago at 12 degrees drew orange and white camouflage where
// ISS075-E-106201 shows orange arterials through white neighbourhoods):
// once a pixel is small against the night map's own 0.6 km texels, the
// district subdivides into eighths, each usually keeping its district's
// lamp (its odds pulled 60 % toward it), so the patchwork does not jump as
// the lens zooms.
vec2 lamp_district(vec2 uv, vec2 dx, vec2 dy, vec2 share) {
    const vec2 CELLS = vec2(8192.0, 4096.0);
    float footprint = max(length(dx * CELLS), length(dy * CELLS));
    float detail = clamp(1.5 - footprint, 0.0, 1.0);
    if (detail <= 0.0) return share;
    vec2 kind = district_level(uv, CELLS, share);
    float fine = clamp(1.5 - 8.0 * footprint, 0.0, 1.0);
    if (fine > 0.0) {
        kind = mix(kind, district_level(uv, CELLS * 8.0, mix(share, kind, 0.6)), fine);
    }
    return mix(share, kind, detail);
}

// Cool green-cyan lamps as the footage draws them: its own white with red
// cut to ~0.76 (India, Japan and the Pearl River Delta alike), seen through
// the air (which takes ~20 % of the blue at these slant paths): India's
// read (0.69, 1, 0.97) and (0.72, 1, 1.14) in linear R, G, B.
const vec3 COOL_LAMP = vec3(0.62, 1.0, 1.15);

// The same lamps seen diffused through air or cloud: scattering treats every
// colour alike, so a lit deck keeps the local lamps' mixed colour (the mid-
// brightness LED and sodium colours below).
vec3 diffuse_lamp(vec2 share) {
    vec3 led = vec3(0.90, 0.935, 0.95);
    return led + (vec3(1.0, 0.53, 0.06) - led) * share.x + (COOL_LAMP - led) * share.y;
}

// Aurora shell: emission lives between 90 and 400 km.
const float aurora_top_radius = surface_radius * (1.0 + 400.0 / 6378.137);
// Night glows reach 400 km (the 630 nm airglow layer): rays that pass over
// the air but under this still shade.
const float night_glow_top_radius = surface_radius * (1.0 + 400.0 / 6378.137);

// Noise with an explicit LOD: derivatives are undefined inside the march.
float aurora_noise(vec2 uv, vec2 tiling, float footprint_uv) {
    float texels = footprint_uv * max(tiling.x, tiling.y) * 1024.0;
    return textureLod(tiling_noise, uv * tiling * noise_scale(), max(log2(max(texels, 1.0e-6)), 0.0)).r;
}

// The noise texture's cells (G: domes of mixed sizes, normal-distributed,
// mean 0.5, sd 0.15), for discrete structure the smooth fractal lacks.
float aurora_cells(vec2 uv, vec2 tiling, float footprint_uv) {
    float texels = footprint_uv * max(tiling.x, tiling.y) * 1024.0;
    return textureLod(tiling_noise, uv * tiling * noise_scale(), max(log2(max(texels, 1.0e-6)), 0.0)).g;
}

// Smooth value noise on the sphere map, periodic in longitude; two octaves.
// The tiling detail texture is too grainy to steer whole arcs.
float aurora_value_noise(vec2 uv, vec2 cells) {
    float sum = 0.0;
    float amplitude = 0.65;
    for (int octave = 0; octave < 2; ++octave) {
        vec2 x = uv * cells;
        vec2 i = floor(x);
        vec2 f = x - i;
        f = f * f * (3.0 - 2.0 * f);
        vec2 j = vec2(mod(i.x + 1.0, cells.x), i.y + 1.0);
        i.x = mod(i.x, cells.x);
        float a = hash21(i + 0.5);
        float b = hash21(vec2(j.x, i.y) + 0.5);
        float c = hash21(vec2(i.x, j.y) + 0.5);
        float d = hash21(j + 0.5);
        sum += amplitude * mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
        cells *= 2.0;
        amplitude = 0.35;
    }
    return sum;
}

// Aurora. Volume emission rate in kilorayleigh per km of path (a
// column of 1 kR per km summed along the ray is 1 kR); 1 kR at 557.7 nm is
// 4.7e-9 in sunlight units (see the airglow note). Bright discrete arcs are
// 10-100 kR overhead and several times that edge-on at the limb.
const float KILORAYLEIGH = 4.7e-9;
// Display gain (vulkan.rs aurora_display_gain, in material_state.z; 0
// when there is no OVATION field): x150 with no Moon, bringing quiet ovals
// (~1-5 kR, under the night key) to the brightness of the curtains in
// orbital time-lapses and the Incredible Earth reference renders, and
// falling under moonlight to x3 (ISS075-E-35551).
float aurora_display_gain() {
    return frame.material_state.z;
}

// Volumetric march through the 90-400 km auroral shell. NOAA OVATION gives
// where the oval is and how active it is; the structure follows DMSP/VIIRS
// night imagery and ISS photography:
//  - a diffuse, patchy glow filling the oval (brightest equatorward);
//  - discrete arcs along its poleward flank that follow the oval's contours,
//    fold and break up, multiplying with activity;
//  - field-aligned rays, constant along the (near-vertical) magnetic field:
//    vertical striations when a curtain is seen edge-on at the limb;
//  - altitude profiles: O(1S) 557.7 nm green with a sharp lower border near
//    100 km and a ~30 km scale height above; O(1D) 630 nm red from ~180 km,
//    peaking near 235 km and fading slowly above (a dim, tall maroon haze
//    over the curtains in ISS photos, crimson only in the ray tops); N2+
//    391/428 nm and N2 1PG pink-violet along the lower edge of bright arcs,
//    and violet ray tops where the aurora stands in sunlight.
vec3 aurora_emission(vec3 camera, vec3 ray, vec3 sun, float surface_hit) {
    if (frame.material_state.z < 0.5) return vec3(0.0);
    float b = dot(camera, ray);
    float c = dot(camera, camera) - aurora_top_radius * aurora_top_radius;
    float disc = b * b - c;
    if (disc <= 0.0) return vec3(0.0);
    float root = sqrt(disc);
    float t0 = max(-b - root, 0.0);
    float t1 = -b + root;
    // Only the ground occludes. Clipping at the 90 km sphere would drop the
    // far half of grazing rays and draw a seam along the limb.
    if (surface_hit > 0.0) t1 = min(t1, surface_hit);
    if (t1 <= t0) return vec3(0.0);
    // The oval never reaches below ~45 degrees geomagnetic; skip rays whose
    // whole segment stays at lower latitude.
    vec3 p0 = normalize(camera + ray * t0);
    vec3 p1 = normalize(camera + ray * t1);
    vec3 pm = normalize(camera + ray * (0.5 * (t0 + t1)));
    if (max(max(abs(p0.z), abs(p1.z)), abs(pm.z)) < 0.55) return vec3(0.0);

    // ~25 km steps: a downward ray crosses the 90-320 km layer in a few
    // hundred km and needs ~10 samples; grazing limb rays keep 40.
    int steps = int(clamp(ceil((t1 - t0) * KM_PER_UNIT / 25.0), 10.0, 40.0));
    float dt = (t1 - t0) / float(steps);
    // Where along its step each sample sits: one offset for a 2x2 pixel
    // quad (interleaved-gradient noise, fixed in place: drawn anew every
    // frame, until 2026-11-07, it flickered at the wallpaper's 8 fps) and
    // a quarter step more for each of the quad's four pixels. main() then
    // takes the mean over the quad (aurora_quad_mean): together a march
    // four times finer, at half the sharpness, which a glow does not need.
    // One white-noise offset a pixel left the band visibly grainy.
    float time = frame.celestial_state.w;
    vec2 quad = floor(gl_FragCoord.xy * 0.5);
    vec2 corner = gl_FragCoord.xy - 2.0 * quad - 0.5;
    float jitter = fract(52.9829189 * fract(dot(quad, vec2(0.06711056, 0.00583715)))
        + 0.5 * corner.x + 0.25 * corner.y);
    float pixel_angle = 2.0 * frame.projection_tangents.y / frame.canvas_rect.w;
    float step_km = dt * KM_PER_UNIT;
    vec3 emission = vec3(0.0);
    for (int i = 0; i < steps; ++i) {
        float ts = t0 + (float(i) + jitter) * dt;
        vec3 p = camera + ray * ts;
        float r = length(p);
        vec3 n = p / r;
        float h = (r - surface_radius) * KM_PER_UNIT;
        if (h < 90.0) continue;
        // Hidden only over sunlit ground (Sun more than ~1-5 degrees up
        // below it): ISS footage shows the curtains bright up to the dawn
        // terminator, beside the blue sunlit limb, where fading them through
        // nautical twilight (-9 to -1 degrees) left no aurora near any dawn
        // or dusk. (A fade by the ray's background cost 8 more registers.)
        float visible = 1.0 - smoothstep(-0.02, 0.08, dot(n, sun));
        if (visible <= 0.0) continue;
        vec2 uv = sphere_uv(n);
        float probability = textureLod(weather_fields, uv, 3.0).a;
        if (probability < 0.01) continue;
        // Oval side and contour spacing from the probability ~1.1 degrees
        // (120 km) poleward and equatorward.
        vec2 pole_step = vec2(0.0, n.z > 0.0 ? -0.006 : 0.006);
        float p_pole = textureLod(weather_fields, uv + pole_step, 3.0).a;
        float p_equator = textureLod(weather_fields, uv - pole_step, 3.0).a;
        float slope = (p_pole - p_equator) / 240.0;
        float poleward = smoothstep(0.0, -0.3, (p_pole - p_equator) / (probability + 0.02));
        float activity = smoothstep(0.0, 0.12, max(probability, p_equator));
        // What one sample stands for horizontally: the pixel footprint or
        // the march step along the ground track, whichever is larger (for
        // the smooth fields); the step's span across the oval (poleward)
        // and along it, for the thin sheets and their rays.
        vec3 horizontal = ray - n * dot(ray, n);
        float pixel_km = ts * pixel_angle * KM_PER_UNIT;
        float footprint_km = max(pixel_km, step_km * length(horizontal));
        float footprint_uv = footprint_km / (6.2831853 * R_GROUND * max(length(n.xy), 0.2));
        vec3 north = vec3(0.0, 0.0, 1.0) - n * n.z;
        float across = abs(dot(horizontal, north)) / max(length(north), 1.0e-3);
        float along_arc = sqrt(max(dot(horizontal, horizontal) - across * across, 0.0));

        // Discrete arcs: contours of the OVATION field at fixed levels, so
        // quiet ovals carry one or two and storms several; folds displace
        // them by up to ~100 km and drift over minutes.
        float fold = aurora_noise(uv + vec2(time * 3.0e-4, time * 4.0e-5), vec2(3.0, 1.5), footprint_uv)
            + 0.35 * aurora_noise(uv - vec2(time * 9.0e-4, 0.0), vec2(11.0, 4.0), footprint_uv);
        float fold_km = (fold - 0.675) * 320.0;
        float spacing = max(abs(slope), 4.0e-5);
        // A bright arc is a bundle of 1-10 km sheets: from orbit a thin
        // ribbon (ISS075-E-35551/38251: a few km where it crosses the view).
        // Each sample integrates the sheet exactly over its step: the
        // Gaussian box-averaged across the step's poleward span (erf, as a
        // tanh), so a ~25 km step neither misses a 5 km sheet nor smears
        // it; widened only by the pixel, with its energy conserved. (Widened
        // by the step, every arc was a 20-30 km haze.)
        const float arc_km = 5.0;
        float arc_sigma = sqrt(arc_km * arc_km + pixel_km * pixel_km);
        float arc_gain = arc_km / arc_sigma;
        // (The folds move a contour ~0.3 km per km along the arc: seen
        // edge-on a sheet is crossed that way, or it sparkled.)
        float half_span = max(0.5 * step_km * (across + 0.3 * along_arc), 0.05 * arc_sigma);
        float box = arc_sigma * 1.2533 / (2.0 * half_span);
        float erf_scale = 0.85 / arc_sigma;
        float arcs = 0.0;
        // Contours up to 60 %: quiet ovals carry the first two or three, a
        // storm all six. An arc's brightness follows its level (the local
        // precipitating energy flux), ~20 kR at 7.5 % to ~130 kR at 60 %:
        // IBC II to III-IV, as in storm-time ISS footage.
        const float levels[6] = float[6](0.045, 0.075, 0.115, 0.2, 0.35, 0.6);
        const float weights[6] = float[6](0.6, 1.0, 1.2, 2.2, 3.5, 6.0);
        for (int k = 0; k < 6; ++k) {
            if (max(probability, p_equator) < 0.5 * levels[k]) break;
            vec2 offset = vec2(0.31, 0.17) * float(k + 1);
            float own = aurora_value_noise(vec2(uv.x - time * (1.2e-5 + 0.6e-5 * float(k % 3)), uv.y) + offset,
                vec2(18.0, 30.0));
            float along = (probability - levels[k]) / spacing + fold_km + (own - 0.5) * 180.0;
            float segment = smoothstep(0.35, 0.70, own);
            arcs += weights[k] * segment * box
                * (tanh(erf_scale * (along + half_span)) - tanh(erf_scale * (along - half_span)));
        }
        arcs *= arc_gain * poleward * activity;
        // Field-aligned rays: horizontal structure only (constant along the
        // near-vertical field), so edge-on at the limb they stand as
        // vertical striations and seen from above they bead the ribbon.
        // They vary along the arc at ~3-10 km and little across it: the
        // noise texture's cells stretched 4:1 across the (zonal) oval,
        // lognormal in brightness, drifting eastward. The smooth fractal
        // at 15-40 km read as a uniform band. Filtered by the footprint so
        // coarse samples average out.
        // Filtered over the pixel and the step's span along the arc: a
        // sheet crossed side-on keeps its rays sharp, one seen edge-on
        // averages them along the line of sight.
        float ray_km = max(pixel_km, step_km * along_arc);
        float ray_cells = aurora_cells(vec2(uv.x + time * 2.5e-4, uv.y), vec2(90.0, 22.0),
            ray_km / (6.2831853 * R_GROUND * max(length(n.xy), 0.2)));
        float ray_z = (ray_cells - 0.5) * (1.0 / 0.15);
        float rays = mix(1.0, exp(0.9 * ray_z - 0.405), 1.0 - smoothstep(25.0, 140.0, ray_km));
        // Phase from the cells at a gentle rate: steeper, neighbouring
        // samples flickered against each other as sparkle.
        float pulse = 0.88 + 0.12 * sin(time * 1.1 + ray_cells * 6.0);
        // Diffuse aurora: large patches over the whole oval, patchy and
        // contrasted as ISS footage shows it from above (p95/p5 ~4).
        float patches = aurora_noise(uv + vec2(time * 1.0e-4, 0.0), vec2(26.0, 13.0), footprint_uv);
        // ~1 kR from 25 % probability. (Rising further with probability it
        // tripled in storms and, with the display gain, outshone moonlit
        // cumulus everywhere under the oval; ISS075-E-35551, Kp 5.7, shows
        // a green tint ~1/10 of the limb band over bright moonlit cloud.)
        float diffuse = smoothstep(0.05, 0.25, probability)
            * (1.0 - 0.5 * poleward) * (0.15 + 2.0 * patches * patches * patches);

        // The sharp lower border, averaged over the step's height span so
        // a sheet's edge does not fall between samples as grain.
        float rise = 0.5 * abs(dot(ray, n)) * step_km;
        float green = smoothstep(94.0 - rise, 104.0 + rise, h) * exp(-max(h - 108.0, 0.0) / 30.0);
        float red_x = (h - 235.0) / 65.0;
        float red = (h < 235.0 ? exp(-red_x * red_x) : exp(-(h - 235.0) / 110.0)) * smoothstep(150.0, 190.0, h);
        // Outside the Earth's shadow N2+ ions resonantly scatter sunlight.
        float shadow_cos = -sqrt(max(1.0 - surface_radius * surface_radius / (r * r), 0.0));
        float sunlit = smoothstep(shadow_cos - 0.02, shadow_cos + 0.03, dot(n, sun));
        // The thin N2 layer at the arcs' lower edge, widened (energy kept)
        // by the step's height span: at 4 km it fell between samples as
        // pink-white grain along every bright border.
        float fringe_width = sqrt(16.0 + rise * rise);
        float fringe_x = (h - 97.0) / fringe_width;
        float fringe = exp(-fringe_x * fringe_x) * (4.0 / fringe_width);
        // kR per km: diffuse ~1 kR overhead over ~50 km of column, arcs
        // ~20 kR over ~40 km.
        float discrete = arcs * rays * pulse;
        // O(1D) lives ~110 s and the atoms drift in it: 630 nm follows the
        // arcs but not their rays (as rays it stood as tall red pillars).
        float discrete_red = arcs * mix(1.0, rays, 0.25) * pulse;
        // Arcs carry the display along the limb; seen from above, the
        // diffuse glow lights the ground under the oval green (footage:
        // 0.2-0.4 of the limb band, 6-14x what 0.02 gave). The 630 nm red,
        // desaturated toward maroon, comes partly from the whole oval: a
        // smooth tall layer over the limb band (ISS075-E-35551, -236701),
        // with crimson toward the ray tops. Drawn from the arcs it stood as
        // saturated red pillars; much more of it from the oval and its tall
        // column turned the green ground under a storm brown from above.
        vec3 local = vec3(0.15, 1.0, 0.25) * green * (0.08 * diffuse + 0.9 * discrete)
            + vec3(1.0, 0.15, 0.13) * red * (0.006 * diffuse + 0.05 * discrete_red)
            + vec3(0.9, 0.25, 0.8) * fringe * 0.25 * discrete * smoothstep(0.3, 1.0, discrete)
            + vec3(0.45, 0.30, 1.0) * red * 0.06 * discrete_red * sunlit;
        emission += local * (visible * step_km);
    }
    return emission * KILORAYLEIGH;
}

// Night airglow layers, integrated analytically along the ray: a layer of
// Gaussian vertical profile (peak h0, width w) and zenith intensity I seen
// along a chord with tangent altitude ht has column
//   I * sqrt(2 R / w) / sqrt(pi) * g((ht - h0) / w),
// g(x) = int exp(-(x + y^2)^2) dy, ~sqrt(pi / (c - x)) below the layer and
// exp(-x^2) sqrt(pi / (c + 2x)) above (c = 0.956 matches g(0) = 1.813). The
// tangent (limb) path is ~80x the zenith column: the thin band ISS night
// photographs show on the horizon.
//   O(1S) 557.7 nm at 97 km, ~400 R near solar maximum: green, which a
//     camera sensor records as a teal green (ISS footage: B/G 0.4-0.5)
//   Na D 589 nm at 91 km, ~100 R: yellow-orange
//   OH Meinel (visible red tail) at 87 km, ~130 R: the thin amber line
//     under the green one in moonless footage
//   O(1D) 630 nm from the F region, peak ~250 km and ~75 km thick: ~60 R at
//     middle latitudes, ~300 R over the equatorial anomaly near solar maximum. ISS footage
//     shows it as a red-orange band at 235-250 km above a darker gap.
// 1 R of 557.7 nm is 2.8e-10 W m^-2 sr^-1, 1/59 of a white Lambertian
// surface under the Sun in the green channel per 1e-10: sunlight units.
float airglow_column(float tangent_km, float h0, float w, float slant) {
    float x = (tangent_km - h0) / w;
    const float c = 0.956;
    float g = x < 0.0 ? sqrt(PI / (c - x)) : exp(-x * x) * sqrt(PI / (c + 2.0 * x));
    float chord = sqrt(2.0 * R_GROUND / w) / sqrt(PI) * g;
    // A ray that meets the ground crosses the layer once: its column is the
    // slant factor 1/cos(zenith), which the tangent chord overestimates.
    return slant > 0.0 ? min(0.5 * chord, slant) : chord;
}

// Display gain, as the aurora's: ISS night footage is shot at high gain,
// where the limb airglow reads as a distinct green-yellow band; at the
// physical scale under the night key it was all but invisible.
const float AIRGLOW_GAIN = 4.0;
// Like the stars and the Milky Way, the airglow is shown as a night series
// at a fixed exposure (EV 17) records it, whatever the camera's exposure:
// following the camera it was too bright in moonless views (EV 18) and lost
// under moonlight (EV 16), where the footage still shows the line and the
// red 630 nm band.
const float AIRGLOW_DISPLAY_PREEXPOSURE = 131072.0;

// Airglow keeps its display brightness at any exposure. The meter counts
// it in the night series' units, as night_gain() does the rest of the night.
float airglow_display_gain(float exposure) {
    if (METER_MODE != 0) {
        return METER_MODE == 1 ? AIRGLOW_DISPLAY_PREEXPOSURE / NIGHT_SERIES_PREEXPOSURE : 0.0;
    }
    return AIRGLOW_DISPLAY_PREEXPOSURE / exposure;
}

// Geomagnetic north pole (IGRF dipole, 80.8 N 72.6 W) in the scene's
// mirrored frame (east longitude = -atan(y, x), see sphere_uv).
const vec3 GEOMAGNETIC_POLE = vec3(0.0478, 0.1526, 0.9871);

// `far_half` dims the second crossing of a limb ray (which misses the
// ground) by the air below its tangent point: the march's transmittance.
vec3 night_airglow(vec3 camera, vec3 ray, vec3 sun, float surface_hit, float far_half) {
    vec3 tangent = camera - ray * dot(camera, ray);
    float slant = 0.0;
    if (surface_hit > 0.0) {
        if (dot(tangent - camera, ray) > surface_hit) tangent = camera + ray * surface_hit;
        float t_layer = sphere_intersection(camera, ray, surface_radius * (1.0 + 94.0 / 6378.137));
        vec3 layer_normal = normalize(camera + ray * max(t_layer, 0.0));
        slant = 1.0 / max(dot(-ray, layer_normal), 0.02);
    }
    float tangent_km = (length(tangent) - surface_radius) * KM_PER_UNIT;
    if (tangent_km > 400.0) return vec3(0.0);
    vec3 up = normalize(tangent);
    float dark = 1.0 - smoothstep(-0.25, -0.05, dot(up, sun));
    if (dark <= 0.0) return vec3(0.0);
    // Beyond a pixel the layers are unresolved: widen them, keeping the
    // height-integrated brightness.
    float footprint_km = length(tangent - camera) * KM_PER_UNIT
        * 2.0 * frame.projection_tangents.y / frame.canvas_rect.w;
    float w_green = sqrt(25.0 + footprint_km * footprint_km);
    float w_na = sqrt(16.0 + footprint_km * footprint_km);
    float w_red = sqrt(2025.0 + footprint_km * footprint_km);
    // 630 nm: brightest within ~18 degrees of the magnetic equator.
    float magnetic_latitude = asin(clamp(dot(up, GEOMAGNETIC_POLE), -1.0, 1.0));
    float red_rayleigh = 60.0 + 240.0 * exp(-magnetic_latitude * magnetic_latitude / 0.0987);
    vec3 glow = vec3(0.20, 1.0, 0.42) * 400.0 * airglow_column(tangent_km, 97.0, w_green, slant) * sqrt(5.0 / w_green)
        + vec3(1.0, 0.62, 0.02) * 100.0 * airglow_column(tangent_km, 91.0, w_na, slant) * sqrt(4.0 / w_na)
        + vec3(1.0, 0.30, 0.04) * 130.0 * airglow_column(tangent_km, 87.0, w_na, slant) * sqrt(4.0 / w_na)
        + vec3(1.0, 0.10, 0.03) * red_rayleigh * airglow_column(tangent_km, 250.0, w_red, slant) * sqrt(45.0 / w_red);
    if (slant <= 0.0) glow *= far_half;
    // The display gain is for the line on the limb (long exposures record
    // it); seen against the ground the column keeps the ground's own
    // exposure, or the slant column near the horizon (up to 50x the
    // zenith) painted the moonless ground olive under the line.
    return glow * 4.7e-12 * (slant > 0.0 ? 1.0 : AIRGLOW_GAIN) * dark;
}

// --- Lightning -----------------------------------------------------------
// Flashes belong to the 1 degree cells (~110 km, wider than any glow) of the
// weather fields where NOAA GFS reports convective energy, rain and cloud
// water (the cell's storm blob). Every cell keeps its own clock, so no two
// flash on a common beat, and draws a new flash in each slot of FLASH_SLOT
// seconds: position, size, length and stroke pattern all differ, nothing
// repeats. A flash is the intracloud kind that fills the top of a storm: a
// soft elongated glow, 5-17 km across (the Gaussian sigma), that lasts
// 0.1-0.4 s, several return strokes (each decaying in ~20-50 ms) and a
// dimmer continuing glow behind them. Big flashes are bright, wide and long;
// most are small. The cells around the pixel are all asked, so a glow is
// never cut at a cell edge.
const float FLASH_SLOT = 0.8;
// Flashes per second of a cell with blob 1. The pipeline puts storms on the
// observed cold cloud tops (data_pipeline.py steer_storms), ~2.7x the
// model's storm area; 0.17 keeps the global rate near the observed
// 44-46 flashes per second.
const float FLASH_RATE = 0.17;
// Frames are drawn at 8-20 per second: averaging each stroke over the last
// 90 ms, as a camera does, shows every flash in the frame it falls in.
const float FLASH_WINDOW = 0.09;
// Radiance scale of a flash in sunlight units: its centre reaches a few 1e-5,
// the brightest ~1e-4 of sunlit cloud.
const float FLASH_RADIANCE = 5.0e-5;
// Brightness of the 1st-4th return stroke of a flash, before its own variation.
const vec4 STROKE_WEIGHT = vec4(1.0, 0.62, 0.48, 0.38);

// The night series is EV 16 (night_gain brings a flash there from a shorter
// exposure). A camera opened further, EV 19 from the ISS at night, would burn
// every flash out to a flat white blob: night_gain holds the whole night
// side at the display brightness it has at EV ~17.5, so a flash's structure
// stays while its core still clips. Held at EV 16 (3 stops back) flashes
// peaked at 0.04-0.13 beside city lights at 1.0; in ISS footage every flash
// core clips like a city.

// Mean over the window ending at `time` of a pulse that starts at `onset` and
// decays with time constant `tau`.
float flash_pulse(float time, float onset, float tau) {
    if (time <= onset) return 0.0;
    float from = max(time - FLASH_WINDOW, onset);
    return tau * (exp(-(from - onset) / tau) - exp(-(time - onset) / tau)) / FLASH_WINDOW;
}

// How thick and lumpy the cloud top is under a flash, 0 (a gap) to 1 (a
// tower): the glow follows it, so a flash shows the cauliflower top it lights
// instead of a smooth disc. The fractal is read three times coarser than a
// pixel: towers a few km across, not pixel noise.
float flash_lumps(vec3 normal, float pixel_km) {
    vec3 w = pow(abs(normal), vec3(8.0));
    w /= w.x + w.y + w.z;
    float mean = textureLod(tiling_noise, vec2(0.5), 16.0).r;
    float lumps = 0.0;
    for (int octave = 0; octave < 2; ++octave) {
        float tile_km = octave == 0 ? 160.0 : 45.0;
        float lod = log2(max(3.0 * pixel_km * 1024.0 / tile_km, 1.0));
        vec3 p = (normal * (R_GROUND / tile_km) + float(octave) * 0.37) * noise_scale();
        vec3 s = vec3(textureLod(tiling_noise, p.yz, lod).r,
                      textureLod(tiling_noise, p.zx, lod).r,
                      textureLod(tiling_noise, p.xy, lod).r);
        float n = mean + (dot(w, s) - mean) * inversesqrt(dot(w, w));
        lumps += (octave == 0 ? 0.65 : 0.35) * (n - mean);
    }
    return clamp(0.5 + 3.5 * lumps, 0.0, 1.0);
}

// Light the storms add to the cloud tops at map position `uv` (`normal` is the
// same point as a direction); `pixel_km` is the ground size of a pixel.
vec3 lightning_light(vec2 uv, vec3 normal, float pixel_km, float time) {
#ifdef WEB
    return vec3(0.0);
#endif
    if (!weather_valid()) return vec3(0.0);
    ivec2 size = textureSize(weather_fields, 0) / 4;
    vec2 grid = vec2(size);
    ivec2 home = ivec2(floor(uv * grid));
    vec3 light = vec3(0.0);
    float lumps = -1.0;
    // The compiler must not be able to count these as nine. Unrolled, it
    // fetched all nine cells up front and the whole Earth shader needed 116
    // registers instead of 64: every pixel ran slower, not only the storms.
    int cells = 9 + int(min(preexposure(), 0.0));
    for (int cell = 0; cell < cells; ++cell) {
        int row = home.y + cell / 3 - 1;
        if (row < 0 || row >= size.y) continue;
        ivec2 texel = ivec2((home.x + cell % 3 - 1 + size.x) % size.x, row);
        vec3 weather = textureLod(weather_fields, (vec2(texel) + 0.5) / grid, 2.0).rgb;
        float storm_blob = smoothstep(0.025, 0.4, weather.g) * smoothstep(0.05, 0.5, weather.b)
            * smoothstep(0.3, 0.8, weather.r);
        if (storm_blob <= 0.0) continue;
        // A cell is 111 km tall and 111 cos(latitude) km wide.
        float cos_lat = cos((0.5 - (float(row) + 0.5) / grid.y) * PI);
        float cell_km = 111.0 * max(cos_lat, 0.25);
        vec2 strike_cell = vec2(texel);
        // The cell's own clock, and an activity that waxes and wanes over
        // ~9 s (mean 1): storms flash in bursts, not at an even rate.
        vec4 own = storm_random4(strike_cell, 0u);
        float slot_time = time / FLASH_SLOT + own.x;
        float phase = floor(slot_time);
        float local = (slot_time - phase) * FLASH_SLOT;
        // Read at the start of the slot: were it read now, the rate would
        // move while a flash is on and start or stop it halfway.
        float wave = 0.5 - 0.5 * cos(6.2831853 * fract((phase - own.x) * (FLASH_SLOT / 9.0) + own.y));
        float rate = FLASH_RATE * storm_blob * cos_lat * (0.25 + 2.0 * wave * wave);
        float roll = storm_random(strike_cell, uint(phase));
        if (roll >= rate * FLASH_SLOT) continue;

        vec4 draw = storm_random4(strike_cell, uint(phase) ^ 0x68e31da4u);
        vec4 jitter = storm_random4(strike_cell, uint(phase) ^ 0xb5297a4du);
        vec4 place = storm_random4(strike_cell, uint(phase) ^ 0x1b56c4e9u);
        float flash_size = pow(draw.x, 2.2);
        float duration = 0.10 + 0.30 * pow(flash_size, 0.7);
        // The flash, tail included, ends inside its slot.
        float start = draw.y * max(FLASH_SLOT - duration - 0.25, 0.0);
        float finish = start + duration + 0.24;
        if (local < start || local > finish) continue;

        // Fades out towards the edge of the cells asked, so no glow can
        // be cut there however bright it is.
        vec2 from_cell = uv * grid - (strike_cell + 0.5);
        from_cell.x -= round(from_cell.x / grid.x) * grid.x;
        float inside = 1.0 - smoothstep(1.0, 1.5, max(abs(from_cell.x), abs(from_cell.y)));
        if (inside <= 0.0) continue;

        // A storm re-flashes around its core: every cell has a hot spot,
        // each flash lands within a quarter of a cell of it.
        vec2 center = (strike_cell + clamp(0.2 + 0.6 * own.zw + 0.5 * (place.xy - 0.5), 0.05, 0.95)) / grid;
        vec2 offset = uv - center;
        offset.x -= round(offset.x);
        vec2 km = vec2(offset.x * 2.0 * PI * cos((0.5 - center.y) * PI), offset.y * PI) * R_GROUND;
        float sigma = 4.5 + 13.0 * pow(flash_size, 0.8);
        // The odd flash lights a whole cloud shield. None is wider than
        // the cells asked about it can carry (a tail of 4 sigma).
        if (jitter.w > 0.96) sigma *= 1.6;
        sigma = min(sigma, 0.22 * cell_km);
        // The glow spreads over the first ~100 ms, as the discharge branches.
        sigma *= 0.55 + 0.45 * smoothstep(0.0, 0.12, local - start);
        // Under a pixel the glow cannot be narrower than the pixel: widen
        // it and give up a share of its peak.
        float wide = sqrt(sigma * sigma + 0.3 * pixel_km * pixel_km);
        float stretch = 1.0 + 1.2 * jitter.x;
        vec2 axis = normalize(place.zw - 0.5 + 1.0e-3);
        float along = dot(km, axis);
        float across = dot(km, vec2(-axis.y, axis.x));
        float r2 = (along * along / stretch + across * across * stretch) / (wide * wide);
        // Out to ~10 widths for the halo below; the core and glow end by 6.
        if (r2 > 100.0) continue;
        if (lumps < 0.0) lumps = flash_lumps(normal, pixel_km);
        float reach = 0.6 + 0.9 * lumps;       // thick lobes of the cloud reach further
        float strength = 0.55 + 0.9 * lumps;   // and glow brighter
        // The tail is faded out over its last 0.2 s: it is still a few
        // percent of the peak where the flash ends, and would vanish at once.
        float fade = 1.0 - smoothstep(finish - 0.2, finish, local);
        float amplitude = (0.45 + 0.75 * flash_size) * sigma / wide * inside * fade;

        // The continuing glow sits on the flash; every return stroke lights
        // the cloud a little further along it, so the lit part changes
        // from one stroke to the next instead of one disc fading.
        float tau = 0.018 + 0.030 * draw.z;
        int strokes = 2 + int(draw.w * 3.0);
        float glow = 0.2 * flash_pulse(local, start, 0.04 + 0.5 * duration);
        float temporal = glow;
        for (int k = 0; k < 4; ++k) {
            if (k >= strokes) break;
            float onset = start + duration * (float(k) + (k == 0 ? 0.0 : 0.8 * jitter[k])) / float(strokes);
            float pulse = STROKE_WEIGHT[k] * (0.6 + 0.8 * fract(jitter[k] * 17.31 + draw[k]))
                * flash_pulse(local, onset, tau);
            temporal += pulse;
            if (pulse < 1.0e-3) continue;
            float shift = k == 0 ? 0.0 : (fract(jitter[k] * 7.7 + draw.x) - 0.5) * 2.4 * wide;
            float a = along - shift;
            float stroke_r2 = (a * a / stretch + across * across * stretch) / (wide * wide * reach);
            if (stroke_r2 > 18.0) continue;
            // Blue-violet in the deck (footage halos R/G 0.5-0.8, B/G
            // 1.3-2.4) around a small white core that clips.
            light += (vec3(0.55, 0.50, 1.0) * exp(-0.5 * stroke_r2) + vec3(2.2, 2.2, 2.4) * exp(-4.0 * stroke_r2))
                * (pulse * amplitude * strength);
        }
        float glow_r2 = r2 / (1.4 * reach);
        if (glow_r2 < 18.0) {
            light += vec3(0.55, 0.50, 1.0) * (exp(-0.5 * glow_r2) * glow * amplitude * strength);
        }
        // The cloud deck around the flash, lit through its thick parts out
        // to 5-15 core widths at ~10 % of the core, as in the footage. Kept
        // inside the cells asked, and faded to nothing by the cut above (it
        // is still ~15 % of its peak at 6 widths: a hard rim there).
        float halo_sigma = min(3.5 * wide, 0.30 * cell_km);
        float halo_r2 = (along * along / sqrt(stretch) + across * across * sqrt(stretch)) / (halo_sigma * halo_sigma);
        if (halo_r2 < 18.0) {
            light += vec3(0.45, 0.45, 1.0) * (exp(-0.5 * halo_r2) * (1.0 - smoothstep(45.0, 100.0, r2))
                * lumps * lumps * 0.12 * amplitude * temporal);
        }
    }
    return light;
}

#include "unreal_night.glsl"
#include "unreal_earth.glsl"
#include "unreal_aurora.glsl"

void main() {
    vec2 surface_uv = in_uv;
    vec2 global_xy = frame.viewport_rect.xy + surface_uv * frame.viewport_rect.zw;
    vec2 canonical_ndc = vec2(
        2.0 * (global_xy.x - frame.projection_tangents.z) / frame.canvas_rect.z,
        2.0 * (frame.projection_tangents.w - global_xy.y) / frame.canvas_rect.w
    );
    vec3 ray = normalize(
        frame.camera_forward.xyz
        + frame.camera_right.xyz * canonical_ndc.x * frame.projection_tangents.x
        + frame.camera_up.xyz * canonical_ndc.y * frame.projection_tangents.y);

    vec3 camera = frame.camera_position_distance.xyz;
    // Earth uniforms already Y-mirror the Sun/Moon to match the westward map
    // U, so lighting and the sky disc share one vector. Do not mirror again.
    vec3 sun = normalize(frame.sun_direction.xyz);
    vec3 moon = moon_direction();
    float earth_distance = sphere_intersection(camera, ray, surface_radius);
    // map_uv + gradients in uniform control flow: the discard and the
    // earth_distance branch both diverge at silhouettes. A ray that misses
    // takes the point it passes closest to the ground, which it meets at the
    // limb: with none, the ground beside it read its maps at their coarsest,
    // and the glint shone in dashes along a limb of dry land.
    vec3 earth_point = camera + ray * (earth_distance > 0.0 ? earth_distance : max(-dot(camera, ray), 0.0));
    vec3 earth_normal = normalize(earth_point);
    vec2 map_uv = sphere_uv(earth_normal);
    vec2 map_dx = dFdx(map_uv);
    vec2 map_dy = dFdy(map_uv);
    // U wraps at the antimeridian: fold the jump here for every reader. The
    // sea ice and snow reads took it unfolded, chose the coarsest mip there
    // and drew a dashed line of open water along 180 degrees (Ross Sea).
    map_dx.x -= round(map_dx.x);
    map_dy.x -= round(map_dy.x);
    // Compute Unreal cloud shell UV gradients in uniform control flow for
    // 8x hardware anisotropic sampling (`textureGrad`) across all 3440x1440 pixels.
    vec3 unreal_cloud_normal = earth_normal;
    vec2 unreal_cloud_uv = map_uv;
    vec2 unreal_cloud_dx = map_dx;
    vec2 unreal_cloud_dy = map_dy;
    float unreal_t_cloud = -1.0;
    if (unreal_clouds()) {
        float u_cloud_r = surface_radius * (1.0 + UP_CLOUD_KM / 6378.137);
        unreal_t_cloud = sphere_intersection(camera, ray, u_cloud_r);
        unreal_cloud_normal = normalize(camera + ray * (unreal_t_cloud > 0.0 ? unreal_t_cloud : max(-dot(camera, ray), 0.0)));
        unreal_cloud_uv = sphere_uv(unreal_cloud_normal);
        unreal_cloud_dx = dFdx(unreal_cloud_uv);
        unreal_cloud_dy = dFdy(unreal_cloud_uv);
        unreal_cloud_dx.x -= round(unreal_cloud_dx.x);
        unreal_cloud_dy.x -= round(unreal_cloud_dy.x);
    }
    float atmosphere_t0, atmosphere_t1;
    float atm_radius = unreal_clouds() ? surface_radius * (R_TOP_UNREAL / R_GROUND) : atmosphere_radius;
    vec3 atm_camera = unreal_clouds() ? camera - UNREAL_ATM_CENTER_KM / KM_PER_UNIT : camera;
    bool in_air = sphere_span(atm_camera, ray, atm_radius, atmosphere_t0, atmosphere_t1) && atmosphere_t1 > 0.0;
    // The Moon in front of the Earth and its air (seen from beyond it: the
    // Artemis II Earthset) is the star pass's: leave it, and at its
    // anti-aliased limb draw only the uncovered share. The meter reads the
    // Moon on the CPU (post.rs), so its draws skip this.
    float moon_cover = 0.0;
    float moon_pixel = max(length(dFdx(ray)), length(dFdy(ray)));
    float moon_nearest = (max(frame.celestial_distances.y, 1.0) - frame.celestial_distances.w) * surface_radius;
    // (From nearer than the Moon it is never in front of the air.)
    if (METER_MODE == 0 && (!in_air || dot(camera, camera) >= moon_nearest * moon_nearest)) {
        MoonHit moon_body = moon_hit(moon * (max(frame.celestial_distances.y, 1.0) * surface_radius) - camera,
            max(frame.celestial_distances.w, 1.0e-4) * surface_radius, ray, moon_pixel);
        float moon_t = moon_body.t > 0.0 ? moon_body.t : moon_body.along;
        if (moon_body.coverage > 0.0 && (!in_air || moon_t < atmosphere_t0)) {
            moon_cover = moon_body.coverage;
        }
        if (moon_cover >= 0.999) {
            discard;
        }
    }
    if (!in_air && sphere_intersection(camera, ray, night_glow_top_radius) < 0.0) {
        discard;
    }
    if (unreal_clouds() && !in_air && sphere_intersection(camera, ray, UNREAL_AURORA_TOP_R) < 0.0) {
        discard;
    }

    float solar_au = frame.celestial_distances.x * (6378.137 / 149597870.7);
    float sun_irradiance = 1.0 / (solar_au * solar_au);
    float moon_irradiance = unreal_clouds() ? 0.0 : moonlight_scale();
    float exposure = preexposure();
    // Moonlight matters only once the camera has opened up for the night.
    // The meter's first draw always counts it (a reading that changed with
    // the exposure would feed back into it); its sunlit draw never does:
    // moonlit air read as sunlit gave a moonlit view the dusk compensation,
    // 2.6 stops under the night exposure.
    bool with_moon = !unreal_clouds() && (METER_MODE == 1 || (METER_MODE == 0 && moon_irradiance * exposure > 2.0e-4));
    float view_sun = dot(ray, sun);
    float view_moon = unreal_clouds() ? 0.0 : dot(ray, moon);
    // Scattered radiance per unit irradiance is per steradian; the scene
    // unit (white Lambertian = 1) is irradiance / pi, hence the factor pi.
    Light sun_light = Light(sun, vec3(PI * sun_irradiance), SUN_ANGULAR_RADIUS,
        rayleigh_phase(view_sun), unreal_clouds() ? unreal_mie_phase(view_sun) : aerosol_phase(view_sun));
    Light moon_light = Light(moon, vec3(PI * moon_irradiance), MOON_ANGULAR_RADIUS,
        unreal_clouds() ? 0.0 : rayleigh_phase(view_moon), unreal_clouds() ? 0.0 : aerosol_phase(view_moon));

    vec3 origin_km = camera * KM_PER_UNIT;
    float t_entry = max(atmosphere_t0, 0.0) * KM_PER_UNIT;
    float t_exit = atmosphere_t1 * KM_PER_UNIT;
    vec3 radiance = vec3(0.0);
    vec3 transmittance = vec3(1.0);
    float coverage = 0.0;
    // The alpha's sign: negative on ground with the Sun over 9 degrees
    // down. Nothing reads it since the meter has draws of its own, but
    // without it the driver (NVIDIA 610.57) gives this shader 72 registers
    // instead of 64, a scheduling choice and no extra work: check
    // EARTH_NATIVE_SHADER_STATS=1 before removing it.
    bool lit_ground = true;
    // The meter's sunlit draw counts twilight as the night side's once the
    // Sun is ~9 degrees down (eased over 7.5-11 degrees), as the footage
    // keeps its night exposure until sunrise: counted as sunlit all the way,
    // the camera closed ~70 s early at ISS dawn and dimmed the lights.
    float meter_sunlit = 1.0;
    // The meter's night draw also records how much of the light is cities'
    // (blue): a frame filled by a city is exposed for its lights.
    float meter_city = 0.0;
    float meter_city_cloud = 0.0;

    if (earth_distance > 0.0 && unreal_clouds()) {
        // Standalone IncredibleEarth80K path: evaluate the 11.49 km cloud layer
        // FIRST so (1) clouds sit inside true above-cloud Rayleigh atmosphere,
        // and (2) opaque storm decks (ucloud.a >= 0.995) skip 100% of ground
        // VT, relief, shadow, specular, night, and under-cloud march work.
        float t_ground = earth_distance * KM_PER_UNIT;
        vec3 point = earth_point;
        vec3 normal = earth_normal;
        float view_cos = max(dot(normal, -ray), 0.0);
        float mu_sun = dot(normal, sun);
        lit_ground = mu_sun > -0.16;
        float night_weight = unreal_night_weight(mu_sun);
        float mu_moon = dot(normal, moon);
        float t_cloud = unreal_t_cloud * KM_PER_UNIT;
        bool through_cloud = t_cloud > 0.0 && t_cloud < t_ground && !clouds_off();
        vec4 ucloud = vec4(0.0);
        vec4 shared_aux = vec4(1.0, 0.0, 0.0, 0.0);
        float cloud_field_val = 0.0;
        if (through_cloud) {
            float view_mu = max(dot(unreal_cloud_normal, -ray), 0.05);
            float cloud_mu = dot(unreal_cloud_normal, sun);
            vec3 aurora_bounce = unreal_aurora_cloud_bounce(unreal_cloud_normal, sun, sun_irradiance);
            ucloud = unreal_cloud_layer_eval(
                unreal_cloud_normal, unreal_cloud_uv, unreal_cloud_dx, unreal_cloud_dy,
                view_mu, cloud_mu, sun, moon, aurora_bounce, sun_irradiance,
                cloud_field_val, shared_aux);
            if (cloud_mu < 0.0 && ucloud.a > 0.0) {
                ucloud.rgb += unreal_city_cloud_glow(unreal_cloud_uv, cloud_mu, cloud_field_val);
            }
        }
        if (through_cloud && ucloud.a >= 0.995) {
            if (view_cos < 0.35) {
                vec3 above_rad = vec3(0.0);
                vec3 above_trans = vec3(1.0);
                march(origin_km, ray, t_entry, t_cloud, t_cloud, 8, sun_light, moon_light, false,
                    GROUND_HAZE_ALBEDO, above_rad, above_trans);
                if (night_weight > 0.0) {
                    above_rad += night_weight
                        * unreal_moonlit_ground_air(origin_km, ray, t_cloud, view_cos, moon, above_trans);
                    above_trans = mix(above_trans, unreal_dim_transmittance(above_trans), night_weight);
                }
                float limb_w = smoothstep(0.35, 0.06, view_cos);
                radiance = mix(ucloud.rgb, above_rad + above_trans * ucloud.rgb, limb_w * mix(0.65, 1.0, night_weight));
            } else {
                radiance = ucloud.rgb;
            }
        } else {
            float ground_c = max(length(normal.xy), 1.0e-4);
            float ground_km = max(length(vec2(map_dx.x * 40075.0 * ground_c, map_dx.y * 20037.5)),
                                  length(vec2(map_dy.x * 40075.0 * ground_c, map_dy.y * 20037.5)));
            float white = unreal_white(normal, ground_km);
            vec4 around;
            vec3 land_map;
            vec4 day_material = unreal_day_material(map_uv, map_dx, map_dy,
                (white > 0.004 && white < 0.98) || mu_sun > -0.05, around, land_map);
            float pole = smoothstep(0.99966, 0.999994, abs(normal.z));
            float south_cap = pole * step(normal.z, 0.0);
            day_material = mix(day_material, vec4(0.88, 0.88, 0.88, 0.0), south_cap);
            float water = day_material.a;
            // No relief is read on the 71 % that is sea.
            vec3 relief = normal;
            if (water < 0.99 && pole < 0.999) {
                relief = normalize(mix(relief_normal(normal, map_uv, map_dx, map_dy), normal, pole));
            }
            float snow = 0.0;
            if (white > 0.004) {
                if (water < 0.99) {
                    // Slopes that lean north, away from the noon Sun, and
                    // ground brighter than its 10 km go white first.
                    float first = 5.0 * (relief.z - normal.z * dot(relief, normal)) / max(ground_c, 0.05);
                    if (white < 0.98 && around.a < 0.7) {
                        first += 0.6 * (1.0 - smoothstep(0.3, 0.7, around.a))
                            * clamp(log2(max(dot(land_map, GROUND_Y), 1.0e-4) * (1.0 - around.a)
                                / max(dot(around.rgb, GROUND_Y), 1.0e-4)), -1.0, 1.0);
                    }
                    snow = (1.0 - water) * unreal_snow_cover(white, land_map, first,
                        nasa_lights(sample_static(static_night_atlas, night_emission, map_uv, map_dx, map_dy).r));
                }
                if (water > 0.01 && white > 0.5) {
                    float open_sea = sample_day_preview(map_uv, vec2(1.0e-3, 0.0), vec2(0.0, 2.0e-3)).a;
                    vec2 ice = water * unreal_ice(white, open_sea, map_uv, map_dx, map_dy);
                    water -= ice.x;
                    snow += ice.y;
                }
            }
            snow = max(snow, (1.0 - water) * unreal_lasting_snow(land_map));
            if (water < 0.99) day_material.rgb = unreal_season(day_material.rgb, textureLod(lamp_mix, map_uv, 0.0).b * (1.0 - water));
            // Snow hides the shadows that the ground map holds, and shows the
            // slopes' own.
            vec3 shading_normal = normalize(mix(normal, relief, min(0.45 * snow
                + (0.12 + clamp(max(mu_sun, night_weight * mu_moon), 0.0, 1.0) / 5.0) * UP_GROUND_NORMAL_STRENGTH, 1.0)));
            float unreal_shadow = 0.0;
            if (mu_sun > -0.05 && !clouds_off()) {
                float c = ground_c;
                vec3 e_u = vec3(normal.y, -normal.x, 0.0) / c;
                vec3 e_v = vec3(normal.z * normal.x / c, normal.z * normal.y / c, -c);
                // Up the sunbeam to a cloud 4 km high, then along the line of
                // sight to where this look draws it, on its 11.5 km shell: the
                // shadow stands beside its cloud as below a real one. The
                // look's own shift, 50 km whatever the Sun's height, left
                // blots with no cloud near them.
                vec3 lean = sun * (UNREAL_SHADOW_CLOUD_KM / max(mu_sun, 0.04))
                    - ray * ((UP_CLOUD_KM - UNREAL_SHADOW_CLOUD_KM) / max(view_cos, 0.15));
                vec2 shift = UP_TILING * vec2(dot(lean, e_u) / (40075.0 * c), dot(lean, e_v) / 20037.5);
                vec4 unused_m; vec4 unused_a;
                unreal_shadow = clamp(unreal_field_sample(map_uv, map_dx, map_dy, normal, ground_km, shift, false, unused_m, unused_a) * UP_MASTER_OPACITY, 0.0, 1.0);
            }
            float toning = clamp(mu_sun, 0.0, 1.0) * 0.25 + UP_NOON_TONING;
            vec3 land = unreal_ground_albedo(UNREAL_GROUND_FLOOR + (UP_GROUND_MAX - UNREAL_GROUND_FLOOR) * day_material.rgb);
            float blend = 1.0 - unreal_shadow * mix(UP_SHADOW_GROUND, UNREAL_SHADOW_SEA, water);
            // Of the ground between the snow; `albedo` has the snow's too.
            vec3 bare = pow(mix(land, unreal_sea_albedo(day_material.rgb), water) * blend, vec3(toning)) * (1.0 - snow);
            vec3 albedo = bare + UNREAL_SNOW * (snow * blend);

            float sun_visible = solar_visibility(point);
            vec3 ground_atm = point * KM_PER_UNIT - UNREAL_ATM_CENTER_KM;
            float r_atm = length(ground_atm);
            float mu_atm = dot(ground_atm / r_atm, sun);
            vec3 beam = light_transmittance(r_atm, mu_atm, SUN_ANGULAR_RADIUS);
            vec3 sun_beam = beam * sun_irradiance * sun_visible;
            float lambert = max(dot(shading_normal, sun), 0.0);
            float moonglint = 0.0;
            // The sky's own light on the land. The look has the beam alone,
            // which the air has reddened: snow came out tan and whole
            // countries maroon under a low Sun. (The sea's colour is measured
            // with what the sky gives it in it.)
            vec3 skylight = water < 0.99 && mu_sun > -0.12
                ? sky_irradiance_at(r_atm, mu_atm) * (sun_irradiance * sun_visible * (1.0 - water)) : vec3(0.0);
            vec3 ground = bare * (skylight + sun_beam * lambert)
                + albedo * (UP_MOONLIGHT * (1.0 - night_weight) * sun_irradiance * max(dot(shading_normal, moon), 0.0));
            if (snow > 0.0 && mu_sun > -0.12) {
                ground += unreal_snow_light(mu_sun, dot(shading_normal, sun), beam)
                    * (snow * blend * sun_irradiance * sun_visible);
            }
            if (night_weight > 0.0) {
                float moon_beam = unreal_moon_beam(r_atm, mu_moon);
                vec3 night = albedo * unreal_night_light(moon_beam, max(dot(shading_normal, moon), 0.0),
                    sky_irradiance_at(r_atm, mu_moon).g);
                night *= unreal_night_gain(mu_moon);
                // The Unreal water's wide sheen does not draw the moonglint.
                ground += night_weight * night;
                moonglint = night_weight * water * unreal_moonglint(normal, moon, ray, moon_beam);
            }
            if (mu_sun > -0.15 && mu_sun < 0.35) {
                vec3 glow = clamp(bare * 30.0 * UP_RED_STRENGTH * vec3(1.0, 0.496242, 0.068455)
                    * ((mu_sun + 0.8) * 0.05) * ((mu_sun - 0.35) * -0.1), 0.0, 1.0);
                // Half the level's red, and none on the sea: it dyed whole
                // countries maroon and the sea mauve for ten minutes a pass.
                ground += glow * (lambert * UP_SUNSET_BOOST * (PI / UP_SUN_LUX) * sun_irradiance * (0.5 - 0.5 * water));
            }
            if (mu_sun > 0.0 && water > 0.0) {
                // A third of its colour: the Sun's glint is silver until low.
                vec3 glint = mix(vec3(dot(sun_beam, vec3(0.2126, 0.7152, 0.0722))), sun_beam, 0.35);
                ground += glint * (water * (1.0 - unreal_shadow) * unreal_sunglint(normal, sun, ray, map_uv, map_dx, map_dy));
            }
            if (mu_sun < 0.0) {
                ground += unreal_city_lights(map_uv, map_dx, map_dy, mu_sun, water);
            }
            if (water < 0.99 && mu_sun > -0.05) {
                vec3 dust_light = (skylight + sun_beam * ((1.0 - water) * max(mu_sun, 0.0))) * (0.5 + 0.5 * blend);
                ground = mix(ground, UNREAL_DUST * dust_light, unreal_dust(around, view_cos, mu_sun) * (1.0 - water) * (1.0 - snow));
            }
            vec3 gnd_rad = vec3(0.0);
            vec3 gnd_trans = vec3(1.0);
            // Toward the horizon, and for a camera inside the air, a march.
            float layered = t_entry > 0.0 ? smoothstep(0.25, 0.32, view_cos) : 0.0;
            if (layered < 1.0) {
                march(origin_km, ray, t_entry, t_ground, t_ground, 9, sun_light, moon_light, false,
                    GROUND_HAZE_ALBEDO, gnd_rad, gnd_trans);
            }
            if (layered > 0.0) {
                vec3 layers_rad = vec3(0.0);
                vec3 layers_trans = vec3(1.0);
                unreal_ground_air(view_cos, mu_sun, view_sun, sun_light, layers_rad, layers_trans);
                gnd_rad = mix(gnd_rad, layers_rad, layered);
                gnd_trans = mix(gnd_trans, layers_trans, layered);
            }
            if (night_weight > 0.0) {
                gnd_rad += night_weight * unreal_moonlit_ground_air(origin_km, ray, t_ground, view_cos, moon, gnd_trans);
            }
            // The air between takes the blue from the ground's light, and none
            // from the clouds' (this look draws them above it): snow beside
            // them was beige. It keeps its colour and loses half as much.
            vec3 snow_trans = mix(gnd_trans, vec3(sqrt(dot(gnd_trans, vec3(0.2126, 0.7152, 0.0722)))), 0.85 * snow);
            radiance = gnd_rad + (snow_trans * ground + unreal_dim_transmittance(gnd_trans) * (moonglint * UNREAL_MOON_TINT)) * UNREAL_SURFACE_TRANSMISSION;
            if (through_cloud) {
                radiance = mix(radiance, ucloud.rgb, ucloud.a);
            }
        }
        transmittance = vec3(0.0);
        coverage = 1.0;
    } else if (earth_distance > 0.0) {
        float t_ground = earth_distance * KM_PER_UNIT;
        vec3 point = earth_point;
        vec3 normal = earth_normal;
        float r_ground = R_GROUND;
        vec4 day_material = sample_day_material(map_uv, map_dx, map_dy);
        // The map's rows converge on the poles: column-to-column differences
        // (1.5-2.5 % in the source) became radial spokes, and the relief's
        // tangent frame degenerates there (a dark disk at the South Pole).
        // Within 1.5 degrees the ground fades to the plain sphere normal and
        // the Antarctic plateau to its own mean (linear 0.88 grey).
        // (The last rows hold no data and read as water: a dark sea in the
        // middle of the ice sheet. The South Pole cap is land.)
        float pole = smoothstep(0.99966, 0.999994, abs(normal.z));
        float south_cap = pole * step(normal.z, 0.0);
        day_material = mix(day_material, vec4(0.88, 0.88, 0.88, 0.0), south_cap);
        float water = day_material.a;
        vec3 shading_normal = normalize(mix(relief_normal(normal, map_uv, map_dx, map_dy), normal, pole));
        float mu_sun = dot(normal, sun);
        float mu_moon = dot(normal, moon);
        lit_ground = mu_sun > -0.16;
        if (METER_MODE == 2) {
            meter_sunlit = smoothstep(-0.19, -0.13, mu_sun);
        }
        // Cloud shadows: march the sun-leg from the surface into the cloud
        // shell and attenuate direct sun by the density found there.
        float cloud_shadow = 0.0;
        if (mu_sun > -0.02 && cloud_layer_valid()) {
            cloud_shadow = texelFetch(cloud_shadow_layer, ivec2(gl_FragCoord.xy), 0).r;
        } else if (mu_sun > -0.02) {
            // 0.0005 scene units is 4.1 km (8178 km a unit): the sun leg of
            // the single 5.5 km shell has always started there, which set
            // its shadows ~1.4 km/tan(elevation) out, about where a low
            // cloud's fall; kept without observed heights. With them the
            // leg starts at the ground (8 m up), or every cloud under 4 km
            // was above the leg's start and cast nothing of its own.
            vec3 lifted = point + normal * (live_cloud_props() ? 1.0e-6 : 0.0005);
            float sun_leg = sphere_intersection(lifted, sun, cloud_radius);
            if (sun_leg > 0.0) {
                vec3 shadow_normal = normalize(lifted + sun * sun_leg);
                vec4 shadow_props = cloud_props(sphere_uv(shadow_normal));
                // The shadow falls from the cloud's own height: a fair-
                // weather cumulus at 1.5 km casts it ~3 km out at 30
                // degrees, not the 9.5 km of the mean 5.5 km shell, which
                // set every small cloud's shadow apart from it.
                if (live_cloud_props()) {
                    float leg = sphere_intersection(lifted, sun, surface_radius * (1.0 + shadow_props.x / R_GROUND));
                    if (leg > 0.0) shadow_normal = normalize(lifted + sun * leg);
                }
                cloud_shadow = clamp(sample_cloud_density(sphere_uv(shadow_normal), shadow_normal, shadow_props), 0.0, 1.0);
            }
        }
        // Thick cloud blocks ~90 % of the direct beam; thin cloud forward-
        // scatters most of it. At 70 % the shadows of cumulus stayed ~1.6
        // stops dark, where ISS footage shows them nearly black on the sea
        // (sea in shadow / cloud top ~1/20).
        float sun_shadow = 1.0 - 0.9 * pow(cloud_shadow, 1.6);

        vec3 albedo = mix(vec3(dot(day_material.rgb, vec3(0.2126, 0.7152, 0.0722))), day_material.rgb, surface_saturation);
        // Wind 10 m over the sea, m/s: Cox and Munk's mean until today's
        // is read below.
        float sea_wind = 7.0;
        // Open ocean: Blue Marble paints water a flat, too-dark fill. Use
        // Case-1 water-leaving reflectance averaged over the sRGB colour
        // bands (single wavelengths, Rrs 443/555/670 x pi, made it 1.7x too
        // dark and navy against the footage's deep water) and keep the map
        // where it is brighter (shallow banks, turbid coasts).
        const vec3 deep_water = vec3(0.0006, 0.0075, 0.033);
        albedo = mix(albedo, max(day_material.rgb, deep_water), water);
        // Blue Marble oceans are open all year; lay today's pack ice over
        // them. Snow-covered first-year ice is a little greyer and bluer
        // than the ice sheet, and it has no specular glint.
        if (!unreal_clouds() && live_sea_ice() && water > 0.0) {
            float ice = water * textureGrad(cloud_terrain_height, map_uv, map_dx, map_dy).g;
            albedo = mix(albedo, vec3(0.70, 0.75, 0.80), ice);
            water -= ice;
        }
        // Today's snow (NOAA IMS, 1 km in ~10 km cells): the ground mosaic is
        // one snow-free season, so winter Canada, Siberia and the Alps lay
        // brown and green under ISS photos' white. Fresh snow is ~0.8 in the
        // visible. The summer ground says where it lies (linear luminance:
        // boreal forest 0.008-0.025, prairie and tundra 0.04-0.09, steppe
        // 0.13-0.25): in a partly snowy cell the open, bright texels take it
        // first, so its edge follows the land rather than the 10 km grid; a
        // forest canopy hides most of the snow under it, so snowed-in taiga
        // reads mottled grey (~0.2-0.3, as VIIRS shows it) beside white
        // prairie. IMS lake and coastal ice (G) covers the Great Lakes,
        // Ladoga and the Caspian that the 10 km sea-ice product leaves open.
        if (!unreal_clouds() && live_snow()) {
            vec4 surface_state = textureGrad(snow_cover, map_uv, map_dx, map_dy);
            vec2 white = surface_state.rg;
            // B: today's wind over the sea (pipeline/surface_state.py), 0
            // where not known. Whitecaps cover 2.95e-6 U^3.52 of the water
            // (Monahan and O'Muircheartaigh 1980) and reflect 0.22 (Koepke
            // 1984): nothing at 7 m/s, +0.01 at 15, +0.025 at 20.
            if (surface_state.b > 0.0) {
                sea_wind = (surface_state.b * 255.0 - 1.0) * (30.0 / 254.0);
                albedo += water * (0.22 * 2.95e-6) * pow(sea_wind, 3.52);
            }
            float bright = smoothstep(0.006, 0.06, dot(albedo, vec3(0.2126, 0.7152, 0.0722)));
            float green = (albedo.g - albedo.r) / max(albedo.g + albedo.r, 1e-4);
            // Trees are dark and green ((g-r)/(g+r) +0.1..+0.4 over taiga,
            // boreal Canada, Scandinavia and Alpine forest). Shadowed rock
            // and dark bare ground (Tibet: -1..0) take the snow; darkness
            // alone read every dark 0.3 km texel as forest and peppered
            // snowfields with black dots.
            float trees = (1.0 - bright) * smoothstep(0.0, 0.12, green);
            // A: the season. The map is one cloudless composite, green all
            // year; 1 - A is the share of the place's summer green that is
            // gone today (monthly MODIS NDVI, pipeline/surface_state.py; 0
            // where not known). Its green texels turn toward what is left
            // when the leaves are: dry grass and stubble reflect about 3.2,
            // 1.5 and 2.2 times a green field's red, green and blue, bare
            // branches and litter 2.2, 1.0 and 1.5 times a canopy's. Rock,
            // soil and towns (not green in the map) stay as they are.
            albedo *= 1.0 + (mix(vec3(2.2, 1.0, 1.5), vec3(3.2, 1.5, 2.2), bright) - 1.0)
                * ((1.0 - surface_state.a) * smoothstep(0.0, 0.2, green) * (1.0 - water));
            float rank = (1.0 - trees) * (0.5 + 0.5 * bright);
            float threshold = 1.0 - white.r;
            float lying = mix(smoothstep(threshold - 0.5, threshold + 0.5, rank), 1.0, white.r * white.r);
            albedo = mix(albedo, vec3(0.80, 0.82, 0.86), (1.0 - water) * step(0.004, white.r) * lying * (1.0 - 0.7 * trees));
            float lake_ice = water * white.g;
            albedo = mix(albedo, vec3(0.70, 0.75, 0.80), lake_ice);
            water -= lake_ice;
        }

        float sun_visible = solar_visibility(point);
        vec3 sun_beam = light_transmittance(r_ground, mu_sun, SUN_ANGULAR_RADIUS) * sun_irradiance * sun_visible;
        vec3 sky = sky_irradiance_at(r_ground, mu_sun) * sun_irradiance * sun_visible;
        // The tables assume the climatological aerosol; correct the beam for
        // the local load (dust or smoke dims and reddens it) and hand what
        // the extra aerosol scatters, mostly forward, to the diffuse sky.
        vec3 extra_depth = (aerosol_extinction_at(normal) - AEROSOL_EXTINCTION) * AEROSOL_SCALE;
        vec3 beam_change = exp(-extra_depth / max(mu_sun, 0.05));
        vec3 horizontal_beam = sun_beam * max(mu_sun, 0.0);
        sky = max(sky + horizontal_beam * (1.0 - beam_change) * AEROSOL_ALBEDO * 0.8, vec3(0.0));
        sun_beam *= beam_change;
        float lambert = max(dot(shading_normal, sun), 0.0);
        // Opposition hot spot: looking down along the sunbeam, a canopy
        // hides its own shadows and the ground brightens over a few degrees
        // around the antisolar point (POLDER/MODIS forest signatures: ~+30 %
        // in the visible, e-fold ~3 degrees). The Sentinel-2 mosaic was
        // imaged well away from it (phase 30-60 degrees), so it is not in
        // the map. Under tropical noon haze it lifts the total by ~3 %.
        float phase = acos(clamp(dot(sun, -ray), -1.0, 1.0));
        lambert *= 1.0 + 0.3 * (1.0 - water) * exp(-phase / 0.05);
        vec3 ground = albedo * (sun_beam * lambert * sun_shadow + sky * (1.0 - 0.6 * cloud_shadow));
        float view_cos = max(dot(normal, -ray), 0.0);
        {
            // Ocean surface: Cox-Munk sunglint plus the Fresnel reflection of
            // the sky (~2 % near nadir, rising toward grazing views, where the
            // mirrored ray sees the bright sky near the horizon rather than the
            // sky's average).
            float fresnel = 0.02037 + 0.97963 * pow(1.0 - view_cos, 5.0);
            // Calm streaks and slicks (a few km to a few hundred) glint
            // brighter, rough water dimmer: the texture inside ISS sunglint,
            // where one 7 m/s everywhere drew a smooth even glow. The clouds'
            // 1/f^2 fractal stretched 4:1 along the mostly zonal winds (tiles
            // ~500 by 125 km, read ~4 km fine); isotropic it read as haze.
            // The wind itself (sea_wind, 25 km cells) sets the glint's width.
            float calm = 1.0;
            if (water > 0.0) {
                // Mip 2 of the 256 texel fractal: four levels down in the 1024
                // texture that stretches it (two in the old one).
                const float calm_lod = 4.0;                      // log2(1024 / 64)
                // A slow warp moves each ~500 x 125 km repeat against its
                // neighbours (as cloud_noise4 does): read straight, the repeats
                // lined up into a diamond mesh over the glint in the globe view
                // (Arabian Sea, 07 Nov), several hundred km of it at a time.
                vec2 calm_uv = map_uv * vec2(80.0, 160.0) * noise_scale();
                calm_uv += 0.35 * vec2(sin(calm_uv.y * 1.37 + 1.7) + sin(calm_uv.x * 0.71 + 4.1),
                                       sin(calm_uv.x * 1.13 + 2.9) + sin(calm_uv.y * 0.83 + 0.6));
                // At least four levels down, coarser once a pixel spans more
                // (the globe: its ~2 km texels at mip 4 grained the glint).
                vec2 calm_texels = vec2(80.0, 160.0) * noise_scale() * vec2(textureSize(tiling_noise, 0));
                float footprint_lod = log2(max(max(length(map_dx * calm_texels), length(map_dy * calm_texels)), 1.0));
                calm = clamp(1.0 + 1.5 * (textureLod(tiling_noise, calm_uv, max(calm_lod, footprint_lod)).r
                    - textureLod(tiling_noise, vec2(0.5), 16.0).r), 0.55, 1.45);
            }
            // Light scattered through a cloud makes no glint: the cloud's shadow
            // takes it all, a dark hole in the glint as in the footage. The
            // camera's saturation tinted a white glint peach; footage shows it
            // silver under a high Sun.
            float slope_variance = 0.003 + 0.00512 * sea_wind;
            vec3 glint = cox_munk_glint(normal, sun, ray, slope_variance) * sun_beam * ((1.0 - cloud_shadow) * calm);
            glint = mix(vec3(dot(glint, vec3(0.2126, 0.7152, 0.0722))), glint, 0.75);
            ground += water * (glint + fresnel * sky * (1.0 + 1.5 * (1.0 - view_cos)));
            // Light the ground reflects and the air then scatters forward still
            // reaches the camera from about the same place, in the ground's own
            // colour, but the march's transmittance removes it as if absorbed;
            // the multiple-scattering table gives it back only as the haze of a
            // grey 0.12 ground (src/sky.rs GROUND_ALBEDO). From orbit the
            // Sahara read blue/green 1.02 where a successive-orders solution of
            // this same atmosphere gives 0.89, and the open sea was too bright.
            // Add the difference: two-stream forward fractions (Rayleigh 1/2,
            // aerosol 0.91 x its albedo) match that solution to ~5 % near nadir
            // and ~10 % at 70 degrees.
            vec3 forward_depth = 0.5 * RAYLEIGH_SCATTERING * AIR_COLUMN
                + (0.91 * AEROSOL_ALBEDO * AEROSOL_SCALE) * aerosol_extinction_at(normal);
            ground += (exp(forward_depth / max(view_cos, 0.2)) - 1.0)
                * (ground - GROUND_HAZE_ALBEDO * (sun_beam * max(mu_sun, 0.0) + sky));

            // Night: moonlight, starlight/airglow and city lights.
            vec3 moon_beam = light_transmittance(r_ground, mu_moon, MOON_ANGULAR_RADIUS) * moon_irradiance;
            float night = 1.0 - smoothstep(-0.05, 0.02, mu_sun);
            float lamps_mu = lamp_mu(mu_sun, sun_visible);
            float lamps_on = 1.0 - smoothstep(-0.05, 0.02, lamps_mu);
            vec3 night_light = NIGHT_TINT * night_gain(mu_sun);
            // The moonlit sky lights the ground as the sunlit sky does by day
            // (the same table): a tenth of the direct light under a high Moon,
            // half of it under a low one, and all there is in a shadow.
            vec3 moon_sky = sky_irradiance_at(r_ground, mu_moon) * moon_irradiance;
            ground += albedo * (moon_beam * max(dot(shading_normal, moon), 0.0) + moon_sky + NIGHT_SKY_IRRADIANCE) * night_light;
            ground += water * cox_munk_glint(normal, moon, ray, slope_variance) * moon_beam * night_light;
            // Lights are hidden by daylight at any exposure; skip the fetches.
            if (night > 0.0) {
                // Black Marble lights are grayscale radiance; colour them by lamp
                // type and intensity: sodium suburbs read orange, LED suburbs
                // cool white, and dense cores warm white in both.
                float lights = nasa_lights(sample_static(static_night_atlas, night_emission, map_uv, map_dx, map_dy).r);
                // In radiance (VIIRS-like): suburbs 10-50 nW (0.4-2), dense
                // cores 100-400 (4-16).
                float bright = night_log_radiance() ? smoothstep(0.8, 6.0, lights) : smoothstep(0.02, 0.25, lights);
                // (Sodium cores stay orange-yellow: brighter, not whiter; a camera
                // turns them yellow-white only by clipping, which the night
                // highlight compression in post.frag now avoids. High-pressure
                // sodium gives a camera little blue: at 0.18 of red the Gulf's
                // lights read blue/green 0.54 against the footage's 0.29-0.36.)
                vec3 sodium_lamp = mix(vec3(1.0, 0.42, 0.03), vec3(1.0, 0.58, 0.07), bright);
                vec3 led_lamp = mix(vec3(0.80, 0.90, 1.0), vec3(1.0, 0.97, 0.90), bright);
                vec2 lamps = lamp_shares(map_uv);
                // (Unlit ground, most of the night side, skips the district hash.)
                vec2 kind = lights > 0.0 ? lamp_district(map_uv, map_dx, map_dy, lamps) : lamps;
                vec3 city = (led_lamp + (sodium_lamp - led_lamp) * kind.x + (COOL_LAMP - led_lamp) * kind.y) * lights;
                // Light scattered by the air over a city: a faint wide halo.
                float texture_width = float(textureSize(night_emission, 0).x);
                float narrow = city_glow_at(map_uv, max(log2(texture_width * 0.0044), 0.0));
                float wide = city_glow_at(map_uv, max(log2(texture_width * 0.0120), 0.0));
                city += diffuse_lamp(lamps) * (narrow * 0.06 + wide * 0.04);
                ground += city * CITY_RADIANCE * lamps_on * night_gain(lamps_mu);
                if (METER_MODE == 1) meter_city = dot(city, vec3(0.2126, 0.7152, 0.0722)) * CITY_RADIANCE * night;
            }
        }

        // Air between the cloud tops and the ground, then the ground itself.
        float t_cloud = sphere_intersection(camera, ray, cloud_radius) * KM_PER_UNIT;
        bool through_cloud = t_cloud > 0.0 && t_cloud < t_ground && !clouds_off();
        {
            float t_split = through_cloud ? t_cloud : t_ground;
            vec3 above_radiance = vec3(0.0);
            vec3 above_transmittance = vec3(1.0);
            // Short downward paths need fewer samples than grazing views;
            // preserve the 16-step integration near the horizon and the
            // separate 32-step limb march below.
            int air_steps = view_cos > 0.35 ? 12 : 16;
            // What lies below lights the air from beneath: the observed cover.
            float albedo_below = live_clouds() && !clouds_off()
                ? mix(GROUND_HAZE_ALBEDO, 0.7, clamp(live_cloud_cover(map_uv, map_dx, map_dy), 0.0, 1.0)) : GROUND_HAZE_ALBEDO;
            march(origin_km, ray, t_entry, t_split, t_split, air_steps, sun_light, moon_light, with_moon, albedo_below,
                above_radiance, above_transmittance);
            vec3 below_radiance = vec3(0.0);
            vec3 below_transmittance = vec3(1.0);
            if (through_cloud) {
                march(origin_km, ray, t_cloud, t_ground, t_ground, 6, sun_light, moon_light, with_moon, GROUND_HAZE_ALBEDO,
                    below_radiance, below_transmittance);
                // Air under the tops that lies in cloud shadow scatters little
                // sunlight: over the sea it is most of a cumulus shadow.
                if (cloud_layer_valid()) below_radiance *= 1.0 - texelFetch(cloud_shadow_layer, ivec2(gl_FragCoord.xy), 0).g;
            }
            vec3 under = below_radiance + below_transmittance * ground;

            if (through_cloud) {
                vec3 cloud_normal = normalize(camera + ray * (t_cloud / KM_PER_UNIT));
                vec2 cloud_uv = sphere_uv(cloud_normal);
                vec4 props = cloud_props(cloud_uv);
                // Clouds sit at their observed top height: met at the mean 5.5 km
                // shell, the ray is carried on to its own layer (one parallax
                // step; heights vary over ~20 km, so one is enough).
                if (live_cloud_props()) {
                    float t_layer = sphere_intersection(camera, ray, surface_radius * (1.0 + props.x / R_GROUND)) * KM_PER_UNIT;
                    if (t_layer > 0.0 && t_layer < t_ground) {
                        cloud_normal = normalize(camera + ray * (t_layer / KM_PER_UNIT));
                        cloud_uv = sphere_uv(cloud_normal);
                    }
                }
                float view_mu = max(dot(cloud_normal, -ray), 0.05);
                float slant = min(sqrt(1.0 - view_mu * view_mu) / view_mu, 12.0);
                vec3 cloud_sample;
                float r_cloud = R_GROUND + props.x;
                vec3 shell_km = cloud_normal * r_cloud;
                vec3 px = dFdx(shell_km);
                vec3 py = dFdy(shell_km);
                float cloud_mu = dot(cloud_normal, sun);
                float cloud_moon_mu = dot(cloud_normal, moon);
                // What multiplies the light at the cloud: for the Sun and the
                // Moon their cosine on the cloud's relief (and the Sun's cut by
                // the cloud's shadow on itself), for the sky its share.
                float sun_factor;
                float moon_factor;
                float sky_light = 0.6;
                // Thick cloud tops scatter strongly back toward the Sun and stay
                // bright at grazing light (not Lambertian): a small forward/back
                // term keeps sunset tops lit, as ISS photos show.
                float cloud_lambert = 0.12 * smoothstep(-0.02, 0.05, cloud_mu) + 0.88 * max(cloud_mu, 0.0);
                if (live_clouds() && cloud_layer_valid()) {
                    // The pre-pass found this cloud (cloud_layer.frag): opacity,
                    // albedo, the factor of the Sun (the Moon's once the Sun is
                    // down at the cloud; x2) and of the sky. Up close it is the
                    // volume's: a tower's sunlit side, its shaded side.
                    vec4 layer = texelFetch(cloud_layer, ivec2(gl_FragCoord.xy), 0);
                    cloud_sample = vec3(layer.x, layer.y, clamp((layer.y - 0.62) * 1.6, 0.0, 1.0) * 0.5);
                    bool sun_key = cloud_mu > -0.06;
                    sun_factor = sun_key ? 2.0 * layer.z : cloud_lambert;
                    moon_factor = sun_key ? max(cloud_moon_mu, 0.0) : 2.0 * layer.z;
                    sky_light = 0.6 * layer.w;
                } else {
                    // Low Sun: a cumulus top shades the cloud behind it. Where the
                    // relief one step toward the Sun rises above the sunbeam
                    // (0.4 km over the step), the direct light is cut; some still
                    // diffuses through the tower. The relief is the noise's (the
                    // field's smooth part, ~0.6 km per standard deviation), faded
                    // out as the noise is once a pixel spans kilometres.
                    float self_shadow = 0.0;
                    if (live_clouds()) {
                        cloud_sample = live_cloud(cloud_uv, cloud_normal, slant, props);
                        float sun_mu = dot(cloud_normal, sun);
                        float pixel_km = R_GROUND * max(length(dFdx(cloud_normal)), length(dFdy(cloud_normal)));
                        if (sun_mu > 0.02 && sun_mu < 0.5 && cloud_sample.x > 0.02 && pixel_km < 6.0) {
                            float tan_e = sun_mu * inversesqrt(1.0 - sun_mu * sun_mu);
                            float step_km = min(0.4 / tan_e, 6.0);
                            float broken = 1.0 - smoothstep(0.15, 0.6, cloud_sample.x);
                            float here = cloud_field(cloud_normal, broken, props.z, pixel_km).z;
                            float ahead = cloud_field(normalize(cloud_normal + normalize(sun - cloud_normal * sun_mu) * (step_km / R_GROUND)),
                                                      broken, props.z, pixel_km).z;
                            self_shadow = (1.0 - smoothstep(1.5, 6.0, pixel_km))
                                * smoothstep(0.0, 0.25, (ahead - here) / 0.15 * 0.6 - step_km * tan_e);
                        }
                    } else {
                        float nasa = 1.0 - pow(1.0 - nasa_cloud_opacity(cloud_uv), 1.0 + CLOUD_ASPECT * slant);
                        cloud_sample = vec3(nasa, nasa_cloud_albedo(cloud_uv), nasa);
                    }
                    // Cloud tops are lumpy: shade them as a height field whose
                    // relief follows the cloud's depth (~1.5 km from edge to core).
                    // Its slope comes from screen-space derivatives (no fetches),
                    // solved into the tangent plane of the shell.
                    vec2 relief_d = 1.5 * vec2(dFdx(cloud_sample.z), dFdy(cloud_sample.z));
                    float gxx = dot(px, px);
                    float gxy = dot(px, py);
                    float gyy = dot(py, py);
                    float det = gxx * gyy - gxy * gxy;
                    vec3 slope = det > 1.0e-12
                        ? ((gyy * relief_d.x - gxy * relief_d.y) * px + (gxx * relief_d.y - gxy * relief_d.x) * py) / det
                        : vec3(0.0);
                    slope *= min(1.0, 1.2 / max(length(slope), 1.0e-6));
                    vec3 top_normal = normalize(cloud_normal - slope);
                    // Light diffuses inside a cloud, so the shading wraps: a face
                    // turned from the Sun is dimmed, not black.
                    float top_mu = dot(top_normal, sun);
                    sun_factor = cloud_lambert * (1.0 - 0.7 * self_shadow)
                        * clamp(1.0 + 0.75 * (top_mu - cloud_mu) / max(cloud_mu, 0.12), 0.35, 1.6);
                    moon_factor = max(cloud_moon_mu, 0.0) * clamp(1.0 + 0.75 * (dot(top_normal, moon) - cloud_moon_mu)
                        / max(cloud_moon_mu, 0.12), 0.35, 1.6);
                }
                float cloud_opacity = cloud_sample.x;
                float cloud_albedo = cloud_sample.y;
                float cloud_visible = solar_visibility(cloud_normal * (surface_radius * r_cloud / R_GROUND));
                float cloud_lamps_mu = lamp_mu(cloud_mu, cloud_visible);
                vec3 cloud_sun = light_transmittance(r_cloud, cloud_mu, SUN_ANGULAR_RADIUS) * sun_irradiance
                    * cloud_visible;
                vec3 cloud_sky = sky_irradiance_at(r_cloud, cloud_mu) * sun_irradiance;
                vec3 cloud_moon = light_transmittance(r_cloud, cloud_moon_mu, MOON_ANGULAR_RADIUS) * moon_irradiance;
                float cloud_night = 1.0 - smoothstep(-0.12, 0.0, cloud_lamps_mu);
                vec3 cloud_day = cloud_albedo * (cloud_sun * sun_factor + sky_light * cloud_sky);
                // As for the ground: the air above the tops scatters their light
                // forward, in their colour, not the grey 0.12 of the table. The
                // haze over a cloud is the climatological one: little of the
                // load is above the tops, and the local fetch cost 8 registers.
                vec3 above_forward = 0.5 * RAYLEIGH_SCATTERING * air_column_above(props.x)
                    + (0.91 * AEROSOL_ALBEDO * AEROSOL_SCALE) * AEROSOL_EXTINCTION * exp(-props.x / AEROSOL_SCALE);
                cloud_day += (exp(above_forward / max(view_mu, 0.2)) - 1.0)
                    * (cloud_day - GROUND_HAZE_ALBEDO * (cloud_sun * max(cloud_mu, 0.0) + cloud_sky));
                vec3 cloud_colour = cloud_day
                    + cloud_albedo * (cloud_moon * moon_factor + NIGHT_SKY_IRRADIANCE
                        + sky_light * sky_irradiance_at(r_cloud, cloud_moon_mu) * moon_irradiance)
                        * NIGHT_TINT * night_gain(cloud_mu);
                if (cloud_night > 0.0) {
                    // Thunderstorm lightning as seen from orbit: the flash lights the
                    // cloud from inside, so it takes the cloud's own shape,
                    // brightest through its thick cores.
                    float scatter = smoothstep(0.20, 0.60, cloud_opacity);
                    float thick = 0.3 + 0.9 * cloud_sample.z;
                    if (scatter > 0.0) {
                        cloud_colour += lightning_light(cloud_uv, cloud_normal, max(length(px), length(py)), frame.celestial_state.w)
                            * (cloud_night * scatter * thick * FLASH_RADIANCE * night_gain(cloud_lamps_mu));
                    }
                    // City light under the cloud comes through it, diffused over
                    // about the cloud's thickness (a kilometre or two: the light
                    // map's own resolution) and dimmed by what the cloud reflects
                    // back down. Blurred over 48 and 176 km, as before, it lit
                    // every deck within ~100 km of a town as a grey glow: moonless
                    // desert cloud near the Nile showed as bright patches, where
                    // ISS night footage shows black.
                    float city_signal_cloud = city_signal_at(cloud_uv, vec2(0.0));
                    // (Black Marble's plateau is <= 1, where the 1.4 power only
                    // trims faint fog; VIIRS radiance is used as it is.)
                    float under_lights = night_log_radiance() ? city_signal_cloud : pow(city_signal_cloud, 1.4);
                    vec3 city_cloud = diffuse_lamp(lamp_shares(cloud_uv)) * ((1.0 - 0.8 * cloud_albedo) * under_lights)
                        * cloud_night * CITY_RADIANCE * night_gain(cloud_lamps_mu);
                    cloud_colour += city_cloud;
                    if (METER_MODE == 1) meter_city_cloud = dot(city_cloud, vec3(0.2126, 0.7152, 0.0722));
                }
                // Weighted as the image mixes them: ground lights behind the
                // cloud's opacity, the cloud's own city glow by it.
                if (METER_MODE == 1) meter_city = mix(meter_city, meter_city_cloud, cloud_opacity);
                under = mix(under, cloud_colour, cloud_opacity);
            }
            if (METER_MODE == 1) meter_city *= dot(above_transmittance, vec3(0.2126, 0.7152, 0.0722));
            radiance = above_radiance + above_transmittance * under;
        }
        transmittance = vec3(0.0);
        coverage = 1.0;
    } else if (in_air) {
        // Limb: the densest air is at the ray's closest approach.
        float t_closest = -dot(origin_km, ray);
        float limb_albedo = GROUND_HAZE_ALBEDO;
        if (!unreal_clouds() && live_clouds() && !clouds_off()) {
            vec2 tangent_uv = sphere_uv(normalize(origin_km + ray * t_closest));
            limb_albedo = mix(GROUND_HAZE_ALBEDO, 0.7, clamp(textureLod(cloud_terrain_height, tangent_uv, 6.0).r, 0.0, 1.0));
        }
        march(origin_km, ray, t_entry, t_exit, t_closest, 32, sun_light, moon_light,
            with_moon && !unreal_clouds(), limb_albedo, radiance, transmittance);
        if (unreal_clouds()) {
            float night_weight = unreal_night_weight(dot(normalize(origin_km + ray * t_closest), sun));
            if (night_weight > 0.0) {
                radiance += night_weight * unreal_moonlit_limb_air(origin_km, ray, t_closest, moon, transmittance);
            }
        }
        coverage = 1.0 - dot(transmittance, vec3(0.2126, 0.7152, 0.0722));
        if (METER_MODE == 2) {
            // Air seen past the limb is sunlit where its closest approach
            // clears the Earth's shadow, eased over the lowest 60 km.
            vec3 tangent = origin_km + ray * clamp(t_closest, t_entry, t_exit);
            float r_tangent = length(tangent);
            float mu_tangent = dot(tangent, sun) / r_tangent;
            float shadow_axis = r_tangent * sqrt(max(1.0 - mu_tangent * mu_tangent, 0.0));
            meter_sunlit = mu_tangent >= 0.0 ? 1.0 : smoothstep(R_GROUND - 60.0, R_GROUND, shadow_axis);
        }
    }
    vec2 quad_side = 1.0 - 2.0 * (gl_FragCoord.xy - 2.0 * floor(gl_FragCoord.xy * 0.5) - 0.5);
    if (unreal_clouds()) {
        if ((uint(frame.material_state.x) & 4096u) != 0u) {
            vec3 aurora = textureLod(aurora_front, in_uv, 0.0).rgb;
            if (earth_distance <= 0.0) aurora += textureLod(aurora_behind, in_uv, 0.0).rgb;
            radiance += unreal_aurora_radiance(aurora, camera, sun, sun_irradiance);
        }
        // The airglow line over the limb, as in the live look (against the
        // ground its column is far under this look's night).
        float sky_gate = earth_distance > 0.0 ? 0.0 : night_sky_gate(camera, sun);
        if (sky_gate > 0.0) {
            radiance += night_airglow(camera, ray, sun, earth_distance,
                0.5 + 0.5 * dot(transmittance, vec3(0.2126, 0.7152, 0.0722)))
                * (sky_gate * airglow_display_gain(exposure));
        }
    } else {
        float far_half = 0.5 + 0.5 * dot(transmittance, vec3(0.2126, 0.7152, 0.0722));
        // The aurora as the mean of this pixel and its two neighbours in the
        // 2x2 quad (each marched at another quarter-step offset): from the
        // screen-space differences of a value all four pixels compute.
        vec3 aurora = aurora_emission(camera, ray, sun, earth_distance);
        aurora = max(aurora + (dFdxFine(aurora) * quad_side.x + dFdyFine(aurora) * quad_side.y) * (1.0 / 3.0), vec3(0.0));
        vec3 night_sky = aurora_display_gain() * aurora * night_gain()
            + night_airglow(camera, ray, sun, earth_distance, far_half)
            * (night_sky_gate(camera, sun) * airglow_display_gain(exposure));
        radiance += night_sky;
    }
    if (METER_MODE != 0) {
        // The meter's draws: scene luminance (draw 1 keeps red, draw 2
        // green, by write mask) and coverage. Clamped as the image is at a
        // day exposure; the target is cleared, so the blend adds nothing.
        float luminance = dot(min(radiance, vec3(30000.0)), vec3(0.2126, 0.7152, 0.0722)) * meter_sunlit;
        out_color = vec4(luminance, luminance, METER_MODE == 1 ? min(meter_city, luminance) : 0.0, coverage);
    } else {
        out_color = vec4(min(radiance * exposure, vec3(30000.0)) * (1.0 - moon_cover), lit_ground ? coverage : -coverage);
    }
    // Under the Moon's limb the star pass left the Moon's share alone (the
    // stars behind an opaque Earth are already black): keep all of it.
    out_transmittance = vec4(moon_cover > 0.0 && earth_distance > 0.0 ? vec3(1.0) : transmittance, 1.0);
}

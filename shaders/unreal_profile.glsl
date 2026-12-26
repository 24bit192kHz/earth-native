// IncredibleEarth80K.umap material, sky, post-process, and Aurora V2 profile.
// Verified directly against Unreal Engine 5.1.1 PIE dumps and NS_AuroraFromTexture.t3d.
#ifndef UNREAL_PROFILE_GLSL
#define UNREAL_PROFILE_GLSL

// SkyAtmosphere (IncredibleEarth80K.umap)
const float UP_SKY_BOTTOM_KM = 1079.5;
const float UP_SKY_HEIGHT_KM = 25.0;
// The level's own air (0.4, 2.5 km) is 14.8 km thick at the Earth's size, 1.75
// times the real 8.4 km: a doubled limb, and forest and sea under blue haze.
// Real height, and at the ground the real density.
const float UP_RAYLEIGH_SCALE = 0.95;
const float UP_RAYLEIGH_KM = 1.4233;
const float UP_MIE_SCALE = 0.003996;
const float UP_MIE_ABSORPTION_SCALE = 0.3;
const float UP_MIE_KM = 1.2;
const float UP_EARTH_MESH_KM = 1081.8237;
const float UP_CLOUD_KM = 11.4921;
const vec3 UP_ATM_OFFSET = vec3(9.205048e-05, 3.848942e-14, 3.907310e-05);

// Derived real-Earth-scale sky coefficients (shared between sky.rs and earth_textured.frag)
const float UNREAL_SCALE = UP_SKY_BOTTOM_KM / 6371.0;
const vec3 UNREAL_RAYLEIGH = UP_RAYLEIGH_SCALE * UNREAL_SCALE * vec3(0.175287, 0.409607, 1.0);
const float UNREAL_RAYLEIGH_KM = UP_RAYLEIGH_KM / UNREAL_SCALE;
const float UNREAL_MIE_SCATTERING = UP_MIE_SCALE * UNREAL_SCALE;
const vec3 UNREAL_MIE_ABSORPTION = UP_MIE_ABSORPTION_SCALE * UNREAL_SCALE * vec3(0.9, 1.1, 0.9);
const float UNREAL_MIE_KM = UP_MIE_KM / UNREAL_SCALE;
const float UNREAL_GROUND_OFFSET_KM = (UP_EARTH_MESH_KM - UP_SKY_BOTTOM_KM) / UNREAL_SCALE;
const vec3 UNREAL_OZONE = 0.001881 * UNREAL_SCALE * vec3(0.345561, 1.0, 0.045189);
const float UNREAL_OZONE_TIP_KM = 25.0 / UNREAL_SCALE;
const float UNREAL_OZONE_WIDTH_KM = 15.0 / UNREAL_SCALE;
const vec3 UNREAL_ATM_CENTER_KM = UP_ATM_OFFSET / UNREAL_SCALE;
const float R_TOP_UNREAL = 6378.137 + (UP_SKY_BOTTOM_KM + UP_SKY_HEIGHT_KM - UP_EARTH_MESH_KM) / UNREAL_SCALE;
const vec3 UNREAL_SURFACE_TRANSMISSION = vec3(0.75, 0.80, 0.86);
// UE5 SkyAtmosphere MieAnisotropy = 0.8 (tighter, crisper horizon forward-scatter aureole).
const float UNREAL_MIE_G = 0.8;
const float UNREAL_MIE_K = 3.0 / (8.0 * 3.14159265358979) * (1.0 - UNREAL_MIE_G * UNREAL_MIE_G) / (2.0 + UNREAL_MIE_G * UNREAL_MIE_G);
float unreal_mie_phase(float c) {
    float denom = 1.0 + UNREAL_MIE_G * UNREAL_MIE_G - 2.0 * UNREAL_MIE_G * c;
    return UNREAL_MIE_K * (1.0 + c * c) / (denom * sqrt(max(denom, 1.0e-6)));
}

// Lights (Sun 13 lux, MoonLight 0.5 lux FColor(177,205,255))
const float UP_SUN_LUX = 13.0;
const vec3 UP_MOONLIGHT = vec3(0.0167, 0.0234808, 0.0384615);

// M_EarthGround80K day & night parameters
const float UP_GROUND_MAX = 1.0;
const float UP_NOON_TONING = 0.9;
const float UP_GROUND_NORMAL_STRENGTH = 1.0;
const float UP_SHADOW_GROUND = 0.65;
const float UP_RED_STRENGTH = 8.0;
const float UP_SUNSET_BOOST = 3.0;

// M_Clouds parameters
const vec2 UP_TILING = vec2(2.0, 2.0);
const vec2 UP_OFFSET1 = vec2(1.24662, 0.3);
const vec2 UP_OFFSET2 = vec2(-1.60263, 0.71429);
const vec2 UP_FORMATION = vec2(1.7, 1.5);
const float UP_TOP_DENSITY = 1.72267;
const float UP_MASTER_OPACITY = 1.0;
const float UP_DAY_LINE = 0.5;
const float UP_DAY_REACH = 0.0;
const float UP_DAY_BRIGHTNESS = 4.0;
const float UP_HORIZON_EDGE = 1.1;
const float UP_HORIZON_CONTRAST = 4.0;
const vec3 UP_DAY_CLOUDS_RAW = vec3(0.7986, 0.9651, 1.2);
const vec3 UP_SHADOW_TINT = vec3(0.3681, 0.4598, 0.6717);
const float UP_SHADOW_TINT_BRIGHTNESS = 2.5;
const vec3 UP_NIGHT_CLOUDS_COLOR = vec3(0.0549, 0.0541, 0.0586);
const float UP_NIGHT_CLOUDS = 4.39524;
const float UP_SUNSET_COLOR = 2.5;
const float UP_SUNSET_HIGHLIGHT = 0.7;
const float UP_SUNSET_LOW_CUT = 0.1;
const float UP_SUNSET_REACH_DAY = -0.25;
const float UP_SUNSET_REACH_NIGHT = 0.01;
const float UP_POLE_LAT_START = 0.88;
const float UP_POLE_LAT_END = 0.965;

// ColorCorrection PostProcessVolume (white_temp=7000K, white_tint=-0.08, ACES film, FFT bloom)
const vec3 UP_WHITE_BALANCE = vec3(1.0436, 1.0, 0.933296);
const float UP_FILM_SLOPE = 0.95;
const float UP_FILM_TOE = 0.5;
const float UP_FILM_SHOULDER = 0.15;
const float UP_FILM_WHITE_CLIP = 0.04;
const float UP_COLOR_CONTRAST = 1.16;
const float UP_VIGNETTE = 0.20;
const float UP_BLOOM_STRENGTH = 0.052;
// Pre-multiplied ACES AP1 + BlueCorrection (0.6) matrices and compile-time film constants
// (collapses 8 mat3 multiplies and 3 per-pixel log() calls to 2 mat3 multiplies).
const mat3 UNREAL_IN_AP1 = mat3(0.59128630, 0.06516443, 0.02060000, 0.33103592, 0.83449082, 0.10960000, 0.07767779, 0.10034474, 0.86980000);
const mat3 UNREAL_OUT_SRGB = mat3(1.77177470, -0.13520340, -0.02494136, -0.69766909, 1.28009128, -0.14476356, -0.07419846, -0.14489140, 1.16970495);
const float UNREAL_TOE_SCALE = 0.50000000;
const float UNREAL_SH_SCALE = 0.89000000;
const float UNREAL_TOE_MATCH = -0.34568868;
const float UNREAL_STRAIGHT_MATCH = 0.87200447;
const float UNREAL_SH_MATCH = -0.71410973;

// Heights and strength of NS_AuroraFromTexture (IncredibleEarth80K Aurora V2);
// its shape and colours are unreal_aurora.glsl's own.
const float UP_AURORA_BOTTOM_KM = 98.0;
const float UP_AURORA_HEIGHT_KM = 223.0;
const float UP_AURORA_BRIGHTNESS = 4.0;

#endif

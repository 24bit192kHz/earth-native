// IncredibleEarth80K.umap material, sky, post-process, and Aurora V2 profile.
// Verified directly against Unreal Engine 5.1.1 PIE dumps and NS_AuroraFromTexture.t3d.
#ifndef UNREAL_PROFILE_GLSL
#define UNREAL_PROFILE_GLSL

// SkyAtmosphere (IncredibleEarth80K.umap)
const float UP_SKY_BOTTOM_KM = 1079.5;
const float UP_SKY_HEIGHT_KM = 25.0;
const float UP_RAYLEIGH_SCALE = 0.4;
const float UP_RAYLEIGH_KM = 2.5;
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
const float UP_CITY = 3.5;
const float UP_CITY_TURN_ON = -0.096;
const float UP_LAMP_EXP = 20.0;
const float UP_SPEC_SIZE = 0.63;
const float UP_GROUND_MIN = 0.02;
const float UP_GROUND_MAX = 1.0;
const float UP_NOON_TONING = 0.9;
const float UP_WATER_SPREAD = 1.0;
const float UP_RIVER_LAKES = 0.5;
const float UP_GROUND_REFLECTION = 0.1;
const float UP_GROUND_NORMAL_STRENGTH = 1.0;
const float UP_SHADOW_GROUND = 0.65;
const float UP_SHADOW_OCEAN = 0.75;
const float UP_SHADOW_SHIFT = 200.0;
const float UP_RED_STRENGTH = 8.0;
const float UP_SUNSET_BOOST = 3.0;

// M_EarthGround80K night emissive
const float UP_CITY_BRIGHTNESS = 15.0;
const vec3 UP_CITY_COLOR = vec3(1.0, 0.5985, 0.1161);
const float UP_UNMASKED = 2.0;
const vec3 UP_UNMASKED_COLOR = vec3(1.0, 0.3603, 0.0333);
const vec3 UP_NIGHT_GLOW_COLOR = vec3(0.1419, 0.0075, 0.0114);
const float UP_NIGHT_GLOW = 0.5;
const float UP_CLOUD_GLOW_APPEAR = -0.2232;
const float UP_CLOUD_CITY_GLOW = 1.0;
const vec3 UP_CLOUD_CITY_GLOW_COLOR = vec3(0.0526, 0.0164, 0.0013);
const float UP_TOTAL_CITY_GLOW = 1.0;
const float UP_NIGHT_MOUNTAIN = 0.85;
const float UP_CLOUD_GLOW_ON_MOUNTAINS = 5.0;
const float UP_CITY_CENTER_GLOW = 2.5;
const vec3 UP_CITY_CENTER_COLOR = vec3(0.6632, 0.3635, 0.0119);
const float UP_STREET_SCALE = 233.0;
const vec3 UP_GLOW_SHIFT = vec3(0.0749834, 0.152038, 0.196859);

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

// M_Atmosphere rim shell
const float UP_RIM_KM = 59.3942;
const float UP_RIM_BRIGHTNESS = 1.0;
const float UP_RIM_BRIGHTNESS_EDGE = 1.0;
const float UP_RIM_EXP = 7.0;
const float UP_RIM_EXP_EDGE = 173.28;
const float UP_RIM_FRESNEL = 0.5;
const float UP_RIM_FRESNEL_EDGE = 0.1;
const vec3 UP_RIM_EDGE_COLOR = vec3(0.011, 0.1005, 0.1842);
const vec3 UP_RIM_GRADIENT_COLOR = vec3(0.011, 0.0687, 0.1842);
const float UP_RIM_LINE = 1.1;
const float UP_RIM_CONTRAST = 0.13129;
const float UP_RIM_OPACITY = 0.06;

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

// NS_AuroraFromTexture + NMS_AuroraColor (IncredibleEarth80K Aurora V2)
const float UP_AURORA_BOTTOM_KM = 98.0;
const float UP_AURORA_HEIGHT_KM = 223.0;
const vec3 UP_AURORA_MAIN_COLOR = vec3(0.0, 8.0, 0.0);
const vec3 UP_AURORA_ACCENT_COLOR = vec3(4.0, 0.0, 0.8542);
const float UP_AURORA_LOWER_BOOST = 2.5;
const float UP_AURORA_GREEN_LIFT = 1.5;
const float UP_AURORA_BRIGHTNESS = 4.0;
// MaskPoleCut / EarthR = 250 / 1081.82 (~0.231), MaskScale / EarthR = 550 / 1081.82 (~0.508)
const float UP_AURORA_INNER_SIN = 0.231;
const float UP_AURORA_OUTER_SIN = 0.508;

// Empirical mapping from VIIRS radiance to M_EarthGround80K's Black Marble L^1.25 / L^4 + street E[s^3]
const float UP_LAMP_L125[20] = float[](0.00821366, 0.0114175, 0.0164401, 0.0286618, 0.058383, 0.111052, 0.191402, 0.295855, 0.415141, 0.539876, 0.671291, 0.789874, 0.873312, 0.920879, 0.938905, 0.938905, 0.938905, 0.938905, 0.938905, 0.938905);
const float UP_LAMP_L4[20] = float[](0.00160054, 0.00218354, 0.00299645, 0.00525206, 0.0129009, 0.0317659, 0.0698309, 0.134881, 0.22568, 0.342483, 0.493054, 0.653375, 0.784485, 0.86947, 0.908947, 0.908947, 0.908947, 0.908947, 0.908947, 0.908947);
const vec2 UP_LAMP_ZERO = vec2(0.00014058, 3.474624e-05);
const float UP_STREET_E3[11] = float[](0.0063486, 0.00310933, 0.00160958, 0.00120827, 0.00102528, 0.000954547, 0.000921543, 0.000906684, 0.000898637, 0.000897021, 0.000895737);

#endif

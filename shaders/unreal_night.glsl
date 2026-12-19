// The night side of the max-realism look: moonlight by the Moon's real phase,
// distance and height, the moonless sky's own light, moonlit air, moonglint.
// Included by shaders/earth_textured.frag when CLOUD_LOOK == 1.
//
// The look's camera stays at its daylight exposure, where real moonlight
// (2.5e-6 of sunlight at best) is black, and the Unreal level's MoonLight is a
// constant 0.5 lux lamp: until 2026-12-19 every phase lit the ground alike,
// the clouds not at all, and a Moon below the horizon left a pitch black
// Earth. The night is shown as the dark-adapted eye, or a photographer's
// night series, shows it instead.
#ifndef UNREAL_NIGHT_GLSL
#define UNREAL_NIGHT_GLSL

// White ground under a full Moon in the zenith, beside 1 under the Sun: the
// ISS night series' exposure (EV 16: 2.5e-6 x 2^16) over this look's own
// (0.085), half a stop up for its film curve's deeper toe.
const float UNREAL_NIGHT_FULL = 0.12;
// Starlight, zodiacal light and airglow on the ground (~2e-3 lux) over a full
// Moon's (0.25 lux): what is left when the Moon is down or new.
const float UNREAL_NIGHT_SKY = 0.008;
// Nearly colourless, as light this dim is to the eye, a little cool; luminance 1.
const vec3 UNREAL_NIGHT_SKY_TINT = vec3(0.94, 1.01, 1.08);
// Sunlight off the reddish Moon, luminance 1: NIGHT_TINT's hue, less of it,
// as this look's film curve deepens the colour of dim light (the brightest
// clouds come out at 1 : 0.93 : 0.82 in sRGB, the live look's at 1 : 0.92 : 0.77).
const vec3 UNREAL_MOON_TINT = vec3(1.06, 0.99, 0.87);
// The same light in the air, held to what the crew's cameras record of it: a
// full Moon's horizon reads 93/120/145 in NASA's iss071e456772.
const vec3 UNREAL_MOON_AIR_TINT = vec3(0.87, 1.0, 1.17);
// Air under the night sky alone: half of what it scatters goes back up.
const vec3 UNREAL_NIGHT_AIR = 0.5 * UNREAL_NIGHT_SKY * UNREAL_NIGHT_SKY_TINT;
// Thick cloud's share of the light it reflects.
const float UNREAL_NIGHT_CLOUD_ALBEDO = 0.85;

// Moonlight outside the air over the mean full Moon's (vulkan.rs
// moonlight_share: Allen's phase law, the distance, the Earth's shadow in a
// lunar eclipse).
float unreal_moon_share() {
    return frame.material_state.y;
}

// The night's share of the picture: none with the Sun 3 degrees up, all of it
// with the Sun as far down. The look's own dusk is black by then, where real
// twilight still outshines any Moon: a later start left a black strip along
// the terminator.
float unreal_night_weight(float mu_sun) {
    return 1.0 - smoothstep(-0.055, 0.05, mu_sun);
}

// The adapted eye's gain under `light`, the moonlight that falls there beside
// a full Moon's in the zenith: what is shown goes as the 0.3 power of the
// light. With the film curve's toe on top, the 125:1 from a full Moon to none
// reads as about 4:1 on the screen, near the eye's own response (Stevens' law,
// 0.33: 5:1). A half Moon (a tenth of the full one's light) is plainly dimmer, a
// crescent dimmer still, and a moonless night keeps the faint shapes of cloud
// and coast. `light` is the smooth globe's, never the pixel's: relief and
// cloud keep their own contrast, and there is no meter to lag or pulse.
float unreal_night_gain(float light) {
    return UNREAL_NIGHT_FULL * pow(unreal_moon_share() * max(light, 0.0) + UNREAL_NIGHT_SKY, -0.7);
}

// What the air lets through of the ground's light on its way to the camera,
// with half its reddening: the eye sees little colour in light this dim.
vec3 unreal_dim_transmittance(vec3 t) {
    return mix(vec3(dot(t, vec3(0.2126, 0.7152, 0.0722))), t, 0.5);
}

// The Moon's beam after the air, its strength alone: the look's thick air
// would draw a setting Moon's light as orange as a sunset.
float unreal_moon_beam(float r, float mu) {
    return light_transmittance(r, mu, MOON_ANGULAR_RADIUS).g;
}

// Light on a surface: the Moon's beam (after the air) on its slope, the
// moonlit sky (the same table as the sunlit one's) and the night sky.
vec3 unreal_night_light(float beam, float lambert, float moon_sky) {
    return UNREAL_MOON_TINT * (unreal_moon_share() * (beam * lambert + moon_sky))
        + UNREAL_NIGHT_SKY * UNREAL_NIGHT_SKY_TINT;
}

// Moonglint on the sea, its luminance (tinted as the Moon where it is shown):
// Cox and Munk at a 5 m/s wind, with the waves' own shadows (a grazing view or
// a low Moon sees only the near faces). Its gain is the phase's alone, and it
// eases off at twice moonlit white ground: a low Moon's glint is hundreds of
// times the sea around it.
float unreal_moonglint(vec3 normal, vec3 moon, vec3 ray, float moon_beam) {
    float nv = max(dot(normal, -ray), 0.0);
    float nl = max(dot(normal, moon), 0.0);
    float glint = unreal_moon_share() * unreal_night_gain(1.0) * cox_munk_glint(normal, moon, ray, 0.003 + 0.00512 * 5.0)
        * nv * nl / ((nv + 0.07) * (nl + 0.07));
    const float ceiling = 2.0 * UNREAL_NIGHT_FULL;
    return moon_beam * glint * inversesqrt(1.0 + glint * glint / (ceiling * ceiling));
}

// Moonlit air along a ray, without a march: the source changes slowly beside
// the optical depth, so one sample of it `back` km before `t_end`, times the
// share of the ray's light the air takes out, is the integral.
// The gain is held for a low Moon: the air catches it before the ground does
// and scatters it forward, which by the ground's dim light alone burned the
// horizon under a setting Moon.
vec3 unreal_moonlit_air(vec3 origin_km, vec3 ray, float t_end, float back, vec3 moon) {
    vec3 p = origin_km + ray * max(t_end - back, 0.0) - UNREAL_ATM_CENTER_KM;
    float r = max(length(p), R_GROUND);
    float h = r - R_GROUND + UNREAL_GROUND_OFFSET_KM;
    float mu = dot(p / r, moon);
    float view_moon = dot(ray, moon);
    vec3 rayleigh = UNREAL_RAYLEIGH * exp(-h / UNREAL_RAYLEIGH_KM);
    float dm = exp(-h / UNREAL_MIE_KM);
    float mie = UNREAL_MIE_SCATTERING * dm;
    vec3 source = unreal_moon_beam(r, mu) * (rayleigh * rayleigh_phase(view_moon) + mie * unreal_mie_phase(view_moon))
        + multiscatter(r, mu) * (rayleigh + mie);
    vec3 scattering = rayleigh + mie;
    vec3 extinction = scattering + UNREAL_MIE_ABSORPTION * dm
        + UNREAL_OZONE * max(1.0 - abs(h - UNREAL_OZONE_TIP_KM) / UNREAL_OZONE_WIDTH_KM, 0.0);
    return (unreal_moon_share() * PI * UNREAL_MOON_AIR_TINT * source + UNREAL_NIGHT_AIR * scattering) / extinction
        * unreal_night_gain(max(mu, 0.35 * smoothstep(-0.12, 0.15, mu)));
}

// The ozone layer, above the air that scatters: it only takes light away (the
// limb came out teal while its share counted as scattered). Vertical depth.
const vec3 UNREAL_NIGHT_OZONE = UNREAL_OZONE * UNREAL_OZONE_WIDTH_KM;

// Over the ground (or cloud), met at `view_cos`: half the optical depth lies
// above the height where the slant column is 1, on the curved Earth.
vec3 unreal_moonlit_ground_air(vec3 origin_km, vec3 ray, float t_ground, float view_cos, vec3 moon, vec3 transmittance) {
    float height = UNREAL_RAYLEIGH_KM * log(1.0 + 1.0 / max(view_cos, 0.04));
    float up = R_GROUND * view_cos;
    return unreal_moonlit_air(origin_km, ray, t_ground, sqrt(up * up + 2.0 * R_GROUND * height) - up, moon)
        * (1.0 - transmittance) * exp(-UNREAL_NIGHT_OZONE * inversesqrt(view_cos * view_cos + 0.045));
}

// Past the limb: at the closest approach, or where a lower ray's air is
// already half spent, at the same height as over the horizon.
vec3 unreal_moonlit_limb_air(vec3 origin_km, vec3 ray, float t_closest, vec3 moon, vec3 transmittance) {
    float h = length(origin_km + ray * t_closest - UNREAL_ATM_CENTER_KM) - R_GROUND;
    const float height = UNREAL_RAYLEIGH_KM * 3.2581;
    // 4.7: the ozone layer's slant column from the limb, crossed twice.
    return unreal_moonlit_air(origin_km, ray, t_closest, sqrt(2.0 * R_GROUND * clamp(height - h, 0.0, height)), moon)
        * max(1.0 - transmittance * exp(9.4 * UNREAL_NIGHT_OZONE), 0.0) * exp(-4.7 * UNREAL_NIGHT_OZONE);
}

#endif

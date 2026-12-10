// Transmittance of the Unreal look's SkyAtmosphere along a grazing limb ray.
#ifndef UNREAL_LIMB_GLSL
#define UNREAL_LIMB_GLSL

vec3 unreal_limb_transmission(float altitude_km) {
    float s = UP_SKY_BOTTOM_KM / 6371.0;
    float off = (UP_EARTH_MESH_KM - UP_SKY_BOTTOM_KM) / s;
    float hr = UP_RAYLEIGH_KM / s;
    float hm = UP_MIE_KM / s;
    vec3 tau = vec3(0.0058, 0.01356, 0.0331) * UP_RAYLEIGH_SCALE * s * sqrt(6.2832 * 6371.0 * hr)
            * exp(-(max(altitude_km, 0.0) + off) / hr)
        + vec3((UP_MIE_SCALE + UP_MIE_ABSORPTION_SCALE) * s * sqrt(6.2832 * 6371.0 * hm)
            * exp(-(max(altitude_km, 0.0) + off) / hm));
    return exp(-tau);
}

#endif

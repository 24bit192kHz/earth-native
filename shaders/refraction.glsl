// Refraction of the sky seen across the Earth's limb from above the air.
//
// Light that passes the Earth at height h is bent toward it over its whole
// pass in and out of the air. An exponential layer of scale height H bends
// a grazing ray by (n - 1) sqrt(2 pi r / H); the ray's own curve keeps it
// in the dense air longer, as if the Earth were 1 / (1 - k) larger, with k
// the ray's curvature over the Earth's (0.19 at sea level). At sea level
// that is 69 arcminutes, twice the 34.5 a ground observer sees at the
// horizon. So the Sun, the Moon and the stars rise early and set late,
// lifted by up to 1.15 degrees, and their discs are squeezed flat against
// the limb. src/sky.rs holds the same numbers (a test there keeps them
// equal, and checks the formula against the exact ray integral) and the
// same inverse, used for the lens glare.
//
// Scene units: the Earth's radius is 0.78.

// n - 1 of sea-level air in visible light.
const float REFRACTIVITY = 2.775e-4;
// (n - 1) R at sea level, km: the straight line the camera looks along runs
// this much, times the density, above the light's real closest approach
// (Bouguer's invariant n r sin z).
const float REFRACTIVITY_KM = 1.77;
// No bending is modelled above this height (it is 1e-7 radians there).
const float REFRACTION_TOP_KM = 90.0;
const float REFRACTION_GROUND_KM = 6378.137;
const float REFRACTION_KM_PER_UNIT = REFRACTION_GROUND_KM / 0.78;

// The air of earth_textured.frag (US Standard Atmosphere 1976).
float refraction_air_density(float h) {
    return exp(-(h * (1.0 / 9.3) + max(h - 11.0, 0.0) * (1.0 / 6.4 - 1.0 / 9.3) + max(h - 47.0, 0.0) * (1.0 / 7.9 - 1.0 / 6.4)));
}

// The density's scale height, eased across the tropopause.
float refraction_scale_km(float h) {
    return mix(9.3, 6.4, smoothstep(7.0, 12.5, h));
}

// Whole bend (radians) of light whose closest approach is `h` km up, where
// the air has this density and scale height.
float refraction_bend(float h, float density, float scale) {
    return REFRACTIVITY * density
        * sqrt(6.2831853 * (REFRACTION_GROUND_KM + h) / (scale - REFRACTIVITY_KM * density));
}

float refraction_bend(float h) {
    return refraction_bend(h, refraction_air_density(h), refraction_scale_km(h));
}

// From what the camera sees to where it is: `ray` from `camera` becomes the
// straight line the light came along before it met the air, which is the
// same line turned about the Earth's centre by the bend. Unchanged for rays
// that miss the air, and from inside it (not modelled).
void refract_to_sky(inout vec3 camera, inout vec3 ray) {
    float along = -dot(camera, ray);
    float top = 0.78 + REFRACTION_TOP_KM / REFRACTION_KM_PER_UNIT;
    if (along <= 0.0 || dot(camera, camera) <= top * top) return;
    vec3 closest = camera + ray * along;
    float miss = length(closest);
    float h = (miss - 0.78) * REFRACTION_KM_PER_UNIT;
    // Deeper than this the solid Earth is drawn over the sky anyway.
    if (h >= REFRACTION_TOP_KM || h < -20.0) return;
    // The light's closest approach lies under the line: two Newton steps on
    // perigee + REFRACTIVITY_KM * density(perigee) = h.
    float perigee = max(h, 0.0);
    for (int i = 0; i < 2; ++i) {
        float density = refraction_air_density(perigee);
        float curve = REFRACTIVITY_KM * density / refraction_scale_km(perigee);
        perigee = max(perigee - (perigee + REFRACTIVITY_KM * density - h) / (1.0 - curve), 0.0);
    }
    float bend = refraction_bend(perigee);
    vec3 outward = closest / miss;
    float sine = sin(bend);
    float cosine = cos(bend);
    vec3 turned = ray * cosine - outward * sine;
    camera = (outward * cosine + ray * sine) * miss - turned * along;
    ray = turned;
}

// The angle from the nadir at which a far source truly lies when its light,
// closest to the Earth at height `h`, reaches a camera `distance_km` from
// the Earth's centre; `seen` is the angle the camera sees it at.
float refraction_true_angle(float h, float distance_km, out float seen) {
    float density = refraction_air_density(h);
    seen = asin(min((REFRACTION_GROUND_KM + h + REFRACTIVITY_KM * density) / distance_km, 1.0));
    return seen - refraction_bend(h, density, refraction_scale_km(h));
}

// From where a far source is to where the camera sees it: the direction
// lifted off the limb. `dilution` is the share of a point source's light
// that still arrives (its image is squeezed toward the limb, as the discs
// are); 0 when the ground hides it.
vec3 refract_from_sky(vec3 camera, vec3 direction, out float dilution) {
    dilution = 1.0;
    float distance_km = length(camera) * REFRACTION_KM_PER_UNIT;
    float top_km = REFRACTION_GROUND_KM + REFRACTION_TOP_KM;
    if (distance_km <= top_km) return direction;
    vec3 centre = -normalize(camera);
    float cosine = dot(direction, centre);
    if (cosine <= 0.0) return direction;
    float sine = sqrt(max(1.0 - cosine * cosine, 0.0));
    if (sine * distance_km >= top_km) return direction;
    float angle = acos(min(cosine, 1.0));
    float seen;
    if (refraction_true_angle(0.0, distance_km, seen) > angle) {
        dilution = 0.0;
        return direction;
    }
    // The true angle rises with the height of the closest approach: halve
    // the air's depth to the one that gives this source's (to 1.4 m).
    float low = 0.0;
    float high = REFRACTION_TOP_KM;
    for (int i = 0; i < 16; ++i) {
        float middle = 0.5 * (low + high);
        if (refraction_true_angle(middle, distance_km, seen) > angle) {
            high = middle;
        } else {
            low = middle;
        }
    }
    float h = 0.5 * (low + high);
    float seen_above;
    float truth = refraction_true_angle(h, distance_km, seen);
    float truth_above = refraction_true_angle(h + 0.05, distance_km, seen_above);
    dilution = clamp((seen_above - seen) / max(truth_above - truth, 1.0e-12), 0.0, 1.0);
    float bend = seen - truth;
    vec3 tangent = (direction * cosine - centre) / max(sine, 1.0e-6);
    return direction * cos(bend) + tangent * sin(bend);
}

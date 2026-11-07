// The Moon as a body in the scene: a sphere of its real radius at its real
// place (Earth-fixed scene frame, scene units, Earth radius 0.78), ray traced
// from wherever the camera is: from the ISS it is a 0.5 degree disc beside
// the Earth, from Orion (Artemis II, 8 282 km from its centre) a globe that
// fills a quarter of the view and hides the Earth behind its limb.
//
// Maps (pipeline/moon_kit.py, NASA SVS CGI Moon Kit): LROC WAC colour,
// LOLA heights (km over 1737.4 km, encoded (h + 9.5) / 21) and LOLA unit
// normals as east/north components (0.5 + 0.5 n). Equirectangular with
// longitude 0 at the centre and east to the right (Mare Crisium at
// U = 0.664). The Moon's body frame is IAU: +X the prime meridian (towards
// Earth), +Y 90 degrees east, +Z north.

const float MOON_HEIGHT_RANGE_KM = 21.0;
const float MOON_HEIGHT_BASE_KM = -9.5;
const float MOON_RADIUS_KM = 1737.4;

struct MoonHit {
    // Distance along the ray to the surface (scene units), -1 when missed.
    float t;
    // Distance along the ray to the point nearest the centre (scene units).
    float along;
    // Anti-aliased share of the pixel the disc covers (0-1).
    float coverage;
    // Outward geometric normal at the hit; for a miss, at the limb point
    // nearest the ray (smooth across the edge, for screen derivatives).
    vec3 normal;
};

// `to_centre`: Moon centre minus camera. `pixel`: angular size of a pixel
// (radians). Precise at any distance: the miss distance is formed from the
// perpendicular, never as the difference of two squared distances ~47^2.
MoonHit moon_hit(vec3 to_centre, float radius, vec3 ray, float pixel) {
    MoonHit hit;
    hit.along = dot(to_centre, ray);
    vec3 perpendicular = to_centre - ray * hit.along;
    float miss = length(perpendicular);
    float half_chord = sqrt(max(radius * radius - miss * miss, 0.0));
    hit.normal = normalize(-perpendicular - ray * half_chord);
    hit.t = (hit.along > 0.0 && miss < radius) ? hit.along - half_chord : -1.0;
    // Angle between the ray and the limb, small-angle: (miss - R) / distance.
    float outside = (miss - radius) / max(hit.along, 1.0e-6);
    hit.coverage = hit.along > 0.0 ? clamp(0.5 - outside / max(pixel, 1.0e-7), 0.0, 1.0) : 0.0;
    return hit;
}

// Body-frame direction -> map UV (east to the right).
vec2 moon_map_uv(vec3 body) {
    return vec2(
        fract(0.5 + atan(body.y, body.x) * 0.15915494309189535),
        clamp(0.5 - asin(clamp(body.z, -1.0, 1.0)) * 0.3183098861837907, 0.0, 1.0));
}

// Local east and north of a body-frame direction (zero east at the poles).
void moon_tangents(vec3 body, out vec3 east, out vec3 north) {
    east = cross(vec3(0.0, 0.0, 1.0), body);
    float length_east = length(east);
    east = length_east > 1.0e-5 ? east / length_east : vec3(0.0, 1.0, 0.0);
    north = cross(body, east);
}

// Lunar-Lambert weight of the Lommel-Seeliger term against phase angle
// (McEwen 1991's fit for the Moon, degrees): 1 at full Moon, so the disc
// stays flat-bright to the limb, falling to ~0.2 at 90 degrees, where the
// terminator side shades like a matte ball (Artemis II far-side frames).
float moon_lunar_lambert_weight(float phase_degrees) {
    float g = phase_degrees;
    return clamp(1.0 - 0.019 * g + 2.42e-4 * g * g - 1.46e-6 * g * g * g, 0.0, 1.0);
}

// Brightness of the regolith against phase angle relative to full Moon
// before the surge: the albedo's own fall, 0.008 mag per degree, and the
// opposition surge (coherent backscatter, ~40 % within ~7 degrees). With
// the photometric law over the disc this gives Allen's whole-Moon phase
// curve within 0.3 stops out to 120 degrees (90: 0.089 of full against
// 0.091). At 0.016 mag per degree the far side seen from Orion at 110-120
// degrees came out 1.3 stops under the crew's frames at their exposure.
float moon_phase_function(float phase_degrees) {
    return pow(10.0, -0.4 * 0.008 * phase_degrees) * (1.0 + 0.4 * exp(-phase_degrees / 6.9));
}

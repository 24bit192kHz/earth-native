// Shared by earth.frag (the drawn body) and stars_textured.frag (the
// bodies in the sky and the companion globe): the per-frame block
// vulkan/body_points.rs writes (set 3), and the light laws both use.
// Requires `frame` (the push constants) to be declared first.

// The bodies seen but not drawn by the body pass: the other planets,
// moons, dwarf planets and asteroids in view (brightest first), and away
// from the Earth the Earth and the Moon.
struct BodyPoint {
    vec4 direction_radius;  // from the camera (scene frame); angular radius
    vec4 sun_direction;     // from the body to the Sun; w distance from the camera (scene units)
    vec4 radiance_flux;     // sunlit disc radiance at normal incidence; whole-disc irradiance
};
// The drawn body, for the ids without a built-in branch (9 and up).
struct DrawnBody {
    vec4 shape;          // b/a, c/a, true albedo, Minnaert k (<= 0: Lunar-Lambert; -A dark for the icy law)
    vec4 look;           // map resident, icy law's A bright (0: none), emissive (the Sun), -
    vec4 colour;         // mean colour (linear, luminance 1); icy law's phase coefficient per degree
    vec4 occluders[4];   // eclipsers: centre (scene units from the body's centre), radius
    vec4 shine;          // direction to its planet; the planet's irradiance (planetshine)
    vec4 shine_colour;   // the planet's colour; its angular radius
    vec4 haze;           // normal optical depth (550 nm), scale height / R, top / R, HG g (x 0: none)
};
// The planet seen from its moon (or Charon from Pluto), traced by the star pass.
struct Companion {
    vec4 centre_radius;  // centre from the camera (scene units); equatorial radius (0: none)
    vec4 axis_x;         // world-to-body rows; x.w polar/equatorial radius
    vec4 axis_y;         //                     y.w true albedo
    vec4 axis_z;         //                     z.w Minnaert k (<= 0: Lunar-Lambert)
    vec4 sun;            // direction to the Sun; sunlight there (1/au^2)
    vec4 colour;         // colour; w flags: 1 rings, 2 replace colour, 4 map resident
};
layout(set = 3, binding = 0, std140) uniform BodyPoints {
    uvec4 count;
    BodyPoint points[64];
    DrawnBody drawn;
    Companion companion;
} bodies;

// Disk-resolved photometry, in albedo-times-cosine units like Lambert.
// Airless regoliths barely limb-darken: Lunar-Lambert with McEwen's (1996)
// phase function L(alpha). Bodies with atmospheres or haze follow
// Minnaert's law mu0^k mu^(k-1), which gives their limb darkening.
// The whole map's mean colour from its 8 x 4 top mip (power-of-two maps,
// pipeline/body_maps.py), area-weighted: each lookup lands between texels,
// so four cover a row pair exactly. The bare centre of that level (as this
// was) averages only the 90 degrees around longitude 0: wrong by a factor
// on maps with a bright and a dark half (Iapetus, Pluto).
vec3 map_whole_mean(sampler2D map) {
    vec3 middle = vec3(0.0);
    vec3 poles = vec3(0.0);
    for (int i = 0; i < 4; i++) {
        float u = (float(i) + 0.5) / 4.0;
        middle += textureLod(map, vec2(u, 0.5), 12.0).rgb;
        poles += textureLod(map, vec2(u, 0.125), 12.0).rgb + textureLod(map, vec2(u, 0.875), 12.0).rgb;
    }
    // Area of the +-45 degree band and of the two caps.
    return (middle * 0.7071 + poles * 0.1464) / 4.0;
}

float body_photometry(float k, float mu0, float mu, float phase_degrees) {
    mu0 = max(mu0, 0.0);
    mu = max(mu, 0.05);
    if (k <= 0.0) {
        float a = phase_degrees;
        float l = clamp(1.0 - 0.019 * a + 2.42e-4 * a * a - 1.46e-6 * a * a * a, 0.0, 1.0);
        return l * 2.0 * mu0 / (mu0 + mu) + (1.0 - l) * mu0;
    }
    return pow(mu0, k) * pow(mu, k - 1.0);
}

// Pluto's lunar-Lambert law as New Horizons measured it (Hofgartner et al.
// 2023): I/F = f(alpha) [A cos i / (cos i + cos e) + (1 - A) cos i], A
// from `a_dark` on terrain of normal reflectance 0.10 (Cthulhu) to
// `a_bright` at 0.86 (Sputnik Planitia). Written per unit normal
// reflectance: l = A / (2 - A) of it is Lommel-Seeliger, so bright ice
// limb-darkens like a matte surface and dark ground stays flat.
float icy_photometry(float reflectance, float a_dark, float a_bright, float per_degree,
        float mu0, float mu, float phase_degrees) {
    mu0 = max(mu0, 0.0);
    mu = max(mu, 0.05);
    float a = mix(a_dark, a_bright, clamp((reflectance - 0.10) / 0.76, 0.0, 1.0));
    float l = a / (2.0 - a);
    return exp(-per_degree * phase_degrees) * (l * 2.0 * mu0 / (mu0 + mu) + (1.0 - l) * mu0);
}

// Share of the Sun's disc (angular radius sun_radius, direction sun) seen
// past a sphere at `to_occluder` (from the point) of radius `radius`:
// penumbra between, an annulus when the sphere is smaller than the Sun.
float eclipse_visibility(vec3 to_occluder, float radius, vec3 sun, float sun_radius) {
    float distance = length(to_occluder);
    if (radius <= 0.0 || distance <= radius) return radius <= 0.0 ? 1.0 : 0.0;
    float occluder_radius = asin(clamp(radius / distance, 0.0, 1.0));
    float separation = acos(clamp(dot(to_occluder / distance, sun), -1.0, 1.0));
    float darkest = 1.0 - min(1.0, (occluder_radius * occluder_radius) / max(sun_radius * sun_radius, 1.0e-12));
    return mix(darkest, 1.0, smoothstep(abs(occluder_radius - sun_radius), occluder_radius + sun_radius, separation));
}

// Saturn's rings as a thin plane in a body frame (z = 0), radii in units of
// Saturn's equatorial radius `scale` (scene units): rgba with the layer's own
// light (premultiplied by alpha) and opacity, for a ray from `origin` along
// `direction` (both in Saturn's body frame), its globe hit at `globe_t`
// (< 0: none). Same physics as earth.frag's `saturn_ring_colour`.
vec4 ring_layer(sampler2D ring, vec3 origin, vec3 direction, vec3 sun, float scale, float globe_t, float solar_au, float polar_ratio) {
    const float inner = 74490.0 / 60268.0;
    const float outer = 140600.0 / 60268.0;
    if (abs(direction.z) < 1.0e-7) return vec4(0.0);
    float hit = -origin.z / direction.z;
    if (hit <= 0.0 || (globe_t > 0.0 && hit > globe_t)) return vec4(0.0);
    vec3 point = (origin + direction * hit) / scale;
    float radius = length(point.xy);
    if (radius < inner || radius > outer) return vec4(0.0);
    vec4 sample_ = textureLod(ring, vec2((radius - inner) / (outer - inner), 0.5), 0.0);
    vec3 scaled_point = point / vec3(1.0, 1.0, polar_ratio);
    vec3 scaled_sun = normalize(sun / vec3(1.0, 1.0, polar_ratio));
    float projection = dot(scaled_point, scaled_sun);
    float miss = length(scaled_point - scaled_sun * projection) - 1.0;
    float visibility = projection < 0.0 ? smoothstep(-0.01, 0.01, miss) : 1.0;
    float mu0 = max(abs(sun.z), 1.0e-3);
    float mu = max(abs(direction.z), 0.02);
    float tau = -log(max(1.0 - sample_.a, 0.005));
    float phase = acos(clamp(dot(sun, -direction), -1.0, 1.0));
    float phase_law = 0.85 * (sin(phase) + (3.14159265 - phase) * cos(phase)) / 3.14159265 + 0.15;
    bool lit_side = (sun.z > 0.0) == (origin.z > 0.0);
    float layer;
    if (lit_side) {
        layer = mu0 / (mu0 + mu) * (1.0 - exp(-tau * (1.0 / mu0 + 1.0 / mu)));
    } else if (abs(mu - mu0) > 1.0e-3) {
        layer = mu0 / (mu - mu0) * (exp(-tau / mu) - exp(-tau / mu0));
    } else {
        layer = tau / mu * exp(-tau / mu);
    }
    vec3 reflectance = sample_.rgb * (1.83 * phase_law * max(layer, 0.0)) * visibility;
    float opacity = 1.0 - exp(-tau / mu);
    return vec4(reflectance / max(solar_au * solar_au, 1.0e-6), opacity);
}

// The listed bodies nearer than `hit_distance` (scene units) along the ray:
// a moon crossing its planet's disc, drawn over the globe by the body pass
// (the star pass lies behind it). A disc lit by the Sun once it spans a
// pixel, else a point of light spread over the lens's blur; radiance in
// the body pass's units (before exposure).
vec3 bodies_in_front(vec3 colour, vec3 ray, float pixel_angle, float hit_distance) {
    uint listed = min(bodies.count.x, 64u);
    for (uint i = 0u; i < listed; ++i) {
        if (bodies.points[i].sun_direction.w >= hit_distance) continue;
        vec3 direction = bodies.points[i].direction_radius.xyz;
        float radius = bodies.points[i].direction_radius.w;
        float along = dot(ray, direction);
        if (along <= 0.0) continue;
        float angle = length(cross(ray, direction));
        if (angle > radius + 6.0 * pixel_angle) continue;
        vec3 radiance = bodies.points[i].radiance_flux.rgb;
        if (radius > 0.75 * pixel_angle) {
            float coverage = clamp(0.5 - (angle - radius) / pixel_angle, 0.0, 1.0);
            float rho = clamp(angle / radius, 0.0, 1.0);
            vec3 tangent = ray - direction * along;
            float tangent_length = length(tangent);
            vec3 outward = tangent_length > 1.0e-9 ? tangent / tangent_length : vec3(0.0, 0.0, 1.0);
            vec3 normal = normalize(-direction * sqrt(max(1.0 - rho * rho, 0.0)) + outward * rho);
            float incidence = max(dot(normal, bodies.points[i].sun_direction.xyz), 0.0);
            colour = mix(colour, radiance * incidence, coverage);
        } else {
            float sigma = 0.7 * pixel_angle;
            float luminance = max(dot(radiance, vec3(0.2126, 0.7152, 0.0722)), 1.0e-12);
            float spread = 2.0 * sigma * sigma;
            colour += radiance / luminance * (bodies.points[i].radiance_flux.w / spread * exp(-angle * angle / spread));
        }
    }
    return colour;
}

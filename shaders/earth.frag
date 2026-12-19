#version 460

layout(location = 0) noperspective in vec2 in_uv;
// Dual-source output: premultiplied radiance and the transmittance of what
// lies behind; the camera stage (post.frag) applies the tone curve.
layout(location = 0, index = 0) out vec4 out_color;
layout(location = 0, index = 1) out vec4 out_transmittance;

// The exposure meter's draws (earth_textured.frag METER_MODE): scene
// luminance with no exposure. This material has no night side of its own,
// so both draws read the same.
layout(constant_id = 0) const int METER_MODE = 0;

// These values are supplied independently for every output. The shared camera
// uses the complete logical desktop, so adjacent outputs sample the same frustum.
// The planet albedos (equirectangular 2:1) plus Saturn's ring alpha
// (radial strip), bound in the same descriptor set as the star panorama. Only
// the selected body's sampler is read, so Earth never samples them.
// Binding 11 holds the resident body's albedo (only one body is ever shown);
// 12..=14 are legacy fallback slots kept for an unchanged descriptor layout.
layout(set = 0, binding = 11) uniform sampler2D planet_texture;
layout(set = 0, binding = 15) uniform sampler2D saturn_ring_texture;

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
    // Precomputed camera-relative celestial geometry (see ShaderFrame). The
    // procedural path does not read these; they keep the push-constant block
    // identical across every pipeline sharing this layout.
    vec4 celestial_sun_view;
    vec4 celestial_moon_view;
    vec4 material_state;
} frame;

#include "bodies.glsl"

// Calibrated to the main 5.5x capture. The actor bounds that define the
// camera scale include a wider shell than the visible Earth surface.
const float surface_radius = 0.78;
// Global mean cloud-top height (ISCCP ~500-600 hPa). At 12 km every cloud's
// shadow landed twice as far out, reading as a doubled cloud field.
const float cloud_radius = surface_radius * (1.0 + 5.5 / 6378.137);
const float atmosphere_radius = surface_radius * (1.0 + 100.0 / 6378.137);
const float civil_twilight_sine = -0.10452846326765347;

float sphere_intersection(vec3 origin, vec3 direction, float radius) {
    float b = dot(origin, direction);
    vec3 miss = origin - direction * b;
    float discriminant = radius * radius - dot(miss, miss);
    if (discriminant < 0.0) {
        return -1.0;
    }
    float root = sqrt(discriminant);
    float near_distance = -b - root;
    return near_distance > 0.0 ? near_distance : -b + root;
}


float hash21(vec2 value) {
    value = fract(value * vec2(123.34, 456.21));
    value += dot(value, value + 45.32);
    return fract(value.x * value.y);
}

// The planet albedo sampled through the same lighting treatment as
// the Earth day face: a day/night terminator from the shared sun direction,
// subtle limb darkening, and the star field already composited behind the
// planet. Sampling is equirectangular (2:1) from the sphere normal, with
// latitude from world +Z (camera up) so the pole points to screen top.
vec3 world_to_body(vec3 vector) {
    return vec3(dot(frame.moon_body_x.xyz, vector),
        dot(frame.moon_body_y.xyz, vector), dot(frame.moon_body_z.xyz, vector));
}

vec3 body_to_world(vec3 vector) {
    return frame.moon_body_x.xyz * vector.x
        + frame.moon_body_y.xyz * vector.y + frame.moon_body_z.xyz * vector.z;
}

// Polar / equatorial radius (NASA/JPL planetary physical parameters).
// 1 Jupiter, 2 Mercury, 3 Mars, 4 Saturn, 5 Venus, 6 Uranus, 7 Neptune, 8 Moon.
float polar_ratio(int body) {
    if (body == 1) return 66854.0 / 71492.0;
    if (body == 3) return 3376.2 / 3396.19;
    if (body == 4) return 54364.0 / 60268.0;
    if (body == 6) return 24973.0 / 25559.0;
    if (body == 7) return 24341.0 / 24764.0;
    return 1.0;
}

// The globe's radii over its equatorial radius: the planets' oblate
// spheroids, and from the block the triaxial moons and small bodies (ids 9
// and up; Phobos 13 x 11.4 x 9.1 km, Haumea 1161 x 852 x 513 km).
vec3 body_axes(int body) {
    if (body >= 9) return vec3(1.0, max(bodies.drawn.shape.x, 0.05), max(bodies.drawn.shape.y, 0.05));
    return vec3(1.0, 1.0, polar_ratio(body));
}

// Disk-resolved photometry, in albedo-times-cosine units like Lambert.
// Airless regoliths (Moon, Mercury) barely limb-darken: Lunar-Lambert with
// McEwen's (1996) phase function L(alpha). Bodies with atmospheres follow
// Minnaert's law mu0^k mu^(k-1): Mars k~0.75 (dust haze), Venus' cloud deck
// and the giant planets k~0.8-0.9, which gives their visible limb darkening.
float photometry(int body, float mu0, float mu, float phase_degrees) {
    mu0 = max(mu0, 0.0);
    mu = max(mu, 0.05);
    if (body == 2 || body == 8) {
        float a = phase_degrees;
        float l = clamp(1.0 - 0.019 * a + 2.42e-4 * a * a - 1.46e-6 * a * a * a, 0.0, 1.0);
        return l * 2.0 * mu0 / (mu0 + mu) + (1.0 - l) * mu0;
    }
    float k = body == 3 ? 0.75 : (body == 5 ? 0.80 : (body == 6 || body == 7 ? 0.85 : 0.90));
    return pow(mu0, k) * pow(mu, k - 1.0);
}

// The oblate globe as a unit sphere in stretched coordinates; the miss
// distance form keeps it exact from far away (flights between planets).
float planet_intersection(vec3 camera, vec3 ray, vec3 axes) {
    vec3 origin = world_to_body(camera) / axes;
    vec3 direction = world_to_body(ray) / axes;
    float stretch = length(direction);
    direction /= stretch;
    float b = dot(origin, direction);
    vec3 miss = origin - direction * b;
    float discriminant = surface_radius * surface_radius - dot(miss, miss);
    if (discriminant < 0.0) return -1.0;
    float root = sqrt(discriminant);
    float near_hit = (-b - root) / stretch;
    return near_hit > 0.0 ? near_hit : (-b + root) / stretch;
}

vec3 planet_textured(vec3 normal, vec2 uv, vec2 planet_dx, vec2 planet_dy, vec3 sun, vec3 ray, int body) {
    // uv + wrap-folded gradients arrive precomputed in uniform control flow
    // at the call site: dFdx/dFdy inside the disc branch below would be
    // undefined at silhouette quads (non-uniform participation). textureGrad
    // needs no derivatives itself, so fetching here stays well-defined.
    // The ice giants are almost featureless: their maps' gradients are
    // below what BC1 blocks can carry and show as streaks and squares, so
    // Uranus is read four mips down and Neptune two.
    float soften = body == 6 ? 16.0 : (body == 7 ? 4.0 : 1.0);
    planet_dx *= soften;
    planet_dy *= soften;
    vec3 albedo = textureGrad(planet_texture, uv, planet_dx, planet_dy).rgb;
    // The maps are display-stretched photographs (Mercury's averages twice
    // its true reflectance): scale each to the body's real albedo, from
    // its geometric albedo p (NASA) and its photometric law, A = p (2k + 1)
    // / 2 for Minnaert's k (Lambert: 1.5 p), A = p for the Lommel-Seeliger
    // regolith of Mercury (as the Moon's map is scaled, stars_textured.frag).
    float map_mean = dot(map_whole_mean(planet_texture), vec3(0.2126, 0.7152, 0.0722));
    float true_albedo = body == 1 ? 0.538 * 1.4 : body == 2 ? 0.142 : body == 3 ? 0.170 * 1.25
        : body == 4 ? 0.499 * 1.4 : body == 5 ? 0.689 * 1.3 : body == 6 ? 0.488 * 1.35
        : body == 7 ? 0.442 * 1.35 : 0.12;
    albedo *= true_albedo / max(map_mean, 0.02);
    if (body == 6 || body == 7) {
        // The ice giants' true colours (Irwin et al. 2024, from Hubble STIS
        // and MUSE spectra): both pale greenish-blue, Neptune a little
        // bluer; Voyager's deep-blue Neptune was a contrast stretch. Keep
        // half the map's banding about that colour.
        vec3 mean = textureLod(planet_texture, uv, 12.0).rgb * (true_albedo / max(map_mean, 0.02));
        float shade = dot(albedo, vec3(0.2126, 0.7152, 0.0722)) / max(dot(mean, vec3(0.2126, 0.7152, 0.0722)), 1.0e-3);
        vec3 true_colour = body == 6 ? vec3(0.41, 0.63, 0.65) : vec3(0.31, 0.51, 0.67);
        true_colour *= true_albedo / dot(true_colour, vec3(0.2126, 0.7152, 0.0722));
        albedo = true_colour * mix(1.0, shade, 0.5);
    }
    if (body == 5) {
        // Venus' cloud deck in visible light shows a percent or two of
        // contrast (its markings are ultraviolet ones); the cloud map is
        // contrast-stretched. Keep a fifth of its structure about its mean.
        vec3 mean = textureLod(planet_texture, uv, 12.0).rgb * (true_albedo / max(map_mean, 0.02));
        albedo = mix(mean, albedo, 0.2);
    }

    // Solar response with a finite angular solar disk at the terminator.
    float sunlight = dot(normal, sun);
    float terminator_width = frame.celestial_sun_view.w;
    float day = smoothstep(-terminator_width, terminator_width, sunlight);
    float phase_degrees = degrees(acos(clamp(dot(sun, -ray), -1.0, 1.0)));
    float lit = photometry(body, sunlight, dot(normal, -ray), phase_degrees) * day;
    // Unit: a white Lambertian surface under a zenith Sun at 1 AU is 1, as
    // for the Earth: Jupiter gets 1/27 of it, Neptune 1/900. The camera's
    // exposure (metered) adapts, as Voyager's and Cassini's did.
    float solar_au = frame.celestial_distances.x * (6378.137 / 149597870.7);
    return albedo * lit / max(solar_au * solar_au, 1.0e-6);
}

// Solar granulation: convection cells ~1000 km across (2 x 10^3 around the
// limb's quarter) with dark lanes, ~13% contrast at disc centre (white
// light), fading toward the limb and when a cell is under two pixels.
float granulation(vec3 normal, float footprint) {
    vec3 p = normal * 700.0;
    vec3 cell = floor(p);
    float nearest = 8.0;
    float second = 8.0;
    for (int x = -1; x <= 1; ++x) for (int y = -1; y <= 1; ++y) for (int z = -1; z <= 1; ++z) {
        vec3 c = cell + vec3(x, y, z);
        vec3 jitter = fract(sin(vec3(dot(c, vec3(127.1, 311.7, 74.7)), dot(c, vec3(269.5, 183.3, 246.1)), dot(c, vec3(113.5, 271.9, 124.6)))) * 43758.5453);
        float d = length(c + jitter - p);
        if (d < nearest) { second = nearest; nearest = d; } else if (d < second) { second = d; }
    }
    float lane = smoothstep(0.0, 0.25, second - nearest);
    float resolved = 1.0 - smoothstep(0.25, 0.5, footprint * 700.0);
    return 1.0 + 0.13 * resolved * (lane - 0.75);
}

// Sunlight left at `point` (scene units from the drawn body's centre)
// after the bodies that can eclipse it (bodies.drawn.occluders: a moon's
// planet, or a planet's big moons whose shadows cross it).
float occluder_visibility(vec3 point, vec3 sun) {
    float visible = 1.0;
    for (int i = 0; i < 4; ++i) {
        vec4 occluder = bodies.drawn.occluders[i];
        if (occluder.w > 0.0) {
            visible *= eclipse_visibility(occluder.xyz - point, occluder.w, sun, frame.celestial_sun_view.w);
        }
    }
    return visible;
}

// The drawn body when it is one of the ids without a built-in branch (9 and
// up): the map (if resident) scaled to the true albedo and, when grey,
// tinted by the body's colour (its B-V); or the mean albedo and colour.
// Shaded by its photometric law, eclipsed by its planet or a planet's big
// moons (penumbra and annulus), and on the night side lit by its planet
// (planetshine). The Sun is emissive instead: its photosphere's radiance
// with wavelength-dependent limb darkening and granulation.
vec3 generic_body(vec3 normal, vec2 uv, vec2 planet_dx, vec2 planet_dy, vec3 sun, vec3 ray, vec3 point) {
    if (bodies.drawn.look.z > 0.5) {
        // 1 / (R_sun / AU)^2: the photosphere's mean radiance in sunlight
        // units (as stars_textured.frag's disc). Linear limb darkening
        // I(mu) = 1 - u (1 - mu) with u at ~610, 550, 465 nm (Neckel &
        // Labs 1994: 0.63, 0.70, 0.79), normalised to the disc mean 1 - u/3.
        const float mean_radiance = 46200.0;
        vec3 u = vec3(0.63, 0.70, 0.79);
        float mu = max(dot(normal, -ray), 0.0);
        vec3 limb = (1.0 - u * (1.0 - mu)) / (1.0 - u / 3.0);
        float footprint = max(length(fwidth(normal)), 1.0e-6);
        return mean_radiance * limb * mix(1.0, granulation(normal, footprint), mu);
    }
    float true_albedo = bodies.drawn.shape.z;
    vec3 tint = bodies.drawn.colour.rgb;
    vec3 albedo = tint * true_albedo;
    if (bodies.drawn.look.x > 0.5) {
        vec3 map = textureGrad(planet_texture, uv, planet_dx, planet_dy).rgb;
        vec3 whole = map_whole_mean(planet_texture);
        float map_mean = dot(whole, vec3(0.2126, 0.7152, 0.0722));
        albedo = map * (true_albedo / max(map_mean, 0.02));
        // A grey mosaic (most moons: single-filter or clear) takes the
        // body's colour from its B-V; a colour map (Io, Triton; balanced
        // to it in pipeline/body_maps.py) keeps its own.
        if (max(whole.r, max(whole.g, whole.b)) - min(whole.r, min(whole.g, whole.b)) < 0.01) {
            albedo = dot(albedo, vec3(0.2126, 0.7152, 0.0722)) * tint;
        }
    }
    float sunlight = dot(normal, sun);
    float terminator_width = frame.celestial_sun_view.w;
    float day = smoothstep(-terminator_width, terminator_width, sunlight);
    float phase_degrees = degrees(acos(clamp(dot(sun, -ray), -1.0, 1.0)));
    float lit;
    if (bodies.drawn.look.y > 0.0) {
        float reflectance = dot(albedo, vec3(0.2126, 0.7152, 0.0722));
        lit = icy_photometry(reflectance, -bodies.drawn.shape.w, bodies.drawn.look.y, bodies.drawn.colour.w,
            sunlight, dot(normal, -ray), phase_degrees) * day;
    } else {
        lit = body_photometry(bodies.drawn.shape.w, sunlight, dot(normal, -ray), phase_degrees) * day;
    }
    float visible = occluder_visibility(point, sun);
    float solar_au = frame.celestial_distances.x * (6378.137 / 149597870.7);
    vec3 radiance = albedo * lit * visible / max(solar_au * solar_au, 1.0e-6);
    // Planetshine: the planet's sunlit face (its whole-disc irradiance here)
    // on the side facing it, Lambertian; the night side of Io, Europa or
    // Titan is lit by Jupiter or Saturn as the Earth lights the Moon's.
    if (bodies.drawn.shine.w > 0.0) {
        float facing = max(dot(normal, bodies.drawn.shine.xyz), 0.0);
        radiance += albedo * bodies.drawn.shine_colour.rgb * (bodies.drawn.shine.w * facing);
    }
    return radiance;
}

// The Saturn ring alpha/colour, sampled as a flat annulus in the planet's
// equatorial plane (z = 0 in world space, pole at +Z). Returns RGBA; the
// alpha is zero when the ray misses the ring or the ring is behind the planet.
vec4 saturn_ring_colour(vec3 ray, vec3 camera, float planet_distance) {
    ray = world_to_body(ray);
    camera = world_to_body(camera);
    const float ring_inner = surface_radius * (74490.0 / 60268.0);
    const float ring_outer = surface_radius * (140600.0 / 60268.0);
    // Saturn's main rings are only tens of metres thick. At orbital display
    // scales, a plane is both more accurate and cheaper than the former slab.
    // Sampling coordinate + gradients in uniform control flow: the range gates
    // below diverge at the ring silhouette, where implicit LOD (and fresh
    // derivatives) would be undefined. u is radial (no wraparound), so no fold.
    float hit = abs(ray.z) < 1.0e-7 ? -1.0 : -camera.z / ray.z;
    vec3 ring_point = camera + ray * hit;
    float ring_radius = length(ring_point.xy);
    vec2 ring_uv = vec2((ring_radius - ring_inner) / (ring_outer - ring_inner), 0.5);
    vec2 ring_dx = dFdx(ring_uv);
    vec2 ring_dy = dFdy(ring_uv);
    if (abs(ray.z) < 1.0e-7) return vec4(0.0);
    if (hit <= 0.0 || (planet_distance > 0.0 && hit > planet_distance)) return vec4(0.0);
    vec3 point = ring_point;
    float radius = ring_radius;
    if (radius < ring_inner || radius > ring_outer) return vec4(0.0);
    vec4 ring = textureGrad(saturn_ring_texture, ring_uv, ring_dx, ring_dy);
    vec3 sun = normalize(world_to_body(frame.sun_direction.xyz));
    vec3 scaled_point = point / vec3(1.0, 1.0, 54364.0 / 60268.0);
    vec3 scaled_sun = normalize(sun / vec3(1.0, 1.0, 54364.0 / 60268.0));
    float projection = dot(scaled_point, scaled_sun);
    float miss = length(scaled_point - scaled_sun * projection) - surface_radius;
    float penumbra = max(length(point) * frame.celestial_sun_view.w, 1.0e-5);
    float visibility = projection < 0.0 ? smoothstep(-penumbra, penumbra, miss) : 1.0;
    // The texture (pipeline/saturn_rings.py): alpha the normal opacity from
    // Voyager 2's PPS occultation, rgb the particles' albedo and colour.
    // A layer of particles reflects like Lommel-Seeliger, mu0 / (mu0 + mu),
    // on the Sun's side; seen from the other side only the light diffusing
    // through it shows, mu0 / (mu - mu0) (e^-tau/mu - e^-tau/mu0): the thin
    // C ring and Cassini Division glow and the dense B ring goes dark, as
    // in Cassini's unlit-side views. Scaled so the B ring's I/F is ~0.55
    // at low phase (Cassini ISS), with a sphere's phase law.
    float mu0 = max(abs(sun.z), 1.0e-3);
    float mu = max(abs(ray.z), 0.02);
    float tau = -log(max(1.0 - ring.a, 0.005));
    float phase = acos(clamp(dot(sun, -ray), -1.0, 1.0));
    float phase_law = 0.85 * (sin(phase) + (3.14159265 - phase) * cos(phase)) / 3.14159265 + 0.15;
    bool lit_side = (sun.z > 0.0) == (camera.z > 0.0);
    float layer;
    if (lit_side) {
        layer = mu0 / (mu0 + mu) * (1.0 - exp(-tau * (1.0 / mu0 + 1.0 / mu)));
    } else if (abs(mu - mu0) > 1.0e-3) {
        layer = mu0 / (mu - mu0) * (exp(-tau / mu) - exp(-tau / mu0));
    } else {
        layer = tau / mu * exp(-tau / mu);
    }
    vec3 reflectance = ring.rgb * (1.83 * phase_law * max(layer, 0.0)) * visibility;
    float opacity = 1.0 - exp(-tau / mu);
    float edge = smoothstep(ring_inner, ring_inner + 0.001, radius)
        * (1.0 - smoothstep(ring_outer - 0.001, ring_outer, radius));
    float solar_au = frame.celestial_distances.x * (6378.137 / 149597870.7);
    // Composited as mix(behind, colour, opacity): colour * opacity is the
    // layer's own light.
    return vec4(reflectance / max(opacity, 1.0e-3) / max(solar_au * solar_au, 1.0e-6), opacity * edge);
}

// Sunlight left at a point of Saturn's globe (body frame) after the rings:
// the slant path through the ring plane toward the Sun.
float ring_shadow(vec3 point) {
    const float ring_inner = surface_radius * (74490.0 / 60268.0);
    const float ring_outer = surface_radius * (140600.0 / 60268.0);
    vec3 sun = normalize(world_to_body(frame.sun_direction.xyz));
    if (abs(sun.z) < 1.0e-5) return 1.0;
    float t = -point.z / sun.z;
    if (t <= 0.0) return 1.0;
    float radius = length(point.xy + sun.xy * t);
    if (radius < ring_inner || radius > ring_outer) return 1.0;
    float alpha = textureLod(saturn_ring_texture, vec2((radius - ring_inner) / (ring_outer - ring_inner), 0.5), 0.0).a;
    return pow(max(1.0 - alpha, 0.0), 1.0 / max(abs(sun.z), 0.02));
}

// A thin haze around the drawn body (bodies.drawn.haze; Pluto's): single
// scattering of sunlight in an exponential layer, in I/F units like the
// surface (a thin layer: I/F = tau P / 4, P averaging 1 over the sphere,
// Henyey-Greenstein). Closed form, no march: a ray past the limb crosses
// the column tau0 exp(-h/H) sqrt(2 pi r / H) about its closest point (the
// grazing Chapman column), lit unless that point is in the globe's
// shadow; a ray to the surface crosses tau0 / (mu + sqrt(H / 2 pi R)), lit
// where the ground below is or the haze above it still sees the Sun.
// Blue: optical depth as wavelength^-2 at 610, 550, 465 nm (its ~10 nm
// monomers). rgb light, a the transmittance along the ray.
vec4 haze(vec3 camera, vec3 ray, vec3 sun, float surface_t, vec3 surface_normal) {
    vec4 h = bodies.drawn.haze;
    float radius = surface_radius;
    float scale = radius * h.y;
    float top = radius * h.z;
    float b = dot(camera, ray);
    vec3 closest = camera - ray * b;
    float r_min = length(closest);
    if (r_min >= radius + top) return vec4(0.0, 0.0, 0.0, 1.0);
    vec3 spectral = vec3(pow(550.0 / 610.0, 2.0), 1.0, pow(550.0 / 465.0, 2.0));
    float grazing = sqrt(6.28318530718 * radius / scale);
    float column;
    float lit;
    float sun_path;
    if (surface_t > 0.0) {
        float mu = max(dot(surface_normal, -ray), 0.0);
        float mu0 = dot(surface_normal, sun);
        column = h.x / (mu + 1.0 / grazing);
        // Haze z above the ground still sees the Sun to mu0 = -sqrt(2z/R):
        // over the night side, the lit share of the column is
        // exp(-mu0^2 R / 2H) (twilight).
        lit = mu0 >= 0.0 ? 1.0 : exp(-mu0 * mu0 / (2.0 * h.y));
        sun_path = h.x / (max(mu0, 0.0) + 1.0 / grazing);
    } else {
        // The ray must pass its closest point ahead of the camera.
        if (-b <= 0.0) return vec4(0.0, 0.0, 0.0, 1.0);
        float height = r_min - radius;
        float fade = 1.0 - smoothstep(0.7 * top, top, height);
        float local = h.x * exp(-height / scale) * fade;
        column = local * grazing;
        // The lit share of the column: the density along the ray falls as
        // a Gaussian of width sqrt(r H) about the closest point; four
        // Gauss-Hermite nodes (past the limb the far half can be sunlit
        // while the closest point is in the globe's shadow).
        float spread = sqrt(2.0 * r_min * scale);
        lit = 0.0;
        for (int i = 0; i < 4; ++i) {
            float x = i < 2 ? (i == 0 ? -2.3344 : -0.7420) : (i == 2 ? 0.7420 : 2.3344);
            float w = (i == 0 || i == 3) ? 0.0459 : 0.4541;
            vec3 p = closest + ray * (x * spread);
            float along_p = dot(p, sun);
            float miss_p = length(p - sun * along_p);
            lit += w * (along_p > 0.0 ? 1.0 : smoothstep(radius, radius + scale, miss_p));
        }
        float along = dot(closest, sun);
        float mu0 = along / max(r_min, 1.0e-6);
        sun_path = local / (max(mu0, 0.0) + 1.0 / grazing);
    }
    float g = h.w;
    float cos_scatter = dot(ray, sun);
    float phase = (1.0 - g * g) / pow(1.0 + g * g - 2.0 * g * cos_scatter, 1.5);
    vec3 depth = spectral * column;
    float solar_au = frame.celestial_distances.x * (6378.137 / 149597870.7);
    // Self-extinction about half the path; sunlight dimmed on its way in.
    vec3 radiance = depth * (phase / 4.0) * lit * exp(-0.5 * depth - spectral * sun_path)
        / max(solar_au * solar_au, 1.0e-6);
    return vec4(radiance, exp(-column));
}

vec4 meter_or_image(vec3 premultiplied, float alpha) {
    if (METER_MODE != 0) {
        float luminance = dot(min(premultiplied, vec3(30000.0)), vec3(0.2126, 0.7152, 0.0722));
        return vec4(luminance, luminance, 0.0, alpha);
    }
    return vec4(premultiplied * frame.camera_position_distance.w, alpha);
}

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
    vec3 sun = normalize(frame.sun_direction.xyz);
    // The atmosphere discard must NOT gate the planet/ring path: Saturn's ring
    // extends well beyond the atmosphere sphere, so a ray to the ring would be
    // discarded here before the ring is ever drawn. It is enforced only on the
    // Earth material below.
    float atmosphere_distance = sphere_intersection(camera, ray, atmosphere_radius);
    float earth_distance = sphere_intersection(camera, ray, surface_radius);

    // Switchable body: `sun_direction.w` carries the integer body id
    // (0 Earth, 1 Jupiter, 2 Mercury, 3 Mars, 4 Saturn, 5 Venus, 6 Uranus,
    // 7 Neptune, 8 Moon).
    int body = int(frame.sun_direction.w + 0.5);
    float pixel_angle = max(length(dFdx(ray)), length(dFdy(ray)));
    if (body >= 1) {
        vec3 axes = body_axes(body);
        float body_distance = planet_intersection(camera, ray, axes);
        vec3 colour = vec3(0.0);
        float alpha = 0.0;
        // Equirect UV + wrap-folded gradients in uniform control flow (this
        // `body >= 1` branch is push-constant-uniform). body_distance is
        // garbage off-disc, but derivatives only need uniform participation,
        // not valid values; the hit branch below diverges at the limb.
        vec3 raw_normal = normalize(world_to_body(camera + ray * body_distance));
        float raw_lon = atan(raw_normal.y, raw_normal.x);
        vec2 planet_uv = vec2(0.5 + raw_lon / 6.28318530718,
            0.5 - asin(clamp(raw_normal.z, -1.0, 1.0)) / 3.14159265359);
        vec2 planet_dx = dFdx(planet_uv);
        vec2 planet_dy = dFdy(planet_uv);
        planet_dx.x -= floor(planet_dx.x + 0.5);
        planet_dy.x -= floor(planet_dy.x + 0.5);
        if (body_distance > 0.0) {
            vec3 body_point = world_to_body(camera + ray * body_distance);
            vec3 body_normal = normalize(body_to_world(body_point / (axes * axes)));
            vec3 surface = camera + ray * body_distance;
            if (body >= 9) {
                colour = generic_body(body_normal, planet_uv, planet_dx, planet_dy, sun, ray, surface);
            } else {
                // The planets: the shadows of their moons (Io's on Jupiter,
                // Titan's on Saturn) and, for the Moon, the Earth's shadow
                // and earthshine.
                colour = planet_textured(body_normal, planet_uv, planet_dx, planet_dy, sun, ray, body)
                    * occluder_visibility(surface, sun);
                if (bodies.drawn.shine.w > 0.0) {
                    vec3 albedo = textureGrad(planet_texture, planet_uv, planet_dx, planet_dy).rgb;
                    float map_mean = dot(map_whole_mean(planet_texture), vec3(0.2126, 0.7152, 0.0722));
                    colour += albedo * (0.12 / max(map_mean, 0.02)) * bodies.drawn.shine_colour.rgb
                        * (bodies.drawn.shine.w * max(dot(body_normal, bodies.drawn.shine.xyz), 0.0));
                }
            }
            if (body == 4) colour *= ring_shadow(body_point);
            // Moons crossing the disc (Io in front of Jupiter beside its
            // shadow), nearer than the globe.
            colour = bodies_in_front(colour, ray, pixel_angle, body_distance);
            alpha = 1.0;
        }
        // Saturn's ring composites over the planet (and shows alone where the
        // disk is absent), with correct front/back occlusion against the globe.
        if (body == 4) {
            vec4 ring = saturn_ring_colour(ray, camera, body_distance);
            if (ring.a > 0.0) {
                if (alpha > 0.0) {
                    colour = mix(colour, ring.rgb, ring.a);
                } else {
                    colour = ring.rgb;
                    alpha = ring.a;
                }
            }
        }
        // Pluto's haze, over the globe and beyond its limb: its light adds,
        // and it dims the surface and stars behind it a little.
        if (body >= 9 && bodies.drawn.haze.x > 0.0) {
            vec3 hit_normal = alpha > 0.0 ? normalize(camera + ray * body_distance) : vec3(0.0, 0.0, 1.0);
            vec4 layer = haze(camera, ray, sun, alpha > 0.0 ? body_distance : -1.0, hit_normal);
            float behind = (1.0 - alpha) * layer.a;
            vec3 premultiplied = colour * alpha * layer.a + layer.rgb;
            float covered = 1.0 - behind;
            if (covered <= 0.0 && dot(layer.rgb, vec3(1.0)) <= 0.0) {
                discard;
            }
            out_color = meter_or_image(premultiplied, max(covered, 1.0e-6));
            out_transmittance = vec4(vec3(behind), 1.0);
            return;
        }
        if (alpha <= 0.0) {
            discard;
        }
        out_color = meter_or_image(colour * alpha, alpha);
        out_transmittance = vec4(vec3(1.0 - alpha), 1.0);
        return;
    }

    // sunlight + fwidth in uniform control flow: the atmosphere discard and
    // the earth_distance branch both diverge at silhouettes, where fresh
    // derivatives would be undefined. Off-disc values are unused except as
    // derivative donors.
    vec3 earth_point = camera + ray * earth_distance;
    vec3 earth_normal = normalize(earth_point);
    float sunlight = dot(earth_normal, sun);
    float horizon_width = max(fwidth(sunlight), 1.0e-4);
    // Earth-only: a ray that misses the atmosphere is outside the Earth disc.
    if (atmosphere_distance < 0.0) {
        discard;
    }
    vec3 colour = vec3(0.0);
    float alpha = 0.0;
    if (earth_distance > 0.0) {
        vec3 point = earth_point;
        vec3 normal = earth_normal;
        float daylight = max(sunlight, 0.0);
        float direct_day = smoothstep(-horizon_width, horizon_width, sunlight);
        float night_visibility = 1.0 - smoothstep(civil_twilight_sine, 0.0, sunlight);
        vec3 day = mix(vec3(0.035, 0.12, 0.20), vec3(0.20, 0.34, 0.15), normal.z * 0.5 + 0.5);
        vec3 night = vec3(0.003, 0.007, 0.015);
        night *= 0.70;
        float city_pattern = step(0.997, hash21(floor(normal.xy * 400.0)));
        night += city_pattern * vec3(1.0, 0.48, 0.12) * night_visibility;
        vec3 half_vector = normalize(sun - ray);
        float fresnel = pow(1.0 - max(dot(normal, -ray), 0.0), 5.0);
        float water_glint = pow(max(dot(normal, half_vector), 0.0), 220.0) * fresnel;
        colour = day * (0.18 + 0.82 * daylight) * direct_day + night * night_visibility;
        colour += water_glint * direct_day * vec3(0.55, 0.78, 1.0);
        // Same 7% albedo floor as the other bodies.
        float planet_day = smoothstep(-0.23, 0.23, sunlight);
        colour += day * 0.07 * (1.0 - planet_day);

        // A cheap analytical cloud shell is retained until density and normal
        // tiles are available. It stays spatially stable at idle frame rates.
        float cloud_distance = sphere_intersection(camera, ray, cloud_radius);
        if (cloud_distance > 0.0 && cloud_distance < earth_distance) {
            vec3 cloud_normal = normalize(camera + ray * cloud_distance);
            float cloud_noise = hash21(floor(cloud_normal.xy * 180.0));
            float cloud_alpha = smoothstep(0.82, 0.98, cloud_noise) * 0.45;
            float cloud_daylight = smoothstep(civil_twilight_sine, 0.0, dot(cloud_normal, sun));
            vec3 cloud_colour = vec3(0.72, 0.78, 0.84)
                * (0.25 + 0.75 * max(dot(cloud_normal, sun), 0.0))
                * mix(0.05, 1.0, cloud_daylight);
            colour = mix(colour, cloud_colour, cloud_alpha * mix(0.16, 1.0, cloud_daylight));
        }
        alpha = 1.0;
    } else {
        vec3 atmosphere_point = camera + ray * atmosphere_distance;
        vec3 atmosphere_normal = normalize(atmosphere_point);
        float edge = clamp(1.0 - dot(atmosphere_normal, -ray), 0.0, 1.0);
        float daylight = smoothstep(civil_twilight_sine, 0.0, dot(atmosphere_normal, sun));
        alpha = pow(edge, 2.5) * (0.02 + 0.40 * daylight);
        colour = vec3(0.08, 0.28, 0.72) * alpha;
    }

    out_color = meter_or_image(colour * 0.75 * alpha, alpha);
    out_transmittance = vec4(vec3(1.0 - alpha), 1.0);
}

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
// Binding 11 holds the albedo of the globe this draw is for (each has its own
// set), 13 its relief (Mars's, from MOLA; unit normals, east and north).
layout(set = 0, binding = 11) uniform sampler2D planet_texture;
layout(set = 0, binding = 13) uniform sampler2D planet_relief;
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

// The oblate globe as a unit sphere in stretched coordinates; the miss
// distance form keeps it exact from far away (flights between planets).
// `edge`: how far outside the limb the ray passes (negative inside). A ray
// that misses gives its closest point, so a pixel the limb crosses still
// has a surface to shade and map gradients stay smooth across the edge.
float planet_intersection(vec3 camera, vec3 ray, vec3 axes, out float edge) {
    vec3 origin = world_to_body(camera) / axes;
    vec3 direction = world_to_body(ray) / axes;
    float stretch = length(direction);
    direction /= stretch;
    float b = dot(origin, direction);
    vec3 miss = origin - direction * b;
    edge = length(miss) - surface_radius;
    float root = sqrt(max(surface_radius * surface_radius - dot(miss, miss), 0.0));
    float near_hit = (-b - root) / stretch;
    return near_hit > 0.0 ? near_hit : (-b + root) / stretch;
}

// The surface normal with the body's relief on it (slopes east and north of
// the globe's own normal, true to scale), in the world frame.
vec3 relief_normal(vec3 normal, vec2 uv, vec2 planet_dx, vec2 planet_dy) {
    vec3 up = world_to_body(normal);
    vec3 east = vec3(-up.y, up.x, 0.0) / max(length(up.xy), 1.0e-4);
    vec3 north = cross(up, east);
    vec2 slope = textureGrad(planet_relief, uv, planet_dx, planet_dy).rg * 2.0 - 1.0;
    return normalize(body_to_world(east * slope.x + north * slope.y + up * sqrt(max(1.0 - dot(slope, slope), 0.04))));
}

// Jupiter from close by (a low orbit), where a pixel of its map (27 km) covers
// several of the screen: finer cloud between the map's pixels, which no global
// map has. It is the map's own turbulence at a quarter of its size (the
// folded filaments of 35 to 55 degrees north). The map's hue comes from its
// next levels: a compressed texture's colour steps show at this size. Nothing
// changes where a pixel covers a texel.
vec3 near_jupiter(vec3 colour, vec2 uv, vec2 planet_dx, vec2 planet_dy) {
    const vec3 luma = vec3(0.2126, 0.7152, 0.0722);
    const float times = 4.0;
    vec2 size = vec2(textureSize(planet_texture, 0));
    float texels = sqrt(length(planet_dx * size) * length(planet_dy * size));
    float near = 1.0 - smoothstep(0.35, 0.8, texels);
    if (near <= 0.0) return colour;
    vec3 soft = textureLod(planet_texture, uv, 2.0).rgb;
    colour = mix(colour, soft * (dot(colour, luma) / max(dot(soft, luma), 1.0e-3)), near);
    // The strip runs there and back; a second one, half a strip on and
    // elsewhere round the planet, takes over where the first turns.
    float row = uv.y * times / 0.111;
    float detail = 0.0;
    for (int strip = 0; strip < 2; ++strip) {
        float fold = abs(fract(0.5 * row + 0.25 * float(strip)) * 2.0 - 1.0);
        vec2 at = vec2(uv.x * times + 0.37 * float(strip), 0.194 + 0.111 * fold);
        float fine = dot(textureGrad(planet_texture, at, planet_dx * times, planet_dy * times).rgb, luma);
        float mean = dot(textureLod(planet_texture, at, 5.0).rgb, luma);
        float weight = smoothstep(0.0, 1.0, 1.0 - abs(2.0 * fold - 1.0));
        detail += weight * (fine / max(mean, 1.0e-3) - 1.0);
    }
    return colour * (1.0 + near * 0.8 * detail);
}

vec3 planet_textured(vec3 normal, vec2 uv, vec2 planet_dx, vec2 planet_dy, vec3 sun, vec3 ray, int body) {
    // uv + wrap-folded gradients arrive precomputed in uniform control flow
    // at the call site: dFdx/dFdy inside the disc branch below would be
    // undefined at silhouette quads (non-uniform participation). textureGrad
    // needs no derivatives itself, so fetching here stays well-defined.
    // The maps are photographs, stretched and tinted for display: each is
    // scaled, channel by channel, to the planet's measured mean reflectance
    // (body.rs `reflectance`), so its picture has the true colour and level
    // and the map only says how that varies over the globe.
    vec3 measured = bodies.drawn.colour.rgb * bodies.drawn.shape.z;
    vec3 balance = measured / max(map_whole_mean(planet_texture), vec3(0.004));
    vec3 albedo = textureGrad(planet_texture, uv, planet_dx, planet_dy).rgb;
    if (body == 1) albedo = near_jupiter(albedo, uv, planet_dx, planet_dy);
    albedo *= balance;
    if (bodies.drawn.look.x < 0.5) albedo = measured;
    // Venus' cloud deck in visible light shows a percent or two of contrast
    // (its markings are ultraviolet ones); the cloud map is
    // contrast-stretched. Keep a fifth of its structure about its mean.
    if (body == 5) albedo = mix(measured, albedo, 0.2);

    // Solar response with a finite angular solar disk at the terminator.
    float sunlight = dot(normal, sun);
    float terminator_width = frame.celestial_sun_view.w;
    float day = smoothstep(-terminator_width, terminator_width, sunlight);
    if (bodies.drawn.look.w > 0.5) sunlight = dot(relief_normal(normal, uv, planet_dx, planet_dy), sun);
    float phase_degrees = degrees(acos(clamp(dot(sun, -ray), -1.0, 1.0)));
    vec3 lit = limb_photometry(bodies.drawn.limb.rgb, sunlight, dot(normal, -ray), phase_degrees) * day;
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
    if (bodies.drawn.look.w > 0.5) sunlight = dot(relief_normal(normal, uv, planet_dx, planet_dy), sun);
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

// Saturn's rings around the drawn globe: premultiplied light and opacity
// (bodies.glsl `ring_layer`), and the distance along the ray.
vec4 saturn_rings(vec3 ray, vec3 camera, float pixel_angle, out float ring_distance) {
    vec3 origin = world_to_body(camera);
    vec3 direction = world_to_body(ray);
    ring_distance = abs(direction.z) < 1.0e-7 ? -1.0 : -origin.z / direction.z;
    float solar_au = frame.celestial_distances.x * (6378.137 / 149597870.7);
    return ring_layer(saturn_ring_texture, origin, direction, normalize(world_to_body(frame.sun_direction.xyz)),
        surface_radius, -1.0, solar_au, 54364.0 / 60268.0, pixel_angle);
}

// Where the sunlight that reaches a point of Saturn's globe (body frame)
// crosses the ring plane: distance from the axis (scene units), and how far
// before the point (<= 0: it does not cross).
vec2 ring_crossing(vec3 point, vec3 sun) {
    float t = -point.z / (abs(sun.z) < 1.0e-5 ? 1.0e-5 : sun.z);
    return vec2(length(point.xy + sun.xy * t), t);
}

// Sunlight left there after the rings: the slant path through them, blurred
// by the Sun's own width and over the pixel (`reach`, in ring radius).
float ring_shadow(vec2 crossing, float reach, vec3 sun) {
    const float ring_inner = surface_radius * (74490.0 / 60268.0);
    const float ring_outer = surface_radius * (140600.0 / 60268.0);
    if (crossing.y <= 0.0 || abs(sun.z) < 1.0e-5) return 1.0;
    float blur = max(max(reach, 2.0 * frame.celestial_sun_view.w * crossing.y / abs(sun.z)), 1.0e-6);
    float coverage = clamp((min(crossing.x + 0.5 * blur, ring_outer) - max(crossing.x - 0.5 * blur, ring_inner)) / blur, 0.0, 1.0);
    if (coverage <= 0.0) return 1.0;
    float share = (clamp(crossing.x, ring_inner, ring_outer) - ring_inner) / (ring_outer - ring_inner);
    float alpha = textureLod(saturn_ring_texture, vec2(share, 0.5), ring_lod(saturn_ring_texture, blur / (ring_outer - ring_inner))).a;
    return mix(1.0, pow(max(1.0 - alpha, 0.0), 1.0 / max(abs(sun.z), 0.02)), coverage);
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
// monomers). rgb light, a the transmittance along the ray. In the body's
// frame stretched to a sphere, so the layer follows a flattened globe.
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
        float height = max(r_min - radius, 0.0);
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

// A haze too deep to see through (Titan's), as the whole visible body: its
// ground never shows. Marched from the top of the haze down to where it has
// become opaque, each step lit as the limb law lights a globe there: at the
// disc's centre that is the haze just above the ground, at the edge some
// 200 km higher, and past the edge it thins into a bluish outer layer.
// Sunlight scattered only once goes mostly forward: the bright ring Cassini
// saw around Titan with the Sun behind it.
vec4 deep_haze(vec3 camera, vec3 ray, vec3 sun) {
    vec4 h = bodies.drawn.haze;
    float scale = surface_radius * h.y;
    float top = surface_radius * (1.0 + h.z);
    float b = dot(camera, ray);
    vec3 closest = camera - ray * b;
    float r_min = length(closest);
    if (-b <= 0.0 || r_min >= top) return vec4(0.0, 0.0, 0.0, 1.0);
    // Along the ray from its closest point: in at the top, out at the top or
    // on the ground.
    float begin = -sqrt(top * top - r_min * r_min);
    float end = r_min < surface_radius ? -sqrt(surface_radius * surface_radius - r_min * r_min) : -begin;
    const int steps = 28;
    float stride = (end - begin) / float(steps);
    float grazing = sqrt(6.28318530718 / h.y);
    float dip = sqrt(2.0 * h.y);
    float g = h.w;
    float phase = (1.0 - g * g) / pow(1.0 + g * g - 2.0 * g * dot(ray, sun), 1.5)
        - (1.0 - g * g) / pow(1.0 + g * g + 2.0 * g, 1.5);
    vec3 globe = bodies.drawn.colour.rgb * bodies.drawn.shape.z;
    vec3 thin = vec3(0.72, 0.95, 1.7) * dot(globe, vec3(0.2126, 0.7152, 0.0722));
    vec3 light = vec3(0.0);
    float through = 1.0;
    for (int i = 0; i < steps && through > 0.003; ++i) {
        vec3 p = closest + ray * (begin + (float(i) + 0.5) * stride);
        float r = length(p);
        float height = r - surface_radius;
        float vertical = h.x * exp(-height / scale) * (1.0 - smoothstep(0.7, 1.0, height / (surface_radius * h.z)));
        float kept = exp(-vertical / scale * stride);
        vec3 up = p / r;
        float mu0 = dot(up, sun);
        // Scattered many times: no sharp terminator, the light fades out over
        // the dip of the horizon seen from a scale height up (10 degrees).
        float soft = 0.5 * (mu0 + sqrt(mu0 * mu0 + 0.5 * dip * dip)) * smoothstep(-1.6 * dip, 0.5 * dip, mu0);
        vec3 many = mix(thin, globe, smoothstep(0.004, 0.06, vertical))
            * limb_photometry(bodies.drawn.limb.rgb, soft, dot(up, -ray), 0.0);
        // Scattered once: what the haze (and the ground) toward the Sun lets by.
        float lowest = mu0 >= 0.0 ? r : r * sqrt(max(1.0 - mu0 * mu0, 0.0));
        float sunward = mu0 >= 0.0 ? vertical / (mu0 + 1.0 / grazing)
            : (lowest <= surface_radius ? 1.0e3 : h.x * exp(-(lowest - surface_radius) / scale) * grazing);
        vec3 once = mix(vec3(0.85, 0.95, 1.1), bodies.drawn.colour.rgb, 0.6) * (0.25 * phase * exp(-0.5 * sunward));
        light += (many + once) * (through * (1.0 - kept));
        through *= kept;
    }
    if (r_min < surface_radius) {
        light /= max(1.0 - through, 0.05);
        through = 0.0;
    }
    float solar_au = frame.celestial_distances.x * (6378.137 / 149597870.7);
    return vec4(light / max(solar_au * solar_au, 1.0e-6), through);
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
        float edge;
        float body_distance = planet_intersection(camera, ray, axes, edge);
        // How much of the pixel the globe covers: its limb is a sharp edge.
        float edge_width = max(length(vec2(dFdx(edge), dFdy(edge))), 1.0e-9);
        float globe_coverage = body_distance > 0.0 ? clamp(0.5 - edge / edge_width, 0.0, 1.0) : 0.0;
        vec3 colour = vec3(0.0);
        float alpha = 0.0;
        // Equirect UV + wrap-folded gradients in uniform control flow (this
        // `body >= 1` branch is push-constant-uniform); the hit branch below
        // diverges at the limb.
        vec3 raw_normal = normalize(world_to_body(camera + ray * body_distance));
        float raw_lon = atan(raw_normal.y, raw_normal.x);
        vec2 planet_uv = vec2(0.5 + raw_lon / 6.28318530718,
            0.5 - asin(clamp(raw_normal.z, -1.0, 1.0)) / 3.14159265359);
        vec2 planet_dx = dFdx(planet_uv);
        vec2 planet_dy = dFdy(planet_uv);
        planet_dx.x -= floor(planet_dx.x + 0.5);
        planet_dy.x -= floor(planet_dy.x + 0.5);
        vec3 sun_in_body = normalize(world_to_body(sun));
        vec2 crossing = vec2(0.0);
        float crossing_reach = 0.0;
        if (body == 4) {
            crossing = ring_crossing(world_to_body(camera + ray * body_distance), sun_in_body);
            crossing_reach = length(vec2(dFdx(crossing.x), dFdy(crossing.x)));
        }
        if (globe_coverage > 0.0) {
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
            if (body == 4) colour *= ring_shadow(crossing, crossing_reach, sun_in_body);
            // Moons crossing the disc (Io in front of Jupiter beside its
            // shadow), nearer than the globe.
            colour = bodies_in_front(colour, ray, pixel_angle, body_distance);
            alpha = globe_coverage;
        }
        // Saturn's ring composites over the planet (and shows alone where the
        // disk is absent), with correct front/back occlusion against the globe.
        if (body == 4) {
            float ring_distance;
            vec4 ring = saturn_rings(ray, camera, pixel_angle, ring_distance);
            if (ring.a > 0.0) {
                bool in_front = alpha <= 0.0 || ring_distance < body_distance;
                vec3 light = in_front ? ring.rgb + colour * alpha * (1.0 - ring.a) : colour * alpha + ring.rgb * (1.0 - alpha);
                alpha += ring.a * (1.0 - alpha);
                colour = light / alpha;
            }
        }
        // The haze of an atmosphere, over the globe and beyond its limb: its
        // light adds, and it dims the surface and stars behind it a little.
        if (bodies.drawn.haze.x > 0.0) {
            vec3 round_camera = world_to_body(camera) / axes;
            vec3 round_ray = normalize(world_to_body(ray) / axes);
            vec4 beyond = vec4(0.0, 0.0, 0.0, 1.0);
            vec4 over = vec4(0.0, 0.0, 0.0, 1.0);
            if (bodies.drawn.haze.x > 1.0) {
                // The eclipses of its planet reach the haze as the ground.
                beyond = deep_haze(round_camera, round_ray, sun_in_body);
                beyond.rgb *= occluder_visibility(camera + ray * body_distance, sun);
                alpha = 0.0;
            } else {
                if (alpha < 1.0) beyond = haze(round_camera, round_ray, sun_in_body, -1.0, vec3(0.0, 0.0, 1.0));
                if (alpha > 0.0) {
                    vec3 hit_normal = normalize(world_to_body(camera + ray * body_distance) / axes);
                    over = haze(round_camera, round_ray, sun_in_body, body_distance, hit_normal);
                }
            }
            // The limb pixel: part globe under haze, part haze over the sky.
            vec3 light = alpha * (colour * over.a + over.rgb) + (1.0 - alpha) * beyond.rgb;
            float behind = (1.0 - alpha) * beyond.a;
            float covered = 1.0 - behind;
            if (covered <= 0.0 && dot(light, vec3(1.0)) <= 0.0) {
                discard;
            }
            out_color = meter_or_image(light, max(covered, 1.0e-6));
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

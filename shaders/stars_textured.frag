#version 460

layout(location = 0) noperspective in vec2 in_uv;
layout(location = 0) out vec4 out_color;

// The raw BGRA8 payload is copied directly into a B8G8R8A8_SRGB image, so this
// sampler returns linear scene values. The procedural shader remains separate
// when the optional production panorama is absent.
layout(set = 0, binding = 0) uniform sampler2D star_panorama;
layout(set = 0, binding = 10) uniform sampler2D moon_albedo;
// LOLA unit normals (east, north as 0.5 + 0.5 n; BC5) and heights (BC4,
// moon_body.glsl); 1x1 flat / zero when not installed.
layout(set = 0, binding = 21) uniform sampler2D moon_relief;
layout(set = 0, binding = 22) uniform sampler2D moon_height;
// The companion globe's map (the planet a moon circles; vulkan.rs
// PinnedPlanetTextures) and Saturn's ring strip (resident when Saturn is
// drawn or is the companion).
layout(set = 0, binding = 12) uniform sampler2D companion_texture;
layout(set = 0, binding = 15) uniform sampler2D ring_texture;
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
    // Per-frame precomputed celestial geometry (see ShaderFrame): camera-space
    // body directions plus apparent radii. moon_body_x.w / moon_body_y.w carry
    // the sidereal sine/cosine pair and moon_body_z.w the sun-gate threshold.
    vec4 celestial_sun_view;
    vec4 celestial_moon_view;
    vec4 material_state;
} frame;

const float inv_two_pi = 0.15915494309189535;
const float inv_pi = 0.3183098861837907;
const float scene_earth_radius = 0.78;

#include "moon_body.glsl"
#include "bodies.glsl"
#include "refraction.glsl"

vec2 spherical_uv(vec3 direction) {
    return vec2(
        fract(0.5 - atan(direction.y, direction.x) * inv_two_pi),
        clamp(0.5 - asin(clamp(direction.z, -1.0, 1.0)) * inv_pi, 0.0, 1.0));
}

vec3 asset_to_equator_of_date(vec3 direction) {
    // The world frame is Earth-fixed for every body (the Sun and Moon
    // directions live in it), so only Earth's rotation and precession are
    // undone; the angle pair is precomputed once per frame on the CPU. An
    // earlier (-x, y, z) flip mirrored the sky: at the 2026-08-23 conjunction
    // it put Regulus 156 degrees from the Sun instead of 0.5.
    float sine = frame.moon_body_x.w;
    float cosine = frame.moon_body_y.w;
    return vec3(
        cosine * direction.x - sine * direction.y,
        sine * direction.x + cosine * direction.y,
        direction.z);
}

vec3 stable_perpendicular(vec3 direction) {
    vec3 reference = abs(direction.z) < 0.95 ? vec3(0.0, 0.0, 1.0) : vec3(0.0, 1.0, 0.0);
    return normalize(cross(reference, direction));
}

// Daylight gate for the sky over Earth. Stars and the Milky Way are recorded
// only at a night exposure: with the Sun up over the camera's nadir horizon,
// the sunlit ground sets a short exposure and the sky is black (footage of
// every daylit ISS view). The gate is 1 at or below 20 degrees of solar
// depression under the nadir, 0 at or above 5 degrees (vulkan.rs mirrors it).
float sky_daylight_gate(vec3 camera, vec3 sun) {
    float t = clamp((dot(normalize(camera), normalize(sun)) + 0.0872) / -0.2548, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// Rayleigh extinction of the sky seen across the limb (see stars_points.vert).
vec3 limb_transmission(vec3 camera, vec3 ray) {
    if (dot(camera, ray) >= 0.0) return vec3(1.0);
    float impact = length(cross(camera, ray));
    if (impact <= scene_earth_radius) return vec3(1.0);
    float altitude_km = (impact - scene_earth_radius) / scene_earth_radius * 6371.0;
    float column = 34.3 * exp(-altitude_km / 8.5);
    return exp(-vec3(0.050, 0.097, 0.216) * column);
}

// Far from the Earth the sky is not gated by the ground's daylight but by
// the exposure itself: the camera records stars only at a night exposure
// (EV 6-12 and up, vulkan.rs mirrors it for the catalogue stars), so the
// sky beside a sunlit Moon is black, as in every Artemis II frame.
float sky_gate(vec3 camera, vec3 sun, float exposure) {
    float near_earth = sky_daylight_gate(camera, sun);
    float by_exposure = smoothstep(6.0, 12.0, log2(max(exposure, 1.0e-6)));
    float away = smoothstep(3.0, 6.0, length(camera) / scene_earth_radius);
    return mix(near_earth, by_exposure, away);
}

float moon_height_km(vec2 uv, float lod) {
    return textureLod(moon_height, uv, lod).r * MOON_HEIGHT_RANGE_KM + MOON_HEIGHT_BASE_KM;
}

// Share of the Sun's disc a point of the Moon sees over the terrain toward
// the Sun's azimuth: the steepest rise of the LOLA heights (less the
// sphere's fall, d^2 / 2R) against the Sun's elevation, soft over the disc.
// `base_lod`: the mip the pixel itself samples; nearer terrain than its
// footprint is not resolved and not marched.
float moon_sun_visibility(vec3 body_normal, vec3 body_sun, vec2 uv, float texel_km, float base_lod) {
    float sun_sine = dot(body_normal, body_sun);
    vec3 toward = body_sun - body_normal * sun_sine;
    float toward_length = length(toward);
    if (toward_length < 1.0e-4) return 1.0;
    toward /= toward_length;
    float sun_tangent = sun_sine / max(sqrt(max(1.0 - sun_sine * sun_sine, 0.0)), 1.0e-3);
    float h0 = moon_height_km(uv, base_lod);
    float steepest = -1.0e9;
    float distance_km = 0.7 * texel_km * exp2(base_lod);
    for (int i = 0; i < 14 && distance_km < 420.0; ++i) {
        vec3 p = normalize(body_normal + toward * (distance_km / MOON_RADIUS_KM));
        float lod = max(base_lod, log2(max(distance_km / (3.0 * texel_km), 1.0)));
        float rise = (moon_height_km(moon_map_uv(p), lod) - h0
            - distance_km * distance_km / (2.0 * MOON_RADIUS_KM)) / distance_km;
        steepest = max(steepest, rise);
        distance_km *= 1.5;
    }
    // The Sun's disc is 0.53 degrees across (tangent 0.0047 either side).
    return smoothstep(-0.0047, 0.0047, sun_tangent - steepest);
}

float celestial_disc(float cosine_angle, float angular_radius, float edge) {
    return smoothstep(
        cos(angular_radius + edge),
        cos(max(angular_radius - edge, 0.0)),
        cosine_angle);
}


// One body of the sky list: a point of light spread over the lens's blur
// (a Gaussian holding its whole flux), or once it spans a pixel a disc lit
// by the Sun, in the renderer's radiance units like the drawn body.
// `ray` is where the sky behind the pixel is (refracted at the Earth's
// limb), `through` the line the camera looks along, which crosses the air.
vec3 draw_point(vec3 colour, uint i, vec3 ray, vec3 through, vec3 camera, float pixel_angle, float exposure, int body) {
    vec3 direction = bodies.points[i].direction_radius.xyz;
    float radius = bodies.points[i].direction_radius.w;
    float along = dot(ray, direction);
    if (along <= 0.0) return colour;
    float angle = length(cross(ray, direction));
    float sigma = 0.7 * pixel_angle;
    if (angle > radius + 6.0 * pixel_angle) return colour;
    vec3 radiance = bodies.points[i].radiance_flux.rgb;
    vec3 through_air = body == 0 ? limb_transmission(camera, through) : vec3(1.0);
    if (radius > 0.75 * pixel_angle) {
        float coverage = clamp(0.5 - (angle - radius) / pixel_angle, 0.0, 1.0);
        float rho = clamp(angle / radius, 0.0, 1.0);
        vec3 tangent = ray - direction * along;
        float tangent_length = length(tangent);
        vec3 outward = tangent_length > 1.0e-9 ? tangent / tangent_length : stable_perpendicular(direction);
        vec3 normal = normalize(-direction * sqrt(max(1.0 - rho * rho, 0.0)) + outward * rho);
        float incidence = max(dot(normal, bodies.points[i].sun_direction.xyz), 0.0);
        return mix(colour, radiance * incidence * through_air * exposure, coverage);
    }
    float luminance = max(dot(radiance, vec3(0.2126, 0.7152, 0.0722)), 1.0e-12);
    float spread = 2.0 * sigma * sigma;
    return colour + radiance / luminance * through_air
        * (bodies.points[i].radiance_flux.w / spread * exp(-angle * angle / spread) * exposure);
}

void main() {
    vec2 output_uv = in_uv;
    vec2 global_xy = frame.viewport_rect.xy + output_uv * frame.viewport_rect.zw;
    vec2 canonical_ndc = vec2(
        2.0 * (global_xy.x - frame.projection_tangents.z) / frame.canvas_rect.z,
        2.0 * (frame.projection_tangents.w - global_xy.y) / frame.canvas_rect.w
    );
    vec3 ray = normalize(
        frame.camera_forward.xyz
        + frame.camera_right.xyz * canonical_ndc.x * frame.projection_tangents.x
        + frame.camera_up.xyz * canonical_ndc.y * frame.projection_tangents.y);
    // Return an opaque value so DONT_CARE remains valid. The planet will
    // overwrite this interior; the small inset preserves every silhouette pixel.
    vec3 camera = frame.camera_position_distance.xyz;
    float closest = dot(camera, ray);
    // `sun_direction.w` carries the body id: 0 = Earth.
    int body = int(frame.sun_direction.w + 0.5);
    // Where the sky behind this pixel really is: across the Earth's limb the
    // air bends the light toward the ground (refraction.glsl), so the Sun,
    // the Moon and the stars are seen lifted and squeezed flat. The Earth's
    // silhouette and the air's extinction stay on the line the camera looks
    // along.
    vec3 sky_camera = camera;
    vec3 sky_ray = ray;
    if (body == 0) refract_to_sky(sky_camera, sky_ray);
    // An inscribed sphere is conservative for the oblate gas giants.
    float opaque_radius = frame.sun_direction.w == 1.0 ? 0.78 * (66854.0 / 71492.0)
        : frame.sun_direction.w == 3.0 ? 0.78 * (3376.2 / 3396.19)
        : frame.sun_direction.w == 4.0 ? 0.78 * (54364.0 / 60268.0)
        : frame.sun_direction.w == 6.0 ? 0.78 * (24973.0 / 25559.0)
        : frame.sun_direction.w == 7.0 ? 0.78 * (24341.0 / 24764.0)
        : frame.sun_direction.w >= 9.0 ? 0.78 * min(1.0, min(bodies.drawn.shape.x, bodies.drawn.shape.y)) : 0.78;
    opaque_radius -= 0.001;
    float hidden = closest * closest - dot(camera, camera) + opaque_radius * opaque_radius;
    // Panorama UV: U=0.5-atan(Y,X)/(2*pi), V=0.5-asin(Z)/pi.
    // The NASA SVS map is in J2000 equatorial coordinates with RA 0h at the
    // centre and RA increasing leftward, so no extra yaw is applied.
    // REPEAT on U keeps the antimeridian value-continuous (but not its screen
    // derivative — folded explicit gradients below keep mip selection continuous);
    // CLAMP_TO_EDGE preserves the polar rows exactly as the raw top-left-origin export stored them.
    const float star_dome_yaw_turns = 0.0;
    // The scene is longitude-mirrored (Y negated): unmirror the ray before
    // turning it to the sky's frame (until 2026-11-08 the mirrored ray made
    // the Milky Way the mirror image of the sky about the Greenwich plane).
    vec3 inertial_ray = asset_to_equator_of_date(vec3(sky_ray.x, -sky_ray.y, sky_ray.z));
    float longitude = atan(inertial_ray.y, inertial_ray.x);
    float latitude = asin(clamp(inertial_ray.z, -1.0, 1.0));
    vec2 panorama_uv = vec2(
        fract(0.5 - longitude * inv_two_pi + star_dome_yaw_turns),
        clamp(0.5 - latitude * inv_pi, 0.0, 1.0));
    vec2 panorama_dx = dFdx(panorama_uv);
    vec2 panorama_dy = dFdy(panorama_uv);
    panorama_dx.x -= floor(panorama_dx.x + 0.5);
    panorama_dy.x -= floor(panorama_dy.x + 0.5);
    // panorama_uv + gradients are computed above this occluded-pixel branch on
    // purpose: it diverges at the planet silhouette, where fresh derivatives
    // would be undefined. textureGrad itself stays valid inside the branch.
    // The Moon, a sphere at its real place (moon_body.glsl), ray traced from
    // the camera: a 0.5 degree disc from the ISS, a globe from Orion. Its
    // geometry and wrap-folded map gradients sit in uniform control flow,
    // above the occlusion early-out and the shading branch, which both
    // diverge. The Moon only belongs to Earth; every other body hides it.
    vec3 moon_from_earth = normalize(vec3(
        frame.camera_forward.w,
        frame.camera_right.w,
        frame.camera_up.w));
    vec3 moon_centre = moon_from_earth * (max(frame.celestial_distances.y, 1.0) * scene_earth_radius);
    float moon_radius = max(frame.celestial_distances.w, 1.0e-4) * scene_earth_radius;
    float pixel_angle = max(length(dFdx(ray)), length(dFdy(ray)));
    // A pixel's reach in the sky: more than its own where the limb's air
    // squeezes the image.
    float sky_pixel_angle = max(length(dFdx(sky_ray)), length(dFdy(sky_ray)));
    // The Moon is seen through the limb's air unless the camera is beyond it
    // (then it is in front of the air, and drawn where it is).
    bool moon_beyond_air = dot(moon_centre - camera, ray) > -closest;
    vec3 moon_ray = moon_beyond_air ? sky_ray : ray;
    MoonHit moon = moon_hit(moon_centre - (moon_beyond_air ? sky_camera : camera), moon_radius, moon_ray,
        moon_beyond_air ? max(pixel_angle, sky_pixel_angle) : pixel_angle);
    vec3 moon_body_normal = normalize(vec3(
        dot(frame.moon_body_x.xyz, moon.normal),
        dot(frame.moon_body_y.xyz, moon.normal),
        dot(frame.moon_body_z.xyz, moon.normal)));
    vec2 moon_uv = moon_map_uv(moon_body_normal);
    // fract() wraps the value but not its screen derivative across the cut.
    vec2 moon_dx = dFdx(moon_uv);
    vec2 moon_dy = dFdy(moon_uv);
    moon_dx.x -= floor(moon_dx.x + 0.5);
    moon_dy.x -= floor(moon_dy.x + 0.5);
    // Whichever globe is nearer along the ray hides the other: seen from
    // beyond the Moon, its limb covers the Earth (the Artemis II Earthset).
    bool earth_hit = closest < 0.0 && hidden > 0.0;
    float earth_t = earth_hit ? -closest - sqrt(hidden) : 1.0e30;
    bool moon_shown = body == 0 && moon.coverage > 0.0
        && (moon.t > 0.0 ? moon.t : moon.along) < earth_t;
    if (earth_hit && !moon_shown) {
        out_color = vec4(0.0);
        return;
    }
    // Scene-linear radiance in sunlight units times the camera pre-exposure
    // (post.frag makes glare and the tone curve), for every body.
    float exposure = frame.camera_position_distance.w;
    // The panorama only supplies the unresolved background (Milky Way,
    // zodiacal and faint-star glow). A 4-tap minimum (morphological erosion)
    // removes its magnified, BC1-blocky point stars, which cannot cover all
    // four taps, while the diffuse light survives.
    vec2 erosion = 2.5 / vec2(textureSize(star_panorama, 0));
    vec3 source_colour = min(
        min(textureGrad(star_panorama, panorama_uv + erosion * vec2(1.0, 1.0), panorama_dx, panorama_dy).rgb,
            textureGrad(star_panorama, panorama_uv + erosion * vec2(-1.0, 1.0), panorama_dx, panorama_dy).rgb),
        min(textureGrad(star_panorama, panorama_uv + erosion * vec2(1.0, -1.0), panorama_dx, panorama_dy).rgb,
            textureGrad(star_panorama, panorama_uv + erosion * vec2(-1.0, -1.0), panorama_dx, panorama_dy).rgb));
    vec3 colour = pow(max(source_colour, vec3(0.0)), vec3(1.3)) * 0.75;
    // ISS night frames record the Milky Way in colour (a camera, not the
    // rod-only eye), but the map's H-alpha red is a photographic stretch:
    // keep a third of the map's colour.
    colour = mix(vec3(dot(colour, vec3(0.2126, 0.7152, 0.0722))), colour, 0.35);
    // The Milky Way's brightest clouds are ~19 mag/arcsec^2, ~7e-8 of
    // sunlight per steradian. Shown as a long night exposure records it
    // (ISS footage: star clouds at L ~0.003-0.006 with dark lanes, empty
    // sky black), gated by the daylight state and dimmed across the limb
    // below. The map's star clouds are only ~0.04 linear: at a night
    // series' EV 17 with a 1.7 power the grade took them to exactly zero
    // between the stars; the gentler 1.3 power keeps empty sky black.
    colour *= 18.0 * 1.0e-6 * 131072.0;
    if (body == 0) {
        colour *= sky_gate(camera, frame.sun_direction.xyz, exposure) * limb_transmission(camera, ray);
    } else {
        // No air: the exposure alone (vulkan.rs StarFrame mirrors it).
        colour *= smoothstep(6.0, 12.0, log2(max(exposure, 1.0e-6)));
    }
    // The catalogue stars themselves are drawn next, one quad per star
    // (stars_points.vert/.frag).


    // Camera-relative Sun direction and apparent radius arrive precomputed
    // once per frame (the old per-fragment normalize/length/asin chain).
    vec3 sun = frame.celestial_sun_view.xyz;
    float sun_angular_radius = frame.celestial_sun_view.w;
    float sun_cosine = dot(sky_ray, sun);
    float sun_angle = acos(clamp(sun_cosine, -1.0, 1.0));
    {
        // Photosphere: mean radiance = irradiance / disc solid angle, the
        // same from every planet (1 / (R_sun / AU)^2 in sunlight units),
        // with visible-band limb darkening I(mu) = 1 - 0.6 (1 - mu)
        // normalised to the disc mean. No painted glow: the lens makes it
        // (post.frag).
        const float mean_radiance = 46200.0;
        float radial_sun = clamp(sin(sun_angle) / sin(max(sun_angular_radius, 1.0e-6)), 0.0, 1.0);
        float mu_disc = sqrt(max(1.0 - radial_sun * radial_sun, 0.0));
        float limb = (1.0 - 0.6 * (1.0 - mu_disc)) / 0.8;
        // Where refraction squeezes the disc thinner than a pixel, the
        // pixel takes the share of it that its reach in the sky covers.
        float sun_edge = max(sun_angular_radius * 0.04, 0.5 * (sky_pixel_angle - pixel_angle));
        float disc = celestial_disc(sun_cosine, sun_angular_radius, sun_edge)
            * min(1.0, 2.0 * sun_angular_radius / (sun_angular_radius + sun_edge));
        // Stored at most 40x white: the lens model (post.frag) carries the
        // rest of the Sun's energy analytically; this keeps the disc
        // saturated without the box pyramid spreading 46000x radiance into a
        // halo. Behind the limb the Earth pass then multiplies it by the
        // air's transmittance (~0.02-0.3), which left the reddened Sun dimmer
        // than the twilight arc beside it: in ISS footage it is the brightest
        // thing in the frame. The cap is raised by the two-way Rayleigh
        // column (the luminance of limb_transmission squared), so the disc
        // reaches the camera still saturated and keeps the air's reddening.
        vec3 across = limb_transmission(camera, ray);
        float behind_air = max(dot(across * across, vec3(0.2126, 0.7152, 0.0722)), 0.004);
        colour += vec3(disc * limb * min(mean_radiance * exposure, 40.0 / behind_air));
        // The corona is always there; the lens glare drowns it until the Moon
        // or the Earth hides the disc (then the glare goes too, vulkan.rs).
        // Its brightness is Baumbach's fit to ten eclipses (1937), in millionths
        // of the disc centre (mean_radiance / 0.8): the steep terms are the
        // inner corona, the r^-2.5 term the dust's, which runs on into the
        // zodiacal light. So it has no edge: until 2026-11-08 an r^-3 law was
        // cut at 14 solar radii, which a night exposure showed as a flat white
        // disc 7.5 degrees wide behind the Earth. Like the disc and its glare
        // (vulkan.rs SUN_GLARE) it is shown as the adapted eye sees it, not
        // through the night side's long exposure: at EV 18 the true corona is
        // white out to 16 radii and grey across the whole sky. EV 9 keeps the
        // inner corona white and sinks into black by about 10 radii, as at
        // totality. The Moon's and the Earth's discs are drawn over it.
        float corona_r = sun_angle / max(sun_angular_radius, 1.0e-6);
        if (body == 0 && corona_r > 1.0 && corona_r < 40.0) {
            const float CORONA_MAX_EXPOSURE = 512.0;
            float r2 = corona_r * corona_r;
            float r7 = r2 * r2 * r2 * corona_r;
            float baumbach = 0.0532 / (r2 * sqrt(corona_r)) + 1.425 / r7 + 2.565 / (r7 * r7 * r2 * corona_r);
            colour += vec3(0.93, 0.96, 1.0) * (1.0 - smoothstep(20.0, 40.0, corona_r))
                * (mean_radiance / 0.8 * 1.0e-6 * baumbach * min(exposure, CORONA_MAX_EXPOSURE));
        }
    }
    // The companion globe (the planet a moon circles, Charon from Pluto),
    // ray traced as an oblate spheroid with its map, lit like the drawn
    // body (earth.frag) under its own sunlight, Saturn with its rings. Its
    // geometry and map gradients sit in uniform control flow (the block is
    // uniform), above the shading branches.
    vec4 companion = bodies.companion.centre_radius;
    float companion_t = 1.0e30;
    float companion_coverage = 0.0;
    vec3 companion_light = vec3(0.0);
    if (companion.w > 0.0) {
        vec3 ax = bodies.companion.axis_x.xyz;
        vec3 ay = bodies.companion.axis_y.xyz;
        vec3 az = bodies.companion.axis_z.xyz;
        float polar = bodies.companion.axis_x.w;
        vec3 scale_ = vec3(companion.w, companion.w, companion.w * polar);
        vec3 origin = vec3(dot(ax, -companion.xyz), dot(ay, -companion.xyz), dot(az, -companion.xyz));
        vec3 local_ray = vec3(dot(ax, ray), dot(ay, ray), dot(az, ray));
        vec3 o = origin / scale_;
        vec3 d = local_ray / scale_;
        float stretch = length(d);
        d /= stretch;
        float b = dot(o, d);
        vec3 miss = o - d * b;
        float miss_length = length(miss);
        float root = sqrt(max(1.0 - miss_length * miss_length, 0.0));
        float near_t = (-b - root);
        vec3 unit_point = o + d * near_t;
        float lon = atan(unit_point.y, unit_point.x);
        vec2 uv = vec2(0.5 + lon / 6.28318530718, 0.5 - asin(clamp(unit_point.z, -1.0, 1.0)) / 3.14159265359);
        vec2 uv_dx = dFdx(uv);
        vec2 uv_dy = dFdy(uv);
        uv_dx.x -= floor(uv_dx.x + 0.5);
        uv_dy.x -= floor(uv_dy.x + 0.5);
        float centre_distance = length(companion.xyz);
        float edge = (miss_length - 1.0) * companion.w / max(centre_distance, 1.0e-6) / max(pixel_angle, 1.0e-7);
        float flags = bodies.companion.colour.w;
        float solar_au = 1.0 / sqrt(max(bodies.companion.sun.w, 1.0e-12));
        if (b < 0.0 && miss_length < 1.0 + 2.0 * pixel_angle * centre_distance / companion.w) {
            companion_coverage = clamp(0.5 - edge, 0.0, 1.0);
            companion_t = near_t / stretch;
            vec3 normal_local = normalize(unit_point / vec3(1.0, 1.0, polar));
            vec3 normal = normalize(ax * normal_local.x + ay * normal_local.y + az * normal_local.z);
            vec3 sun_c = bodies.companion.sun.xyz;
            float mu0 = dot(normal, sun_c);
            float mu = dot(normal, -ray);
            float phase_degrees = degrees(acos(clamp(dot(sun_c, -ray), -1.0, 1.0)));
            float day = smoothstep(-0.004, 0.004, mu0);
            float true_albedo = bodies.companion.axis_y.w;
            vec3 albedo = bodies.companion.colour.rgb * true_albedo;
            if (mod(floor(flags / 4.0), 2.0) > 0.5) {
                vec3 map = textureGrad(companion_texture, uv, uv_dx, uv_dy).rgb;
                float map_mean = dot(map_whole_mean(companion_texture), vec3(0.2126, 0.7152, 0.0722));
                albedo = map * (true_albedo / max(map_mean, 0.02));
                if (mod(floor(flags / 2.0), 2.0) > 0.5) {
                    // Ice giants: their true colour, half the map's banding.
                    float shade = dot(albedo, vec3(0.2126, 0.7152, 0.0722)) / max(true_albedo, 1.0e-3);
                    vec3 tint = bodies.companion.colour.rgb / dot(bodies.companion.colour.rgb, vec3(0.2126, 0.7152, 0.0722));
                    albedo = tint * true_albedo * mix(1.0, shade, 0.5);
                }
            }
            companion_light = albedo * body_photometry(bodies.companion.axis_z.w, mu0, mu, phase_degrees) * day
                * bodies.companion.sun.w;
        }
        if (mod(flags, 2.0) > 0.5) {
            // Saturn's rings, in its equatorial plane (seen nearly edge-on
            // from the moons that orbit in it).
            vec3 sun_local = vec3(dot(ax, bodies.companion.sun.xyz), dot(ay, bodies.companion.sun.xyz), dot(az, bodies.companion.sun.xyz));
            vec4 ring = ring_layer(ring_texture, origin, local_ray, normalize(sun_local), companion.w,
                companion_coverage > 0.0 ? companion_t : -1.0, solar_au, polar);
            if (ring.a > 0.0) {
                float ring_t = -origin.z / local_ray.z;
                companion_light = mix(companion_light, ring.rgb / max(ring.a, 1.0e-3), ring.a);
                companion_coverage = max(companion_coverage, ring.a);
                companion_t = min(companion_t, ring_t);
            }
        }
    }
    // The sky list: behind the companion first, then the companion over
    // them, then whatever is in front of it (a moon crossing its planet).
    uint listed = min(bodies.count.x, 64u);
    for (uint i = 0u; i < listed; ++i) {
        if (bodies.points[i].sun_direction.w >= companion_t || companion_coverage <= 0.0) {
            colour = draw_point(colour, i, sky_ray, ray, camera, pixel_angle, exposure, body);
        }
    }
    if (companion_coverage > 0.0) {
        colour = mix(colour, companion_light * exposure, companion_coverage);
        for (uint i = 0u; i < listed; ++i) {
            if (bodies.points[i].sun_direction.w < companion_t) {
                colour = draw_point(colour, i, sky_ray, ray, camera, pixel_angle, exposure, body);
            }
        }
    }
    // Behind the Earth's limb only the Moon's own edge shows.
    if (earth_hit) {
        colour = vec3(0.0);
    }
    if (moon_shown) {
        vec3 albedo = textureGrad(moon_albedo, moon_uv, moon_dx, moon_dy).rgb;
        vec3 sun_from_earth = normalize(frame.sun_direction.xyz);
        vec3 sun_position = sun_from_earth
            * (max(frame.celestial_distances.x, 1.0) * scene_earth_radius);
        vec3 sun_from_moon = normalize(sun_position - moon_centre);
        vec3 earth_from_moon = normalize(-moon_centre);
        vec3 body_sun = normalize(vec3(
            dot(frame.moon_body_x.xyz, sun_from_moon),
            dot(frame.moon_body_y.xyz, sun_from_moon),
            dot(frame.moon_body_z.xyz, sun_from_moon)));
        // Relief: the LOLA normal in the local east/north/up frame.
        vec3 east, north;
        moon_tangents(moon_body_normal, east, north);
        vec2 slope = textureGrad(moon_relief, moon_uv, moon_dx, moon_dy).rg * 2.0 - 1.0;
        vec3 relief_body = normalize(east * slope.x + north * slope.y
            + moon_body_normal * sqrt(max(1.0 - dot(slope, slope), 0.04)));
        vec3 surface_normal = normalize(frame.moon_body_x.xyz * relief_body.x
            + frame.moon_body_y.xyz * relief_body.y + frame.moon_body_z.xyz * relief_body.z);
        float incidence = max(dot(surface_normal, sun_from_moon), 0.0);
        float emission = max(dot(surface_normal, -moon_ray), 0.02);
        // Lunar-Lambert photometry (McEwen): near full Moon the regolith
        // scatters by the Lommel-Seeliger law 2 mu0 / (mu0 + mu), bright to
        // the limb; at high phase it shades like a matte ball.
        float phase_degrees = degrees(acos(clamp(dot(sun_from_moon, -moon_ray), -1.0, 1.0)));
        float lighting = incidence * mix(1.0, 2.0 / (incidence + emission),
            moon_lunar_lambert_weight(phase_degrees));
        float phase = moon_phase_function(phase_degrees);
        // Shadows near the terminator: crater rims and mountains cast them
        // across the floors, and peaks past the terminator still catch the
        // Sun (march along the Sun's azimuth over the LOLA heights).
        float sun_sine = dot(moon_body_normal, body_sun);
        float sunlit = 1.0;
        vec2 height_size = vec2(textureSize(moon_height, 0));
        if (height_size.x > 1.0) {
            if (sun_sine <= -0.2) {
                // 11.5 degrees past the terminator nothing reaches the Sun.
                sunlit = 0.0;
            } else if (sun_sine < 0.35) {
                float texel_km = 6.2831853 * MOON_RADIUS_KM / height_size.x;
                float footprint = max(length(moon_dx * height_size), length(moon_dy * height_size));
                float base_lod = max(log2(max(footprint, 1.0)), 0.0);
                sunlit = moon_sun_visibility(moon_body_normal, body_sun, moon_uv, texel_km, base_lod);
            }
        }
        float shadow_separation = acos(clamp(dot(earth_from_moon, sun_from_moon), -1.0, 1.0));
        float earth_angular_radius = asin(clamp(
            scene_earth_radius / max(length(moon_centre), scene_earth_radius),
            0.0,
            0.999999));
        float sun_from_moon_radius = asin(clamp(
            frame.celestial_distances.z * scene_earth_radius
                / max(length(sun_position - moon_centre), 1.0e-5),
            0.0,
            0.999999));
        float eclipse_visibility = smoothstep(
            max(earth_angular_radius - sun_from_moon_radius, 0.0),
            earth_angular_radius + sun_from_moon_radius,
            shadow_separation);
        // Totality is not black: sunlight bent through the Earth's
        // atmosphere (all its sunsets at once) reaches the umbra, ~1e-4 of
        // sunlight and red, darker toward the centre (a Danjon 2-3 eclipse).
        // The air also widens the umbra by about a fiftieth.
        float umbra_radius = max(1.02 * earth_angular_radius - sun_from_moon_radius, 1.0e-5);
        float in_umbra = 1.0 - smoothstep(0.93 * umbra_radius, 1.02 * umbra_radius, shadow_separation);
        float umbral_light = 1.6e-4 * mix(0.35, 1.0, smoothstep(0.0, umbra_radius, shadow_separation)) * in_umbra;
        // Earthshine: sunlight reflected by the whole sunlit Earth falls on
        // the Moon's Earth-facing hemisphere, bluish and phase-dependent.
        float earth_facing = max(dot(surface_normal, earth_from_moon), 0.0);
        // Physically the full Earth lights the Moon with ~8e-5 of sunlight
        // (albedo 0.3 x (R/d)^2).
        const float earthshine_scale = 8.3e-5;
        vec3 earthshine = vec3(0.55, 0.62, 0.85)
            * (earthshine_scale * earth_facing * (1.0 - clamp(frame.celestial_state.y, 0.0, 1.0)));
        // Shadowed floors are not black: sunlit walls and rims around
        // them light them (~6 % of the sunlit level in the crew's frames,
        // art002e021219), on the day side only.
        sunlit = sun_sine > 0.0 ? mix(0.06, 1.0, sunlit) : sunlit;
        vec3 moon_colour = albedo * (earthshine + lighting * sunlit * phase
            * (vec3(eclipse_visibility) + vec3(1.0, 0.36, 0.13) * umbral_light));
        {
            float solar_au = frame.celestial_distances.x * (6378.137 / 149597870.7);
            float moon_exposure = exposure / (solar_au * solar_au);
            // The SVS colour map is stretched for display (mean linear
            // albedo ~0.5); scale its near side to the Moon's normal albedo
            // of 0.12 (maria ~0.07, highlands ~0.15).
            float map_mean = dot(textureLod(moon_albedo, vec2(0.5), 12.0).rgb, vec3(0.2126, 0.7152, 0.0722));
            moon_colour *= 0.12 / max(map_mean, 0.02);
            // Local adaptation, as the eye (or an HDR merge) sees a small
            // Moon: one night exposure clips it ~13 stops over, a flat white
            // disc. Compress the disc so average sunlit ground sits at 0.35
            // before the camera's contrast grade (highlands then just under
            // white, maria mid-grey). Its glare scales the same way (vulkan.rs).
            // Keyed to how lit the disc is: the eclipsed Moon stays a dim
            // red disc (0.35 x illumination^0.3: ~0.02 in totality) instead
            // of the full Moon's compression leaving it black. A Moon that
            // fills the view is the subject the camera exposes for (the
            // meter reads it, earth_textured.frag): no compression.
            float lit = max(eclipse_visibility + umbral_light, 1.0e-6);
            float apparent = asin(clamp(moon_radius / max(length(moon_centre - camera), moon_radius), 0.0, 1.0));
            float adapt = 1.0 - smoothstep(0.02, 0.06, apparent);
            moon_exposure *= mix(1.0, min(1.0, 0.35 * pow(lit, 0.3) / (0.12 * moon_exposure * lit)), adapt);
            moon_colour *= moon_exposure;
        }
        colour = mix(colour, moon_colour, moon.coverage);
    }

    out_color = vec4(min(colour, vec3(30000.0)), 0.0);
}

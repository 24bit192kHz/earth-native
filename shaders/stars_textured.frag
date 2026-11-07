#version 460

layout(location = 0) noperspective in vec2 in_uv;
layout(location = 0) out vec4 out_color;

// The raw BGRA8 payload is copied directly into a B8G8R8A8_SRGB image, so this
// sampler returns linear scene values. The procedural shader remains separate
// when the optional production panorama is absent.
layout(set = 0, binding = 0) uniform sampler2D star_panorama;
layout(set = 0, binding = 10) uniform sampler2D moon_albedo;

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

float celestial_disc(float cosine_angle, float angular_radius, float edge) {
    return smoothstep(
        cos(angular_radius + edge),
        cos(max(angular_radius - edge, 0.0)),
        cosine_angle);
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
    // An inscribed sphere is conservative for the oblate gas giants.
    float opaque_radius = frame.sun_direction.w == 1.0 ? 0.78 * (66854.0 / 71492.0)
        : frame.sun_direction.w == 3.0 ? 0.78 * (3376.2 / 3396.19)
        : frame.sun_direction.w == 4.0 ? 0.78 * (54364.0 / 60268.0)
        : frame.sun_direction.w == 6.0 ? 0.78 * (24973.0 / 25559.0)
        : frame.sun_direction.w == 7.0 ? 0.78 * (24341.0 / 24764.0) : 0.78;
    opaque_radius -= 0.001;
    float hidden = closest * closest - dot(camera, camera) + opaque_radius * opaque_radius;
    // Panorama UV: U=0.5-atan(Y,X)/(2*pi), V=0.5-asin(Z)/pi.
    // The NASA SVS map is in J2000 equatorial coordinates with RA 0h at the
    // centre and RA increasing leftward, so no extra yaw is applied.
    // REPEAT on U keeps the antimeridian value-continuous (but not its screen
    // derivative — folded explicit gradients below keep mip selection continuous);
    // CLAMP_TO_EDGE preserves the polar rows exactly as the raw top-left-origin export stored them.
    const float star_dome_yaw_turns = 0.0;
    vec3 inertial_ray = asset_to_equator_of_date(ray);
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
    // Same precompute for the Moon: camera-relative direction and apparent
    // radius. Scene-space positions are only needed by the eclipse math and
    // are derived inside the tiny moon-disc branch below. The Moon only
    // belongs to Earth; every other body hides it (`sun_direction.w` carries
    // the body id: 0 = Earth).
    int body = int(frame.sun_direction.w + 0.5);
    vec3 moon_direction = frame.celestial_moon_view.xyz;
    float moon_reference_radius = frame.celestial_moon_view.w;
    float moon_cosine = dot(ray, moon_direction);
    float moon_alpha = smoothstep(frame.celestial_state.x, frame.material_state.w, moon_cosine);
    // Disc geometry + wrap-folded gradients in uniform control flow. This sits
    // above both the planet-occlusion early-out and the fetch branch below:
    // both diverge (silhouette quads, varying moon_alpha), where fresh
    // derivatives would be undefined. textureGrad itself stays valid.
    float sin_theta = sqrt(max(1.0 - moon_cosine * moon_cosine, 0.0));
    float radial = clamp(sin_theta / sin(moon_reference_radius), 0.0, 1.0);
    vec3 tangent = ray - moon_direction * moon_cosine;
    float tangent_length = length(tangent);
    vec3 tangent_direction = tangent_length > 1.0e-6
        ? tangent / tangent_length
        : stable_perpendicular(moon_direction);
    vec3 surface_normal = normalize(
        -moon_direction * sqrt(max(1.0 - radial * radial, 0.0))
        + tangent_direction * radial);
    vec3 body_normal = normalize(vec3(
        dot(frame.moon_body_x.xyz, surface_normal),
        dot(frame.moon_body_y.xyz, surface_normal),
        dot(frame.moon_body_z.xyz, surface_normal)));
    vec2 moon_uv = spherical_uv(body_normal);
    // Same antimeridian treatment as the planet branch: fract() wraps the
    // value but not its screen derivative across the cut.
    vec2 moon_dx = dFdx(moon_uv);
    vec2 moon_dy = dFdy(moon_uv);
    moon_dx.x -= floor(moon_dx.x + 0.5);
    moon_dy.x -= floor(moon_dy.x + 0.5);
    if (closest < 0.0 && hidden > 0.0) {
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
        colour *= sky_daylight_gate(camera, frame.sun_direction.xyz) * limb_transmission(camera, ray);
    }
    // The catalogue stars themselves are drawn next, one quad per star
    // (stars_points.vert/.frag).


    // Camera-relative Sun direction and apparent radius arrive precomputed
    // once per frame (the old per-fragment normalize/length/asin chain).
    vec3 sun = frame.celestial_sun_view.xyz;
    float sun_angular_radius = frame.celestial_sun_view.w;
    float sun_cosine = dot(ray, sun);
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
        float disc = celestial_disc(sun_cosine, sun_angular_radius, sun_angular_radius * 0.04);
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
        // The corona is always there, ~1e-6 of the photosphere's radiance
        // just off the limb and falling with about the cube of the distance;
        // the lens glare drowns it until the Moon hides the disc (then the
        // glare goes too, vulkan.rs). The Moon's disc is mixed over it below.
        float corona_r = sun_angle / max(sun_angular_radius, 1.0e-6);
        if (body == 0 && corona_r > 1.0 && corona_r < 14.0) {
            colour += vec3(0.93, 0.96, 1.0) * (mean_radiance * 1.2e-6 * pow(corona_r, -3.0) * exposure);
        }
    }
    if (body == 0 && moon_alpha > 0.0) {
        vec3 albedo = textureGrad(moon_albedo, moon_uv, moon_dx, moon_dy).rgb;
        // Scene-space body positions for the eclipse geometry, reconstructed
        // from the Earth-fixed directions only inside this small disc branch.
        vec3 sun_from_earth = normalize(frame.sun_direction.xyz);
        vec3 sun_position = sun_from_earth
            * (max(frame.celestial_distances.x, 1.0) * scene_earth_radius);
        vec3 moon_from_earth = normalize(vec3(
            frame.camera_forward.w,
            frame.camera_right.w,
            frame.camera_up.w));
        vec3 moon_position = moon_from_earth
            * (max(frame.celestial_distances.y, 1.0) * scene_earth_radius);
        vec3 sun_from_moon = normalize(sun_position - moon_position);
        float incidence = max(dot(surface_normal, sun_from_moon), 0.0);
        // Lunar-Lambert photometry (McEwen): regolith scatters mostly by the
        // Lommel-Seeliger law 2 mu0 / (mu0 + mu), so the full Moon stays
        // bright to the limb instead of darkening like a matte ball.
        float emission = max(dot(surface_normal, normalize(-moon_position)), 1.0e-3);
        float lighting = mix(incidence, 2.0 * incidence / (incidence + emission), 0.85);
        // Opposition surge: lunar regolith backscatters, so the full Moon is
        // ~40% brighter near zero phase than a Lambert surface predicts
        // (Hapke-style coherent backscatter; phase angle in celestial_state.z).
        float phase_surge = 1.0 + 0.4 * exp(-abs(frame.celestial_state.z) / 0.12);
        vec3 earth_from_moon = normalize(-moon_position);
        float shadow_separation = acos(clamp(dot(earth_from_moon, sun_from_moon), -1.0, 1.0));
        float earth_angular_radius = asin(clamp(
            scene_earth_radius / max(length(moon_position), scene_earth_radius),
            0.0,
            0.999999));
        float sun_from_moon_radius = asin(clamp(
            frame.celestial_distances.z * scene_earth_radius
                / max(length(sun_position - moon_position), 1.0e-5),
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
        // (albedo 0.3 x (R/d)^2); the old display scale is kept off-Earth.
        const float earthshine_scale = 8.3e-5;
        vec3 earthshine = vec3(0.55, 0.62, 0.85)
            * (earthshine_scale * earth_facing * (1.0 - clamp(frame.celestial_state.y, 0.0, 1.0)));
        vec3 moon_colour = albedo
            * (earthshine + lighting * phase_surge * (vec3(eclipse_visibility) + vec3(1.0, 0.36, 0.13) * umbral_light));
        {
            float solar_au = frame.celestial_distances.x * (6378.137 / 149597870.7);
            float moon_exposure = exposure / (solar_au * solar_au);
            // The SVS colour map is stretched for display (mean linear
            // albedo ~0.5); scale its near side to the Moon's normal albedo
            // of 0.12 (maria ~0.07, highlands ~0.15).
            float map_mean = dot(textureLod(moon_albedo, vec2(0.5), 12.0).rgb, vec3(0.2126, 0.7152, 0.0722));
            moon_colour *= 0.12 / max(map_mean, 0.02);
            // Local adaptation, as the eye (or an HDR merge) sees it: one
            // night exposure clips the Moon ~13 stops over, a flat white
            // disc. Compress the disc so average sunlit ground sits at 0.35
            // before the camera's contrast grade (highlands then just under
            // white, maria mid-grey). Its glare scales the same way (vulkan.rs).
            // Keyed to how lit the disc is: the eclipsed Moon stays a dim
            // red disc (0.35 x illumination^0.3: ~0.02 in totality) instead
            // of the full Moon's compression leaving it black.
            float lit = max(eclipse_visibility + umbral_light, 1.0e-6);
            moon_exposure *= min(1.0, 0.35 * pow(lit, 0.3) / (0.12 * moon_exposure * lit));
            moon_colour *= moon_exposure;
        }
        colour = mix(colour, moon_colour, moon_alpha);
    }

    out_color = vec4(min(colour, vec3(30000.0)), 0.0);
}

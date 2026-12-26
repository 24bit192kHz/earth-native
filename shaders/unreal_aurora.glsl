// The max look's aurora: curtains along the auroral oval, without any data.
//
// A curtain is a sheet a few kilometres thick that stands on the magnetic
// field, so a line of sight meets it at one point. The march looks for those
// points: `unreal_aurora_sheets` is a smooth function of the place whose whole
// numbers are the arcs, and from its values at the two ends of a step follow
// the arc in between, where it is crossed and how much of it is seen. Height,
// colour and rays are read there. (Sampled 170 km apart from a dithered start,
// the curtains were a dotted net with hard steps in it. Against 1200 samples a
// stretch this is off by 3 of 255, with at most 20 steps.)
//
// Drawn ahead of the Earth in a pass of its own (aurora_layer.frag), at half
// the picture's width and height: a curtain is several pixels thick at the very
// least, and only a picture with an oval above its horizon pays for it.
//
// Colours and layers as the crew photograph them (ISS075-E-35551, -36001,
// -38251, -236701): green bands with a sharp lower edge near 100 km, rays that
// fade within 100 km, and a tall deep red haze over the whole oval.
#ifndef UNREAL_AURORA_GLSL
#define UNREAL_AURORA_GLSL

const float UNREAL_AURORA_BOT_R = surface_radius * (1.0 + UP_AURORA_BOTTOM_KM / 6378.137);
const float UNREAL_AURORA_TOP_R = surface_radius * (1.0 + (UP_AURORA_BOTTOM_KM + UP_AURORA_HEIGHT_KM) / 6378.137);

// The geomagnetic pole (80.9 N, 72.8 W; IGRF-14 for 2026) in the globe's frame,
// whose longitude is mirrored, and two axes across it. The oval lies around it
// and not around the pole of rotation: overhead in Canada and south of
// Australia, beyond the horizon in Siberia.
const vec3 UNREAL_DIPOLE = vec3(0.04677, 0.15109, 0.98741);
const vec3 UNREAL_DIPOLE_X = normalize(vec3(UNREAL_DIPOLE.z, 0.0, -UNREAL_DIPOLE.x));
const vec3 UNREAL_DIPOLE_Y = cross(UNREAL_DIPOLE, UNREAL_DIPOLE_X);
const float UNREAL_AURORA_REACH = 0.49;    // the furthest from the magnetic pole it comes, in sine
const float UNREAL_AURORA_ARC = 0.030;     // from one arc to the next: 190 km
const float UNREAL_AURORA_SHEET = 0.030;   // an arc's half width, of that: 6 km
const vec3 UNREAL_AURORA_GREEN = vec3(0.24, 1.0, 0.20);
const vec3 UNREAL_AURORA_RED = vec3(1.0, 0.13, 0.12);
const vec3 UNREAL_AURORA_FRINGE = vec3(1.0, 0.30, 0.85);

// In whole numbers: both cells at a corner must get the same value, and a
// `fract` of a large product, rounded two ways, drew lines up the curtains.
float unreal_aurora_hash(ivec2 p) {
    uint h = uint(p.x) * 0x9E3779B1u + uint(p.y) * 0x85EBCA77u;
    h = (h ^ (h >> 15)) * 0x2C1B3C6Du;
    return float((h ^ (h >> 13)) >> 8) * (1.0 / 16777216.0);
}

float unreal_aurora_vnoise(vec2 p) {
    ivec2 i = ivec2(floor(p));
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    float a = unreal_aurora_hash(i);
    float b = unreal_aurora_hash(i + ivec2(1, 0));
    float c = unreal_aurora_hash(i + ivec2(0, 1));
    float d = unreal_aurora_hash(i + ivec2(1, 1));
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

// A place over the magnetic poles' plane, in Earth radii: field lines are
// points there, and both hemispheres show the same aurora.
vec2 unreal_aurora_place(vec3 n) {
    return vec2(dot(n, UNREAL_DIPOLE_X), dot(n, UNREAL_DIPOLE_Y));
}

// The oval's own centre lies 4 degrees from the magnetic pole toward midnight.
vec2 unreal_aurora_centre(vec3 sun) {
    vec2 noon = unreal_aurora_place(sun);
    return noon * (-0.07 / max(length(noon), 0.2));
}

// How much of the oval stands over a place `s` from its centre.
float unreal_aurora_oval(float s, float mu_sun) {
    return smoothstep(0.42, 0.37, s) * smoothstep(0.26, 0.31, s) * (1.0 - smoothstep(-0.14, -0.02, mu_sun));
}

// An aurora is a ten-thousandth of a sunlit cloud: a camera over the day side
// records none, one over the dark side all of it.
float unreal_aurora_recorded(vec3 camera, vec3 sun) {
    return 1.0 - smoothstep(-0.10, 0.08, dot(camera, sun) * inversesqrt(dot(camera, camera)));
}

// The arcs are where this is a whole number: circles around the oval's centre
// that swell over 900 km and fold over 400. With it, how much it changes when
// the place moves by `go`. `away` is the place from the centre, `s` its length.
vec2 unreal_aurora_sheets(vec2 q, vec2 go, vec2 away, float s, float time) {
    const vec2 SWELL = vec2(31.0, 19.0), SWELL_BY = vec2(-17.0, 41.0);
    const vec2 FOLD = vec2(-58.0, 83.0), FOLD_BY = vec2(67.0, 35.0);
    float swell_by = dot(q, SWELL_BY) + 0.0021 * time;
    float fold_by = dot(q, FOLD_BY) - 0.0047 * time;
    float swell = dot(q, SWELL) + 0.0013 * time + 0.9 * sin(swell_by);
    float fold = dot(q, FOLD) + 0.0037 * time + 0.8 * sin(fold_by);
    return vec2((s - 0.34) * (1.0 / UNREAL_AURORA_ARC) + 0.50 * sin(swell) + 0.17 * sin(fold),
        dot(away, go) / (max(s, 0.01) * UNREAL_AURORA_ARC)
            + 0.50 * cos(swell) * (dot(go, SWELL) + 0.9 * cos(swell_by) * dot(go, SWELL_BY))
            + 0.17 * cos(fold) * (dot(go, FOLD) + 0.8 * cos(fold_by) * dot(go, FOLD_BY)));
}

// What the oval gives off between its arcs, per kilometre: green in patches,
// low down, and the red haze of the thin air above.
vec3 unreal_aurora_haze(vec2 q, float km, float time) {
    float patches = 0.5 + 0.5 * sin(dot(q, vec2(39.0, -53.0)) + 1.6 * sin(dot(q, vec2(71.0, 44.0)) + 0.003 * time));
    float up = (km - 225.0) * (1.0 / 75.0);
    return UNREAL_AURORA_GREEN * (0.018 * patches * patches * smoothstep(98.0, 112.0, km) * exp(-max(km - 112.0, 0.0) * (1.0 / 28.0)))
        + UNREAL_AURORA_RED * (0.0013 * exp(-up * up));
}

// A sheet of light, (1 - u*u)^2 bright at u half widths from its middle, seen
// over the way from `a` to `b`: how bright on average, and how far along that
// way the middle of its light lies. (Read at a guess of that middle instead,
// the curtains' rays had rungs like a ladder's.)
vec2 unreal_aurora_across(float a, float b) {
    float way = b - a;
    if (abs(way) < 0.02) {
        float dim = 1.0 - min(0.25 * (a + b) * (a + b), 1.0);
        return vec2(dim * dim, 0.5);
    }
    vec2 u = clamp(vec2(a, b), -1.0, 1.0);
    vec2 u2 = u * u;
    vec2 light = u * (1.0 - u2 * (2.0 / 3.0 - 0.2 * u2));
    vec2 rim = 1.0 - u2;
    vec2 moment = rim * rim * rim * (-1.0 / 6.0);
    float seen = light.y - light.x;
    float middle = (moment.y - moment.x) / (abs(seen) > 1.0e-9 ? seen : 1.0);
    return vec2(seen / way, clamp((middle - a) / way, 0.0, 1.0));
}

// What a sheet gives off per kilometre at `foot`, `km` up. `sheet` tells the
// arcs apart, `along_km` is how much ground in it the reading stands for.
vec3 unreal_aurora_light(vec2 foot, float km, float sheet, float along_km, float time) {
    // Rays, 25 and 7 km apart, along the field and so the same at every height.
    // A reading that stands for several of them takes their mean.
    float wide = mix(0.55, unreal_aurora_vnoise(foot * (6371.0 / 25.0) + vec2(0.05 * time, 0.0)), 1.0 - smoothstep(12.0, 50.0, along_km));
    float fine = mix(0.55, unreal_aurora_vnoise(foot * (6371.0 / 7.0) + vec2(0.0, 0.11 * time)), 1.0 - smoothstep(4.0, 20.0, along_km));
    float rays = (0.25 + 2.5 * wide * wide) * (0.5 + 1.7 * fine * fine);
    // An arc is bright for some hundred kilometres and faint for the next.
    float piece = 0.5 + 0.5 * sin(dot(foot, vec2(23.0, -31.0)) + 2.4 * sheet + 1.5 * sin(dot(foot, vec2(47.0, 29.0)) + 0.002 * time));
    piece = 0.06 + smoothstep(0.15, 0.9, piece);
    float green = smoothstep(97.5, 104.0, km) * exp(-max(km - 107.0, 0.0) / (14.0 + 26.0 * wide));
    float edge = (km - 100.0) * (1.0 / 3.5);
    float top = smoothstep(130.0, 190.0, km) * exp(-max(km - 200.0, 0.0) * (1.0 / 45.0));
    return piece * (UNREAL_AURORA_GREEN * (green * rays)
        + UNREAL_AURORA_FRINGE * (0.25 * exp(-edge * edge) * piece * rays)
        + UNREAL_AURORA_RED * (0.03 * top * mix(1.0, rays, 0.5)));
}

// Cuts `from` to `to` down to what lies over the ovals: inside the cones around
// the magnetic axis, where `cone.x t^2 + 2 cone.y t + cone.z` is above zero.
bool unreal_aurora_cut(vec3 cone, inout float from, inout float to) {
    bool from_in = (cone.x * from + 2.0 * cone.y) * from + cone.z > 0.0;
    bool to_in = (cone.x * to + 2.0 * cone.y) * to + cone.z > 0.0;
    if (!(from_in && to_in)) {
        float root = cone.y * cone.y - cone.x * cone.z;
        if (root <= 0.0 || abs(cone.x) < 1.0e-6) return from_in || to_in;
        root = sqrt(root);
        vec2 at = vec2(-cone.y - root, root - cone.y) / cone.x;
        at = vec2(min(at.x, at.y), max(at.x, at.y));
        float first = at.x > from ? at.x : at.y;
        float last = at.y < to ? at.y : at.x;
        if ((!from_in && first < from) || (!to_in && last > to)) return false;
        if (!from_in) from = first;
        if (!to_in) to = last;
    }
    return to - from > 1.0e-5;
}

// The arcs at a point of the ray: the sheets' function there, its slope along
// the ray, and the phase of a curtain's own curls, 120 km long.
vec3 unreal_aurora_arcs(vec3 camera, vec3 ray, vec2 ray_place, vec2 centre, float t, float time) {
    vec3 p = camera + ray * t;
    float r = length(p);
    vec3 n = p / r;
    vec2 q = unreal_aurora_place(n);
    vec2 away = q - centre;
    return vec3(unreal_aurora_sheets(q, (ray_place - q * dot(n, ray)) / r, away, length(away), time),
        dot(q, vec2(310.0, 150.0)) + 0.012 * time);
}

// The curtains and the haze along `ray` from `from` to `to`, two points of the
// shell with no hole in it between them. `rising`: the ray climbs on the way.
vec3 unreal_aurora_stretch(vec3 camera, vec3 ray, vec3 sun, vec2 centre, vec3 cone, float from, float to, bool rising, float pixel_angle, float time) {
    if (to - from <= 1.0e-5 || !unreal_aurora_cut(cone, from, to)) return vec3(0.0);
    vec3 first = camera + ray * from;
    vec3 end = camera + ray * to;
    // Between two sunlit ends all is sunlit.
    if (min(dot(first, sun), dot(end, sun)) > 0.0) return vec3(0.0);
    // Short steps low down, where the curtains have their edge and most of
    // their light, and three times as long ones at the top.
    const int PARTS = 7;
    const float LOWEST = 0.5;
    float span = to - from;
    float climb = abs(length(end) - length(first));
    int steps = int(clamp(ceil(max(span * (KM_PER_UNIT / 85.0), climb * (KM_PER_UNIT / 20.0))), 1.0, 20.0));
    vec2 ray_place = unreal_aurora_place(ray);
    vec3 light = vec3(0.0);
    vec3 last_haze = vec3(0.0);
    vec3 last_arcs = vec3(0.0);
    float last_oval = 0.0;
    float last_t = 0.0;
    bool last_known = false;
    for (int i = 0; i <= steps; ++i) {
        float t = float(rising ? i : steps - i) / float(steps);
        t *= LOWEST + (1.0 - LOWEST) * t;
        t = rising ? from + span * t : to - span * t;
        vec3 p = camera + ray * t;
        float r = length(p);
        vec3 n = p / r;
        vec2 q = unreal_aurora_place(n);
        float oval = unreal_aurora_oval(length(q - centre), dot(n, sun));
        vec3 haze = oval > 0.0 ? oval * unreal_aurora_haze(q, (r - surface_radius) * KM_PER_UNIT, time) : vec3(0.0);
        bool known = i > 0 && oval + last_oval > 0.002;
        vec3 arcs = last_arcs;
        if (known) {
            float dt = t - last_t;
            float part_km = dt * KM_PER_UNIT * (1.0 / float(PARTS));
            light += (0.5 * float(PARTS) * part_km) * (haze + last_haze);
            if (!last_known) last_arcs = unreal_aurora_arcs(camera, ray, ray_place, centre, last_t, time);
            arcs = unreal_aurora_arcs(camera, ray, ray_place, centre, t, time);
            // Along the step the function is the cubic through both ends. Each
            // part of it that meets an arc is read once, at the middle of the
            // light in it. A pixel wider than the sheet spreads that light.
            float pixel_km = t * pixel_angle * KM_PER_UNIT;
            float width = 1.66 * sqrt(UNREAL_AURORA_SHEET * UNREAL_AURORA_SHEET + pixel_km * pixel_km * 1.4e-5);
            vec2 slope = vec2(last_arcs.y, arcs.y) * dt;
            // (How far it can come: the ends, the cubic's bulge, the curls.)
            float slack = 0.085 + width + (4.0 / 27.0) * (abs(slope.x - arcs.x + last_arcs.x) + abs(slope.y - arcs.x + last_arcs.x));
            bool meets = ceil(min(arcs.x, last_arcs.x) - slack) <= max(arcs.x, last_arcs.x) + slack;
            float flat_part_km = part_km * sqrt(max(1.0 - dot(n, ray) * dot(n, ray), 0.0));
            float before = last_arcs.x + 0.085 * sin(last_arcs.z);
            for (int part = 1; meets && part <= PARTS; ++part) {
                float x = float(part) * (1.0 / float(PARTS));
                float after = mix(last_arcs.x, arcs.x, x * x * (3.0 - 2.0 * x))
                    + x * (1.0 - x) * ((1.0 - x) * slope.x - x * slope.y) + 0.085 * sin(mix(last_arcs.z, arcs.z, x));
                float arc = round(0.5 * (before + after));
                vec2 lit = unreal_aurora_across((before - arc) / width, (after - arc) / width);
                if (lit.x > 1.0e-3) {
                    float at = x - (1.0 - lit.y) * (1.0 / float(PARTS));
                    vec3 c = camera + ray * mix(last_t, t, at);
                    float r_c = length(c);
                    float along_km = max(pixel_km, flat_part_km * min(1.0, width / max(abs(after - before), 1.0e-4)));
                    light += (lit.x * part_km * (1.66 * UNREAL_AURORA_SHEET) / width * mix(last_oval, oval, at))
                        * unreal_aurora_light(unreal_aurora_place(c / r_c), (r_c - surface_radius) * KM_PER_UNIT, mix(last_arcs.x, arcs.x, at), along_km, time);
                }
                before = after;
            }
        }
        last_haze = haze;
        last_arcs = arcs;
        last_oval = oval;
        last_t = t;
        last_known = known;
    }
    return light;
}

// The green an aurora overhead casts on the clouds under it.
vec3 unreal_aurora_cloud_bounce(vec3 n, vec3 sun, float sun_irradiance) {
    vec2 q = unreal_aurora_place(n);
    if (dot(q, q) > UNREAL_AURORA_REACH * UNREAL_AURORA_REACH) return vec3(0.0);
    return UNREAL_AURORA_GREEN * (0.10 * unreal_aurora_oval(length(q - unreal_aurora_centre(sun)), dot(n, sun))
        * (PI / UP_SUN_LUX) * sun_irradiance);
}

// The aurora along `ray`, in two parts: up to the point where the ray is lowest,
// and from there on, which the Earth hides from the rays that meet it.
void unreal_aurora_layers(vec3 camera, vec3 ray, vec3 sun, float pixel_angle, out vec3 front, out vec3 behind) {
    front = behind = vec3(0.0);
    float b = dot(camera, ray);
    float cam2 = dot(camera, camera);
    float disc_top = b * b - (cam2 - UNREAL_AURORA_TOP_R * UNREAL_AURORA_TOP_R);
    if (disc_top <= 0.0) return;
    float root_top = sqrt(disc_top);
    float t0 = max(-b - root_top, 0.0);
    float t1 = -b + root_top;
    if (t1 <= t0) return;

    // The oval lies within a cone around the magnetic axis (see the cut).
    float camera_up = dot(camera, UNREAL_DIPOLE);
    float ray_up = dot(ray, UNREAL_DIPOLE);
    const float RIM = 1.0 - UNREAL_AURORA_REACH * UNREAL_AURORA_REACH;
    vec3 cone = vec3(ray_up * ray_up - RIM, camera_up * ray_up - RIM * b, camera_up * camera_up - RIM * cam2);

    // The shell's hole, 98 km up, splits the ray at its lowest point; a ray
    // that passes over the hole is split there too, so nothing jumps.
    float hole = sqrt(max(b * b - (cam2 - UNREAL_AURORA_BOT_R * UNREAL_AURORA_BOT_R), 0.0));
    float time = frame.celestial_state.w;
    vec2 centre = unreal_aurora_centre(sun);
    front = unreal_aurora_stretch(camera, ray, sun, centre, cone, t0, min(t1, -b - hole), false, pixel_angle, time);
    // (A little way below the limb too: the picture reads between pixels.)
    float low = surface_radius + 3.0 * pixel_angle * min(b, 0.0);
    if (b >= 0.0 || b * b <= cam2 - low * low) {
        behind = unreal_aurora_stretch(camera, ray, sun, centre, cone, max(t0, -b + hole), t1, true, pixel_angle, time);
    }
}

// The layers' light as the picture shows it.
vec3 unreal_aurora_radiance(vec3 light, vec3 camera, vec3 sun, float sun_irradiance) {
    light *= unreal_aurora_recorded(camera, sun) * UP_AURORA_BRIGHTNESS * 0.011 * (PI / UP_SUN_LUX) * sun_irradiance;
    return light / (1.0 + 0.18 * dot(light, vec3(0.2126, 0.7152, 0.0722)));
}

#endif

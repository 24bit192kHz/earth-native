// IncredibleEarth80K max-realism Earth ground, tiled 32K clouds (with planar
// polar cap projection), night city glow + cloud underglow, and atmosphere rim.
// Included by shaders/earth_textured.frag when CLOUD_LOOK == 1.
#ifndef UNREAL_EARTH_GLSL
#define UNREAL_EARTH_GLSL

const float UNREAL_TEXEL_KM = 40075.0 / 32768.0;
const float UNREAL_CLOUD_RELIEF = 3.6;
const float UNREAL_CLOUD_GAIN = 1.4;
const float UNREAL_DETAIL_GAIN = 0.08;
const float UNREAL_DETAIL_RELIEF = 0.06;
// How much wider than a pixel the detail is read: at 1 it was grain.
const float UNREAL_DETAIL_SOFTNESS = 1.8;

// The look doubles its ground map (Blend_Overlay in M_EarthGround80K) and clips
// it at 1, which printed the Sahara as one flat yellow and the Tibetan plateau
// as orange speckle: red ran out first. Dark ground is doubled still; bright
// ground by UNREAL_GROUND_BRIGHT of that, which keeps all of its contrast under
// the clip, and only snow and salt ease into white. The brightest channel is
// what is scaled, so the hue holds (ISS075-E-31051 beside the same view).
const float UNREAL_GROUND_BRIGHT = 0.72;
// The look's floor under the ground map, 0.02, in the hue of what is that dark:
// forest. The grey one left the taiga and the Congo navy under the blue air.
const vec3 UNREAL_GROUND_FLOOR = vec3(0.014, 0.0225, 0.010);
const float UNREAL_GROUND_SATURATION = 0.72;
// The sea's own colour. Mapped like the land (doubled over a grey floor) it
// held 1.6 times the red of the crew's wide frames beside the same white cloud
// ((77, 112, 156) for (46, 89, 138) in ISS075-E-200251): a milky sea.
const float UNREAL_SEA_GAIN = 1.3;
const vec3 UNREAL_SEA_LIGHT = vec3(0.020, 0.036, 0.008);
vec3 unreal_sea_albedo(vec3 map) {
    return map * UNREAL_SEA_GAIN + UNREAL_SEA_LIGHT;
}

// How high the clouds stand that shade the ground, and how much of the sea's
// light their shadow takes (the air's own light stays).
const float UNREAL_SHADOW_CLOUD_KM = 4.0;
const float UNREAL_SHADOW_SEA = 0.45;

vec3 unreal_ground_albedo(vec3 base) {
    vec3 doubled = 2.0 * mix(vec3(dot(base, vec3(0.2126, 0.7152, 0.0722))), base, UNREAL_GROUND_SATURATION);
    float peak = max(max(doubled.r, doubled.g), max(doubled.b, 1.0e-4));
    float held = peak * mix(1.0, UNREAL_GROUND_BRIGHT, smoothstep(0.15, 0.6, peak));
    float over = max(held - 0.75, 0.0);
    return doubled * ((min(held, 0.75) + over / (1.0 + over / 0.22)) / peak);
}

// The haze over land, thickest where it is dry: this look's air is clean, and
// blue air over orange ground made Arabia and the Sahara mauve toward the
// horizon, where the crew's pictures show them under pale dust
// (ISS075-E-31051). The dust's albedo, and how much of the ground it hides;
// `around` is the ground of the 10 km around (alpha 1: not known).
const vec3 UNREAL_DUST = vec3(0.68, 0.74, 0.56);
float unreal_dust(vec4 around, float view_cos, float mu_sun) {
    float dry = 0.0;
    if (around.a < 0.9) {
        dry = smoothstep(0.04, 0.16, dot(around.rgb, vec3(0.2126, 0.7152, 0.0722)) / (1.0 - around.a))
            * smoothstep(1.02, 1.25, around.r / max(around.g, 1.0e-4));
    }
    return (1.0 - exp(-mix(0.02, 0.09, dry) / (view_cos + 0.04))) * smoothstep(-0.05, 0.1, mu_sun);
}

bool unreal_cloud_vt_enabled() {
    return (uint(frame.material_state.x) & 2048u) != 0u;
}

float unreal_pow15(float x) {
    float c = max(x, 0.0);
    return c * sqrt(c);
}

// Half-texel clamped reads into the vertically split `unreal-aux.bgra` atlas
// (top half: 4 formation masks; bottom half: desert/land/city-glow/city-core)
// preventing any bilinear bleed across the v = 0.5 seam near poles.
vec4 unreal_masks_sample(vec2 muv) {
    float half_v = 0.5 / float(textureSize(cloud_props_map, 0).y);
    return textureLod(cloud_props_map, vec2(muv.x, clamp(0.5 * muv.y, half_v, 0.5 - half_v)), 0.0);
}

vec4 unreal_aux_sample(vec2 muv) {
    float half_v = 0.5 / float(textureSize(cloud_props_map, 0).y);
    return textureLod(cloud_props_map, vec2(muv.x, clamp(0.5 + 0.5 * muv.y, 0.5 + half_v, 1.0 - half_v)), 0.0);
}

bool unreal_cloud_tile_coords(vec2 uv, int mip, uint cols, out vec2 origin_px, out vec2 local_px) {
    uvec2 dims = uvec2(128u >> uint(mip), 64u >> uint(mip));
    vec2 wuv = fract(uv);
    vec2 grid = wuv * vec2(dims);
    uvec2 page = min(uvec2(grid), dims - 1u);
    uint slot = texelFetch(unreal_cloud_page_table, ivec3(ivec2(page), CLOUD_PAGES + mip), 0).r;
    if (slot == 0xffffffffu) return false;
    origin_px = vec2(float(slot % cols), float(slot / cols)) * 264.0;
    local_px = fract(grid) * 256.0 + 4.0;
    return true;
}

float unreal_cloud_vt_level(vec2 uv, int mip, uint cols, vec2 inv_atlas) {
    for (int m = mip; m < 2; ++m) {
        vec2 origin, local;
        if (unreal_cloud_tile_coords(uv, m, cols, origin, local)) {
            return textureLod(unreal_cloud_atlas, (origin + local) * inv_atlas, 0.0).r;
        }
    }
    return textureLod(clouds_ba, uv, 0.0).r;
}

// 4-tap cubic B-spline inside a 264x264 wrapped BC4 tile (or full resident mip 0).
// Engaged only under true magnification (lod < -0.5) so native 1:1 views stay
// razor-sharp with a single hardware bilinear tap.
float unreal_cloud_bspline(sampler2D tex, vec2 origin_px, vec2 local_px, vec2 inv_size) {
    vec2 p = local_px - 0.5;
    vec2 i = floor(p);
    vec2 f = p - i;
    vec2 f2 = f * f;
    vec2 f3 = f2 * f;
    vec2 w0 = (1.0 - 3.0 * f + 3.0 * f2 - f3) * (1.0 / 6.0);
    vec2 w1 = (4.0 - 6.0 * f2 + 3.0 * f3) * (1.0 / 6.0);
    vec2 w2 = (1.0 + 3.0 * f + 3.0 * f2 - 3.0 * f3) * (1.0 / 6.0);
    vec2 w3 = f3 * (1.0 / 6.0);
    vec2 g0 = w0 + w1;
    vec2 g1 = w2 + w3;
    vec2 uv0 = (origin_px + i + 0.5 - 1.0 + w1 / g0) * inv_size;
    vec2 uv1 = (origin_px + i + 0.5 + 1.0 + w3 / g1) * inv_size;
    return g0.y * (g0.x * textureLod(tex, vec2(uv0.x, uv0.y), 0.0).r
                 + g1.x * textureLod(tex, vec2(uv1.x, uv0.y), 0.0).r)
         + g1.y * (g0.x * textureLod(tex, vec2(uv0.x, uv1.y), 0.0).r
                 + g1.x * textureLod(tex, vec2(uv1.x, uv1.y), 0.0).r);
}

// The ground of today: how white it is, NOAA's daily chart of snow and ice
// (pipeline/snow_cover.py write_white) on an equal-area map of the north seen
// from over the pole, 22 N in the middle of its edges, 2.8 km cells.
const float UNREAL_WHITE_REACH = 0.79082;
const float UNREAL_WHITE_KM = 2.78;
const vec3 UNREAL_SNOW = vec3(0.80, 0.82, 0.86);
const float UNREAL_SNOW_DEPTH = 0.9;

float unreal_white(vec3 normal, float pixel_km) {
    if (!live_snow() || normal.z < 0.3) return 0.0;
    vec2 uv = 0.5 + normal.xy * (0.5 / UNREAL_WHITE_REACH) * inversesqrt(1.0 + normal.z);
    float white = textureLod(snow_cover, uv, log2(max(pixel_km / UNREAL_WHITE_KM, 1.0))).r;
    // Smooth along the snow's edge, where its cells would show.
    if (white > 0.0 && white < 1.0 && pixel_km < UNREAL_WHITE_KM) {
        vec2 size = vec2(textureSize(snow_cover, 0));
        white = unreal_cloud_bspline(snow_cover, vec2(0.0), uv * size, 1.0 / size);
    }
    return white;
}

// How much of a texel of the summer map its snow hides. `white` is the share
// of the ground it covers around here, measured from orbit; within that it
// takes the texels that are open and bright, or that `first` favours, before
// dark trees, so its edge follows the land and not the map's cells. A canopy
// (dark and green) hides most of the snow under it, and streets are cleared
// (`lamps`): the crew see white plains with grey towns and dark woods
// (iss075e0327335, iss068e044249).
// The snow that the summer map has itself, on glaciers and ice sheets (and
// salt, as white): sand is as bright, but holds a third of the blue.
float unreal_lasting_snow(vec3 map) {
    return smoothstep(0.30, 0.60, map.b);
}

float unreal_snow_cover(float white, vec3 map, float first, float lamps) {
    float bright = smoothstep(0.006, 0.06, dot(map, vec3(0.2126, 0.7152, 0.0722)));
    float trees = (1.0 - bright) * smoothstep(0.0, 0.12, (map.g - map.r) / max(map.g + map.r, 1.0e-4));
    first = clamp(first + (1.0 - trees) * (1.0 + bright) - 1.6, -1.0, 1.0);
    float lying = clamp(white + 2.2 * first * white * (1.0 - white), 0.0, 1.0);
    return lying * (1.0 - 0.7 * trees) * (1.0 - 0.5 * smoothstep(0.4, 3.0, lamps));
}

// Long streaks as the wind draws them on water, in standard deviations about
// 0: the cloud tile's height, read 3 km wide and 15 long and bent by the
// cloud map's own large shapes.
const mat2 UNREAL_WIND_LATTICE = mat2(41.0, 3.0, -4.0, 9.0);
float unreal_streaks(vec2 uv, vec2 dx, vec2 dy, out float bend) {
    bend = textureLod(clouds_ba, uv * 3.0 + vec2(0.37, 0.11), 5.5).r;
    mat2 footprint = UNREAL_WIND_LATTICE * mat2(dx, dy) * UNREAL_DETAIL_SOFTNESS;
    return 8.0 * (textureGrad(tiling_noise, UNREAL_WIND_LATTICE * uv + bend * vec2(0.06, 0.16),
        footprint[0], footprint[1]).r - 128.0 / 255.0);
}

// The season: `gone` is the share of the place's summer green that is gone
// today (src/ground_today.rs). Green texels turn toward what is left when the
// leaves are: dry grass and stubble reflect about 3.2, 1.5 and 2.2 times a
// green field's red, green and blue, bare branches and litter 2.2, 1.0 and 1.5
// times a canopy's. Rock, soil and towns stay as they are.
vec3 unreal_season(vec3 map, float gone) {
    float bright = smoothstep(0.006, 0.06, dot(map, vec3(0.2126, 0.7152, 0.0722)));
    float green = (map.g - map.r) / max(map.g + map.r, 1.0e-4);
    return map * (1.0 + (mix(vec3(2.2, 1.0, 1.5), vec3(3.2, 1.5, 2.2), bright) - 1.0) * (gone * smoothstep(0.0, 0.2, green)));
}

// The most a pixel's footprint may be drawn out in a tile: as many taps are
// read along it. The level is at most twice as fine as its short side, so the
// outer taps lie three texels out, inside the tile's 4 px border.
const float UNREAL_TILE_ANISOTROPY = 4.0;

// One level of the tiles, read along the footprint (`dx`, `dy` in the map's
// uv). By hand, not by an anisotropic sampler: some drivers ignore the given
// gradients there, and draw the tiles' borders.
float unreal_cloud_vt_grad(vec2 uv, vec2 dx, vec2 dy, int mip, uint cols, vec2 inv_atlas) {
    for (int m = mip; m < 2; ++m) {
        vec2 origin, local;
        if (unreal_cloud_tile_coords(uv, m, cols, origin, local)) {
            vec2 texels = vec2(uvec2(32768u, 16384u) >> uint(m));
            vec2 a = dx * texels, b = dy * texels;
            float aa = dot(a, a), bb = dot(b, b);
            float along2 = max(aa, bb);
            float across = max(abs(a.x * b.y - a.y * b.x) * inversesqrt(max(along2, 1.0e-6)), 1.0);
            float taps = clamp(ceil(sqrt(along2) / across - 0.25), 1.0, UNREAL_TILE_ANISOTROPY);
            vec2 step_uv = (aa > bb ? a : b) * (inv_atlas / taps);
            vec2 at = (origin + local) * inv_atlas - step_uv * (0.5 * taps - 0.5);
            float sum = 0.0;
            for (float t = 0.0; t < taps; t += 1.0) {
                sum += textureLod(unreal_cloud_atlas, at + step_uv * t, 0.0).r;
            }
            return sum / taps;
        }
    }
    return textureGrad(clouds_ba, uv, dx, dy).r;
}

// A pixel's footprint on the ground, km: its long side, and the side that
// sets how fine a level is read. The ISS sees the ground at a slant: by the
// long side alone its clouds were blurred two or three times over sideways.
vec2 unreal_footprint(vec2 dx, vec2 dy, float ucl) {
    vec2 km = vec2(40075.0 * ucl, 20037.5);
    vec2 a = dx * km, b = dy * km;
    float along = max(length(a), length(b));
    float across = abs(a.x * b.y - a.y * b.x) / max(along, 1.0e-6);
    return vec2(along, max(across, along / UNREAL_TILE_ANISOTROPY));
}

// 32K tiled BC4 cache + 8x anisotropic 8K tail (1 tap at native ISS scale;
// cubic B-spline only when magnified >1.4x; single rounded-mip tap for shadows/slope).
float unreal_cloud_tap_grad(vec2 uv, vec2 dx, vec2 dy, float lod, bool high_quality) {
    if (unreal_cloud_vt_enabled()) {
        if (lod >= 2.0) {
            return textureGrad(clouds_ba, uv, dx, dy).r;
        }
        ivec2 atlas_sz = textureSize(unreal_cloud_atlas, 0);
        uint cols = max(uint(atlas_sz.x) / 264u, 1u);
        vec2 inv_atlas = 1.0 / vec2(atlas_sz);
        if (!high_quality) {
            int m = clamp(int(floor(lod + 0.5)), 0, 2);
            return m >= 2 ? textureLod(clouds_ba, uv, 0.0).r
                          : unreal_cloud_vt_level(uv, m, cols, inv_atlas);
        }
        if (lod < -0.5) {
            vec2 origin, local;
            if (unreal_cloud_tile_coords(uv, 0, cols, origin, local)) {
                return unreal_cloud_bspline(unreal_cloud_atlas, origin, local, inv_atlas);
            }
            return unreal_cloud_vt_grad(uv, dx, dy, 1, cols, inv_atlas);
        }
        if (lod <= 0.10) {
            return unreal_cloud_vt_grad(uv, dx, dy, 0, cols, inv_atlas);
        }
        int first = int(floor(lod));
        float blend = lod - float(first);
        float c0 = unreal_cloud_vt_grad(uv, dx, dy, first, cols, inv_atlas);
        if (blend < 0.08) return c0;
        float c1 = first == 0 ? unreal_cloud_vt_grad(uv, dx, dy, 1, cols, inv_atlas)
                              : textureGrad(clouds_ba, uv, dx, dy).r;
        return mix(c0, c1, blend);
    }
    if (!high_quality || lod >= -0.5) {
        return textureGrad(clouds_ba, uv, dx, dy).r;
    }
    vec2 size = vec2(textureSize(clouds_ba, 0));
    return unreal_cloud_bspline(clouds_ba, vec2(0.0), uv * size, 1.0 / size);
}

float unreal_cloud_tap(vec2 uv, float lod, bool high_quality) {
    vec2 iso = vec2(exp2(max(lod, 0.0)) / 32768.0, 0.0);
    return unreal_cloud_tap_grad(uv, iso, vec2(0.0, iso.x * 2.0), lod, high_quality);
}

// Singularity-free planar polar projection (matches M_Clouds ProjectedPoleClouds).
float unreal_pole_field(vec3 n, float footprint_km, vec2 shift, bool high_quality) {
    float hemi = n.z >= 0.0 ? 0.0 : 1.0;
    vec2 p = n.xy * 1.15 + shift * 0.5;
    vec2 p2 = vec2(0.60 * p.x - 0.80 * p.y, 0.80 * p.x + 0.60 * p.y);
    vec2 uv1 = fract(p * 0.85 + vec2(0.17 + 0.43 * hemi, 0.31 + 0.37 * hemi));
    vec2 uv2 = fract(p2 * 1.25 + vec2(0.61 - 0.29 * hemi, 0.73 - 0.41 * hemi));
    float lod = max(log2(max(footprint_km / (UNREAL_TEXEL_KM * 0.65), 1.0e-4)), 0.0);
    float c1 = pow(clamp(unreal_cloud_tap(uv1, lod, high_quality), 0.0, 1.0), 1.45);
    float c2 = pow(clamp(unreal_cloud_tap(uv2, lod + 0.5, false), 0.0, 1.0), 1.55);
    return clamp(max(1.25 * c1, 0.95 * c2), 0.0, 1.0);
}

// Evaluate M_Clouds' 3-layer combined field at (uv, n), blending in planar polar clouds.
float unreal_field_sample(
    vec2 uv, vec2 dx, vec2 dy, vec3 n, float footprint_km, vec2 shift,
    bool high_quality, out vec4 masks_out, out vec4 aux_out
) {
    float pole_w = smoothstep(UP_POLE_LAT_START, UP_POLE_LAT_END, abs(n.z));
    vec2 muv = vec2(fract(uv.x + shift.x / UP_TILING.x), clamp(uv.y + shift.y / UP_TILING.x, 0.0, 1.0));
    masks_out = unreal_masks_sample(muv);
    aux_out = unreal_aux_sample(muv);
    float desert = aux_out.r;
    float eq = 0.0;
    if (pole_w < 0.999 && desert > 0.001) {
        float base_lod = log2(max(footprint_km / UNREAL_TEXEL_KM, 1.0e-4));
        float lod1 = base_lod + log2(UP_TILING.x);
        float lod2 = base_lod + log2(UP_TILING.y);
        float c1 = masks_out.r > 0.001
            ? unreal_pow15(unreal_cloud_tap_grad(fract(UP_TILING.x * uv + UP_OFFSET1 + shift), dx * UP_TILING.x, dy * UP_TILING.x, lod1, high_quality))
            : 0.0;
        float c2 = masks_out.g > 0.001
            ? unreal_pow15(unreal_cloud_tap_grad(fract(UP_TILING.y * uv + UP_OFFSET2 + shift), dx * UP_TILING.y, dy * UP_TILING.y, lod2, high_quality))
            : 0.0;
        float l1 = UP_FORMATION.x * masks_out.r * c1;
        float l12 = l1 + UP_FORMATION.y * masks_out.g * (max(c2, l1) - l1);
        eq = desert * (l12 + masks_out.a * (max(masks_out.b, l12) - l12));
    }
    if (pole_w > 0.001) {
        float polar = unreal_pole_field(n, footprint_km, shift, high_quality);
        return mix(eq, polar, pole_w);
    }
    return eq;
}

// Cloud structure finer than the 32K map's 0.6 km texels, which the ISS views
// (0.15-0.35 km a pixel) magnify into blur: x the height of the map's own
// structure at a finer scale (src/cloud_detail_tile.rs) in standard
// deviations, yz its slope per km eastward and southward. The lattice turns the
// tile 26 degrees off the map's rows and repeats it a whole number of times
// around the globe.
const mat2 UNREAL_DETAIL_LATTICE = mat2(230.0, 114.0, -57.0, 115.0);
vec3 unreal_cloud_detail(vec2 uv, vec2 dx, vec2 dy) {
    mat2 footprint = UNREAL_DETAIL_LATTICE * mat2(dx, dy) * UNREAL_DETAIL_SOFTNESS;
    vec3 s = textureGrad(tiling_noise, UNREAL_DETAIL_LATTICE * uv, footprint[0], footprint[1]).rgb - 128.0 / 255.0;
    return vec3(8.0 * s.x, 16.0 * (0.896 * s.y + 0.444 * s.z), 16.0 * (0.896 * s.z - 0.444 * s.y));
}

// The same around the poles, where the lattice above is squeezed between the
// meridians: laid flat over the pole, at the same size on the ground. The
// slope comes out along `east` and `south` as well.
const float UNREAL_DETAIL_POLAR = 6378.137 / 156.1;
vec3 unreal_polar_detail(vec3 n, vec3 east, vec3 south, vec3 dx, vec3 dy) {
    const float scale = UNREAL_DETAIL_POLAR * UNREAL_DETAIL_SOFTNESS;
    vec3 s = textureGrad(tiling_noise, UNREAL_DETAIL_POLAR * n.xy, scale * dx.xy, scale * dy.xy).rgb - 128.0 / 255.0;
    return vec3(8.0 * s.x, 16.0 * dot(s.yz, east.xy), 16.0 * dot(s.yz, south.xy));
}

// Ice on a sea or a lake: how much of the water it covers, and how much of the
// ground is as white as snow with it. `white` holds the ice's share of the
// water around, from a half up (pipeline/snow_cover.py white_map), `open_sea`
// the water's share of the 40 km around. Fast to the shore or on a lake it is
// one white sheet. In the open it drifts, torn into floes and drawn out into
// eddies and tongues, grey where it is thin (iss012e15918, STS099-722-077,
// iss030e162344): shapes that the cloud map has, read 16 times as small.
vec2 unreal_ice(float white, float open_sea, vec2 uv, vec2 dx, vec2 dy) {
    float edge = clamp(2.0 - 2.0 * white, 0.0, 1.0);
    float pack = smoothstep(0.55, 0.95, open_sea);
    float drift = sqrt(textureGrad(clouds_ba, 16.0 * uv + vec2(0.37, 0.11), 16.0 * dx, 16.0 * dy).r);
    // From open water to a closed sheet over a wide range: with a narrow one
    // the ice was cut out like paper, white or nothing.
    float over = drift - mix(-0.09, 0.05, pack) - edge * (0.30 + 0.60 * edge * edge);
    float cover = smoothstep(-0.08, 0.18, over);
    if (cover <= 0.0) return vec2(0.0);
    float grain = unreal_cloud_detail(uv, dx, dy).x;
    float cracks = smoothstep(-0.6, -2.0, grain);
    float sheet = 0.88 + 0.10 * (drift - 0.5) + 0.03 * grain;
    float floes = 0.26 + 0.70 * smoothstep(0.0, 0.42, over) + 0.04 * grain;
    float bright = mix(sheet, floes, pack) * (1.0 - 0.5 * pack * cracks);
    return cover * vec2(1.0, clamp(bright, 0.12, 0.98));
}

// Fast 1-direction neighbor tap reusing centre masks & desert (zero atan/asin,
// samples >= mip 1 for smooth, L2-friendly relief gradient). It fades into the
// polar field as the clouds do: a switch halfway lit them two ways along a
// straight line at 67 degrees.
float unreal_field_neighbor(vec2 uv, vec3 n, float footprint_km, vec4 masks, float desert) {
    float pole_w = smoothstep(UP_POLE_LAT_START, UP_POLE_LAT_END, abs(n.z));
    float eq = 0.0;
    if (pole_w < 0.999 && desert > 0.001) {
        float base_lod = max(log2(max(footprint_km / UNREAL_TEXEL_KM, 1.0e-4)), 0.5);
        float lod1 = base_lod + log2(UP_TILING.x);
        float lod2 = base_lod + log2(UP_TILING.y);
        float c1 = masks.r > 0.001 ? unreal_pow15(unreal_cloud_tap(fract(UP_TILING.x * uv + UP_OFFSET1), lod1, false)) : 0.0;
        float c2 = masks.g > 0.001 ? unreal_pow15(unreal_cloud_tap(fract(UP_TILING.y * uv + UP_OFFSET2), lod2, false)) : 0.0;
        float l1 = UP_FORMATION.x * masks.r * c1;
        float l12 = l1 + UP_FORMATION.y * masks.g * (max(c2, l1) - l1);
        eq = desert * (l12 + masks.a * (max(masks.b, l12) - l12));
    }
    if (pole_w <= 0.001) return eq;
    return mix(eq, unreal_pole_field(n, max(footprint_km, 2.5), vec2(0.0), false), pole_w);
}

float unreal_opacity(float m, float sun_mu, float view_mu) {
    float day = sun_mu / UP_DAY_LINE + UP_DAY_REACH;
    float veil = clamp(day, 0.0, 0.4);
    float m106 = (clamp(day, 0.0, 1.0) + 0.31) * pow(max(m, 0.0), 1.3);
    float o = veil + mix(m106, m, UP_TOP_DENSITY);
    return clamp(pow(max(o * UP_MASTER_OPACITY, 0.0), UP_MASTER_OPACITY), 0.0, 1.0)
         * max(1.0 - UP_HORIZON_EDGE * pow(1.0 - clamp(view_mu, 0.0, 1.0), UP_HORIZON_CONTRAST), 0.0);
}

// Sunglint on the sea, white ground under a zenith Sun being 1: Cox and Munk's
// waves. The look's own water (GGX, roughness 0.63) laid a flat mauve sheen
// over whole seas; the crew's frames show a silver patch with long streaks in
// it, where the wind drops or freshens: a calm streak is brighter in the middle
// of the glint and darker at its edge.
const float UNREAL_GLINT = 0.6;
float unreal_sunglint(vec3 normal, vec3 sun, vec3 ray, vec2 map_uv, vec2 map_dx, vec2 map_dy) {
    float nh = dot(normal, normalize(sun - ray));
    // Past slopes of 0.6 no wind here leaves a thousandth of the glint.
    if (nh < 0.857) return 0.0;
    float bend;
    float gusts = unreal_streaks(map_uv, map_dx, map_dy, bend);
    float wind = clamp(4.4 + 2.0 * bend + 0.45 * gusts, 2.5, 9.0);
    return UNREAL_GLINT * cox_munk_glint(normal, sun, ray, 0.003 + 0.00512 * wind);
}

// City lights: the measured radiance (VIIRS, 1 = 25 nW cm-2 sr-1), which this
// look's exposure happens to take as it is. The film curve does the rest, as in
// the crew's cameras: a lamp's orange is orange where it is faint, gold in a
// suburb, white in a city's heart. The look's own two masks (Black Marble to
// the 1.25th and 4th power) left every town one flat clipped yellow with a hard
// edge and no village at all.
const vec3 UNREAL_SODIUM = vec3(1.0, 0.47, 0.08);
const vec3 UNREAL_WHITE_LAMP = vec3(1.0, 0.72, 0.42);
const vec3 UNREAL_COOL_LAMP = vec3(0.86, 1.0, 0.86);
// What a cloud deck over a city gives back upward of its light, and the clear
// air over it.
const float UNREAL_LAMP_CLOUD = 0.22;
const float UNREAL_LAMP_AIR = 0.012;

// Street lamps come on as the Sun sets and are all lit with it 4 degrees down.
float unreal_lamps_on(float mu_sun) {
    return 1.0 - smoothstep(-0.07, 0.0, mu_sun);
}

vec3 unreal_lamp_colour(vec2 kind) {
    return UNREAL_WHITE_LAMP + (UNREAL_SODIUM - UNREAL_WHITE_LAMP) * kind.x + (UNREAL_COOL_LAMP - UNREAL_WHITE_LAMP) * kind.y;
}

// The night map between its texels. It stores logarithms, and blending those
// shrank a village to a spark finer than a pixel: a lens blends the light.
float unreal_lamp_level(vec2 uv, int mip) {
    uint slot;
    vec2 local;
    if (!static_page(uv, mip, slot, local)) return nasa_lights(textureLod(night_emission, uv, 0.0).r);
    vec2 size = vec2(textureSize(static_night_atlas, 0));
    uint cols = max(uint(size.x) / 264u, 1u);
    vec2 at = vec2(float(slot % cols), float(slot / cols)) * 264.0 + local * 256.0 + 3.5;
    vec2 f = fract(at);
#ifdef WEB
    ivec2 corner = ivec2(floor(at));
    vec4 s = vec4(texelFetch(static_night_atlas, corner + ivec2(0, 1), 0).r, texelFetch(static_night_atlas, corner + ivec2(1, 1), 0).r,
        texelFetch(static_night_atlas, corner + ivec2(1, 0), 0).r, texelFetch(static_night_atlas, corner, 0).r);
#else
    vec4 s = textureGather(static_night_atlas, (floor(at) + 1.0) / size);
#endif
    return mix(mix(nasa_lights(s.w), nasa_lights(s.z), f.x), mix(nasa_lights(s.x), nasa_lights(s.y), f.x), f.y);
}

float unreal_lamp_map(vec2 uv, vec2 dx, vec2 dy) {
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    int mips = int(svt.base_dimensions_mip_count_enabled.z);
    float level = max(static_lod(dx, dy), 0.0);
    if (!static_vt() || level >= float(mips)) return nasa_lights(textureGrad(night_emission, uv, dx, dy).r);
    int first = int(level);
    float fine = unreal_lamp_level(uv, first);
    float blend = level - float(first);
    if (blend < 1.0 / 256.0) return fine;
    float coarse = first + 1 < mips ? unreal_lamp_level(uv, first + 1) : nasa_lights(textureLod(night_emission, uv, 0.0).r);
    return mix(fine, coarse, blend);
}

vec3 unreal_city_lights(vec2 map_uv, vec2 dx, vec2 dy, float mu_sun, float water) {
    float lit = unreal_lamp_map(map_uv, dx, dy);
    vec2 shares = lamp_shares(map_uv);
    vec3 light = vec3(0.0);
    if (lit > 0.0) {
        // Streets and squares finer than the map's 0.6 km (the pattern's mean
        // is 1, and its mips fade to that): alpha of the cloud tile.
        mat2 footprint = UNREAL_DETAIL_LATTICE * mat2(dx, dy);
        float streets = 4.0 * textureGrad(tiling_noise, UNREAL_DETAIL_LATTICE * map_uv, footprint[0], footprint[1]).a;
        light = unreal_lamp_colour(lamp_district(map_uv, dx, dy, shares)) * (lit * streets * (1.0 - 0.85 * water));
    }
    light += unreal_lamp_colour(shares) * (UNREAL_LAMP_AIR * city_glow_at(map_uv, 1.0));
    return light * unreal_lamps_on(mu_sun);
}

// The same light through a cloud deck: a soft glow ~10 km wide over each town.
vec3 unreal_city_cloud_glow(vec2 map_uv, float mu_sun, float cloud) {
    vec2 size = vec2(textureSize(night_emission, 0));
    float around = nasa_glow(unreal_cloud_bspline(night_emission, vec2(0.0), fract(map_uv) * size, 1.0 / size));
    return unreal_lamp_colour(lamp_shares(map_uv))
        * (UNREAL_LAMP_CLOUD * unreal_lamps_on(mu_sun) * around * cloud * (1.0 - 0.5 * cloud));
}

// Single-pass M_Clouds shading with smooth 1-tap sunward relief, atmospheric
// terminator reddening, and subtle tight megacity underglow (returns shared uaux).
// What the look paints its clouds with by day, for a cloud `um` thick: under
// the Sun, and (`shade`) out of it.
vec3 unreal_day_paint(float um, float mu, out vec3 shade) {
    float ud = clamp(mu / UP_DAY_LINE + UP_DAY_REACH, 0.0, 0.4);
    vec3 uc = UP_DAY_CLOUDS_RAW * (UP_DAY_BRIGHTNESS - mu / UP_DAY_LINE * 0.5);
    vec3 us = clamp(vec3(1.0, 0.420223, 0.0) * 1500.0
        * (clamp(mu + UP_SUNSET_REACH_NIGHT, 0.0, 1.0) * 0.25)
        * max((mu + UP_SUNSET_REACH_DAY) * -0.25, 0.0), 0.0, 1.0);
    vec3 usun = max(us - UP_SUNSET_LOW_CUT, vec3(0.0)) / (1.0 - UP_SUNSET_LOW_CUT) * um * UP_SUNSET_COLOR;
    vec3 udc = um * ud * uc;
    shade = UP_DAY_CLOUDS_RAW * um * ud * UP_SHADOW_TINT_BRIGHTNESS * UP_SHADOW_TINT;
    return (clamp((usun + udc) * (UP_SUNSET_HIGHLIGHT * clamp(mu, 0.0, 1.0)), 0.0, 1.0) + udc) * 0.5;
}

// The daylight a snow field sends up. In the crew's pictures snow and cloud
// under one Sun are equally white (iss074e0603570), so it takes the light this
// look gives a thick cloud, through the air above the ground: by the plain
// cosine it lay mud-brown beside clouds four times as bright. Its slopes
// (`slope_dot`) share that light out by the cosine, as real ones do: a low Sun
// draws every ridge.
vec3 unreal_snow_light(float mu_sun, float slope_dot, vec3 beam) {
    vec3 shade;
    vec3 lit = unreal_day_paint(UNREAL_SNOW_DEPTH, mu_sun, shade);
    float slope = clamp(slope_dot / max(mu_sun, 0.08), 0.0, 2.4);
    // Half of what the air takes from a low sunbeam comes down from the sky,
    // and it is the blue half: snow stays white where the beam is orange.
    vec3 snow = lit * mix(vec3(1.0), sqrt(beam), smoothstep(0.35, -0.02, mu_sun))
            * ((0.40 + 0.25 * mu_sun) * mix(1.0, slope, smoothstep(-0.02, 0.06, mu_sun)))
        + shade * (PI / UP_SUN_LUX);
    return mix(vec3(dot(snow, vec3(0.2126, 0.7152, 0.0722))), snow, 0.55) * UNREAL_CLOUD_GAIN;
}

vec4 unreal_cloud_layer_eval(
    vec3 cloud_normal, vec2 cloud_uv, vec2 udx, vec2 udy, float view_mu, float cloud_mu,
    vec3 sun, vec3 moon, vec3 aurora_bounce, float sun_irradiance,
    out float cloud_field_out, out vec4 aux_out
) {
    float ucl = sqrt(max(1.0 - cloud_normal.z * cloud_normal.z, 0.0));
    vec2 footprint = unreal_footprint(udx, udy, ucl);
    float ukm = footprint.y;
    // One tap for the slope: neither side of the footprint, the middle.
    float slope_km = sqrt(footprint.x * footprint.y);
    vec4 masks;
    float um = clamp(unreal_field_sample(cloud_uv, udx, udy, cloud_normal, ukm, vec2(0.0), true, masks, aux_out), 0.0, 1.0);
    // Fine structure where a pixel is finer than the map: it frays edges and
    // breaks up decks, and leaves clear sky clear. Less of it by moonlight,
    // where the film curve makes more of every difference.
    float detail_w = (1.0 - smoothstep(0.45, 1.3, ukm)) * smoothstep(0.06, 0.45, um) * mix(0.7, 1.0, smoothstep(-0.07, 0.0, cloud_mu));
    vec3 detail = vec3(0.0);
    // East and south here, along u and v of the maps.
    float inv_c = 1.0 / max(ucl, 1.0e-3);
    vec3 eu = vec3(cloud_normal.y, -cloud_normal.x, 0.0) * inv_c;
    vec3 ev = cross(cloud_normal, eu);
    if (detail_w > 0.0) {
        float polar = smoothstep(0.76, 0.86, abs(cloud_normal.z));
        if (polar < 1.0) {
            detail = (1.0 - polar) * unreal_cloud_detail(cloud_uv, udx, udy);
        }
        if (polar > 0.0) {
            detail += polar * unreal_polar_detail(cloud_normal, eu, ev,
                eu * (udx.x * 2.0 * PI * ucl) + ev * (udx.y * PI), eu * (udy.x * 2.0 * PI * ucl) + ev * (udy.y * PI));
        }
        detail *= detail_w;
    }
    float smooth_um = um;
    um = clamp(um + UNREAL_DETAIL_GAIN * detail.x, 0.0, 1.0);
    cloud_field_out = um;
    float opacity = unreal_opacity(um, cloud_mu, view_mu);
    if (opacity <= 1.0e-4) {
        return vec4(0.0);
    }

    vec3 ushade;
    vec3 ubase = unreal_day_paint(um, cloud_mu, ushade);
    float moon_lift = 0.28 + 0.72 * clamp(dot(cloud_normal, moon) + 0.15, 0.0, 1.0);
    float night_weight = unreal_night_weight(cloud_mu);
    vec3 uemis = ushade + 0.3 * sqrt(um) * UP_NIGHT_CLOUDS * UP_NIGHT_CLOUDS_COLOR * moon_lift * (1.0 - night_weight)
        * UP_SHADOW_TINT_BRIGHTNESS * UP_SHADOW_TINT;

    // Smoothly ramped 1-direction analytic slope relief toward the light (zero edge
    // contour on thin wisps, zero atan/asin, and L2-friendly mip >= 1 neighbor
    // lookup): toward the Sun, or the Moon once the Sun has set on the cloud tops.
    float moon_mu = dot(cloud_normal, moon);
    bool by_moon = cloud_mu < -0.065;
    vec3 key = by_moon ? moon : sun;
    float key_mu = by_moon ? moon_mu : cloud_mu;
    float key_dot = key_mu;
    float self_shadow = 1.0;
    float relief_w = smoothstep(0.03, 0.22, um);
    if (by_moon) relief_w *= (1.0 - smoothstep(-0.13, -0.065, cloud_mu)) * smoothstep(0.0, 0.01, unreal_moon_share());
    if (relief_w > 0.0 && key_mu > -0.05) {
        vec3 s_tan = key - cloud_normal * key_mu;
        float s_len = length(s_tan);
        if (s_len > 1.0e-4) {
            s_tan /= s_len;
            float ustep = max(slope_km, 1.8);
            vec3 n_step = normalize(cloud_normal + s_tan * (ustep / 6378.137));
            vec2 duv = vec2(dot(s_tan, eu) * inv_c * (ustep / 40075.0), dot(s_tan, ev) * (ustep / 20037.5));
            float u_ahead = clamp(unreal_field_neighbor(cloud_uv + duv, n_step, slope_km, masks, aux_out.r), 0.0, 1.0);
            float slope = UNREAL_CLOUD_RELIEF * (u_ahead - smooth_um)
                + UNREAL_DETAIL_RELIEF * dot(detail.yz, vec2(dot(s_tan, eu), dot(s_tan, ev)));
            float slope_s = clamp(slope, -0.55, 0.55) * relief_w;
            vec3 unormal = normalize(cloud_normal - s_tan * slope_s);
            key_dot = dot(unormal, key);
            float low_key = 1.0 - smoothstep(0.05, 0.45, key_mu);
            self_shadow = 1.0 - 0.28 * relief_w * low_key * smoothstep(0.06, 0.45, u_ahead - smooth_um);
        }
    }
    float sun_dot = by_moon ? cloud_mu : key_dot;
    float sun_shadow = by_moon ? 1.0 : self_shadow;
    vec3 cloud_trans = cloud_mu > -0.065
        ? mix(vec3(1.0), light_transmittance(R_GROUND + UP_CLOUD_KM, cloud_mu, SUN_ANGULAR_RADIUS), smoothstep(0.35, -0.02, cloud_mu))
        : vec3(0.0);
    vec3 ulight = cloud_trans * (max(0.25 + 0.5 * sun_dot, 0.0) * sun_shadow)
        + UP_MOONLIGHT * max(0.25 + 0.5 * dot(cloud_normal, moon), 0.0);

    vec3 colour = (ubase * ulight + uemis * (PI / UP_SUN_LUX)) * sun_irradiance * UNREAL_CLOUD_GAIN
        + aurora_bounce * (0.03 * um);
    if (night_weight > 0.0) {
        // Thick tops scatter some of a low Moon's light up, as the Sun's.
        float moon_dot = by_moon ? key_dot : moon_mu;
        float moon_shadow = by_moon ? self_shadow : 1.0;
        const float r_cloud = R_GROUND + UP_CLOUD_KM;
        // Like the sunbeam on these clouds, dimmed by the air only when low.
        float moon_beam = mix(1.0, unreal_moon_beam(r_cloud, moon_mu), smoothstep(0.35, -0.02, moon_mu));
        float flat_light = max(0.15 + 0.85 * moon_mu, 0.0) * moon_beam;
        // A slope takes its share of that as it does of sunlight: thick cloud
        // glows through, by either light. (Shaded by the cosine alone, every
        // edge had a black rim and thin decks looked carved.) To the power
        // 0.85, as the film curve steepens what is dark.
        float share = pow(max(0.25 + 0.5 * moon_dot, 0.0) / max(0.25 + 0.5 * moon_mu, 0.05), 0.85) * moon_shadow;
        vec3 night = unreal_night_light(moon_beam,
            max(0.15 + 0.85 * moon_mu, 0.0) * share, 0.6 * sky_irradiance_at(r_cloud, moon_mu).g);
        colour += night * (night_weight * UNREAL_NIGHT_CLOUD_ALBEDO * sqrt(um) * unreal_night_gain(flat_light));
    }
    return vec4(colour, opacity);
}

#endif

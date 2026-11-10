// The observed-cloud model shared by the Earth pass (earth_textured.frag)
// and the cloud pre-pass (cloud_layer.frag): where inside the observed cover
// the cloud is, its opacity, albedo and top relief. The including shader
// declares FrameData `frame`, bindings 0 (tiling_noise), 5 (clouds_ba),
// 6 (cloud_props_map) and 12 (cloud_terrain_height), R_GROUND, and
// live_cloud_props() and live_cloud_detail(). Both shaders must see one
// model, or the shadows the pre-pass casts stop matching the clouds.

// Sub-grid structure the ~8 km observation cannot carry, projected
// triplanar from the sphere normal so it is isotropic on the ground with no
// lat/lon shear (which smeared it into streaks away from the prime
// meridian). The variance-preserving blend keeps its contrast where two
// projections overlap.
// Cloud noise (G, B, A of tiling_noise; pipeline cloud_noise_texture): G
// convective cells, B a 1/f^2 fractal, A fibres stretched 6:1. Each is
// normal with mean 0.5 and sd 0.15 in the texture and independent of the
// others, so a variance-preserving blend of them stays normal and the
// observed cover can be cut at a normal quantile.
// The noise texture is 2048 texels (a 208 km tile of cells at 0.1 km a
// texel; at 1024 the 104 km repeat stamped a grid on polar and dawn cloud);
// R is the 1024 field tiled 2x2. Users of R and the old scales multiply
// their coordinates by this, so a 1024 texture of an older install and the
// 2048 one read the same R and the same texel sizes.
float noise_scale() {
    return 1024.0 / float(textureSize(tiling_noise, 0).x);
}

vec4 cloud_noise4(vec3 n, float tile_km, vec2 offset, float bias) {
    vec3 p = n * (R_GROUND / tile_km);
    // The tile repeats every tile_km along each projected axis: at 3-9 km a
    // pixel the 104 km octave showed as rows of identical blocks along the
    // parallels. A slow warp moves each repeat against its neighbours: every
    // axis is shifted by both others (periods ~8-10 tiles, shear up to
    // ~0.5), so in each projection plane both directions lose the period.
    p += 0.35 * (sin(p.yzx * 0.61 + vec3(1.7, 4.1, 2.9)) + sin(p.zxy * 0.83 + vec3(5.3, 0.6, 3.8)));
    vec3 w = pow(abs(n), vec3(8.0));
    w /= w.x + w.y + w.z;
    vec4 s = w.x * texture(tiling_noise, p.yz + offset, bias)
           + w.y * texture(tiling_noise, p.zx + offset, bias)
           + w.z * texture(tiling_noise, p.xy + offset, bias);
    return 0.5 + (s - 0.5) * inversesqrt(dot(w, w));
}

// The same at an explicit LOD (from the pixel's footprint): `texture` adds a
// bias to the derivative LOD, which put the fine octave's "3.5 mips down"
// (~280 m lobes) at ~1.7 km in the usual ISS view, and derivatives are not
// defined inside the per-pixel branches it is called from.
vec4 cloud_noise4_lod(vec3 n, float tile_km, vec2 offset, float lod) {
    vec3 p = n * (R_GROUND / tile_km);
    p += 0.35 * (sin(p.yzx * 0.61 + vec3(1.7, 4.1, 2.9)) + sin(p.zxy * 0.83 + vec3(5.3, 0.6, 3.8)));
    vec3 w = pow(abs(n), vec3(8.0));
    w /= w.x + w.y + w.z;
    vec4 s = w.x * textureLod(tiling_noise, p.yz + offset, lod)
           + w.y * textureLod(tiling_noise, p.zx + offset, lod)
           + w.z * textureLod(tiling_noise, p.xy + offset, lod);
    return 0.5 + (s - 0.5) * inversesqrt(dot(w, w));
}

// How much of a channel's spread survives the mip a pixel reads (measured
// on the texture: the cells keep theirs until texels approach their size;
// the fractal, with nothing under 16 texels, a little longer). `lod` is
// log2(pixel / texel).
float cell_spread(float lod) {
    float x = max(lod, 0.0) / 5.3;
    return 1.0 / (1.0 + x * x * x * x);
}
float fractal_spread(float lod) {
    return 1.0 / (1.0 + pow(max(lod, 0.0) / 7.5, 3.2));
}

// Standard normal quantile (Abramowitz & Stegun 26.2.23, |error| < 5e-4).
float normal_quantile(float p) {
    float q = clamp(p, 1.0e-3, 1.0 - 1.0e-3);
    float t = sqrt(-2.0 * log(min(q, 1.0 - q)));
    float x = t - (2.515517 + t * (0.802853 + t * 0.010328))
        / (1.0 + t * (1.432788 + t * (0.189269 + t * 0.001308)));
    return q < 0.5 ? -x : x;
}

// Where inside the observed ~8 km cover the cloud is. The morphology's
// own structure is mostly below ~25 km, a few data pixels: structure at the
// data's scales is the data's (a 222 km fractal tile, and the static 2002
// NASA cloud map mixed in, regrouped observed fields into large blobs and
// painted the same cloud streets over every day's weather). Broken cloud
// (`broken` 1) is cumulus cells, 0.3-2.8 km across in a power law (most
// small; pipeline cumulus_cells), grouped by the fractal into clusters with
// clear lanes, as trade cumulus is
// seen from orbit; a deck (0) is the fractal's holes and rifts with the
// cells as its lumpy texture. A fine fractal octave, its tile turned and
// offset against the coarse one so their repeats never line up, frays every
// edge. Returns the field (mean 0.5), its sd at this pixel's mip, and the
// field without the fine octave (the cloud tops' relief: shaded from the
// fine octave, a pixel-scale grain made every top look like sand).
const float CLOUD_TILE_KM = 104.0;      // per 1024 texels (0.1 km a texel)
const float CLOUD_FINE_TILE_KM = 26.0;
// Cirrus fibres are the coarse tile's alpha (stretched 6:1). Laid east-west
// on the map, along the mostly zonal upper winds, they took a fetch with its
// own gradients and 8 more registers (64 -> 72, the whole Earth pass's
// occupancy); in the projections they run along the projection axes.
vec3 cloud_field(vec3 n, float broken, float ice, float footprint_km) {
    vec4 coarse = cloud_noise4(n, CLOUD_TILE_KM / noise_scale(), vec2(0.0), 0.0);
    // Until the weather job has written the 1024 texel noise (a renderer
    // started on an older install's 256 texel gray texture), stand the old
    // fractal in for every channel, rescaled to mean 0.5 and sd 0.15: the
    // cut keeps the observed cover, without cells or fibres.
    bool legacy = textureSize(tiling_noise, 0).x < 1024;
    if (legacy) {
        coarse = vec4(coarse.r, vec2(0.5 + 1.19 * (coarse.r - 0.247)), 0.5);
        ice = 0.0;
    }
    // Turned 0.61 rad about the diagonal: the projections no longer share
    // the coarse tile's axes.
    const mat3 turn = mat3(0.8798, 0.3909, -0.2706, -0.2706, 0.8798, 0.3909, 0.3909, -0.2706, 0.8798);
    // Texels of at least 3.5 mips (~280 m, the lobes of a cumulus top), and
    // coarser where the pixel is: finer, the octave frayed edges into specks
    // a pixel wide at nadir, salt rather than cloud.
    float fine_lod = max(log2(footprint_km / (CLOUD_FINE_TILE_KM / 1024.0)), 3.5);
    vec4 fine = cloud_noise4_lod(turn * n, CLOUD_FINE_TILE_KM / noise_scale(), vec2(0.37, 0.71), fine_lod);
    if (legacy) fine.b = 0.5 + 1.19 * (fine.r - 0.247);
    float fibre = legacy ? 0.5 : coarse.a;
    // Weights: cells, fractal, fine fractal, fibres. Water cloud is cells
    // (broken) or the fractal's rifts (deck); ice cloud is fibres.
    // Broken cumulus takes more of the fine lobes (0.45, was 0.20): the
    // cells are round domes and, cut alone, read as bubbles; the lobes fray
    // their outlines like cauliflower. (Pushing the cells' lookup by the
    // lobes did the same, but the dependent read cost 8 registers.)
    vec4 w = mix(mix(vec4(0.45, 0.84, 0.30, 0.0), vec4(0.88, 0.45, 0.45, 0.0), broken),
                 vec4(0.0, 0.45, 0.25, 0.86), ice);
    w *= inversesqrt(dot(w, w));
    float coarse_lod = log2(footprint_km / (CLOUD_TILE_KM / 1024.0));
    float smooth_field = 0.5 + w.x * (coarse.g - 0.5) + w.y * (coarse.b - 0.5) + w.w * (fibre - 0.5);
    float spread = 0.15 * length(w * vec4(cell_spread(coarse_lod), fractal_spread(coarse_lod),
                                          fractal_spread(fine_lod), fractal_spread(coarse_lod)));
    return vec3(smooth_field + w.z * (fine.b - 0.5), spread, smooth_field);
}

// x top height (km), y optical thickness (0 a veil, 1 opaque), z ice share,
// w optical depth of thin cloud the cover leaves out (alpha, cloud_veil.py);
// without observed properties, one opaque mid-level water layer.
vec4 cloud_props(vec2 map_uv) {
    if (!live_cloud_props()) return vec4(5.5, 1.0, 0.0, 0.0);
    vec4 props = textureLod(cloud_props_map, map_uv, 0.0);
    return vec4(16.0 * props.x, props.y, props.z, 4.0 * (1.0 - props.w));
}

// The observed structure (binding 5), B-spline upsampled as the cover is:
// bilinear, the cut traced its 2.4 km texel grid as straight edges. Texels
// without imagery are 0; a tap that reaches one returns below the 0.5/255
// test only where most of the footprint has none.
float live_cloud_detail_at(vec2 map_uv, vec2 dx, vec2 dy) {
    vec2 size = vec2(textureSize(clouds_ba, 0));
    vec2 p = map_uv * size - 0.5;
    vec2 i = floor(p);
    vec2 f = p - i;
    vec2 f2 = f * f;
    vec2 f3 = f2 * f;
    vec2 g0 = (4.0 - 6.0 * f2 + 3.0 * f3) / 6.0 + (1.0 - 3.0 * f + 3.0 * f2 - f3) / 6.0;
    vec2 h0 = (4.0 - 6.0 * f2 + 3.0 * f3) / 6.0 / g0;
    vec2 h1 = (f3 / 6.0) / (1.0 - g0);
    vec2 uv0 = (i + 0.5 - 1.0 + h0) / size;
    vec2 uv1 = (i + 0.5 + 1.0 + h1) / size;
    vec2 g1 = 1.0 - g0;
    float a = textureGrad(clouds_ba, uv0, dx, dy).r;
    float b = textureGrad(clouds_ba, vec2(uv1.x, uv0.y), dx, dy).r;
    float c = textureGrad(clouds_ba, vec2(uv0.x, uv1.y), dx, dy).r;
    float d = textureGrad(clouds_ba, uv1, dx, dy).r;
    // Any tap without imagery: no structure here (a 0 mixed in would read
    // as clear sky).
    if (min(min(a, b), min(c, d)) < 0.5 / 255.0) return 0.0;
    return g0.y * (g0.x * a + g1.x * b) + g1.y * (g0.x * c + g1.x * d);
}

// Cubic B-spline upsampling of the ~10 km cover in four bilinear taps.
// Bilinear alone has kinks on the texel grid, which a sharp cloud edge
// traces as straight, rectangular outlines.
float live_cloud_cover(vec2 map_uv, vec2 dx, vec2 dy) {
    vec2 size = vec2(textureSize(cloud_terrain_height, 0));
    vec2 p = map_uv * size - 0.5;
    vec2 i = floor(p);
    vec2 f = p - i;
    vec2 f2 = f * f;
    vec2 f3 = f2 * f;
    vec2 w0 = (1.0 - 3.0 * f + 3.0 * f2 - f3) / 6.0;
    vec2 w1 = (4.0 - 6.0 * f2 + 3.0 * f3) / 6.0;
    vec2 w2 = (1.0 + 3.0 * f + 3.0 * f2 - 3.0 * f3) / 6.0;
    vec2 w3 = f3 / 6.0;
    vec2 g0 = w0 + w1;
    vec2 g1 = w2 + w3;
    vec2 uv0 = (i + 0.5 - 1.0 + w1 / g0) / size;
    vec2 uv1 = (i + 0.5 + 1.0 + w3 / g1) / size;
    return g0.y * (g0.x * textureGrad(cloud_terrain_height, vec2(uv0.x, uv0.y), dx, dy).r
                 + g1.x * textureGrad(cloud_terrain_height, vec2(uv1.x, uv0.y), dx, dy).r)
         + g1.y * (g0.x * textureGrad(cloud_terrain_height, vec2(uv0.x, uv1.y), dx, dy).r
                 + g1.x * textureGrad(cloud_terrain_height, vec2(uv1.x, uv1.y), dx, dy).r);
}

// The observed cover (a real ~10 km cloud image) is the cloud fraction; the
// morphology decides where inside that area the cloud is. The field is cut
// at its (1 - cover) quantile, so the cloudy area keeps the observed
// fraction while edges, holes and cells come from the fractal and the NASA
// composite. Cumulus and deck edges are sharp at ISS scale (~100 m): the cut
// is a narrow band that widens to one pixel's footprint when that is larger
// (antialiased, and area-averaging to the same cover from afar), with a
// thin translucent fringe. A fixed 0.08-0.92 ramp spread every edge over
// 5-10 km and left wide 30-60 % translucent areas that read as grey smears
// over sunglint.
// x: opacity, y: cloud-top albedo. How far the field rises above the cut
// stands in for optical depth, and reflectance grows with it (two-stream
// R ~ (1-g)tau / (2 + (1-g)tau)): thin fringes stay grey, cores go white,
// so a deck keeps its lumpy texture instead of a flat cut-out fill.
// z: relief of the cloud top (0 at the edge, 1 over a core), for shading.
//
// `slant` is tan(view zenith angle) at the shell. Clouds have sides: a field
// of fraction f and height/width ratio a hides 1 - (1 - f)^(1 + a tan) of
// what is behind it (random overlap), so broken cloud closes up toward the
// horizon, as in every oblique photograph from orbit. Zero for the Sun's
// path (shadows are cast by the cover itself).
const float CLOUD_ASPECT = 0.25;

// The cut, before shading: where the cloud is (the field against the
// threshold) at a point whose pixel spans map gradients dx, dy (wrap
// folded). live_cloud shades it for the 2D layer; the cloud pre-pass's
// zoomed volume (cloud_bake.frag) builds its heights from it.
struct CloudCut {
    vec3 field;        // field (mean 0.5), its spread at the pixel's mip, field without the fine octave
    float threshold;   // the cut: the field's (1 - cover) quantile
    float cover;
    float footprint;   // km, the axis the sampler reads
    float extent;      // km, the pixel's major axis
    float thin_shape;  // the imagery's streaks in the veil
    float shade;       // inside a deck: the imagery's local structure (z, 0 = none)
    bool clear;        // no cover and no veil: nothing to cut
    float noise_share; // how much of the noise's relief (cloud_field's z) is in field.z
};

// Set by live_cloud: how far the relief it returns (its z) moves for a unit
// of the noise's relief (cloud_field's z) at this point. The cloud pre-pass
// reads the tops' slope from the noise one step toward the light and scales
// it by this (cloud_layer.frag), so decks, domes and far views keep the
// smooth tops live_cloud gives them.
float live_cloud_relief_gain = 0.0;

CloudCut live_cloud_cut(vec2 map_uv, vec3 n, float slant, vec4 props, vec2 dx, vec2 dy) {
    CloudCut c;
    float cover = clamp(live_cloud_cover(map_uv, dx, dy), 0.0, 1.0);
    cover = 1.0 - pow(1.0 - cover, 1.0 + CLOUD_ASPECT * slant);
    c.cover = cover;
    // Clear sky without a veil: nothing to cut (the field's tail above the
    // 2.9-sigma cut of 0.2 % cover is no visible cloud).
    c.clear = cover < 0.002 && props.w < 0.01;
    c.field = vec3(0.5, 0.0, 0.5);
    c.threshold = 2.0;
    c.thin_shape = 1.0;
    c.shade = 0.0;
    c.noise_share = 0.0;
    float km_x = length(vec2(dx.x * 40075.0 * sqrt(max(1.0 - n.z * n.z, 0.0)), dx.y * 20037.5));
    float km_y = length(vec2(dy.x * 40075.0 * sqrt(max(1.0 - n.z * n.z, 0.0)), dy.y * 20037.5));
    // The sampler's 8x anisotropy reads the minor axis unless the pixel is
    // more than 8 times longer than wide.
    float footprint = max(min(km_x, km_y), max(km_x, km_y) * 0.125);
    c.footprint = footprint;
    c.extent = max(km_x, km_y);
    if (c.clear) return c;
    vec3 field = cloud_field(n, 1.0 - smoothstep(0.15, 0.6, cover), props.z, footprint);
    // Once both axes of the pixel span several km (the globe, 5-20 km a
    // pixel) the 104 km noise tile is a handful of pixels and what is left
    // of it after the mips repeats as a visible grid inside every deck.
    // There the observed ~8 km cover is all the structure there is: the
    // noise fades out and the cut below becomes the observed fraction.
    float texture_weight = 1.0 - smoothstep(3.0, 9.0, min(km_x, km_y));
    c.noise_share = texture_weight;
    field = vec3(0.5 + (field.xz - 0.5) * texture_weight, field.y * texture_weight).xzy;
    // Where the 1 km geostationary imagery saw the same hour, its structure
    // (standardised over ~7 km: mean 0.5, sd 0.15 like the noise) says where
    // inside the observed cover the cloud is, down to its 2.4 km texels: the
    // real cells, streets and edges instead of the noise's placement. The
    // noise stays in the sum (weight 0.6 of the imagery's, renormalised to
    // sd 0.15) as the lumpy texture below the imagery's texels: alone, the
    // bilinearly magnified imagery cut into flat blobs with straight edges.
    // Its spread falls with the mip (~1/sqrt(2) a level for this correlated
    // field), so from afar the cut softens to the observed fraction as for
    // the noise. 0 = no imagery.
    // Only where the cover is partial (clear sky and full decks cut the same
    // with or without it) or a thin veil takes its streaks from it, and one
    // tap once a pixel spans the imagery's texels (the B-spline matters only
    // where they are magnified). The veil: GOES-19/18 optical depth of the
    // thin pixels (tau < 4) at ~20 km, in the properties' alpha.
    float thin_tau = props.w;
    float thin_shape = 1.0;
    // Inside a deck (cover 0.99+) the cut is the same either way, but the
    // imagery's structure still shades it: Sen's fronts are streaky grey and
    // white where ours were one flat white (15:13 UTC).
    float shade = 0.0;
    if (live_cloud_detail() && (cover > 0.01 || thin_tau > 0.02)) {
        float detail = footprint > 2.0 ? textureGrad(clouds_ba, map_uv, dx, dy).r : live_cloud_detail_at(map_uv, dx, dy);
        if (detail > 0.5 / 255.0) {
            // Near the imagery's edge a tap blends real structure with the
            // zeros beyond it, which read as structure far below the mean:
            // the veil and the cloud were cut away in a dark ring around
            // every patch of imagery (a mesh over the glint) and along a
            // straight line where one satellite's band ended. A mip texel
            // is imagery only when all its finer texels are
            // (cloud_detail.py), so 2.5 levels up the edge lies 4-8 texels
            // inside; the imagery fades into the noise before it.
            float inside = smoothstep(0.3, 0.47, textureLod(clouds_ba, map_uv, max(log2(footprint / 2.44), 0.0) + 2.5).r);
            shade = inside * smoothstep(0.9, 0.99, cover) * (detail - 0.5) / 0.15;
            inside *= step(cover, 0.99);
            // (The imagery takes norm x noise_share of the noise's relief.)
            c.noise_share *= mix(1.0, 0.5145, inside);
            // The imagery's own streaks shape it below the veil's 20 km.
            thin_shape = mix(1.0, clamp(1.0 + 3.0 * (detail - 0.5), 0.0, 2.5), inside);
            float detail_spread = 0.15 * exp2(-0.5 * max(log2(footprint / 2.44), 0.0));
            const float noise_share = 0.6;
            const float norm = 0.8575;          // 1 / sqrt(1 + 0.6^2)
            field = mix(field, vec3(0.5 + norm * (detail - 0.5 + noise_share * (field.x - 0.5)),
                                    norm * sqrt(detail_spread * detail_spread + noise_share * noise_share * field.y * field.y),
                                    0.5 + norm * (detail - 0.5 + noise_share * (field.z - 0.5))), inside);
        }
    }
    c.field = field;
    c.thin_shape = thin_shape;
    c.shade = shade;
    // Cut at the (1 - cover) quantile of the whole field (sd 0.15).
    c.threshold = 0.5 + 0.15 * normal_quantile(1.0 - cover);
    return c;
}

vec3 live_cloud(vec2 map_uv, vec3 n, float slant, vec4 props) {
    vec2 dx = dFdx(map_uv);
    vec2 dy = dFdy(map_uv);
    dx.x -= round(dx.x);
    dy.x -= round(dy.x);
    CloudCut c = live_cloud_cut(map_uv, n, slant, props, dx, dy);
    if (c.clear) return vec3(0.0, 0.62, 0.0);
    vec3 field = c.field;
    float threshold = c.threshold;
    float footprint = c.footprint;
    // Inside a deck the gaps are seldom clear sea: a thin layer fills them.
    // Sen 12:22, 14:00 UTC and the 09:12 deck have no clear sea anywhere
    // in the frame's centre (darkest 5 % 0.23-0.34 grey-blue, ours 0.00-0.04
    // navy): the partial cover drew opaque cloud and black holes.
    float thin_tau = max(props.w, 4.0 * smoothstep(0.55, 0.95, c.cover));
    // What the pixel's mip has averaged away (sd `lost`) is the detail
    // inside the pixel, so the share of the pixel that is cloud is the
    // normal CDF of (field - cut) / lost: crisp where the pixel is smaller
    // than the cells, the observed fraction where it spans many, and the
    // cloudy area equal to the observed cover at every distance. A hard cut
    // of the filtered field aliased once cells went sub-pixel (1.5-3 km a
    // pixel: stepped, speckled cut-outs in the zoomed globe).
    // The sampler averages the field along the pixel's long axis too (its
    // 8x anisotropy): what it averages there is lost to the cut as well.
    // Counting only the short axis, an oblique pixel row over many tiny
    // cells cut hard on or off, and the field of small cumulus shimmered
    // into 1-2 px dashes that changed every frame (the user's ISS view).
    float aniso = clamp(c.extent / max(c.footprint, 1.0e-4), 1.0, 8.0);
    float kept = field.y * inversesqrt(aniso);
    float lost = sqrt(max(0.0225 - kept * kept, 0.0));
    // At least a pixel or two wide (+-0.018 kept edges crisp without the
    // cut-out look of a one-pixel step); ice cloud frays out over a few
    // hundred metres.
    float soft = max(max(0.009 + 0.04 * props.z, 0.5 * fwidth(field.x)), lost);
    float opacity = smoothstep(threshold - 1.7 * soft, threshold + 1.7 * soft, field.x);
    // Thin fringes grey, cores white, reached sooner: decks read as bright
    // lumpy cloud (footage interior L 0.58) rather than a grey mottle (0.48).
    // Depth is counted in the field's spread.
    float rise = max(field.x - threshold, 0.0) / 0.15;
    // Relief keeps rising through a deck's interior (a saturating height
    // left overcast flat), so its lumps still shade.
    // Zoomed in, the fine lobes (in field.x) shape the relief too, once a
    // ~287 m lobe spans several pixels: the tops were smooth domes, bubbles
    // rather than turrets. Nearer to a pixel they would shade as salt.
    float relief = max(mix(field.z, field.x, smoothstep(3.0, 8.0, 0.287 / footprint)) - threshold, 0.0) / 0.15;
    vec3 near = vec3(opacity, mix(0.62, 0.93, smoothstep(0.0, 1.1, rise)), relief / (relief + 2.5));
    // d(relief / (relief + 2.5)) / d(field.z), inside the cloud.
    float relief_gain = relief > 0.0 ? c.noise_share * (2.5 / 0.15) / ((relief + 2.5) * (relief + 2.5)) : 0.0;
    // Thick overcast (nimbostratus, a front's shield) has smooth tops: the
    // sub-km cells' relief, right for cumulus and a front's towers (thinner
    // cloud, Sen 08:59 UTC), read as a sandy grain over the Southern Ocean
    // cyclone (10:42 UTC: 6x Sen's small bright specks, 1.6x its fine texture).
    float overcast = mix(1.0, 0.35, smoothstep(0.85, 0.98, c.cover) * smoothstep(0.6, 0.9, props.y));
    near.z *= overcast;
    relief_gain *= overcast;
    near.y *= clamp(1.0 + 0.1 * c.shade, 0.75, 1.15);
    // A low, warm, nearly overcast deck is stratocumulus: closed cells a few
    // to ~20 km across, each a smooth dome with a bright top, the lanes
    // between them thinner and grey (Sen's live ISS camera off Namibia,
    // where ours was a flat white sheet with a sandy grain). The noise's
    // cells, 8x their cumulus size, are the domes.
    float sc_deck = smoothstep(0.55, 0.9, c.cover) * (1.0 - smoothstep(2.0, 3.0, props.x)) * (1.0 - props.z)
                  * (1.0 - smoothstep(4.0, 12.0, c.extent));
    if (sc_deck > 0.01) {
        float dome = (cloud_noise4(n, 8.0 * CLOUD_TILE_KM / noise_scale(), vec2(0.21, 0.57), 1.5).g - 0.5) / 0.15;
        float top = smoothstep(-2.6, 0.6, dome);
        near.x *= mix(1.0, mix(0.88, 1.0, smoothstep(-2.6, -0.4, dome)), sc_deck);
        near.y *= mix(1.0, mix(0.78, 1.0, top), sc_deck);
        // Their relief is low: stratocumulus tops vary by a few hundred
        // metres (0.12 of the relief, ~0.6 km at cloud_layer's 5 km a unit).
        // At 0.7 the 2-20 km domes stood ~3.5 km tall and, seen obliquely
        // at a low Sun, shaded into sheared bands over a Southern Ocean
        // front (10:42 UTC).
        near.z = mix(near.z, 0.4 + 0.12 * top, sc_deck);
        relief_gain *= 1.0 - sc_deck;
    }
    // From afar, thin cover greyer and the (low-passed) field as texture.
    float far = smoothstep(4.0, 16.0, c.extent);
    vec3 wide = vec3(opacity, mix(0.55, 0.9, smoothstep(0.3, 0.95, c.cover)), opacity);
    vec3 cloud = mix(near, wide, far);
    live_cloud_relief_gain = relief_gain * (1.0 - far);
    // A thin veil (thin cirrus, haze-thin stratus) lets most of what is
    // below through and reflects less: drawn opaque white, a cirrus shield
    // read as a flat snowfield over the sea.
    float veil = smoothstep(0.0, 0.55, props.y);
    cloud = vec3(cloud.x * mix(0.3, 1.0, veil), cloud.y * mix(0.65, 1.0, props.y), cloud.z);
    // A veil reflects R = (1 - g) tau / (2 + (1 - g) tau) (two-stream, ice
    // g ~0.8) and passes the rest, drawn over what the opaque cut leaves
    // clear. At the registered pixels of ISS075-E-200251 and -198901 it
    // lifted our brightness where the photos show thin cloud by 18-20 %
    // against clear sea (the opaque cover had drawn those mostly clear).
    float thin_r = 0.2 * thin_tau * c.thin_shape / (2.0 + 0.2 * thin_tau * c.thin_shape);
    float thin_add = thin_r * (1.0 - cloud.x);
    cloud.y = (cloud.x * cloud.y + thin_add) / max(cloud.x + thin_add, 1.0e-4);
    cloud.x += thin_add;
    return cloud;
}

#version 460

// A shown frame between rendered stills (src/vulkan/between.rs).
//
// The scene's motion is known exactly: the camera's path, a sphere, and a sky
// at infinity. So the scene is rendered in full only a few times a second,
// for moments just ahead of the screen, and every frame shown takes each
// pixel's ray to the point it meets, and that point to where the stills
// around this moment drew it. The ground, its clouds and lamps land where a
// full render would put them; what does not ride on the ground (the glint,
// the light along the limb) fades from one still to the next.
//
// Each still samples the scene a fraction of a pixel aside from the others,
// and two or three of them make up every frame. That is their antialiasing:
// lamps and cloud edges no longer flicker as they cross the pixel grid, and
// the picture is equally sharp at a still's own moment and between two.
//
// The stills hold finished pictures in the display encoding: resampling them
// needs no tone curve, and bright lamps do not ring against a black night.

layout(location = 0) out vec4 out_color;

layout(set = 0, binding = 0) uniform sampler2D still_a;
layout(set = 1, binding = 0) uniform sampler2D still_b;
layout(set = 2, binding = 0) uniform sampler2D still_c;

layout(push_constant) uniform BetweenFrame {
    vec4 rays;     // camera ray of a pixel: xy + gl_FragCoord.xy * zw, 1 ahead
    vec4 centre;   // the body's centre from this camera, w: distance^2 - radius^2
    vec4 shell;    // radius; heights where the depth starts and ends to go to infinity; seed
    vec4 to_a[3];  // rows: this camera's (direction, 1 / depth) to still A's pixels, homogeneous
    vec4 to_b[3];
    vec4 to_c[3];
    vec4 share;    // what A, B and C weigh; w: cubic kernel's a
    vec4 finish;   // 1: store display-encoded; dither step; sensor noise at mid-grey
} frame;

float hash13(vec3 p) {
    p = fract(p * 0.1031);
    p += dot(p, p.zyx + 31.32);
    return fract((p.x + p.y) * p.z);
}

// Cubic convolution of a still at pixel position `p`, in five bilinear taps
// (the four corner taps weigh under half a percent each: left out). Bilinear
// alone would soften the picture and sharpen it again as the ground crosses
// the pixel grid.
vec3 sharp(sampler2D still, vec2 p, vec2 texel, float a) {
    vec2 base = floor(p - 0.5) + 0.5;
    vec2 f = p - base;
    vec2 g = 1.0 - f;
    vec2 w0 = a * f * g * g;
    vec2 w3 = a * g * f * f;
    vec2 w2 = f * f * ((a + 2.0) * -f + (2.0 * a + 3.0)) - a * f;
    vec2 w1 = 1.0 - w0 - w2 - w3;
    vec2 w12 = w1 + w2;
    vec2 middle = (base + w2 / w12) * texel;
    vec2 before = (base - 1.0) * texel;
    vec2 after = (base + 2.0) * texel;
    float centre = w12.x * w12.y;
    float left = w0.x * w12.y;
    float right = w3.x * w12.y;
    float up = w12.x * w0.y;
    float down = w12.x * w3.y;
    vec3 sum = textureLod(still, middle, 0.0).rgb * centre
        + textureLod(still, vec2(before.x, middle.y), 0.0).rgb * left
        + textureLod(still, vec2(after.x, middle.y), 0.0).rgb * right
        + textureLod(still, vec2(middle.x, before.y), 0.0).rgb * up
        + textureLod(still, vec2(middle.x, after.y), 0.0).rgb * down;
    return max(sum / (centre + left + right + up + down), vec3(0.0));
}

// Where a still drew this pixel's point, and what it adds: its share, less
// where the point was out of its frame.
vec3 placed(vec4 to_still[3], vec4 point, vec2 size, float share) {
    vec3 seen = vec3(dot(to_still[0], point), dot(to_still[1], point), dot(to_still[2], point));
    vec2 p = seen.xy / max(seen.z, 1.0e-6);
    vec2 inside = min(p, size - p) + 0.5;
    return vec3(clamp(p, vec2(0.5), size - 0.5), seen.z > 0.0 ? share * clamp(min(inside.x, inside.y), 0.0, 1.0) : 0.0);
}

void main() {
    vec3 direction = normalize(vec3(frame.rays.xy + gl_FragCoord.xy * frame.rays.zw, 1.0));
    // One over the distance to what the ray shows. On the body, its surface;
    // past the limb, the point where the ray passes closest (the two meet at
    // the limb), so the air's layers keep their height; the sky above them
    // is at infinity and only turns.
    float along = dot(frame.centre.xyz, direction);
    float hit = along * along - frame.centre.w;
    float nearness = 0.0;
    if (along > 0.0) {
        if (hit > 0.0) {
            nearness = (along + sqrt(hit)) / frame.centre.w;
        } else {
            float height = sqrt(max(frame.shell.x * frame.shell.x - hit, 0.0)) - frame.shell.x;
            nearness = (1.0 - smoothstep(frame.shell.y, frame.shell.z, height)) / along;
        }
    }
    vec4 point = vec4(direction, nearness);
    vec2 size = vec2(textureSize(still_b, 0));
    vec2 texel = 1.0 / size;
    vec3 a = placed(frame.to_a, point, size, frame.share.x);
    vec3 b = placed(frame.to_b, point, size, frame.share.y);
    vec3 c = placed(frame.to_c, point, size, frame.share.z);
    // What enters or leaves the frame meanwhile is not in all of them. (A
    // share too small to see is not worth its reads.)
    vec3 share = vec3(a.z, b.z, c.z) * step(0.002, vec3(a.z, b.z, c.z));
    float sum = share.x + share.y + share.z;
    if (sum <= 0.0) {
        share.y = sum = 1.0;
    }
    vec3 colour = vec3(0.0);
    if (share.x > 0.0) colour += share.x * sharp(still_a, a.xy, texel, frame.share.w);
    if (share.y > 0.0) colour += share.y * sharp(still_b, b.xy, texel, frame.share.w);
    if (share.z > 0.0) colour += share.z * sharp(still_c, c.xy, texel, frame.share.w);
    colour /= sum;
    vec3 seed = vec3(gl_FragCoord.xy, frame.shell.w);
    if (frame.finish.z > 0.0) {
        // post.frag's sensor noise: it stays on the screen, so the stills
        // are drawn without it.
        float luma = dot(pow(colour, vec3(2.2)), vec3(0.2126, 0.7152, 0.0722));
        colour += (hash13(seed) + hash13(seed + 17.13) - 1.0) * frame.finish.z * sqrt(max(luma, 0.002));
    }
    colour = clamp(colour + (hash13(seed + 3.7) + hash13(seed + 9.1) - 1.0) * frame.finish.y, 0.0, 1.0);
    // An sRGB attachment encodes by itself: hand it linear light.
    out_color = vec4(frame.finish.x > 0.5 ? colour
        : mix(colour / 12.92, pow((colour + 0.055) / 1.055, vec3(2.4)), step(0.04045, colour)), 1.0);
}

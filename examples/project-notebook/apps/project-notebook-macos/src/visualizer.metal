// Live audio visualizer for the Project Notebook.
//
// One full-screen triangle; the fragment shader draws a nebula and a depth-layered starfield
// that breathe with the music, then one of three foreground styles driven by the spectrum,
// waveform, band energies and beat pulse. Output is linear extended Display P3; beat flashes may
// exceed SDR white on EDR displays, bounded by `headroom`.

#include <metal_stdlib>
using namespace metal;

#define BANDS 64
#define WAVE 128

struct VisualizerUniforms {
    float2 resolution;  // drawable size in pixels
    float2 focus;       // centre of the visible area, in unit coordinates
    float2 pointer;     // smoothed mouse offset from the centre, in scene units
    float time;         // seconds, slowed when Reduce Motion is on
    float level;        // overall loudness, 0...1
    float bass;         // 0...1
    float mid;          // 0...1
    float treble;       // 0...1
    float pulse;        // 1 on a beat, decaying to 0
    float style;        // 0 orbit, 1 spectrum, 2 tunnel
    float headroom;     // EDR headroom (>= 1)
    float hue;          // palette rotation, advanced by the music
    float energy;       // slow loudness average, for the background
    float bands[BANDS]; // smoothed spectrum, 0...1, low to high frequencies
    float wave[WAVE];   // oscilloscope trace, -1...1
};

struct VertexOut {
    float4 position [[position]];
    float2 uv;
};

vertex VertexOut visualizer_vertex(uint vid [[vertex_id]]) {
    float2 positions[3] = { float2(-1.0, -1.0), float2(3.0, -1.0), float2(-1.0, 3.0) };
    VertexOut out;
    out.position = float4(positions[vid], 0.0, 1.0);
    out.uv = float2(positions[vid].x * 0.5 + 0.5, 0.5 - positions[vid].y * 0.5);
    return out;
}

static float hash21(float2 p) {
    p = fract(p * float2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

static float noise2(float2 p) {
    float2 i = floor(p);
    float2 f = fract(p);
    float2 u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash21(i), hash21(i + float2(1, 0)), u.x),
               mix(hash21(i + float2(0, 1)), hash21(i + float2(1, 1)), u.x), u.y);
}

static float fbm2(float2 p) {
    float value = 0.0;
    float amplitude = 0.5;
    for (int octave = 0; octave < 3; octave++) {
        value += amplitude * noise2(p);
        p = p * 2.07 + float2(3.1, 1.7);
        amplitude *= 0.5;
    }
    return value;
}

// Cosine palette: vivid, smoothly cycling colours.
static float3 palette(float t) {
    return 0.5 + 0.5 * cos(6.28318 * (t + float3(0.0, 0.33, 0.67)));
}

// Spectrum value at position x in [0, 1], interpolated between bands.
static float band(constant VisualizerUniforms &u, float x) {
    float position = clamp(x, 0.0, 1.0) * float(BANDS - 1);
    int index = int(floor(position));
    int next = min(index + 1, BANDS - 1);
    return mix(u.bands[index], u.bands[next], fract(position));
}

static float wave(constant VisualizerUniforms &u, float x) {
    float position = clamp(x, 0.0, 1.0) * float(WAVE - 1);
    int index = int(floor(position));
    int next = min(index + 1, WAVE - 1);
    return mix(u.wave[index], u.wave[next], fract(position));
}

static float3 background(float2 p, constant VisualizerUniforms &u) {
    float flow = u.time * (0.05 + u.energy * 0.12);
    float2 q = p * 1.6 + float2(fbm2(p * 1.3 + flow), fbm2(p * 1.3 - flow + 4.0));
    float cloud = fbm2(q * 1.4 + flow * 0.7);
    float3 tint = palette(u.hue + cloud * 0.35);
    float3 color = tint * pow(cloud, 2.2) * (0.25 + u.energy * 0.9);
    color += float3(0.02, 0.015, 0.04);

    // Depth-layered stars rushing outward; nearer layers move faster with the bass.
    float radius = length(p);
    float angle = atan2(p.y, p.x);
    for (int layer = 0; layer < 3; layer++) {
        float depth = float(layer + 1);
        float speed = (0.08 + u.bass * 0.6 + u.pulse * 0.4) * depth;
        float2 polar = float2(angle * (18.0 + depth * 10.0) / 6.28318, log(radius + 0.001) * 3.0 - u.time * speed);
        float2 cell = floor(polar);
        float2 local = fract(polar) - 0.5;
        float star = step(0.88, hash21(cell + depth * 17.0));
        float size = 0.06 + 0.05 * depth;
        color += palette(u.hue + hash21(cell) * 0.3) * star * smoothstep(size, 0.0, length(local)) * (0.25 + u.treble) * radius;
    }
    return color;
}

static float3 orbit(float2 p, constant VisualizerUniforms &u, float flash) {
    float radius = length(p);
    float angle = atan2(p.y, p.x);
    float core_radius = 0.16 + u.bass * 0.07 + u.pulse * 0.04;

    // Mirrored left and right: bass at the bottom, treble at the top (`p.y` grows downwards).
    float along = atan2(abs(p.x), p.y) / M_PI_F;
    float slot = along * float(BANDS);
    float gap = smoothstep(0.5, 0.35, abs(fract(slot) - 0.5));
    float value = band(u, floor(slot) / float(BANDS - 1));
    float inner = core_radius + 0.02;
    float outer = inner + 0.02 + value * 0.3;
    float bar = smoothstep(inner - 0.004, inner, radius) * smoothstep(outer + 0.004, outer, radius) * gap;
    float3 color = palette(u.hue + along * 0.5) * bar * (0.6 + value * 1.4);
    color += palette(u.hue + along * 0.5) * exp(-max(radius - outer, 0.0) * 30.0) * value * 0.35 * gap;

    // Core: a glowing disc that swells with the bass and flashes on beats.
    float core = smoothstep(core_radius, core_radius - 0.01, radius);
    color += mix(float3(0.06, 0.05, 0.1), palette(u.hue + 0.5) * 0.6, u.level) * core;
    color += palette(u.hue + 0.15) * exp(-radius * 7.0) * (0.25 + u.pulse * flash);

    // Oscilloscope traced around the core.
    float trace = core_radius * 0.72 + wave(u, angle / (2.0 * M_PI_F) + 0.5) * 0.06;
    color += float3(1.0) * smoothstep(0.006, 0.0, abs(radius - trace)) * (0.4 + u.level);
    return color;
}

static float3 spectrum(float2 uv, float aspect, constant VisualizerUniforms &u, float flash) {
    float x = uv.x;
    if (x < 0.0 || x > 1.0) {
        return float3(0.0);
    }
    float slot = x * float(BANDS);
    float gap = smoothstep(0.5, 0.38, abs(fract(slot) - 0.5));
    float value = band(u, floor(slot) / float(BANDS - 1));
    float horizon = 0.62;
    float height = value * 0.5;
    float above = horizon - uv.y;
    float bar = step(0.0, above) * smoothstep(height + 0.004, height, above) * gap;
    float reflection = step(0.0, -above) * smoothstep(height * 0.45, 0.0, -above) * gap * 0.35;
    float3 color = palette(u.hue + x * 0.6 + above) * (bar * (0.7 + value) + reflection);
    color += palette(u.hue + x * 0.6) * exp(-abs(above - height) * 40.0) * bar * 0.6;

    // Oscilloscope across the upper sky.
    float trace = 0.22 + wave(u, x) * 0.12;
    color += float3(1.0) * smoothstep(0.004 * aspect, 0.0, abs(uv.y - trace)) * (0.35 + u.level);
    // A horizon line that flares on beats.
    color += palette(u.hue + 0.5) * exp(-abs(uv.y - horizon) * 120.0) * (0.25 + u.pulse * flash);
    return color;
}

static float3 tunnel(float2 p, constant VisualizerUniforms &u, float flash) {
    // Parallax: the far end of the tunnel leans towards the pointer while the nearest rings,
    // at the edges of the view, barely move.
    float near = smoothstep(0.0, 0.75, length(p));
    p -= u.pointer * 0.22 * (1.0 - near);
    float radius = max(length(p), 0.001);
    float angle = atan2(p.y, p.x) + u.time * (0.1 + u.mid * 0.4);
    // Perspective: rings recede as 1/r and race forward with the bass.
    float depth = 0.35 / radius + u.time * (0.6 + u.bass * 2.2);
    float ring = abs(fract(depth * 1.5) - 0.5);
    float lines = smoothstep(0.40, 0.49, ring);
    float spoke = abs(fract(angle * 8.0 / 6.28318) - 0.5);
    float spokes = smoothstep(0.46, 0.5, spoke);
    // Triangle wave around the circle, so spectrum bands wrap without a seam.
    float along = abs(fract(angle / 6.28318) * 2.0 - 1.0);
    float value = band(u, along);
    float fade = smoothstep(0.02, 0.3, radius) * exp(-radius * 1.2);
    float3 tint = palette(u.hue + depth * 0.04 + along * 0.3);
    float3 color = tint * (lines * (0.25 + value * 1.8) + spokes * 0.35 * value) * fade;
    color += palette(u.hue + 0.6) * exp(-radius * 9.0) * (0.3 + u.pulse * flash);
    return color;
}

fragment float4 visualizer_fragment(VertexOut in [[stage_in]], constant VisualizerUniforms &u [[buffer(0)]]) {
    float aspect = u.resolution.x / max(u.resolution.y, 1.0);
    float2 p = float2((in.uv.x - u.focus.x) * aspect, in.uv.y - u.focus.y);
    // Beat flashes may climb into EDR, gently.
    float flash = 1.0 + min(u.headroom - 1.0, 1.5);

    float3 color = background(p, u);
    if (u.style < 0.5) {
        color += orbit(p, u, flash);
    } else if (u.style < 1.5) {
        // Bars span the visible area, which ends at the right edge and is centred on `focus`.
        float left = 2.0 * u.focus.x - 1.0;
        float span = max(2.0 * (1.0 - u.focus.x), 0.01);
        color += spectrum(float2((in.uv.x - left) / span, in.uv.y), aspect * span, u, flash);
    } else {
        color += tunnel(p, u, flash);
    }

    float vignette = 1.0 - 0.35 * pow(length(in.uv - 0.5) * 1.3, 2.0);
    color *= vignette;
    color += (hash21(in.position.xy + fract(u.time)) - 0.5) / 512.0;
    return float4(max(color, 0.0), 1.0);
}

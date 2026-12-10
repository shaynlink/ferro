// Animated weather sky for the Project Notebook forecast page.
//
// One full-screen triangle; the fragment shader paints a sky gradient driven by the sun's
// position, raymarches a slab of volumetric clouds through 3D value noise, and layers rain,
// snow, stars, lightning and fog on top. Colours are produced in linear extended Display P3
// so the CAMetalLayer can show wide-gamut skies and, on EDR displays, a sun brighter than
// SDR white (bounded by `headroom`).

#include <metal_stdlib>
using namespace metal;

struct SkyUniforms {
    float2 resolution;    // drawable size in pixels
    float time;           // seconds since the view started animating
    float sun_progress;   // 0 at sunrise, 1 at sunset; outside [0, 1] at night
    float cloud_cover;    // 0...1
    float rain;           // 0...1 intensity
    float snow;           // 0...1 intensity
    float storm;          // 0 or 1
    float fog;            // 0...1
    float is_day;         // 0 or 1
    float headroom;       // EDR headroom reported by the screen (>= 1)
    float scroll;         // 0...1, page scroll used for a subtle parallax
};

struct VertexOut {
    float4 position [[position]];
    float2 uv;
};

vertex VertexOut sky_vertex(uint vid [[vertex_id]]) {
    // Full-screen triangle covering clip space with three vertices.
    float2 positions[3] = { float2(-1.0, -1.0), float2(3.0, -1.0), float2(-1.0, 3.0) };
    VertexOut out;
    out.position = float4(positions[vid], 0.0, 1.0);
    out.uv = float2(positions[vid].x * 0.5 + 0.5, 0.5 - positions[vid].y * 0.5);
    return out;
}

// ---------------------------------------------------------------- noise

static float hash21(float2 p) {
    p = fract(p * float2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

static float hash31(float3 p) {
    p = fract(p * float3(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yxz + 33.33);
    return fract((p.x + p.y) * p.z);
}

static float noise3(float3 p) {
    float3 i = floor(p);
    float3 f = fract(p);
    float3 u = f * f * (3.0 - 2.0 * f);
    float n000 = hash31(i);
    float n100 = hash31(i + float3(1, 0, 0));
    float n010 = hash31(i + float3(0, 1, 0));
    float n110 = hash31(i + float3(1, 1, 0));
    float n001 = hash31(i + float3(0, 0, 1));
    float n101 = hash31(i + float3(1, 0, 1));
    float n011 = hash31(i + float3(0, 1, 1));
    float n111 = hash31(i + float3(1, 1, 1));
    return mix(mix(mix(n000, n100, u.x), mix(n010, n110, u.x), u.y),
               mix(mix(n001, n101, u.x), mix(n011, n111, u.x), u.y), u.z);
}

static float fbm(float3 p) {
    float value = 0.0;
    float amplitude = 0.5;
    for (int octave = 0; octave < 4; octave++) {
        value += amplitude * noise3(p);
        p = p * 2.03 + float3(1.7, 9.2, 3.1);
        amplitude *= 0.5;
    }
    return value;
}

// ---------------------------------------------------------------- sky

static float3 sky_gradient(float2 uv, constant SkyUniforms &u, float3 sun_dir) {
    float daylight = u.is_day * smoothstep(-0.05, 0.12, sin(M_PI_F * clamp(u.sun_progress, 0.0, 1.0)));
    float golden = u.is_day * (1.0 - smoothstep(0.0, 0.18, min(abs(u.sun_progress), abs(1.0 - u.sun_progress))));

    float3 day_zenith = float3(0.06, 0.22, 0.62);
    float3 day_horizon = float3(0.42, 0.66, 0.95);
    float3 dusk_zenith = float3(0.10, 0.10, 0.36);
    float3 dusk_horizon = float3(1.00, 0.46, 0.20);
    float3 night_zenith = float3(0.004, 0.008, 0.035);
    float3 night_horizon = float3(0.025, 0.045, 0.12);

    float height = 1.0 - uv.y;
    float3 zenith = mix(night_zenith, mix(day_zenith, dusk_zenith, golden), daylight);
    float3 horizon = mix(night_horizon, mix(day_horizon, dusk_horizon, golden), daylight);
    float3 color = mix(horizon, zenith, pow(saturate(height), 0.7));

    // Overcast skies flatten towards grey; storms darken further.
    float overcast = saturate((u.cloud_cover - 0.5) * 2.0);
    float grey = dot(color, float3(0.3, 0.55, 0.15));
    color = mix(color, float3(grey) * float3(0.92, 0.96, 1.05), overcast * 0.85);
    color *= mix(1.0, 0.45, u.storm);
    return color;
}

static float3 sun_and_moon(float2 p, float aspect, constant SkyUniforms &u, float clouds) {
    float progress = clamp(u.sun_progress, 0.0, 1.0);
    // The sun travels across the right of the sky, clear of the centred header text.
    float2 sun = float2(mix(0.6, 0.97, progress) * aspect, 0.82 - sin(M_PI_F * progress) * 0.62);
    float distance_to_sun = length(p - sun);
    float visibility = u.is_day * (1.0 - clouds * 0.85) * (1.0 - u.storm);
    float core = smoothstep(0.045, 0.035, distance_to_sun);
    float glow = exp(-distance_to_sun * 7.0) * 0.55 + exp(-distance_to_sun * 2.2) * 0.18;
    // The disc may exceed SDR white on EDR displays; the halo stays within SDR.
    float3 sun_color = float3(1.0, 0.92, 0.78) * core * min(u.headroom, 3.0) + float3(1.0, 0.75, 0.45) * glow;

    float2 moon = float2(0.78 * aspect, 0.22);
    float moon_disc = smoothstep(0.032, 0.028, length(p - moon)) * (1.0 - smoothstep(0.03, 0.02, length(p - moon - float2(0.012, -0.006))));
    float moon_glow = exp(-length(p - moon) * 9.0) * 0.12;
    float night = (1.0 - u.is_day) * (1.0 - clouds * 0.9);
    float3 moon_color = float3(0.85, 0.9, 1.0) * (moon_disc * 0.9 + moon_glow);

    return sun_color * visibility + moon_color * night;
}

static float3 stars(float2 p, constant SkyUniforms &u, float clouds) {
    float2 cell = floor(p * 90.0);
    float star = hash21(cell);
    float2 center = (cell + 0.5 + (float2(hash21(cell + 3.1), hash21(cell + 7.7)) - 0.5) * 0.6) / 90.0;
    float shape = smoothstep(0.0025, 0.0, length(p - center));
    float twinkle = 0.6 + 0.4 * sin(u.time * (1.5 + star * 3.0) + star * 40.0);
    float overcast = saturate(u.cloud_cover * 1.25);
    float visible = step(0.965, star) * (1.0 - u.is_day) * (1.0 - clouds) * (1.0 - overcast) * (1.0 - u.fog);
    return float3(0.9, 0.95, 1.0) * shape * twinkle * visible * 1.4;
}

// Raymarches a slab of clouds between two altitudes, returning premultiplied colour + alpha.
static float4 volumetric_clouds(float2 uv, constant SkyUniforms &u, float3 sun_dir, float3 sky) {
    float aspect = u.resolution.x / max(u.resolution.y, 1.0);
    float3 origin = float3(u.time * 0.06, 0.0, u.time * 0.18 + u.scroll * 2.0);
    float3 direction = normalize(float3((uv.x - 0.5) * aspect * 1.4, (0.62 - uv.y) * 1.2 + 0.18, 1.0));
    if (direction.y <= 0.02) {
        direction.y = 0.02;
    }

    const float bottom = 1.2;
    const float top = 2.6;
    float t_start = bottom / direction.y;
    float t_end = top / direction.y;
    const int steps = 22;
    float step_size = min((t_end - t_start) / float(steps), 0.9);

    float coverage = mix(0.62, 0.18, saturate(u.cloud_cover));
    float3 light_color = mix(float3(0.55, 0.6, 0.75), float3(1.0, 0.94, 0.86), u.is_day);
    float3 shadow_color = mix(float3(0.05, 0.06, 0.1), float3(0.42, 0.47, 0.58), u.is_day) * mix(1.0, 0.45, u.storm);

    float transmittance = 1.0;
    float3 color = float3(0.0);
    float t = t_start + hash21(uv * u.resolution + u.time) * step_size;
    for (int i = 0; i < steps && transmittance > 0.03; i++) {
        float3 position = origin + direction * t;
        float altitude = saturate((position.y - bottom) / (top - bottom));
        float profile = smoothstep(0.0, 0.25, altitude) * smoothstep(1.0, 0.55, altitude);
        float density = saturate((fbm(position * 0.55) - coverage) * 3.2) * profile;
        if (density > 0.01) {
            // Cheap self-shadowing: sample once towards the sun.
            float towards_sun = fbm((position + sun_dir * 0.35) * 0.55);
            float lit = saturate(1.0 - (towards_sun - coverage) * 2.5);
            float3 sample_color = mix(shadow_color, light_color, lit * 0.85 + altitude * 0.15);
            sample_color = mix(sample_color, sky, 0.18);
            float alpha = density * step_size * 1.6;
            color += sample_color * alpha * transmittance;
            transmittance *= 1.0 - saturate(alpha);
        }
        t += step_size;
    }
    float fade = smoothstep(0.02, 0.2, direction.y);
    return float4(color * fade, (1.0 - transmittance) * fade);
}

// Several depth layers of falling streaks; nearer layers are larger, faster and brighter.
static float rain_layer(float2 p, float time, float scale, float speed, float seed) {
    float2 q = float2(p.x + p.y * 0.12, p.y) * scale;
    float column = floor(q.x);
    float offset = hash21(float2(column, seed));
    float y = fract(q.y * 0.18 - time * speed - offset);
    float drop = smoothstep(0.0, 0.03, y) * smoothstep(0.22, 0.0, y);
    float width = smoothstep(0.5, 0.0, abs(fract(q.x) - 0.5) * 9.0);
    return drop * width * step(0.55, hash21(float2(column, seed + 1.0)));
}

static float snow_layer(float2 p, float time, float scale, float speed, float seed) {
    float2 q = p * scale;
    q.y -= time * speed;
    q.x += sin(q.y * 0.7 + seed) * 0.35 + time * 0.05;
    float2 cell = floor(q);
    float2 local = fract(q) - 0.5;
    float2 jitter = float2(hash21(cell + seed), hash21(cell + seed + 4.0)) - 0.5;
    float size = 0.06 + hash21(cell + seed + 9.0) * 0.08;
    float flake = smoothstep(size, size * 0.3, length(local - jitter * 0.6));
    return flake * step(0.35, hash21(cell + seed + 2.0));
}

fragment float4 sky_fragment(VertexOut in [[stage_in]], constant SkyUniforms &u [[buffer(0)]]) {
    float2 uv = in.uv;
    float aspect = u.resolution.x / max(u.resolution.y, 1.0);
    float2 p = float2(uv.x * aspect, uv.y);

    float progress = clamp(u.sun_progress, 0.0, 1.0);
    float3 sun_dir = normalize(float3(mix(-0.8, 0.8, progress), max(sin(M_PI_F * progress), 0.05), 0.6));

    float3 color = sky_gradient(uv, u, sun_dir);
    float4 clouds = volumetric_clouds(uv, u, sun_dir, color);
    color += stars(p, u, clouds.a);
    color += sun_and_moon(p, aspect, u, clouds.a);
    color = color * (1.0 - clouds.a) + clouds.rgb;

    // Lightning: rare, short flashes that brighten the clouds from within.
    float flash_seed = floor(u.time * 1.7);
    float flash = u.storm * step(0.93, hash21(float2(flash_seed, 4.2))) * exp(-fract(u.time * 1.7) * 9.0);
    color += float3(0.75, 0.8, 1.0) * flash * (0.35 + clouds.a);

    float rain = 0.0;
    rain += rain_layer(p, u.time, 70.0, 2.6, 1.0) * 0.18;
    rain += rain_layer(p, u.time, 42.0, 3.4, 2.0) * 0.28;
    rain += rain_layer(p, u.time, 24.0, 4.6, 3.0) * 0.4;
    color += float3(0.75, 0.82, 0.95) * rain * u.rain;

    float snow = 0.0;
    snow += snow_layer(p, u.time, 26.0, 0.35, 1.0) * 0.35;
    snow += snow_layer(p, u.time, 15.0, 0.55, 2.0) * 0.6;
    snow += snow_layer(p, u.time, 8.0, 0.8, 3.0) * 0.9;
    color += float3(0.95, 0.97, 1.0) * snow * u.snow;

    float3 fog_color = mix(float3(0.12, 0.13, 0.16), float3(0.72, 0.75, 0.8), u.is_day);
    color = mix(color, fog_color, u.fog * mix(0.45, 0.8, uv.y));

    // A soft vignette keeps foreground text legible.
    float vignette = 1.0 - 0.28 * pow(length(uv - float2(0.5, 0.45)), 2.0);
    color *= vignette;

    // Blue-noise-like dither hides banding in smooth gradients.
    color += (hash21(in.position.xy + fract(u.time)) - 0.5) / 512.0;
    return float4(max(color, 0.0), 1.0);
}

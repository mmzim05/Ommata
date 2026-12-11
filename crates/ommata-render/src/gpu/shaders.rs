//! The WGSL source of the video and film-grain passes.

/// One triangle covering the target, with `uv` running 0..1 over it from
/// the top-left; the target's first row is the frame's first row.
pub(super) const VERTEX_SHADER: &str = r#"

struct Corner {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex

fn vs_main(@builtin(vertex_index) index: u32) -> Corner {
    let corner = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    var out: Corner;
    out.uv = corner;
    out.position = vec4<f32>(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
    return out;
}
"#;

/// HDR (PQ or HLG, BT.2020) to SDR: decode to light in units of SDR white
/// (203 nits), convert the primaries to BT.709, bring highlights down to
/// white along a soft shoulder that leaves the darker part as it is, and
/// encode with the BT.1886 gamma SDR video uses. Scaling by the brightest
/// channel keeps each colour's hue and saturation. SDR passes through.
pub(super) const TONE_MAP: &str = r#"

const SDR_WHITE: f32 = 203.0;

const KNEE: f32 = 0.6;

fn pq_to_light(signal: vec3<f32>) -> vec3<f32> {
    let power = pow(clamp(signal, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 78.84375));
    let light = pow(
        max(power - 0.8359375, vec3<f32>(0.0)) / (18.8515625 - 18.6875 * power),
        vec3<f32>(1.0 / 0.1593017578125)
    );
    return light * 10000.0 / SDR_WHITE;
}

fn hlg_channel(signal: f32) -> f32 {
    let value = clamp(signal, 0.0, 1.0);
    if value <= 0.5 {
        return value * value / 3.0;
    }
    return (exp((value - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
}

fn hlg_to_light(signal: vec3<f32>) -> vec3<f32> {
    let scene = vec3<f32>(hlg_channel(signal.r), hlg_channel(signal.g), hlg_channel(signal.b));
    // The reference display's system gamma at 1000 nits.
    let luma = dot(scene, vec3<f32>(0.2627, 0.6780, 0.0593));
    return scene * pow(max(luma, 1e-6), 0.2) * 1000.0 / SDR_WHITE;
}

fn bt2020_to_bt709(light: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(light, vec3<f32>(1.6605, -0.5876, -0.0728)),
        dot(light, vec3<f32>(-0.1246, 1.1329, -0.0083)),
        dot(light, vec3<f32>(-0.0182, -0.1006, 1.1187))
    );
}

fn shoulder(light: f32, peak: f32) -> f32 {
    if light <= KNEE || peak <= 1.0 {
        return min(light, 1.0);
    }
    let over = (light - KNEE) / (1.0 - KNEE);
    let top = (peak - KNEE) / (1.0 - KNEE);
    return KNEE + (1.0 - KNEE) * min(over * (1.0 + over / (top * top)) / (1.0 + over), 1.0);
}

fn to_sdr(signal: vec3<f32>, transfer: i32, peak: f32) -> vec3<f32> {
    if transfer == 0 {
        return signal;
    }
    var light: vec3<f32>;
    if transfer == 1 {
        light = pq_to_light(signal);
    } else {
        light = hlg_to_light(signal);
    }
    light = max(bt2020_to_bt709(light), vec3<f32>(0.0));
    let brightest = max(max(light.r, light.g), light.b);
    if brightest > 0.0 {
        light *= shoulder(brightest, peak / SDR_WHITE) / brightest;
    }
    return pow(light, vec3<f32>(1.0 / 2.4));
}
"#;

/// YUV to RGB, filtered from the two planes. `crop` is the part of the
/// (padded) planes the picture covers.
pub(super) const CONVERT_SHADER: &str = r#"

struct Convert {
    matrix: mat3x3<f32>,
    offset: vec3<f32>,
    transfer: i32,
    crop: vec2<f32>,
    peak: f32,
}

@group(0) @binding(0) var<uniform> params: Convert;
@group(0) @binding(1) var luma: texture_2d<f32>;
@group(0) @binding(2) var chroma: texture_2d<f32>;
@group(0) @binding(3) var video_sampler: sampler;

@fragment

fn fs_main(in: Corner) -> @location(0) vec4<f32> {
    let uv = in.uv * params.crop;
    let yuv = vec3<f32>(textureSample(luma, video_sampler, uv).r, textureSample(chroma, video_sampler, uv).rg);
    let rgb = to_sdr(params.matrix * (yuv - params.offset), params.transfer, params.peak);
    return vec4<f32>(rgb, 1.0);
}
"#;

/// A finished frame scaled into another size.
pub(super) const SCALE_SHADER: &str = r#"
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var video_sampler: sampler;

@fragment

fn fs_main(in: Corner) -> @location(0) vec4<f32> {
    return textureSample(source, video_sampler, in.uv);
}
"#;

/// Film grain (grain.rs) per pixel, shared by both grain passes. Pixel
/// values are integers at the stream's bit depth, as the specification
/// computes them.
pub(super) const GRAIN_COMMON: &str = r#"

struct Grain {
    matrix: mat3x3<f32>,
    offset: vec3<f32>,
    transfer: i32,
    size: vec2<i32>,
    apply: vec2<i32>,
    mult: vec2<i32>,
    mult_luma: vec2<i32>,
    uv_offset: vec2<i32>,
    scaling_rows: i32,
    overlap: i32,
    grain_min: i32,
    grain_max: i32,
    scaling_shift: i32,
    shift: i32,
    depth: i32,
    min_value: i32,
    from_luma: i32,
    max_chroma: i32,
    apply_luma: i32,
    max_luma: i32,
    unit_max: f32,
    peak: f32,
}

@group(0) @binding(0) var<uniform> params: Grain;
@group(0) @binding(1) var luma: texture_2d<f32>;
@group(0) @binding(2) var chroma: texture_2d<f32>;
@group(0) @binding(3) var templates: texture_2d<f32>;
@group(0) @binding(4) var offsets: texture_2d<f32>;
@group(0) @binding(5) var scaling_curves: texture_2d<f32>;

// Division by 2^n rounding down, also for negative values (an arithmetic
// shift).
fn shr(value: i32, n: i32) -> i32 {
    return value >> u32(n);
}

fn round2(value: i32, n: i32) -> i32 {
    if n == 0 {
        return value;
    }
    return shr(value + (1 << u32(n - 1)), n);
}

fn luma_value(at: vec2<i32>) -> i32 {
    return shr(i32(textureLoad(luma, at, 0).r * params.unit_max + 0.5), params.shift);
}

fn template_grain(plane: i32, row: i32, block: i32, i: i32, j: i32) -> i32 {
    let offset = i32(textureLoad(offsets, vec2<i32>(block, row), 0).r);
    var sub = 1;
    var first = CB_ROW;
    if plane == 0 {
        sub = 0;
        first = 0;
    } else if plane == 2 {
        first = CR_ROW;
    }
    let x = 3 + (2 >> u32(sub)) * (3 + (offset >> 4u)) + j;
    let y = 3 + (2 >> u32(sub)) * (3 + (offset & 15)) + i;
    return i32(textureLoad(templates, vec2<i32>(x, first + y), 0).r);
}

fn blend(previous: i32, current: i32, index: i32, sub: i32) -> i32 {
    var mixed = previous * 17 + current * 27;
    if sub == 1 {
        mixed = previous * 23 + current * 22;
    } else if index == 0 {
        mixed = previous * 27 + current * 17;
    }
    return clamp(round2(mixed, 5), params.grain_min, params.grain_max);
}

fn row_grain(plane: i32, row: i32, i: i32, x: i32) -> i32 {
    let sub = select(1, 0, plane == 0);
    let size = 32 >> u32(sub);
    let block = x / size;
    let j = x - block * size;
    var grain = template_grain(plane, row, block, i, j);
    if params.overlap != 0 && block > 0 && j < (2 >> u32(sub)) {
        grain = blend(template_grain(plane, row, block - 1, i, j + size), grain, j, sub);
    }
    return grain;
}

fn grain_at(plane: i32, at: vec2<i32>) -> i32 {
    let sub = select(1, 0, plane == 0);
    let size = 32 >> u32(sub);
    let row = at.y / size;
    let i = at.y - row * size;
    var grain = row_grain(plane, row, i, at.x);
    if params.overlap != 0 && row > 0 && i < (2 >> u32(sub)) {
        grain = blend(row_grain(plane, row - 1, i + size, at.x), grain, i, sub);
    }
    return grain;
}

fn scaling(curve: i32, value: i32) -> i32 {
    let at = vec2<i32>(value & 255, curve * params.scaling_rows + (value >> 8u));
    return i32(textureLoad(scaling_curves, at, 0).r);
}
"#;

/// First grain pass, at chroma resolution: grained Cb and Cr as integers.
pub(super) const CHROMA_GRAIN_SHADER: &str = r#"
@fragment

fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<u32> {
    let at = vec2<i32>(position.xy);
    let luma_at = at * 2;
    var average = luma_value(luma_at);
    if luma_at.x + 1 < params.size.x {
        average = (average + luma_value(luma_at + vec2<i32>(1, 0)) + 1) >> 1u;
    }
    let stored = textureLoad(chroma, at, 0).rg;
    var values = vec2<i32>(0, 0);
    for (var plane = 0; plane < 2; plane++) {
        var value = shr(i32(stored[plane] * params.unit_max + 0.5), params.shift);
        if params.apply[plane] != 0 {
            var merged = average;
            var curve = 0;
            if params.from_luma == 0 {
                let combined = average * params.mult_luma[plane] + value * params.mult[plane];
                merged = clamp(
                    shr(combined, 6) + params.uv_offset[plane] * (1 << u32(params.depth - 8)),
                    0,
                    (1 << u32(params.depth)) - 1
                );
                curve = plane + 1;
            }
            let grain = round2(
                scaling(curve, merged) * grain_at(plane + 1, at),
                params.scaling_shift
            );
            value = clamp(value + grain, params.min_value, params.max_chroma);
        }
        values[plane] = value;
    }
    return vec4<u32>(u32(values.x), u32(values.y), 0u, 1u);
}
"#;

/// Second grain pass, at full resolution: grained luma, chroma from the
/// first pass filtered like the clean path's textures, converted to RGB.
pub(super) const LUMA_GRAIN_SHADER: &str = r#"
@group(0) @binding(6) var chroma_grain: texture_2d<u32>;

fn grained_chroma(at: vec2<i32>, last: vec2<i32>) -> vec2<f32> {
    return vec2<f32>(textureLoad(chroma_grain, clamp(at, vec2<i32>(0), last), 0).rg);
}

@fragment

fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(position.xy);
    var value = luma_value(at);
    if params.apply_luma != 0 {
        let grain = round2(scaling(0, value) * grain_at(0, at), params.scaling_shift);
        value = clamp(value + grain, params.min_value, params.max_luma);
    }
    let spot = (vec2<f32>(at) + 0.5) * 0.5 - 0.5;
    let base = floor(spot);
    let weight = spot - base;
    let corner = vec2<i32>(base);
    let last = vec2<i32>(textureDimensions(chroma_grain, 0)) - 1;
    let chroma_value = mix(
        mix(
            grained_chroma(corner, last),
            grained_chroma(corner + vec2<i32>(1, 0), last),
            weight.x
        ),
        mix(
            grained_chroma(corner + vec2<i32>(0, 1), last),
            grained_chroma(corner + vec2<i32>(1, 1), last),
            weight.x
        ),
        weight.y
    );
    // Back to the normalized values the clean path samples.
    let unit = f32(1 << u32(params.shift)) / params.unit_max;
    let yuv = vec3<f32>(f32(value), chroma_value) * unit;
    let rgb = to_sdr(params.matrix * (yuv - params.offset), params.transfer, params.peak);
    return vec4<f32>(rgb, 1.0);
}
"#;

// 使用整数平面纹理读取 RGBA、NV12、YUV420P 和 P010，并在 GPU 中执行色彩转换及 ASS 混合。
struct Settings {
    format: u32,
    color_space: u32,
    padding_0: u32,
    padding_1: u32,
}
@group(0) @binding(0) var plane_0: texture_2d<u32>;
@group(0) @binding(1) var plane_1: texture_2d<u32>;
@group(0) @binding(2) var plane_2: texture_2d<u32>;
@group(0) @binding(3) var<uniform> settings: Settings;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> VertexOutput {
    let positions = array<vec2<f32>, 3>(vec2<f32>(-1.0, -3.0), vec2<f32>(-1.0, 1.0), vec2<f32>(3.0, 1.0));
    let pos = positions[index];
    var output: VertexOutput;
    output.position = vec4<f32>(pos, 0.0, 1.0);
    output.uv = vec2<f32>((pos.x + 1.0) * 0.5, (1.0 - pos.y) * 0.5);
    return output;
}

@fragment
fn fragment(input: VertexOutput) -> @location(0) vec4<f32> {
    let size = textureDimensions(plane_0);
    let pos = min(vec2<u32>(input.uv * vec2<f32>(size)), size - vec2<u32>(1u));
    let a = textureLoad(plane_0, vec2<i32>(pos), 0);
    if settings.format == 0u || settings.format == 4u {
        return vec4<f32>(a) / 255.0;
    }
    let b = textureLoad(plane_1, vec2<i32>(pos / 2u), 0);
    var y: f32;
    var u: f32;
    var v: f32;
    if settings.format == 3u {
        let y10 = (a.x | (a.y << 8u)) >> 6u;
        let u10 = (b.x | (b.y << 8u)) >> 6u;
        let v10 = (b.z | (b.w << 8u)) >> 6u;
        y = (f32(y10) - 64.0) / 876.0;
        u = (f32(u10) - 512.0) / 896.0;
        v = (f32(v10) - 512.0) / 896.0;
    } else {
        y = (f32(a.x) - 16.0) / 219.0;
        u = (f32(b.x) - 128.0) / 224.0;
        if settings.format == 2u {
            v = (f32(textureLoad(plane_2, vec2<i32>(pos / 2u), 0).x) - 128.0) / 224.0;
        } else {
            v = (f32(b.y) - 128.0) / 224.0;
        }
    }
    var rgb: vec3<f32>;
    if settings.color_space == 1u {
        rgb = vec3<f32>(y + 1.4746 * v, y - 0.16455 * u - 0.57135 * v, y + 1.8814 * u);
    } else {
        rgb = vec3<f32>(y + 1.5748 * v, y - 0.18732 * u - 0.46812 * v, y + 1.8556 * u);
    }
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

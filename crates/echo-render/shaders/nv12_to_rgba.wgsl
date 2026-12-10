// NV12 (8-bit YUV 4:2:0) 转 RGBA8 片元着色器，支持 BT.709 与 BT.2020 色彩矩阵。

struct ColorUniforms {
    // 0 = BT.709 (SDR)，1 = BT.2020 (HDR/广色域)
    color_space: u32,
}

@group(0) @binding(0) var y_tex: texture_2d<f32>;
@group(0) @binding(1) var uv_tex: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;
@group(0) @binding(3) var<uniform> uniforms: ColorUniforms;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_fullscreen(@builtin(vertex_index) idx: u32) -> VertexOutput {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    let pos = positions[idx];
    var out: VertexOutput;
    out.position = vec4<f32>(pos, 0.0, 1.0);
    out.uv = vec2<f32>((pos.x + 1.0) * 0.5, (1.0 - pos.y) * 0.5);
    return out;
}

@fragment
fn fs_nv12_to_rgba(in: VertexOutput) -> @location(0) vec4<f32> {
    let y = (textureSample(y_tex, linear_sampler, in.uv).r - (16.0 / 255.0)) * (255.0 / 219.0);
    let uv = (textureSample(uv_tex, linear_sampler, in.uv).rg - vec2<f32>(128.0 / 255.0))
        * (255.0 / 224.0);

    var rgb: vec3<f32>;
    if (uniforms.color_space == 1u) {
        // BT.2020 系数
        rgb = vec3<f32>(
            y + 1.4746 * uv.y,
            y - 0.16455 * uv.x - 0.57135 * uv.y,
            y + 1.8814 * uv.x,
        );
    } else {
        // BT.709 系数
        rgb = vec3<f32>(
            y + 1.5748 * uv.y,
            y - 0.18732 * uv.x - 0.46812 * uv.y,
            y + 1.8556 * uv.x,
        );
    }
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

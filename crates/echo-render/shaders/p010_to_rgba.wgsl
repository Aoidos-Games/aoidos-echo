// P010 (10-bit 高位对齐 YUV 4:2:0) 转 RGBA8 片元着色器（BT.2020 基础色域转换）。

@group(0) @binding(0) var y_tex: texture_2d<f32>;
@group(0) @binding(1) var uv_tex: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@fragment
fn fs_p010_to_rgba(in: VertexOutput) -> @location(0) vec4<f32> {
    let y = (textureSample(y_tex, linear_sampler, in.uv).r - (4096.0 / 65535.0)) * (65535.0 / 56064.0);
    let uv = (textureSample(uv_tex, linear_sampler, in.uv).rg - vec2<f32>(32768.0 / 65535.0))
        * (65535.0 / 57344.0);
    let rgb = vec3<f32>(
        y + 1.4746 * uv.y,
        y - 0.16455 * uv.x - 0.57135 * uv.y,
        y + 1.8814 * uv.x,
    );
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

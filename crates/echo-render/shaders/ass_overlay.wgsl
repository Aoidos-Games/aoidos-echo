// libass RGBA8 字幕位图切片混合叠加着色器（与主视频纹理在 wgpu 管线内单通道合成）。

@group(0) @binding(0) var ass_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@fragment
fn fs_ass_overlay(in: VertexOutput) -> @location(0) vec4<f32> {
    return textureSample(ass_tex, linear_sampler, in.uv);
}

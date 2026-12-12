//! 基于调用方设备的 GPU 视频转换与 ASS 叠加。

use aoidos_media::{PixelFormat, RgbaBitmapSlice, VideoFrame};
use echo_render::ColorSpace;
use slint::wgpu_30::wgpu;
use wgpu::util::DeviceExt as _;

/// 在共享的 wgpu 设备上合成视频帧，输出可直接导入 Slint 的 RGBA 纹理。
pub struct GpuFrameComposer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    video_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
}

impl GpuFrameComposer {
    /// 使用 Slint 的设备和队列建立合成管线。
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("视频与字幕合成"),
            source: wgpu::ShaderSource::Wgsl(include_str!("gpu_composition.wgsl").into()),
        });
        let create_pipeline = |blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("视频与字幕合成"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fragment"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let video_pipeline = create_pipeline(None);
        let overlay_pipeline = create_pipeline(Some(wgpu::BlendState::ALPHA_BLENDING));
        Self {
            device,
            queue,
            video_pipeline,
            overlay_pipeline,
        }
    }

    /// 上传视频平面并合成 ASS 位图，错误时由调用方选择软件合成。
    pub fn compose(
        &mut self,
        frame: &VideoFrame,
        overlays: &[RgbaBitmapSlice],
        color_space: ColorSpace,
    ) -> Result<wgpu::Texture, String> {
        let width = frame.width;
        let height = frame.height;
        let max_size = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max_size || height > max_size {
            return Err(format!(
                "视频帧尺寸 {width}x{height} 超出 GPU 纹理限制 {max_size}"
            ));
        }
        let chroma_width = width.div_ceil(2);
        let chroma_height = height.div_ceil(2);
        let (format, layouts): (u32, &[(wgpu::TextureFormat, u32, u32, usize)]) = match frame.format
        {
            PixelFormat::Rgba8 => (0, &[(wgpu::TextureFormat::Rgba8Uint, width, height, 4)]),
            PixelFormat::Nv12 => (
                1,
                &[
                    (wgpu::TextureFormat::R8Uint, width, height, 1),
                    (wgpu::TextureFormat::Rg8Uint, chroma_width, chroma_height, 2),
                ],
            ),
            PixelFormat::Yuv420p => (
                2,
                &[
                    (wgpu::TextureFormat::R8Uint, width, height, 1),
                    (wgpu::TextureFormat::R8Uint, chroma_width, chroma_height, 1),
                    (wgpu::TextureFormat::R8Uint, chroma_width, chroma_height, 1),
                ],
            ),
            PixelFormat::P010 => (
                3,
                &[
                    (wgpu::TextureFormat::Rg8Uint, width, height, 2),
                    (
                        wgpu::TextureFormat::Rgba8Uint,
                        chroma_width,
                        chroma_height,
                        4,
                    ),
                ],
            ),
        };
        let mut planes = Vec::with_capacity(3);
        for (index, &(texture_format, plane_width, plane_height, bytes_per_pixel)) in
            layouts.iter().enumerate()
        {
            let row_bytes = (plane_width as usize)
                .checked_mul(bytes_per_pixel)
                .ok_or("视频行字节数溢出")?;
            let stride = frame.strides.get(index).copied().unwrap_or(row_bytes);
            let bytes = frame.planes.get(index).ok_or("视频帧缺少平面")?;
            if stride < row_bytes
                || bytes.len()
                    < stride
                        .checked_mul(plane_height as usize)
                        .ok_or("视频平面长度溢出")?
            {
                return Err("视频平面数据长度或步长不足".into());
            }
            if stride % bytes_per_pixel == 0 {
                planes.push(self.upload(
                    texture_format,
                    plane_width,
                    plane_height,
                    stride,
                    bytes,
                )?);
            } else {
                // 解码器步长不一定按像素对齐，紧凑打包以满足纹理复制约束。
                let mut packed = Vec::with_capacity(row_bytes * plane_height as usize);
                for row in 0..plane_height as usize {
                    let start = row * stride;
                    packed.extend_from_slice(&bytes[start..start + row_bytes]);
                }
                planes.push(self.upload(
                    texture_format,
                    plane_width,
                    plane_height,
                    row_bytes,
                    &packed,
                )?);
            }
        }
        while planes.len() < 3 {
            planes.push(self.upload(wgpu::TextureFormat::R8Uint, 1, 1, 1, &[0])?);
        }
        let video_bind = self.bind_group(&self.video_pipeline, &planes, format, color_space);
        let mut overlay_draws = Vec::new();
        for slice in overlays {
            if let Some((x, y, w, h, bytes)) = clip_overlay(slice, width, height) {
                let plane =
                    self.upload(wgpu::TextureFormat::Rgba8Uint, w, h, w as usize * 4, &bytes)?;
                let bind = self.bind_group(
                    &self.overlay_pipeline,
                    &[plane, planes[1].clone(), planes[2].clone()],
                    4,
                    color_space,
                );
                overlay_draws.push((x, y, w, h, bind));
            }
        }
        let output = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("视频合成输出"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = output.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("视频合成"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("视频与字幕合成"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.video_pipeline);
            pass.set_bind_group(0, &video_bind, &[]);
            pass.draw(0..3, 0..1);
            pass.set_pipeline(&self.overlay_pipeline);
            for (x, y, w, h, bind) in &overlay_draws {
                pass.set_viewport(*x as f32, *y as f32, *w as f32, *h as f32, 0.0, 1.0);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        Ok(output)
    }

    fn upload(
        &self,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        stride: usize,
        bytes: &[u8],
    ) -> Result<wgpu::TextureView, String> {
        let bytes_per_row = u32::try_from(stride).map_err(|_| "纹理行步长超过 GPU 限制")?;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("视频或字幕平面"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: None,
            },
            size,
        );
        Ok(texture.create_view(&wgpu::TextureViewDescriptor::default()))
    }

    fn bind_group(
        &self,
        pipeline: &wgpu::RenderPipeline,
        planes: &[wgpu::TextureView],
        format: u32,
        color_space: ColorSpace,
    ) -> wgpu::BindGroup {
        let color = u32::from(color_space == ColorSpace::Bt2020);
        let settings: Vec<u8> = [format, color, 0, 0]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect();
        let buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("视频色彩参数"),
                contents: &settings,
                usage: wgpu::BufferUsages::UNIFORM,
            });
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("视频平面绑定"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&planes[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&planes[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&planes[2]),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: buffer.as_entire_binding(),
                },
            ],
        })
    }
}

fn clip_overlay(
    slice: &RgbaBitmapSlice,
    width: u32,
    height: u32,
) -> Option<(u32, u32, u32, u32, Vec<u8>)> {
    let row_bytes = (slice.width as usize).checked_mul(4)?;
    if slice.width == 0 || slice.height == 0 || slice.stride < row_bytes {
        return None;
    }
    let left = i64::from(slice.x).max(0);
    let top = i64::from(slice.y).max(0);
    let right = (i64::from(slice.x) + i64::from(slice.width)).min(i64::from(width));
    let bottom = (i64::from(slice.y) + i64::from(slice.height)).min(i64::from(height));
    if left >= right || top >= bottom {
        return None;
    }
    let clipped_width = u32::try_from(right - left).ok()?;
    let clipped_height = u32::try_from(bottom - top).ok()?;
    let mut bytes = Vec::new();
    for row in top..bottom {
        let source_row = usize::try_from(row - i64::from(slice.y)).ok()?;
        let row_start = source_row.checked_mul(slice.stride)?;
        let row_end = row_start.checked_add(row_bytes)?;
        if row_end > slice.rgba.len() {
            break;
        }
        let x = usize::try_from(left - i64::from(slice.x)).ok()?;
        let start = row_start.checked_add(x.checked_mul(4)?)?;
        let end = start.checked_add(clipped_width as usize * 4)?;
        bytes.extend_from_slice(&slice.rgba[start..end]);
    }
    let actual_height = u32::try_from(bytes.len() / (clipped_width as usize * 4)).ok()?;
    if actual_height == 0 {
        return None;
    }
    Some((
        left as u32,
        top as u32,
        clipped_width,
        actual_height.min(clipped_height),
        bytes,
    ))
}

//! 基于调用方设备的 GPU 视频转换与 ASS 叠加。

use aoidos_media::{RgbaBitmapSlice, VideoFrame};
use echo_render::{ColorSpace, GPU_COMPOSITION_WGSL, Plane, VideoPlanes, clip_overlay};
use slint::wgpu_30::wgpu;
use wgpu::util::DeviceExt as _;

#[cfg(test)]
mod tests;

/// 在共享的 wgpu 设备上合成视频帧，输出可直接导入 Slint 的 RGBA 纹理。
pub struct GpuFrameComposer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    video_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    inputs: Option<VideoInputCache>,
}

struct VideoInputCache {
    width: u32,
    height: u32,
    format: u32,
    color_space: ColorSpace,
    views: Vec<wgpu::TextureView>,
    bind_group: wgpu::BindGroup,
}

impl GpuFrameComposer {
    /// 使用 Slint 的设备和队列建立合成管线。
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("视频与字幕合成"),
            source: wgpu::ShaderSource::Wgsl(GPU_COMPOSITION_WGSL.into()),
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
            inputs: None,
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
        let (format, planes): (u32, [Option<Plane<'_>>; 3]) = match VideoPlanes::new(frame)? {
            VideoPlanes::Rgba8(rgba) => (0, [Some(rgba), None, None]),
            VideoPlanes::Nv12(y, uv) => (1, [Some(y), Some(uv), None]),
            VideoPlanes::Yuv420p(y, u, v) => (2, [Some(y), Some(u), Some(v)]),
            VideoPlanes::P010(y, uv) => (3, [Some(y), Some(uv), None]),
        };
        let same_inputs = self.inputs.as_ref().is_some_and(|cached| {
            cached.width == width
                && cached.height == height
                && cached.format == format
                && cached.color_space == color_space
        });
        if !same_inputs {
            self.inputs =
                Some(self.create_video_inputs(width, height, format, planes, color_space)?);
        } else if let Some(cached) = self.inputs.as_ref() {
            for (view, plane) in cached.views.iter().zip(planes.iter().flatten()) {
                self.write_plane(view.texture(), *plane)?;
            }
        }
        let mut overlay_draws = Vec::with_capacity(overlays.len());
        for slice in overlays {
            if let Some((x, y, pixels)) = clip_overlay(slice, width, height) {
                let plane = self.upload(pixels)?;
                let bind = self.bind_group(&self.overlay_pipeline, [&plane; 3], 4, color_space);
                overlay_draws.push((x, y, pixels.width, pixels.height, bind));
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
            pass.set_bind_group(
                0,
                &self.inputs.as_ref().ok_or("视频输入缓存未建立")?.bind_group,
                &[],
            );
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

    /// 释放视频输入纹理与绑定，保留设备和渲染管线。
    pub(super) fn clear_inputs(&mut self) {
        self.inputs = None;
    }

    fn create_video_inputs(
        &self,
        width: u32,
        height: u32,
        format: u32,
        planes: [Option<Plane<'_>>; 3],
        color_space: ColorSpace,
    ) -> Result<VideoInputCache, String> {
        let mut views = Vec::with_capacity(planes.iter().flatten().count());
        for plane in planes.iter().flatten() {
            let (texture, view) = self.create_plane_texture(*plane)?;
            self.write_plane(&texture, *plane)?;
            views.push(view);
        }
        let first = views.first().ok_or("视频帧没有输入平面")?;
        let bind_group = self.bind_group(
            &self.video_pipeline,
            [
                first,
                views.get(1).unwrap_or(first),
                views.get(2).unwrap_or(first),
            ],
            format,
            color_space,
        );
        Ok(VideoInputCache {
            width,
            height,
            format,
            color_space,
            views,
            bind_group,
        })
    }

    fn upload(&self, plane: Plane<'_>) -> Result<wgpu::TextureView, String> {
        let (texture, view) = self.create_plane_texture(plane)?;
        self.write_plane(&texture, plane)?;
        Ok(view)
    }

    fn create_plane_texture(
        &self,
        plane: Plane<'_>,
    ) -> Result<(wgpu::Texture, wgpu::TextureView), String> {
        let Plane {
            width,
            height,
            bytes_per_pixel,
            ..
        } = plane;
        let format = match bytes_per_pixel {
            1 => wgpu::TextureFormat::R8Uint,
            2 => wgpu::TextureFormat::Rg8Uint,
            4 => wgpu::TextureFormat::Rgba8Uint,
            _ => return Err("不支持的纹理像素宽度".into()),
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("视频或字幕平面"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Ok((texture, view))
    }

    fn write_plane(&self, texture: &wgpu::Texture, plane: Plane<'_>) -> Result<(), String> {
        let Plane {
            width,
            height,
            stride,
            bytes,
            bytes_per_pixel,
        } = plane;
        // 只有源步长没有按像素对齐时才重新打包。裁剪后的字幕也可以保留原始行距。
        let row_bytes = width as usize * bytes_per_pixel;
        let stride = if height == 1 { row_bytes } else { stride };
        let mut packed;
        let (bytes, stride) = if stride.is_multiple_of(bytes_per_pixel) {
            (bytes, stride)
        } else {
            packed = Vec::with_capacity(row_bytes * height as usize);
            for row in bytes.chunks(stride) {
                packed.extend_from_slice(&row[..row_bytes]);
            }
            (packed.as_slice(), row_bytes)
        };
        let bytes_per_row = u32::try_from(stride).map_err(|_| "纹理行步长超过 GPU 限制")?;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let required = stride
            .checked_mul(height as usize - 1)
            .and_then(|offset| offset.checked_add(row_bytes))
            .ok_or("纹理平面长度溢出")?;
        self.queue.write_texture(
            texture.as_image_copy(),
            &bytes[..required],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: None,
            },
            size,
        );
        Ok(())
    }

    fn bind_group(
        &self,
        pipeline: &wgpu::RenderPipeline,
        planes: [&wgpu::TextureView; 3],
        format: u32,
        color_space: ColorSpace,
    ) -> wgpu::BindGroup {
        let color = u32::from(color_space == ColorSpace::Bt2020);
        let settings = [format, color, 0, 0].map(u32::to_ne_bytes);
        let buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("视频色彩参数"),
                contents: settings.as_flattened(),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("视频平面绑定"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(planes[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(planes[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(planes[2]),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: buffer.as_entire_binding(),
                },
            ],
        })
    }
}

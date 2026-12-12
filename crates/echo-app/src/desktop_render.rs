//! 将播放帧转换为 Slint 可展示的 GPU 纹理或软件像素缓冲。

#[cfg(feature = "gpu-rendering")]
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use aoidos_media::{RgbaBitmapSlice, VideoFrame};
use echo_render::FrameComposer;
#[cfg(feature = "gpu-rendering")]
mod gpu;
#[cfg(feature = "gpu-rendering")]
use gpu::GpuFrameComposer;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer, Window};

#[derive(Clone, Default)]
pub struct DesktopRenderer {
    #[cfg(feature = "gpu-rendering")]
    gpu: Rc<RefCell<Option<GpuFrameComposer>>>,
    #[cfg(feature = "gpu-rendering")]
    gpu_setup_seen: Rc<Cell<bool>>,
    #[cfg(feature = "gpu-rendering")]
    rendering_setup_seen: Rc<Cell<bool>>,
    #[cfg(all(test, feature = "gpu-rendering"))]
    rendered_frames: Rc<Cell<u64>>,
}

impl DesktopRenderer {
    /// 自动模式先尝试 wgpu；显式 SLINT_BACKEND 由用户控制。
    pub fn automatic_gpu_requested() -> bool {
        cfg!(feature = "gpu-rendering") && std::env::var_os("SLINT_BACKEND").is_none()
    }

    pub fn select_backend() -> Result<(), slint::PlatformError> {
        #[cfg(feature = "gpu-rendering")]
        if Self::automatic_gpu_requested() {
            #[cfg(test)]
            if std::env::var_os("AOIDOS_TEST_GPU_FAILURE").is_some() {
                return Err(slint::PlatformError::Other("测试 GPU 启动失败".into()));
            }
            slint::BackendSelector::new()
                .require_wgpu_30(slint::wgpu_30::WGPUConfiguration::default())
                .select()?;
        }
        Ok(())
    }

    pub fn gpu_setup_seen(&self) -> bool {
        #[cfg(feature = "gpu-rendering")]
        {
            self.gpu_setup_seen.get()
        }
        #[cfg(not(feature = "gpu-rendering"))]
        {
            false
        }
    }

    pub fn rendering_setup_seen(&self) -> bool {
        #[cfg(feature = "gpu-rendering")]
        {
            self.rendering_setup_seen.get()
        }
        #[cfg(not(feature = "gpu-rendering"))]
        {
            false
        }
    }

    #[cfg(all(test, feature = "gpu-rendering"))]
    pub fn rendered_frames(&self) -> u64 {
        self.rendered_frames.get()
    }

    pub fn attach(&self, window: &Window) -> bool {
        #[cfg(feature = "gpu-rendering")]
        {
            let gpu = Rc::clone(&self.gpu);
            let gpu_setup_seen = Rc::clone(&self.gpu_setup_seen);
            let rendering_setup_seen = Rc::clone(&self.rendering_setup_seen);
            #[cfg(test)]
            let rendered_frames = Rc::clone(&self.rendered_frames);
            window
                .set_rendering_notifier(move |state, api| match (state, api) {
                    (
                        slint::RenderingState::RenderingSetup,
                        slint::GraphicsAPI::WGPU30 { device, queue, .. },
                    ) => {
                        rendering_setup_seen.set(true);
                        gpu_setup_seen.set(true);
                        *gpu.borrow_mut() =
                            Some(GpuFrameComposer::new(device.clone(), queue.clone()));
                    }
                    (slint::RenderingState::RenderingSetup, _) => {
                        rendering_setup_seen.set(true);
                    }
                    #[cfg(test)]
                    (slint::RenderingState::AfterRendering, _) => {
                        rendered_frames.set(rendered_frames.get() + 1);
                    }
                    (slint::RenderingState::RenderingTeardown, _) => {
                        *gpu.borrow_mut() = None;
                    }
                    _ => {}
                })
                .is_ok()
        }
        #[cfg(not(feature = "gpu-rendering"))]
        {
            let _ = window;
            false
        }
    }

    pub fn compose(
        &self,
        software: &mut FrameComposer,
        frame: &VideoFrame,
        overlay: &[RgbaBitmapSlice],
    ) -> Result<Image, String> {
        #[cfg(feature = "gpu-rendering")]
        if let Some(gpu) = self.gpu.borrow_mut().as_mut()
            && let Ok(texture) = gpu.compose(frame, overlay, software.color_space())
            && let Ok(image) = Image::try_from(texture)
        {
            return Ok(image);
        }

        let composed = software.compose(frame, overlay)?;
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &composed.rgba,
            composed.width,
            composed.height,
        );
        Ok(Image::from_rgba8(pixels))
    }
}

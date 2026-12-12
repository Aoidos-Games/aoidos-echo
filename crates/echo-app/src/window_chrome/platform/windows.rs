//! Windows 无边框窗口属性和自绘窗口按钮。

use slint::winit_030::winit;
use winit::platform::windows::WindowAttributesExtWindows as _;

pub(super) fn window_attributes(
    attributes: winit::window::WindowAttributes,
) -> winit::window::WindowAttributes {
    attributes
        .with_theme(Some(winit::window::Theme::Dark))
        .with_decorations(false)
        .with_transparent(true)
        .with_undecorated_shadow(true)
}

#[cfg(feature = "gpu-rendering")]
pub(super) fn configure_gpu_backend(selector: slint::BackendSelector) -> slint::BackendSelector {
    if std::env::var_os("WGPU_BACKEND").is_none() {
        selector.require_d3d()
    } else {
        selector
    }
}

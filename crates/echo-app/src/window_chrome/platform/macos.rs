//! macOS 原生交通灯和全宽标题栏。

use slint::winit_030::winit;
use winit::platform::macos::WindowAttributesExtMacOS as _;

pub(super) fn window_attributes(
    attributes: winit::window::WindowAttributes,
) -> winit::window::WindowAttributes {
    attributes
        .with_theme(Some(winit::window::Theme::Dark))
        .with_decorations(true)
        .with_transparent(true)
        .with_titlebar_transparent(true)
        .with_title_hidden(true)
        .with_titlebar_buttons_hidden(false)
        .with_fullsize_content_view(true)
}

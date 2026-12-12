//! 按目标平台选择窗口属性、按钮布局和拖放能力。

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use slint::winit_030::winit;

use crate::ui::EchoMainWindow;

struct ButtonLayout {
    native_titlebar_controls: bool,
    left: Vec<&'static str>,
    right: Vec<&'static str>,
}

impl ButtonLayout {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn custom(left: Vec<&'static str>, right: Vec<&'static str>) -> Self {
        Self {
            native_titlebar_controls: false,
            left,
            right,
        }
    }

    #[cfg(target_os = "macos")]
    fn native_titlebar() -> Self {
        Self {
            native_titlebar_controls: true,
            left: Vec::new(),
            right: Vec::new(),
        }
    }
}

pub(super) fn window_attributes(
    attributes: winit::window::WindowAttributes,
) -> winit::window::WindowAttributes {
    #[cfg(target_os = "linux")]
    {
        linux::window_attributes(attributes)
    }
    #[cfg(target_os = "macos")]
    {
        macos::window_attributes(attributes)
    }
    #[cfg(target_os = "windows")]
    {
        windows::window_attributes(attributes)
    }
}

pub(super) fn configure_window(window: &EchoMainWindow) {
    let layout = button_layout();
    window.set_native_titlebar_controls(layout.native_titlebar_controls);
    window.set_window_buttons_left(strings_model(layout.left));
    window.set_window_buttons_right(strings_model(layout.right));
}

pub(super) fn native_drop_supported(window: &winit::window::Window) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::native_drop_supported(window)
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = window;
        true
    }
}

pub(super) fn composited_window(window: &winit::window::Window) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::composited_window(window)
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = window;
        true
    }
}

pub(super) fn logical_position(
    window: &slint::Window,
    position: winit::dpi::PhysicalPosition<f64>,
) -> winit::dpi::LogicalPosition<f64> {
    position.to_logical(scale_factor(window))
}

fn scale_factor(window: &slint::Window) -> f64 {
    f64::from(window.scale_factor())
}

pub(super) fn center_window(
    slint_window: &slint::Window,
    window: &winit::window::Window,
    minimum: slint::LogicalSize,
    fraction: f32,
) {
    let Some(monitor) = window
        .current_monitor()
        .or_else(|| window.primary_monitor())
    else {
        return;
    };
    let monitor_size = monitor.size();
    let monitor_position = monitor.position();
    let scale = scale_factor(slint_window);
    let minimum_width = (f64::from(minimum.width) * scale).ceil() as u32;
    let minimum_height = (f64::from(minimum.height) * scale).ceil() as u32;
    let fraction = f64::from(fraction);
    let width = ((f64::from(monitor_size.width) * fraction) as u32).max(minimum_width);
    let height = ((f64::from(monitor_size.height) * fraction) as u32).max(minimum_height);

    slint_window.set_size(slint::PhysicalSize::new(width, height));

    #[cfg(target_os = "linux")]
    if linux::is_wayland_window(window) {
        return;
    }

    let centered_x =
        i64::from(monitor_position.x) + (i64::from(monitor_size.width) - i64::from(width)) / 2;
    let centered_y =
        i64::from(monitor_position.y) + (i64::from(monitor_size.height) - i64::from(height)) / 2;
    let x = i32::try_from(centered_x).unwrap_or(if centered_x < 0 { i32::MIN } else { i32::MAX });
    let y = i32::try_from(centered_y).unwrap_or(if centered_y < 0 { i32::MIN } else { i32::MAX });
    window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
}

pub(super) fn open_shortcut_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "⌘ O"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "Ctrl + O"
    }
}

pub(super) fn shortcut_modifier_active(modifiers: winit::keyboard::ModifiersState) -> bool {
    #[cfg(target_os = "macos")]
    {
        modifiers.super_key()
    }
    #[cfg(not(target_os = "macos"))]
    {
        modifiers.control_key()
    }
}

#[cfg(feature = "gpu-rendering")]
pub(super) fn configure_gpu_backend(selector: slint::BackendSelector) -> slint::BackendSelector {
    #[cfg(target_os = "windows")]
    {
        windows::configure_gpu_backend(selector)
    }
    #[cfg(not(target_os = "windows"))]
    {
        selector
    }
}

#[cfg(target_os = "macos")]
fn button_layout() -> ButtonLayout {
    ButtonLayout::native_titlebar()
}

#[cfg(target_os = "windows")]
fn button_layout() -> ButtonLayout {
    ButtonLayout::custom(Vec::new(), vec!["minimize", "maximize", "close"])
}

#[cfg(target_os = "linux")]
fn button_layout() -> ButtonLayout {
    linux::button_layout()
}

fn strings_model(values: Vec<&'static str>) -> slint::ModelRc<slint::SharedString> {
    slint::ModelRc::new(slint::VecModel::from(
        values
            .into_iter()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

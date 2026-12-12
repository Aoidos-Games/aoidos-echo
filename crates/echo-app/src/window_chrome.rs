//! Slint 窗口的原生事件、拖放和键盘快捷键适配。

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::winit_030::winit::platform::modifier_supplement::KeyEventExtModifierSupplement as _;
use slint::winit_030::{EventResult, WinitWindowAccessor as _, winit};
use slint::{Timer, TimerMode};

use crate::ui::{EchoMainWindow, EchoTheme};

mod platform;

/// 按目标平台配置无边框窗口属性和透明合成。
pub(crate) fn window_attributes(
    attributes: winit::window::WindowAttributes,
) -> winit::window::WindowAttributes {
    platform::window_attributes(attributes)
}

pub(crate) fn open_shortcut_label() -> &'static str {
    platform::open_shortcut_label()
}

#[cfg(feature = "gpu-rendering")]
pub(crate) fn configure_gpu_backend(selector: slint::BackendSelector) -> slint::BackendSelector {
    platform::configure_gpu_backend(selector)
}

/// 绑定窗口动作、文件拖放、键盘快捷键和指针显隐。
pub(crate) fn bind(window: &EchoMainWindow, on_drop: impl Fn(PathBuf) + 'static) {
    let weak = window.as_weak();
    platform::configure_window(window);
    let theme = window.global::<EchoTheme>();
    let minimum_size =
        slint::LogicalSize::new(theme.get_window_min_width(), theme.get_window_min_height());
    let window_fraction = theme.get_window_start_fraction();
    let topbar_height = f64::from(theme.get_topbar_height());
    let hide_delay =
        Duration::from_millis(theme.get_topbar_hide_delay().try_into().unwrap_or_default());

    window.on_minimize_window({
        let weak = weak.clone();
        move || {
            if let Some(window) = weak.upgrade() {
                window.window().set_minimized(true);
            }
        }
    });
    window.on_toggle_maximize_window({
        let weak = weak.clone();
        move || {
            if let Some(window) = weak.upgrade() {
                let native = window.window();
                native.set_maximized(!native.is_maximized());
            }
        }
    });
    window.on_close_window({
        let weak = weak.clone();
        move || {
            if let Some(window) = weak.upgrade() {
                window
                    .window()
                    .dispatch_event(slint::platform::WindowEvent::CloseRequested);
            }
        }
    });

    window.on_toggle_fullscreen({
        let weak = weak.clone();
        move || {
            if let Some(window) = weak.upgrade() {
                let native = window.window();
                native.set_fullscreen(!native.is_fullscreen());
            }
        }
    });

    let drop_active_window = weak.clone();
    let open_window = weak.clone();
    let pointer_timer = Timer::default();
    let pointer_over_controls = Rc::new(Cell::new(false));
    let pointer_over_controls_for_events = Rc::clone(&pointer_over_controls);
    let mut current_modifiers = winit::keyboard::ModifiersState::empty();
    let native_setup_window = weak.clone();
    let mut native_setup_initialized = false;
    window
        .window()
        .on_winit_window_event(move |slint_window, event| {
            if !native_setup_initialized
                && let Some((drop_supported, composited)) =
                    slint_window.with_winit_window(|native| {
                        (
                            platform::native_drop_supported(native),
                            platform::composited_window(native),
                        )
                    })
            {
                if let Some(window) = native_setup_window.upgrade() {
                    window.set_drop_supported(drop_supported);
                    window.set_composited_window(composited);
                    // 等当前尺寸事件分发结束，避免 Wayland 的初始尺寸覆盖请求。
                    let weak = window.as_weak();
                    Timer::single_shot(Duration::ZERO, move || {
                        if let Some(window) = weak.upgrade() {
                            let slint_window = window.window();
                            let _ = slint_window.with_winit_window(|native| {
                                platform::center_window(
                                    slint_window,
                                    native,
                                    minimum_size,
                                    window_fraction,
                                );
                            });
                        }
                    });
                }
                native_setup_initialized = true;
            }

            match event {
                winit::event::WindowEvent::CursorMoved { position, .. } => {
                    // 指针停在标题栏上时保持显示，离开后再延迟淡出。
                    let over_topbar =
                        platform::logical_position(slint_window, *position).y <= topbar_height;
                    pointer_over_controls_for_events.set(over_topbar);
                    if let Some(window) = open_window.upgrade() {
                        window.set_pointer_active(true);
                    }
                    if over_topbar {
                        pointer_timer.stop();
                    } else {
                        let weak = open_window.clone();
                        let pointer_over_controls = Rc::clone(&pointer_over_controls_for_events);
                        pointer_timer.start(TimerMode::SingleShot, hide_delay, move || {
                            if !pointer_over_controls.get()
                                && let Some(window) = weak.upgrade()
                            {
                                window.set_pointer_active(false);
                            }
                        });
                    }
                }
                winit::event::WindowEvent::CursorLeft { .. } => {
                    pointer_timer.stop();
                    pointer_over_controls_for_events.set(false);
                    if let Some(window) = open_window.upgrade() {
                        window.set_pointer_active(false);
                    }
                }
                winit::event::WindowEvent::HoveredFile(_) => {
                    if let Some(window) = drop_active_window.upgrade() {
                        window.set_drop_active(true);
                    }
                }
                winit::event::WindowEvent::HoveredFileCancelled => {
                    if let Some(window) = drop_active_window.upgrade() {
                        window.set_drop_active(false);
                    }
                }
                winit::event::WindowEvent::DroppedFile(path) => {
                    if let Some(window) = drop_active_window.upgrade() {
                        window.set_drop_active(false);
                    }
                    on_drop(path.clone());
                }
                winit::event::WindowEvent::ModifiersChanged(modifiers) => {
                    current_modifiers = modifiers.state();
                }
                winit::event::WindowEvent::KeyboardInput { event, .. }
                    if event.state == winit::event::ElementState::Pressed
                        && event.logical_key
                            == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape) =>
                {
                    if let Some(window) = open_window.upgrade() {
                        let native = window.window();
                        if native.is_fullscreen() {
                            native.set_fullscreen(false);
                            return EventResult::PreventDefault;
                        }
                    }
                }
                winit::event::WindowEvent::KeyboardInput { event, .. }
                    if event.state == winit::event::ElementState::Pressed
                        && is_open_shortcut(&event.key_without_modifiers())
                        && platform::shortcut_modifier_active(current_modifiers) =>
                {
                    if let Some(window) = open_window.upgrade() {
                        window.invoke_open_media();
                    }
                    return EventResult::PreventDefault;
                }
                _ => {}
            }
            EventResult::Propagate
        });
}

fn is_open_shortcut(key: &winit::keyboard::Key) -> bool {
    matches!(key, winit::keyboard::Key::Character(character) if character.eq_ignore_ascii_case("o"))
}

//! Slint 窗口的原生事件、拖放和键盘快捷键适配。

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::winit_030::winit::platform::modifier_supplement::KeyEventExtModifierSupplement as _;
use slint::winit_030::{EventResult, WinitWindowAccessor as _, winit};
use slint::{Timer, TimerMode};

use crate::playback_ui::show_osd;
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
pub(crate) fn bind(window: &EchoMainWindow, osd: Rc<Timer>, on_drop: impl Fn(PathBuf) + 'static) {
    let weak = window.as_weak();
    platform::configure_window(window);
    let theme = window.global::<EchoTheme>();
    let minimum_size =
        slint::LogicalSize::new(theme.get_window_min_width(), theme.get_window_min_height());
    let window_fraction = theme.get_window_start_fraction();
    let topbar_height = f64::from(theme.get_topbar_height());
    let controlbar_height = f64::from(theme.get_controlbar_height());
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
    let pointer_timer = Rc::new(Timer::default());
    let pointer_over_controls = Rc::new(Cell::new(false));
    let pointer_over_controls_for_events = Rc::clone(&pointer_over_controls);

    window.on_reveal_controls({
        let weak = weak.clone();
        let timer = Rc::clone(&pointer_timer);
        let pointer_over_controls = Rc::clone(&pointer_over_controls);
        move || {
            if let Some(window) = weak.upgrade() {
                reveal_controls(
                    &window,
                    &timer,
                    Rc::clone(&pointer_over_controls),
                    hide_delay,
                );
            }
        }
    });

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
                    // 指针停在顶部或底部控制条时保持显示，离开后再延迟淡出。
                    if let Some(window) = open_window.upgrade() {
                        let logical = platform::logical_position(slint_window, *position);
                        let logical_size =
                            logical_window_size(slint_window.size(), slint_window.scale_factor());
                        let over_topbar = logical.y <= topbar_height;
                        let over_controlbar = window.get_has_media()
                            && logical.y >= f64::from(logical_size.height) - controlbar_height;
                        pointer_over_controls_for_events.set(over_topbar || over_controlbar);
                        reveal_controls(
                            &window,
                            &pointer_timer,
                            Rc::clone(&pointer_over_controls_for_events),
                            hide_delay,
                        );
                    }
                }
                winit::event::WindowEvent::CursorLeft { .. } => {
                    pointer_timer.stop();
                    pointer_over_controls_for_events.set(false);
                    if let Some(window) = open_window.upgrade() {
                        window.set_pointer_active(false);
                        set_cursor_visible(&window, true);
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
                            == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Tab)
                        && (current_modifiers - winit::keyboard::ModifiersState::SHIFT)
                            .is_empty() =>
                {
                    // 先启用隐藏的焦点域，再交给 Slint 正向或反向遍历。
                    // 键盘选项期间不因指针空闲而丢失焦点，指针移动后恢复计时。
                    if let Some(window) = open_window.upgrade()
                        && window.get_has_media()
                        && !window.get_dialog_open()
                    {
                        window.invoke_reveal_controls();
                        pointer_timer.stop();
                    }
                }
                winit::event::WindowEvent::KeyboardInput { event, .. }
                    if event.state == winit::event::ElementState::Pressed
                        && !event.repeat
                        && event.logical_key
                            == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape) =>
                {
                    if let Some(window) = open_window.upgrade() {
                        if window.get_settings_open() || window.get_glossary_open() {
                            return EventResult::Propagate;
                        }
                        if window.get_playlist_open() {
                            window.invoke_dismiss_playlist();
                            return EventResult::PreventDefault;
                        }
                        if window.get_keep_playback_controls() {
                            window.invoke_dismiss_playback_popup();
                            return EventResult::PreventDefault;
                        }
                        let native = window.window();
                        if native.is_fullscreen() {
                            native.set_fullscreen(false);
                            return EventResult::PreventDefault;
                        }
                    }
                }
                winit::event::WindowEvent::KeyboardInput { event, .. }
                    if event.state == winit::event::ElementState::Pressed
                        && current_modifiers.is_empty() =>
                {
                    if let Some(window) = open_window.upgrade()
                        && window.get_has_media()
                        && !window.get_dialog_open()
                        && playback_shortcut(&window, &osd, &event.logical_key, event.repeat)
                    {
                        return EventResult::PreventDefault;
                    }
                }
                winit::event::WindowEvent::KeyboardInput { event, .. }
                    if event.state == winit::event::ElementState::Pressed
                        && is_settings_shortcut(&event.key_without_modifiers())
                        && !cfg!(target_os = "macos")
                        && current_modifiers.control_key()
                        && !current_modifiers.shift_key()
                        && !current_modifiers.alt_key()
                        && !current_modifiers.super_key() =>
                {
                    if let Some(window) = open_window.upgrade()
                        && !window.get_settings_open()
                        && !window.get_glossary_open()
                    {
                        window.invoke_open_settings();
                        return EventResult::PreventDefault;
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

fn playback_shortcut(
    window: &EchoMainWindow,
    osd: &Timer,
    key: &winit::keyboard::Key,
    repeat: bool,
) -> bool {
    use winit::keyboard::{Key, NamedKey};
    let (icon, label) = match key {
        Key::Named(NamedKey::Space) => {
            if repeat {
                return true;
            }
            window.invoke_toggle_play();
            if window.get_is_playing() {
                ("play", window.get_play_label())
            } else {
                ("pause", window.get_pause_label())
            }
        }
        Key::Named(NamedKey::ArrowLeft) => {
            window.invoke_seek_relative(-5000);
            ("rewind", window.get_seek_back_label())
        }
        Key::Named(NamedKey::ArrowRight) => {
            window.invoke_seek_relative(5000);
            ("forward", window.get_seek_forward_label())
        }
        Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown) => {
            let step = if *key == Key::Named(NamedKey::ArrowUp) {
                0.05
            } else {
                -0.05
            };
            window.invoke_change_volume((window.get_volume() + step).clamp(0.0, 1.0));
            let volume = window.get_volume();
            let icon = if volume == 0.0 { "mute" } else { "volume" };
            (icon, format!("{:.0}%", volume * 100.0).into())
        }
        Key::Character(character) if character.eq_ignore_ascii_case("f") => {
            if repeat {
                return true;
            }
            let icon = if window.window().is_fullscreen() {
                "fullscreen-exit"
            } else {
                "fullscreen"
            };
            window.invoke_toggle_fullscreen();
            (icon, "".into())
        }
        Key::Character(character) if character.eq_ignore_ascii_case("c") => {
            if repeat {
                return true;
            }
            window.invoke_set_subtitle_mode((window.get_subtitle_mode() + 1) % 4);
            let labels = window.get_playback_labels();
            let label = match window.get_subtitle_mode() {
                0 => labels.bilingual,
                1 => labels.translation_only,
                2 => labels.original_only,
                _ => labels.hidden,
            };
            let icon = if window.get_subtitle_mode() == 3 {
                "captions-off"
            } else {
                "captions"
            };
            (icon, label)
        }
        Key::Character(character) if character == "[" || character == "]" => {
            let step = if character == "[" { -0.05 } else { 0.05 };
            let rate = ((window.get_playback_rate() + step) * 20.0).round() / 20.0;
            window.invoke_change_rate(rate);
            ("speed", window.get_rate_label())
        }
        _ => return false,
    };
    if window.get_has_media() {
        show_osd(window, osd, icon, &label);
    }
    true
}

fn is_open_shortcut(key: &winit::keyboard::Key) -> bool {
    matches!(key, winit::keyboard::Key::Character(character) if character.eq_ignore_ascii_case("o"))
}

fn is_settings_shortcut(key: &winit::keyboard::Key) -> bool {
    matches!(key, winit::keyboard::Key::Character(character) if character == ",")
}

fn logical_window_size(size: slint::PhysicalSize, scale_factor: f32) -> slint::LogicalSize {
    size.to_logical(scale_factor)
}

fn reveal_controls(
    window: &EchoMainWindow,
    timer: &Timer,
    pointer_over_controls: Rc<Cell<bool>>,
    hide_delay: Duration,
) {
    if !window.get_pointer_active() {
        window.set_pointer_active(true);
        set_cursor_visible(window, true);
    }
    timer.stop();
    if !window.get_auto_hide_controls()
        || !window.get_is_playing()
        || window.get_dialog_open()
        || window.get_keep_playback_controls()
        || pointer_over_controls.get()
    {
        return;
    }

    let weak = window.as_weak();
    timer.start(TimerMode::SingleShot, hide_delay, move || {
        if !pointer_over_controls.get()
            && let Some(window) = weak.upgrade()
            && window.get_auto_hide_controls()
            && window.get_is_playing()
            && !window.get_dialog_open()
            && !window.get_keep_playback_controls()
        {
            window.set_pointer_active(false);
            set_cursor_visible(&window, false);
        }
    });
}

fn set_cursor_visible(window: &EchoMainWindow, visible: bool) {
    let _ = window
        .window()
        .with_winit_window(|native| native.set_cursor_visible(visible));
}

#[cfg(test)]
mod tests {
    use super::logical_window_size;
    use slint::PhysicalSize;

    #[test]
    fn control_strip_threshold_uses_logical_height_at_fractional_scale() {
        let logical = logical_window_size(PhysicalSize::new(1400, 900), 1.25);
        assert_eq!(logical.width, 1120.0);
        assert_eq!(logical.height, 720.0);
    }
}

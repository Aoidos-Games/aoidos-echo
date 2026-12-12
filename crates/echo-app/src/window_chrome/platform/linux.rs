//! Linux GNOME/KDE 控件布局和原生拖放能力检测。

use std::path::PathBuf;
use std::process::Command;

use raw_window_handle::HasDisplayHandle as _;
use slint::winit_030::winit;

use super::ButtonLayout;

const DEFAULT_RIGHT: [&str; 3] = ["minimize", "maximize", "close"];

pub(super) fn window_attributes(
    attributes: winit::window::WindowAttributes,
) -> winit::window::WindowAttributes {
    attributes
        .with_theme(Some(winit::window::Theme::Dark))
        .with_decorations(false)
        .with_transparent(uses_wayland())
}

pub(super) fn native_drop_supported(window: &winit::window::Window) -> bool {
    !display_is_wayland(window)
}

pub(super) fn composited_window(window: &winit::window::Window) -> bool {
    display_is_wayland(window)
}

pub(super) fn is_wayland_window(window: &winit::window::Window) -> bool {
    display_is_wayland(window)
}

fn uses_wayland() -> bool {
    ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .any(|value| !value.is_empty())
}

fn display_is_wayland(window: &winit::window::Window) -> bool {
    matches!(
        window.display_handle().map(|handle| handle.as_raw()),
        Ok(raw_window_handle::RawDisplayHandle::Wayland(_))
    )
}

pub(super) fn button_layout() -> ButtonLayout {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if desktop
        .split(':')
        .any(|name| name.contains("kde") || name.contains("plasma"))
    {
        return kwin_layout().unwrap_or_else(default_layout);
    }
    if desktop.split(':').any(|name| name.contains("gnome")) {
        return gnome_layout().unwrap_or_else(default_layout);
    }
    default_layout()
}

fn default_layout() -> ButtonLayout {
    ButtonLayout::custom(Vec::new(), DEFAULT_RIGHT.to_vec())
}

fn gnome_layout() -> Option<ButtonLayout> {
    let output = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.wm.preferences", "button-layout"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    parse_gnome_layout(&value)
}

fn kwin_layout() -> Option<ButtonLayout> {
    let config_path = config_home()?.join("kwinrc");
    let contents = std::fs::read_to_string(config_path).ok()?;
    parse_kwinrc(&contents)
}

fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

fn parse_gnome_layout(value: &str) -> Option<ButtonLayout> {
    let value = value.trim().trim_matches(['\'', '"']);
    let (left, right) = value.split_once(':')?;
    Some(ButtonLayout::custom(
        parse_gnome_side(left),
        parse_gnome_side(right),
    ))
}

fn parse_gnome_side(value: &str) -> Vec<&'static str> {
    value
        .split(',')
        .filter_map(|button| match button.trim() {
            "minimize" => Some("minimize"),
            "maximize" => Some("maximize"),
            "close" => Some("close"),
            _ => None,
        })
        .collect()
}

fn parse_kwinrc(contents: &str) -> Option<ButtonLayout> {
    let mut in_decoration_group = false;
    let mut found_group = false;
    let mut left = None;
    let mut right = None;
    for line in contents.lines().map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            in_decoration_group = line == "[org.kde.kdecoration2]";
            found_group |= in_decoration_group;
            continue;
        }
        if !in_decoration_group || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "ButtonsOnLeft" => left = Some(parse_kwin_side(value.trim())),
            "ButtonsOnRight" => right = Some(parse_kwin_side(value.trim())),
            _ => {}
        }
    }
    found_group.then(|| {
        ButtonLayout::custom(
            left.unwrap_or_default(),
            right.unwrap_or_else(|| DEFAULT_RIGHT.to_vec()),
        )
    })
}

fn parse_kwin_side(value: &str) -> Vec<&'static str> {
    value
        .chars()
        .filter_map(|button| match button {
            'I' => Some("minimize"),
            'A' => Some("maximize"),
            'X' => Some("close"),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{parse_gnome_layout, parse_kwinrc};

    #[test]
    fn gnome_layout_preserves_order_and_omitted_buttons() {
        let layout = parse_gnome_layout("'close,menu:minimize'");
        assert_eq!(
            layout.map(|value| (value.left, value.right)),
            Some((vec!["close"], vec!["minimize"]))
        );
    }

    #[test]
    fn gnome_empty_sides_keep_all_buttons_hidden() {
        let layout = parse_gnome_layout("':'");
        assert_eq!(
            layout.map(|value| (value.left, value.right)),
            Some((Vec::new(), Vec::new()))
        );
    }

    #[test]
    fn kwin_layout_maps_action_codes_in_each_configured_order() {
        let layout = parse_kwinrc("[org.kde.kdecoration2]\nButtonsOnLeft=XA\nButtonsOnRight=I_X");
        assert_eq!(
            layout.map(|value| (value.left, value.right)),
            Some((vec!["close", "maximize"], vec!["minimize", "close"]))
        );
    }

    #[test]
    fn kwin_empty_configured_side_is_not_replaced_by_defaults() {
        let layout = parse_kwinrc("[org.kde.kdecoration2]\nButtonsOnLeft=\nButtonsOnRight=X");
        assert_eq!(
            layout.map(|value| (value.left, value.right)),
            Some((Vec::new(), vec!["close"]))
        );
    }

    #[test]
    fn unrelated_kwin_section_is_ignored() {
        assert!(parse_kwinrc("[General]\nButtonsOnLeft=X").is_none());
    }
}

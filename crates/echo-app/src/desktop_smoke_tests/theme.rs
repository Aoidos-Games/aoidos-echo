//! 在最小逻辑窗口中向 Slint 注入指针事件，回读实际像素检查状态配色。

use super::*;
use slint::winit_030::WinitWindowAccessor as _;
use slint::{Color, Image, Rgba8Pixel, SharedPixelBuffer};

#[derive(Clone, Copy, Debug)]
enum Stage {
    Welcome,
    Hover,
    Pressed,
    Settings,
    SettingsHover,
    SettingsDown,
    Playback,
    PlayHover,
    PlayDown,
    Disabled,
    Dark,
    Recolored,
    Rate,
    Volume,
    Captions,
}

type Snapshot = SharedPixelBuffer<Rgba8Pixel>;

// 测试窗口固定为 760×500 逻辑像素，快照按实际缩放采样。
fn sample(image: &Snapshot, x: usize, y: usize) -> [u8; 3] {
    let width = image.width() as usize;
    let row = y * image.height() as usize / 500;
    let pixel = image.as_slice()[row * width + x * width / 760];
    [pixel.r, pixel.g, pixel.b]
}

fn luminance(rgb: [u8; 3]) -> f32 {
    let [r, g, b] = rgb.map(|channel| {
        let c = f32::from(channel) / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// 使用渲染后实际的背景，检查透出的亮视频是否让浅色前景消失。
fn contrast(shot: &Snapshot, x: usize, y: usize, color: Color, minimum: f32) -> Result<(), String> {
    let a = luminance(sample(shot, x, y));
    let b = luminance([color.red(), color.green(), color.blue()]);
    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
    if ratio < minimum {
        return Err(format!(
            "背景 ({x}, {y}) 与 {color:?} 对比度 {ratio:.2}，低于 {minimum}"
        ));
    }
    Ok(())
}

/// 抗锯齿边缘不作为图标的前景采样点。
fn probe(image: &Snapshot, x: usize, y: usize, radius: usize, color: Color) -> Result<(), String> {
    let rgb = [color.red(), color.green(), color.blue()];
    let mut hits = 0;
    for row in y - radius..=y + radius {
        for col in x - radius..=x + radius {
            if sample(image, col, row)
                .into_iter()
                .zip(rgb)
                .all(|(a, b)| a.abs_diff(b) <= 3)
            {
                hits += 1;
            }
        }
    }
    let min_hits = if radius == 0 { 1 } else { 6 };
    if hits < min_hits {
        return Err(format!(
            "坐标 ({x}, {y}) 实测 {:?}，周围只有 {hits} 个样本匹配 {rgb:?}",
            sample(image, x, y)
        ));
    }
    Ok(())
}

fn set_background(window: &ui::EchoMainWindow, value: u8) {
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(16, 9);
    pixels
        .make_mut_slice()
        .fill(Rgba8Pixel::new(value, value, value, 255));
    window.set_video_frame(Image::from_rgba8(pixels));
    window.set_video_aspect(16. / 9.);
}

fn verify_playback(shot: &Snapshot, window: &ui::EchoMainWindow, value: u8) -> Result<(), String> {
    let theme = window.global::<ui::EchoTheme>();
    probe(shot, 100, 100, 0, Color::from_rgb_u8(value, value, value))?;
    // 两种视频底色下均须显示双语、音量提示和独立进度轨。
    probe(shot, 380, 333, 14, theme.get_text_primary())?;
    probe(shot, 380, 361, 15, theme.get_text_secondary())?;
    probe(shot, 380, 238, 12, theme.get_icon_foreground())?;
    for color in [theme.get_text_primary(), theme.get_text_secondary()] {
        contrast(shot, 90, 342, color, 4.5)?;
    }
    contrast(shot, 467, 252, theme.get_icon_foreground(), 3.)?;
    probe(shot, 683, 421, 2, theme.get_track_idle())?;
    contrast(shot, 683, 417, theme.get_track_idle(), 3.)?;
    let progress = super::progress_colors(window);
    for color in progress {
        contrast(shot, 570, 434, color, 3.)?;
    }
    if !super::has_progress_track(shot, progress) {
        return Err("未绘制完整字幕进度轨".into());
    }
    probe(shot, 333, 460, 10, theme.get_icon_foreground())?;
    probe(shot, 380, 460, 10, theme.get_icon_on_accent())?;
    probe(shot, 467, 460, 10, theme.get_icon_disabled())
}

fn click(native: &slint::Window, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    native.dispatch_event(WindowEvent::PointerMoved { position });
    native.dispatch_event(WindowEvent::PointerPressed { position, button });
    native.dispatch_event(WindowEvent::PointerReleased { position, button });
    // 移开指针，区分真正的选中状态和悬停。
    native.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(1., 1.),
    });
}

fn advance(window: &ui::EchoMainWindow, stage: Stage) -> Result<Option<Stage>, String> {
    let native = window.window();
    let theme = window.global::<ui::EchoTheme>();
    let shot = native.take_snapshot().map_err(|error| error.to_string())?;
    let scale = native.scale_factor();
    if (shot.width() as f32 - 760. * scale).abs() > 1.
        || (shot.height() as f32 - 500. * scale).abs() > 1.
    {
        return Err(format!(
            "窗口不是 760×500 逻辑像素，实际 {}×{}，缩放 {scale}",
            shot.width(),
            shot.height()
        ));
    }
    let position = match stage {
        Stage::Settings | Stage::SettingsHover | Stage::SettingsDown => {
            LogicalPosition::new(100., 161.)
        }
        Stage::Playback | Stage::PlayHover | Stage::PlayDown => LogicalPosition::new(380., 460.),
        _ => LogicalPosition::new(110., 228.),
    };
    let button = PointerEventButton::Left;
    let browse = |color| probe(&shot, 67, 228, 0, color);
    match stage {
        Stage::Welcome => {
            browse(theme.get_accent_primary())?;
            native.dispatch_event(WindowEvent::PointerMoved { position });
            Ok(Some(Stage::Hover))
        }
        Stage::Hover => {
            browse(theme.get_accent_hover())?;
            native.dispatch_event(WindowEvent::PointerPressed { position, button });
            Ok(Some(Stage::Pressed))
        }
        Stage::Pressed => {
            browse(theme.get_accent_pressed())?;
            native.dispatch_event(WindowEvent::PointerReleased { position, button });
            native.dispatch_event(WindowEvent::PointerMoved {
                position: LogicalPosition::new(1., 1.),
            });
            window.set_dialog(ui::DesktopDialog::Settings);
            Ok(Some(Stage::Settings))
        }
        Stage::Settings => {
            probe(&shot, 45, 114, 0, theme.get_surface_selected())?;
            probe(&shot, 53, 161, 0, theme.get_surface_card())?;
            native.dispatch_event(WindowEvent::PointerMoved { position });
            Ok(Some(Stage::SettingsHover))
        }
        Stage::SettingsHover => {
            probe(&shot, 53, 161, 0, theme.get_surface_card_raised())?;
            native.dispatch_event(WindowEvent::PointerPressed { position, button });
            Ok(Some(Stage::SettingsDown))
        }
        Stage::SettingsDown => {
            probe(&shot, 53, 161, 0, theme.get_surface_pressed())?;
            native.dispatch_event(WindowEvent::PointerReleased { position, button });
            window.set_dialog(ui::DesktopDialog::None);
            window.set_has_media(true);
            window.set_playlist_has_next(false);
            window.set_primary_subtitle_lines(ModelRc::new(VecModel::from(vec![
                "第一班船正驶向码头。".into(),
            ])));
            window.set_secondary_subtitle_lines(ModelRc::new(VecModel::from(vec![
                "The first boat is coming in.".into(),
            ])));
            window.set_osd_icon("volume".into());
            window.set_osd_text("75%".into());
            window.set_osd_visible(true);
            window.set_duration_seconds(150.);
            window.set_timeline_ranges(super::progress_ranges());
            set_background(window, 249);
            Ok(Some(Stage::Playback))
        }
        Stage::Playback => {
            verify_playback(&shot, window, 249)?;
            native.dispatch_event(WindowEvent::PointerMoved { position });
            Ok(Some(Stage::PlayHover))
        }
        Stage::PlayHover => {
            probe(&shot, 365, 460, 0, theme.get_accent_hover())?;
            native.dispatch_event(WindowEvent::PointerPressed { position, button });
            Ok(Some(Stage::PlayDown))
        }
        Stage::PlayDown => {
            probe(&shot, 365, 460, 0, theme.get_accent_pressed())?;
            native.dispatch_event(WindowEvent::PointerReleased { position, button });
            native.dispatch_event(WindowEvent::PointerMoved {
                position: LogicalPosition::new(467., 460.),
            });
            Ok(Some(Stage::Disabled))
        }
        Stage::Disabled => {
            probe(&shot, 457, 460, 0, theme.get_surface_disabled())?;
            probe(&shot, 467, 460, 10, theme.get_icon_disabled())?;
            set_background(window, 6);
            Ok(Some(Stage::Dark))
        }
        Stage::Dark => {
            verify_playback(&shot, window, 6)?;
            theme.set_icon_foreground(Color::from_rgb_u8(255, 132, 181));
            theme.set_icon_on_accent(Color::from_rgb_u8(65, 33, 112));
            Ok(Some(Stage::Recolored))
        }
        Stage::Recolored => {
            probe(&shot, 333, 460, 10, Color::from_rgb_u8(255, 132, 181))?;
            probe(&shot, 380, 460, 10, Color::from_rgb_u8(65, 33, 112))?;
            probe(&shot, 467, 460, 10, theme.get_icon_disabled())?;
            click(native, 515., 460.);
            Ok(Some(Stage::Rate))
        }
        Stage::Rate => {
            probe(&shot, 496, 460, 0, theme.get_surface_selected())?;
            probe(&shot, 463, 344, 0, theme.get_surface_selected())?;
            click(native, 510., 366.);
            window.set_volume(0.);
            click(native, 571., 460.);
            Ok(Some(Stage::Volume))
        }
        Stage::Volume => {
            probe(&shot, 557, 460, 0, theme.get_surface_selected())?;
            probe(&shot, 570, 382, 2, theme.get_track_idle())?;
            contrast(&shot, 570, 374, theme.get_track_idle(), 3.)?;
            click(native, 571., 382.);
            click(native, 617., 460.);
            Ok(Some(Stage::Captions))
        }
        Stage::Captions => {
            probe(&shot, 604, 460, 0, theme.get_surface_selected())?;
            probe(&shot, 548, 267, 0, theme.get_surface_selected())?;
            // 悬停暂停为关，字幕底板为开。点击前者的文字和后者的开关。
            probe(&shot, 604, 392, 0, theme.get_text_secondary())?;
            probe(&shot, 618, 415, 0, theme.get_accent_primary())?;
            click(native, 459., 392.);
            click(native, 618., 415.);
            click(native, 548., 292.);
            Ok(None)
        }
    }
}

#[test]
#[ignore = "需要实际窗口系统和可回读的 Slint 渲染器"]
fn desktop_theme_smoke() -> Result<(), Box<dyn std::error::Error>> {
    DesktopRenderer::select_backend()?;
    let window = ui::EchoMainWindow::new()?;
    // 窗口首次显示时系统可能补发光标位置。过滤原生鼠标移动和按键，
    // 避免在向 Slint 注入悬停和点击后、回读像素前改变控件状态。
    window.window().on_winit_window_event(|_, event| {
        use slint::winit_030::{EventResult, winit::event::WindowEvent as NativeEvent};
        match event {
            NativeEvent::CursorEntered { .. }
            | NativeEvent::CursorMoved { .. }
            | NativeEvent::CursorLeft { .. }
            | NativeEvent::MouseInput { .. } => EventResult::PreventDefault,
            _ => EventResult::Propagate,
        }
    });
    crate::apply_locale(&window, crate::Locale::ZhHans);
    // 固定一行历史记录，浏览按钮的位置随历史行数变化。
    let rows = crate::recent_media_rows(&[PathBuf::from("test/movie.mp4")]);
    window.set_recent_media(ModelRc::new(VecModel::from(rows)));
    window.window().set_size(LogicalSize::new(760., 500.));
    let palette = window.global::<ui::EchoTheme>();
    for [normal, hover, pressed] in [
        [
            palette.get_accent_primary(),
            palette.get_accent_hover(),
            palette.get_accent_pressed(),
        ],
        [
            palette.get_surface_card(),
            palette.get_surface_card_raised(),
            palette.get_surface_pressed(),
        ],
    ] {
        assert_ne!(normal, hover, "悬停需区别于默认态");
        assert_ne!(pressed, hover, "按下需区别于悬停态");
        assert_ne!(pressed, normal, "按下需区别于默认态");
    }
    let volume_window = window.as_weak();
    window.on_change_volume(move |volume| {
        if let Some(window) = volume_window.upgrade() {
            window.set_volume(volume);
        }
    });
    let rates = Rc::new(RefCell::new(Vec::new()));
    let received_rates = Rc::clone(&rates);
    window.on_change_rate(move |rate| received_rates.borrow_mut().push(rate));
    let modes = Rc::new(RefCell::new(Vec::new()));
    let received_modes = Rc::clone(&modes);
    window.on_set_subtitle_mode(move |mode| received_modes.borrow_mut().push(mode));
    let toggles = Rc::new(RefCell::new(Vec::new()));
    let hover = Rc::clone(&toggles);
    window.on_toggle_subtitle_hover_pause(move || hover.borrow_mut().push("hover"));
    let backdrop = Rc::clone(&toggles);
    window.on_toggle_subtitle_backdrop(move || backdrop.borrow_mut().push("backdrop"));
    let weak = window.as_weak();
    let mut stage = Stage::Welcome;
    let mut deadline = Instant::now() + Duration::from_secs(45);
    let result = Rc::new(RefCell::new(Err(String::from("未完成主题检查"))));
    let outcome = Rc::clone(&result);
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(75), move || {
        let Some(window) = weak.upgrade() else { return };
        match advance(&window, stage) {
            Ok(Some(next)) => {
                stage = next;
                deadline = Instant::now() + Duration::from_secs(10);
                window.window().request_redraw();
                return;
            }
            Ok(None) => *outcome.borrow_mut() = Ok(()),
            Err(_) if Instant::now() < deadline => return,
            Err(error) => *outcome.borrow_mut() = Err(format!("{stage:?} 超时：{error}")),
        }
        let _ = slint::quit_event_loop();
    });
    window.run()?;
    result.borrow().clone()?;
    assert!(
        (window.get_volume() - 0.5).abs() < 0.02,
        "从零音量点击轨道中央，实测 {}",
        window.get_volume()
    );
    assert_eq!(
        *toggles.borrow(),
        ["hover", "backdrop"],
        "两个开关应分别响应"
    );
    assert_eq!(*rates.borrow(), [1.25], "选取倍速只应发出一次对应动作");
    assert_eq!(*modes.borrow(), [1], "选取仅译文只应发出一次对应动作");
    assert!(!window.get_keep_playback_controls(), "选取后应关闭弹层");
    Ok(())
}

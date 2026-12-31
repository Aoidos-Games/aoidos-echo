//! 需要真实窗口系统的桌面回归，覆盖控件命中、像素呈现和自动回退。

mod theme;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::{PointerEventButton, WindowEvent};
use slint::{
    ComponentHandle as _, LogicalPosition, LogicalSize, ModelRc, Timer, TimerMode, VecModel,
};

use super::{DesktopRenderer, PlayerController, attach_desktop_renderer, sync_ui_frame, ui};

/// 在最小窗口中经过欢迎页的真实命中区触发选片与最近播放。
#[test]
#[ignore = "需要实际窗口系统；CI 使用 Xvfb"]
fn desktop_welcome_smoke() -> Result<(), Box<dyn std::error::Error>> {
    DesktopRenderer::select_backend()?;
    let window = ui::EchoMainWindow::new()?;
    super::desktop_labels::tests::verify_language_switch(&window);
    let paths = [
        PathBuf::from("/library/cuts/render/scene.mkv"),
        PathBuf::from("/library/dailies/render/scene.mkv"),
    ];
    let rows = super::recent_media_rows(&paths);
    assert_eq!(rows[0].folder.as_str(), "cuts/render");
    assert_eq!(rows[1].folder.as_str(), "dailies/render");
    for (row, path) in rows.iter().zip(&paths) {
        assert_eq!(row.title.as_str(), "scene.mkv");
        assert_eq!(row.path.as_str(), path.to_string_lossy());
    }
    window.set_recent_media(ModelRc::new(VecModel::from(rows)));
    let opened = Rc::new(Cell::new(0));
    let open_count = Rc::clone(&opened);
    window.on_open_media(move || open_count.set(open_count.get() + 1));
    let recent = Rc::new(RefCell::new(Vec::new()));
    let recent_clicks = Rc::clone(&recent);
    window.on_open_recent(move |index| recent_clicks.borrow_mut().push(index));

    let theme = window.global::<ui::EchoTheme>();
    let size = LogicalSize::new(theme.get_window_min_width(), theme.get_window_min_height());
    window.window().set_size(size);
    let weak = window.as_weak();
    Timer::single_shot(Duration::from_millis(350), move || {
        if let Some(window) = weak.upgrade() {
            // 最小窗口内依次点击欢迎卡片的选片按钮和两列最近视频。
            for position in [
                LogicalPosition::new(110.0, 228.0),
                LogicalPosition::new(100.0, 410.0),
                LogicalPosition::new(520.0, 410.0),
            ] {
                let button = PointerEventButton::Left;
                window
                    .window()
                    .dispatch_event(WindowEvent::PointerPressed { position, button });
                window
                    .window()
                    .dispatch_event(WindowEvent::PointerReleased { position, button });
            }
        }
        let _ = slint::quit_event_loop();
    });
    window.run()?;
    assert!(!window.get_has_media(), "打开前应保留欢迎页");
    assert_eq!(opened.get(), 1, "欢迎页选片按钮应触发一次打开操作");
    assert_eq!(*recent.borrow(), [0, 1], "两列最近视频应保持正确的索引");
    Ok(())
}

fn progress_ranges() -> ModelRc<ui::TimelineRange> {
    ModelRc::new(VecModel::from(vec![
        ui::TimelineRange {
            start: 0.05,
            end: 0.25,
            kind: 0,
        },
        ui::TimelineRange {
            start: 0.30,
            end: 0.55,
            kind: 1,
        },
        ui::TimelineRange {
            start: 0.65,
            end: 0.90,
            kind: 2,
        },
    ]))
}

fn progress_colors(window: &ui::EchoMainWindow) -> [slint::Color; 3] {
    let theme = window.global::<ui::EchoTheme>();
    [
        theme.get_subtitle_cache_color(),
        theme.get_subtitle_recognition_color(),
        theme.get_subtitle_translation_color(),
    ]
}

fn has_progress_track(
    snapshot: &slint::SharedPixelBuffer<slint::Rgba8Pixel>,
    progress_colors: [slint::Color; 3],
) -> bool {
    let width = snapshot.width() as usize;
    let height = snapshot.height() as usize;
    // 三个独立区段应在字幕轨的同一行出现，而不是只画出图例色标。
    (height * 3 / 4..height).any(|y| {
        [width / 6, width * 2 / 5, width * 3 / 4]
            .into_iter()
            .zip(progress_colors)
            .all(|(x, color)| {
                let i = (y * width + x) * 4;
                let expected = [color.red(), color.green(), color.blue()];
                snapshot.as_bytes()[i..i + 3]
                    .iter()
                    .zip(expected)
                    .all(|(&actual, channel)| actual.abs_diff(channel) <= 3)
            })
    })
}

/// 读取视频和字幕轨的实际像素。失败时让下一次绘制重试，超时保留最后的回读信息。
fn verify_video_snapshot(
    window: &slint::Window,
    progress_colors: [slint::Color; 3],
) -> Result<(), String> {
    let snapshot = window
        .take_snapshot()
        .map_err(|error| format!("窗口回读失败：{error}"))?;
    if snapshot.width() == 0 || snapshot.height() == 0 {
        return Err(format!(
            "回读尺寸无效 {}×{}",
            snapshot.width(),
            snapshot.height()
        ));
    }
    let width = snapshot.width() as usize;
    let height = snapshot.height() as usize;
    // 居中等比显示的 320×180 演示帧在水平中线上的两个采样点。
    // 避开中间的亮条、上方标题和下方播控，给插值与缩放留出少量余量。
    let samples = [width / 4, width * 3 / 4].map(|x| {
        let i = ((height / 2) * width + x) * 4;
        &snapshot.as_bytes()[i..i + 3]
    });
    let has_video = samples
        .iter()
        .zip([[29, 54, 79], [53, 54, 114]])
        .all(|(pixel, expected)| pixel.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 4));
    let has_progress_track = has_progress_track(&snapshot, progress_colors);
    if has_video && has_progress_track {
        Ok(())
    } else {
        Err(format!(
            "画面像素 {samples:?}，进度轨匹配 {has_progress_track}"
        ))
    }
}

/// 在真实窗口绘制回调中验证 wgpu 纹理导入和软件图像回退。
#[test]
#[ignore = "需要实际窗口系统；CI 使用 Xvfb 和 Mesa"]
fn desktop_slint_smoke() -> Result<(), Box<dyn std::error::Error>> {
    let expect_gpu = std::env::var_os("SLINT_BACKEND").is_none();
    DesktopRenderer::select_backend()?;
    let window = ui::EchoMainWindow::new()?;
    let renderer = attach_desktop_renderer(&window, expect_gpu)?;
    let controller = Rc::new(RefCell::new(PlayerController::new()));
    window.set_is_playing(true);
    window.set_has_media(true);
    super::apply_locale(&window, super::Locale::En);
    window.set_timeline_ranges(progress_ranges());
    let theme = window.global::<ui::EchoTheme>();
    window.window().set_size(LogicalSize::new(
        theme.get_window_min_width(),
        theme.get_window_min_height(),
    ));
    let progress_colors = progress_colors(&window);
    let failure = Rc::new(RefCell::new(Some("窗口提前退出".to_owned())));
    let outcome = Rc::clone(&failure);
    let renderer_for_timer = renderer.clone();
    let mut image_set_after_frame = None;
    let weak = window.as_weak();
    // Mesa 首次编译管线可能占满旧的单一时限。纹理交给 Slint 后再计呈现时间。
    let started = Instant::now();
    let mut deadline = started + Duration::from_secs(45);
    let mut detail = String::from("等待桌面渲染器初始化");
    let mut snapshots = 0;
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(30), move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if let Some(frame_number) = image_set_after_frame {
            if !expect_gpu || renderer_for_timer.rendered_frames() > frame_number {
                snapshots += 1;
                match verify_video_snapshot(window.window(), progress_colors) {
                    Ok(()) => {
                        outcome.borrow_mut().take();
                        let _ = slint::quit_event_loop();
                        return;
                    }
                    Err(error) => detail = error,
                }
            }
        } else if !expect_gpu || renderer_for_timer.gpu_setup_seen() {
            if let Err(error) = sync_ui_frame(&controller, &renderer_for_timer, &window, 0) {
                *outcome.borrow_mut() = Some(format!("提交合成帧失败：{error}"));
                let _ = slint::quit_event_loop();
                return;
            }
            let image = window.get_video_frame();
            let imported = image.to_wgpu_30_texture().is_some();
            if imported == expect_gpu && image.size().width > 0 && Instant::now() < deadline {
                let count = renderer_for_timer.rendered_frames();
                image_set_after_frame = Some(count);
                deadline = Instant::now() + Duration::from_secs(20);
                detail = format!("图像已提交，等待第 {} 帧呈现与回读", count + 1);
                window.window().request_redraw();
            } else {
                detail = format!("导入纹理 {imported}，图像宽度 {}", image.size().width);
            }
        }
        if Instant::now() >= deadline {
            *outcome.borrow_mut() = Some(format!(
                "桌面冒烟超时，耗时 {:?}，期望 GPU {expect_gpu}，GPU 初始化 {}，已绘制 {} 帧，尝试回读 {snapshots} 次，{detail}",
                started.elapsed(),
                renderer_for_timer.gpu_setup_seen(),
                renderer_for_timer.rendered_frames(),
            ));
            let _ = slint::quit_event_loop();
        }
    });
    window.run()?;
    match failure.take() {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

/// 注入自动 GPU 启动错误，确认软件子进程能够启动并退出。
#[test]
#[ignore = "需要实际窗口系统；CI 使用 Xvfb"]
fn desktop_automatic_fallback_smoke() -> Result<(), Box<dyn std::error::Error>> {
    assert!(std::env::var_os("AOIDOS_TEST_GPU_FAILURE").is_some());
    Timer::single_shot(Duration::from_millis(500), || {
        let _ = slint::quit_event_loop();
    });
    super::run_desktop_gui_with_fallback(None)?;
    Ok(())
}

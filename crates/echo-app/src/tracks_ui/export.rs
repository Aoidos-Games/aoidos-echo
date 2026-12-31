//! 整片翻译导出使用独立的反馈区，换片后旧任务只能完成原文件的发布。

use std::cell::RefCell;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::thread::JoinHandle;

use echo_app::{FullTranslationExport, PlayerController};
use slint::ComponentHandle as _;

use crate::ui::{EchoMainWindow, ExportActivity};

#[derive(Default)]
pub(crate) struct Export {
    writing: Option<JoinHandle<io::Result<PathBuf>>>,
    owner: Option<FullTranslationExport>,
}

impl Export {
    pub(crate) fn bind(
        window: &EchoMainWindow,
        controller: &Rc<RefCell<PlayerController>>,
    ) -> Rc<RefCell<Self>> {
        let state = Rc::new(RefCell::new(Self::default()));
        let output = Rc::clone(&state);
        let weak = window.as_weak();
        let controller = Rc::clone(controller);
        window.on_export_full_translation(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut state = output.borrow_mut();
            if state.writing.is_some()
                || !window.get_has_media()
                || window.get_full_translation_running()
            {
                return;
            }
            let controller = controller.borrow();
            let Some(snapshot) = controller.full_translation_export() else {
                return;
            };
            state.clear(&window);
            state.owner = Some(snapshot.clone());
            match std::thread::Builder::new()
                .name("echo-srt-export".into())
                .spawn(move || snapshot.publish())
            {
                Ok(handle) => {
                    state.writing = Some(handle);
                    window.set_export_activity(ExportActivity::Saving);
                }
                Err(error) => Self::show(&window, Err(error)),
            }
        });
        state
    }

    fn clear(&mut self, window: &EchoMainWindow) {
        window.set_export_file("".into());
        window.set_export_error(false);
        self.owner = None;
    }

    fn show(window: &EchoMainWindow, result: io::Result<PathBuf>) {
        match result {
            Ok(path) => window.set_export_file(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref()
                    .into(),
            ),
            Err(error) => {
                eprintln!("导出整片字幕失败：{error}");
                window.set_export_error(true);
            }
        }
    }

    pub(crate) fn poll(&mut self, window: &EchoMainWindow, player: &PlayerController) {
        if self
            .owner
            .as_ref()
            .is_some_and(|snapshot| !snapshot.is_current(player))
        {
            self.clear(window);
            if self.writing.is_some() {
                // 旧写入仍占用唯一的导出线程，但新视频不能显示为正在保存。
                window.set_export_activity(ExportActivity::Waiting);
            }
        }
        if self.writing.as_ref().is_some_and(JoinHandle::is_finished) {
            window.set_export_activity(ExportActivity::Idle);
            if let Some(result) = self.finish()
                && self.owner.is_some()
            {
                Self::show(window, result);
            }
        }
    }

    /// 运行期间只回收已结束的任务。关窗后等待最后一次明确请求的导出完成。
    pub(crate) fn finish(&mut self) -> Option<io::Result<PathBuf>> {
        let write = self.writing.take()?;
        Some(
            write
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("字幕写入线程异常退出"))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_reaps_the_requested_write_and_returns_its_result() -> io::Result<()> {
        let mut state = Export {
            writing: Some(std::thread::spawn(|| Ok(PathBuf::from("video.srt")))),
            owner: None,
        };
        let file = state
            .finish()
            .ok_or_else(|| io::Error::other("没有待写任务"))??;
        assert_eq!(file, PathBuf::from("video.srt"));
        assert!(state.finish().is_none(), "重复关窗不应再次发布");
        Ok(())
    }

    #[cfg(all(feature = "native-media", feature = "gpu-rendering"))]
    fn click_export(window: &EchoMainWindow) -> Result<(), slint::PlatformError> {
        use slint::platform::{PointerEventButton, WindowEvent};
        use slint::{LogicalPosition, LogicalSize, Timer};
        use std::time::Duration;

        window.window().set_size(LogicalSize::new(760.0, 500.0));
        window.set_dialog(crate::ui::DesktopDialog::Settings);
        // 在最小窗口分别点击轨道标签和导出按钮，给轨道页一次布局机会。
        for (delay, x, y) in [(300, 100.0, 205.0), (500, 248.0, 408.0)] {
            let weak = window.as_weak();
            Timer::single_shot(Duration::from_millis(delay), move || {
                if let Some(window) = weak.upgrade() {
                    let position = LogicalPosition::new(x, y);
                    let button = PointerEventButton::Left;
                    window
                        .window()
                        .dispatch_event(WindowEvent::PointerMoved { position });
                    window
                        .window()
                        .dispatch_event(WindowEvent::PointerPressed { position, button });
                    window
                        .window()
                        .dispatch_event(WindowEvent::PointerReleased { position, button });
                }
            });
        }
        Timer::single_shot(Duration::from_millis(650), || {
            let _ = slint::quit_event_loop();
        });
        window.run()?;
        assert!(window.get_tracks_settings_visible(), "未打开轨道页");
        assert_eq!(
            window.get_export_activity(),
            ExportActivity::Saving,
            "未点击到导出按钮"
        );
        Ok(())
    }

    #[cfg(all(feature = "native-media", feature = "gpu-rendering"))]
    #[test]
    #[ignore = "需要真实窗口、原生 SDK 和 AOIDOS_SMOKE_MEDIA 样片"]
    fn desktop_export_smoke() -> Result<(), Box<dyn std::error::Error>> {
        use crate::{DesktopRenderer, tracks_ui};
        use std::time::{Duration, Instant};

        let sample = std::env::var_os("AOIDOS_SMOKE_MEDIA").ok_or("缺少测试视频")?;
        let temp = tempfile::tempdir()?;
        let video = temp.path().join("短片 1.mp4");
        std::fs::copy(sample, &video)?;
        DesktopRenderer::select_backend()?;
        let window = EchoMainWindow::new()?;
        let controller = Rc::new(RefCell::new(PlayerController::new()));
        tracks_ui::bind(&window, &controller);
        let export = Export::bind(&window, &controller);
        crate::apply_locale(&window, echo_core::Locale::ZhHans);
        let (epoch, _) = {
            let mut player = controller.borrow_mut();
            player.defer_live_inference();
            player.open_video(video.clone());
            player.begin_full_translation()?
        };
        window.set_has_media(true);
        window.invoke_refresh_tracks();
        assert!(!window.get_export_available());
        let line = echo_core::SubtitleSegment {
            start_ms: 100,
            end_ms: 800,
            generation: 1,
            source_text: "Good morning.".into(),
            translated_text: Some("早上好。".into()),
        };
        assert!(
            controller
                .borrow_mut()
                .apply_full_translation(epoch, vec![line.clone()])
        );
        window.invoke_refresh_tracks();
        assert!(window.get_export_available());
        assert_eq!(
            window.get_tracks_labels().export_srt.as_str(),
            "导出双语 SRT"
        );
        window.set_full_translation_running(true);
        window.invoke_export_full_translation();
        assert_eq!(
            window.get_export_activity(),
            ExportActivity::Idle,
            "翻译进行中不能导出上一份结果"
        );
        window.set_full_translation_running(false);
        click_export(&window)?;
        window.invoke_export_full_translation();
        assert_eq!(window.get_export_activity(), ExportActivity::Saving);
        controller
            .borrow_mut()
            .select_subtitle_track(echo_app::SubtitleTrack::Off);
        let wait = || -> Result<(), &'static str> {
            let start = Instant::now();
            while window.get_export_activity() != ExportActivity::Idle {
                export.borrow_mut().poll(&window, &controller.borrow());
                if start.elapsed() > Duration::from_secs(10) {
                    return Err("等待字幕导出超时");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        };
        wait()?;
        assert_eq!(
            window.get_export_feedback().as_str(),
            "已存到视频旁 · 短片 1.srt"
        );
        assert!(!window.get_export_error());
        assert!(
            !video.with_extension("aoidos.srt").exists(),
            "重复点击只应写一份文件"
        );
        let original = std::fs::read_to_string(video.with_extension("srt"))?;
        assert!(original.contains("早上好。\nGood morning."), "{original}");
        // 复用同一份已应用的字幕，注入一次写入失败，验证重试会清掉错误。
        export.borrow_mut().writing = Some(std::thread::spawn(|| {
            Err(io::ErrorKind::PermissionDenied.into())
        }));
        window.set_export_activity(ExportActivity::Saving);
        wait()?;
        assert!(window.get_export_error());
        assert_eq!(
            window.get_export_feedback(),
            window.get_tracks_labels().export_failed
        );
        window.invoke_export_full_translation();
        assert!(!window.get_export_error());
        wait()?;
        assert_eq!(window.get_export_file().as_str(), "短片 1.aoidos.srt");

        // 用受控的慢写入覆盖新译文就绪、旧线程尚未结束的交错。
        let (send, recv) = std::sync::mpsc::channel();
        export.borrow_mut().writing = Some(std::thread::spawn(move || {
            recv.recv().map_err(io::Error::other)
        }));
        window.set_export_activity(ExportActivity::Saving);
        let epoch = controller.borrow().full_translation_epoch();
        assert!(
            controller
                .borrow_mut()
                .apply_full_translation(epoch, vec![line])
        );
        export.borrow_mut().poll(&window, &controller.borrow());
        assert_eq!(window.get_export_activity(), ExportActivity::Waiting);
        assert_eq!(
            window.get_export_feedback().as_str(),
            "上一份字幕保存完成后即可导出。"
        );
        assert!(window.get_export_file().is_empty());
        window.invoke_export_full_translation();
        assert_eq!(window.get_export_activity(), ExportActivity::Waiting);
        send.send(video.with_extension("srt"))?;
        wait()?;
        assert_eq!(
            window.get_export_feedback(),
            window.get_tracks_labels().export_hint
        );
        assert!(window.get_export_file().is_empty());
        window.invoke_export_full_translation();
        controller.borrow_mut().close_video();
        wait()?;
        assert!(
            window.get_export_file().is_empty(),
            "不应显示旧片的写入结果"
        );
        assert_eq!(
            std::fs::read_to_string(video.with_extension("aoidos.2.srt"))?,
            original
        );
        Ok(())
    }
}

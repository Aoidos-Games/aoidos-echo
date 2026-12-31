//! 使用已选定渲染后端的真实窗口，覆盖语言切换与异步结果到达的交错顺序。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use echo_app::PlayerController;
use echo_core::SubtitleSegment;
use slint::Timer;

use super::{FullTranslationNotice, Locale, TranslationMessage, UiStrings, apply_locale, ui};
use crate::{FullTranslationTask, bind_settings, poll_full_translation_task, settings};

pub(crate) fn verify_language_switch(window: &ui::EchoMainWindow) {
    let mut notice =
        FullTranslationNotice::show(window, 1, Locale::En, TranslationMessage::Running);
    for locale in [Locale::ZhHans, Locale::ZhHant, Locale::En] {
        apply_locale(window, locale);
        notice.refresh(window, locale);
        let labels = UiStrings::shared(locale);
        assert_eq!(window.get_welcome_title().as_str(), labels.welcome_title);
        assert_eq!(
            window.get_settings_labels().title.as_str(),
            labels.settings_title
        );
        assert_eq!(
            window.get_playlist_labels().title.as_str(),
            labels.playlist_title
        );
        assert_eq!(
            window.get_glossary_labels().title.as_str(),
            labels.glossary_title
        );
        assert_eq!(
            window.get_settings_message().as_str(),
            labels.status_full_translation_running
        );
        assert_eq!(window.get_status_badge(), window.get_settings_message());
    }
    let mut notice = FullTranslationNotice::show(
        window,
        2,
        Locale::En,
        TranslationMessage::Failed("I/O".to_owned()),
    );
    window.set_settings_message("download".into());
    notice.refresh(window, Locale::ZhHans);
    assert!(
        notice
            .text()
            .starts_with(&UiStrings::shared(Locale::ZhHans).status_full_translation_error)
    );
    assert!(notice.text().ends_with("I/O"));
    assert_eq!(window.get_settings_message().as_str(), "download");
    verify_translation_outcomes(window);
    window.set_osd_visible(false);
    window.set_settings_message("".into());
    apply_locale(window, Locale::En);
}

fn verify_translation_outcomes(window: &ui::EchoMainWindow) {
    let labels = UiStrings::shared(Locale::En);
    let controller = Rc::new(RefCell::new(PlayerController::new()));
    let (settings, models) = settings::window_test_state();
    bind_settings(
        window,
        &Rc::new(RefCell::new(settings)),
        &Rc::new(RefCell::new(models)),
        &controller,
    );
    let segment = SubtitleSegment {
        start_ms: 0,
        end_ms: 1000,
        source_text: "test".into(),
        translated_text: None,
        generation: 0,
    };
    for (result, expected) in [
        (
            Some(Ok(vec![segment])),
            &labels.status_full_translation_applied,
        ),
        (Some(Ok(vec![])), &labels.status_full_translation_empty),
        (
            Some(Err("I/O".to_owned())),
            &labels.status_full_translation_error,
        ),
        (None, &labels.settings_ai_idle),
    ] {
        for replacement in [None, Some(""), Some("download")] {
            let replaced = replacement == Some("download");
            let epoch = controller.borrow().full_translation_epoch();
            let cancelled = Arc::new(echo_cli::FullTranslationCancellation::default());
            let (tx, rx) = mpsc::channel();
            let task = Rc::new(RefCell::new(Some(FullTranslationTask {
                epoch,
                cancelled: Arc::clone(&cancelled),
                result: rx,
            })));
            let notice = Rc::new(RefCell::new(Some(FullTranslationNotice::show(
                window,
                epoch,
                Locale::En,
                TranslationMessage::Running,
            ))));
            let osd = Timer::default();
            window.set_full_translation_running(true);
            let poll = || {
                poll_full_translation_task(window, Locale::En, &controller, &task, &notice, &osd)
            };
            assert!(!poll(), "结果尚未到达时应保留任务");
            if let Some(replacement) = replacement {
                window.invoke_open_settings();
                assert!(window.get_settings_open());
                assert!(window.get_settings_message().is_empty());
                if replaced {
                    window.set_settings_message(replacement.into());
                }
            }
            if let Some(result) = &result {
                assert!(
                    tx.send(result.clone()).is_ok(),
                    "测试任务的接收端必须仍在等待"
                );
            } else {
                controller.borrow_mut().close_video();
            }
            assert!(poll(), "完成或取消后应刷新界面");
            assert!(task.borrow().is_none());
            assert!(!window.get_full_translation_running());
            assert_eq!(cancelled.is_cancelled(), result.is_none());
            assert_eq!(notice.borrow().is_none(), result.is_none());
            assert!(window.get_status_badge().starts_with(expected));
            let message = window.get_settings_message();
            if replaced {
                assert_eq!(message.as_str(), "download");
            } else if result.is_some() {
                assert_eq!(message, window.get_status_badge());
            } else {
                assert!(message.is_empty());
            }
            if result.is_some() {
                controller.borrow_mut().close_video();
                assert!(poll(), "已完成的提示也应随媒体失效");
                assert!(notice.borrow().is_none());
                assert_eq!(
                    window.get_settings_message().as_str(),
                    if replaced { "download" } else { "" }
                );
            }
            if window.get_settings_open() {
                window.invoke_dismiss_settings();
                assert!(!window.get_settings_open());
            }
        }
    }
}

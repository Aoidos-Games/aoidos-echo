//! 将内置语言包一次性映射到窗口与各面板的 Slint 属性。

use std::env;

use echo_core::{Locale, UiStrings};
use slint::SharedString;

use crate::{glossary_ui, playback_ui, playlist_ui, tracks_ui, ui, window_chrome};

pub(crate) enum TranslationMessage {
    Running,
    Applied,
    Empty,
    Failed(String),
}

impl TranslationMessage {
    fn localize(&self, locale: Locale) -> SharedString {
        let labels = UiStrings::shared(locale);
        match self {
            Self::Running => labels.status_full_translation_running.as_str().into(),
            Self::Applied => labels.status_full_translation_applied.as_str().into(),
            Self::Empty => labels.status_full_translation_empty.as_str().into(),
            Self::Failed(detail) => {
                format!("{} {detail}", labels.status_full_translation_error).into()
            }
        }
    }
}

/// 翻译提示跨帧保留，只有切换语言时才需重新生成 Slint 文本。
pub(crate) struct FullTranslationNotice {
    pub(crate) epoch: u64,
    locale: Locale,
    message: TranslationMessage,
    text: SharedString,
}

impl FullTranslationNotice {
    pub(crate) fn show(
        window: &ui::EchoMainWindow,
        epoch: u64,
        locale: Locale,
        message: TranslationMessage,
    ) -> Self {
        let text = message.localize(locale);
        window.set_settings_message(text.clone());
        window.set_status_badge(text.clone());
        Self {
            epoch,
            locale,
            message,
            text,
        }
    }

    pub(crate) fn text(&self) -> &str {
        self.text.as_str()
    }

    pub(crate) fn dismiss(&self, window: &ui::EchoMainWindow, locale: Locale) {
        if window.get_settings_message() == self.text {
            window.set_settings_message(SharedString::default());
        }
        if window.get_status_badge() == self.text {
            update_status_badge(window, UiStrings::shared(locale));
        }
    }

    pub(crate) fn update(
        &mut self,
        window: &ui::EchoMainWindow,
        locale: Locale,
        result: Option<TranslationMessage>,
    ) {
        let current = window.get_settings_message();
        // 打开设置会清空消息。新结果可以填补空白，切换语言只更新当前提示。
        let show_result = result.is_some() && current.is_empty();
        if let Some(message) = result {
            self.message = message;
        }
        let text = self.message.localize(locale);
        if show_result || current == self.text {
            window.set_settings_message(text.clone());
        }
        self.locale = locale;
        self.text = text;
        window.set_status_badge(self.text.clone());
    }

    pub(crate) fn refresh(&mut self, window: &ui::EchoMainWindow, locale: Locale) {
        if self.locale != locale {
            self.update(window, locale, None);
            return;
        }
        if window.get_status_badge() != self.text {
            window.set_status_badge(self.text.clone());
        }
    }
}

fn update_status_badge(window: &ui::EchoMainWindow, s: &UiStrings) {
    let status = if !window.get_has_media() {
        s.settings_ai_idle.as_str()
    } else if window.get_inference_degraded() {
        s.status_ai_degraded.as_str()
    } else {
        s.status_badge.as_str()
    };
    window.set_status_badge(status.into());
}

pub(crate) fn apply_locale(window: &ui::EchoMainWindow, locale: Locale) {
    let s = UiStrings::shared(locale);
    playlist_ui::set_labels(window, s);
    glossary_ui::set_labels(window, s);
    tracks_ui::set_labels(window, s);
    window.set_no_media_label(s.no_media_title.as_str().into());
    window.set_skip_to_start_label(s.playlist_skip_to_start.as_str().into());
    playback_ui::apply_labels(window, s);
    if !window.get_has_media() {
        window.set_media_title(s.no_media_title.as_str().into());
    }
    update_status_badge(window, s);
    window.set_open_shortcut(window_chrome::open_shortcut_label().into());
    window.set_welcome_title(s.welcome_title.as_str().into());
    if !window.get_open_status().is_empty() {
        window.set_open_status(s.media_opening.as_str().into());
    }
    window.set_open_label(s.open_label.as_str().into());
    window.set_fullscreen_label(s.btn_fullscreen.as_str().into());
    window.set_change_rate_label(s.btn_change_rate.as_str().into());
    window.set_minimize_label(s.btn_window_minimize.as_str().into());
    window.set_maximize_label(s.btn_window_maximize.as_str().into());
    window.set_close_label(s.btn_window_close.as_str().into());
    window.set_back_label(s.btn_back_to_welcome.as_str().into());
    window.set_drop_label(s.drop_label.as_str().into());
    window.set_recent_label(s.recent_label.as_str().into());
    window.set_state_playing_label(s.state_playing.as_str().into());
    window.set_state_paused_label(s.state_paused.as_str().into());
    window.set_play_label(s.btn_play.as_str().into());
    window.set_pause_label(s.btn_pause.as_str().into());
    window.set_seek_back_label(s.btn_seek_back.as_str().into());
    window.set_seek_forward_label(s.btn_seek_forward.as_str().into());
    window.set_sound_label(s.btn_sound.as_str().into());
    window.set_muted_label(s.btn_muted.as_str().into());
    window.set_full_translation_label(s.btn_full_translate.as_str().into());
    window.set_full_translation_running_label(s.status_full_translation_running.as_str().into());
    window.set_locale_index(match locale {
        Locale::En => 0,
        Locale::ZhHans => 1,
        Locale::ZhHant => 2,
    });
    let model_hint: slint::SharedString = if [
        "AOIDOS_ASR_MODEL",
        "AOIDOS_LLM_MODEL",
        "AOIDOS_ASR_SOURCE_LANGUAGE",
        "AOIDOS_TARGET_LANGUAGE",
        "AOIDOS_ASR_VAD_MODE",
    ]
    .iter()
    .any(|name| env::var_os(name).is_some())
    {
        format!("{} {}", s.settings_next_video, s.settings_model_override).into()
    } else {
        s.settings_next_video.as_str().into()
    };
    window.set_settings_labels(ui::SettingsLabels {
        title: s.settings_title.as_str().into(),
        glossary: s.glossary_title.as_str().into(),
        general: s.settings_general.as_str().into(),
        offline_ai: s.settings_offline_ai.as_str().into(),
        subtitle_languages: s.settings_subtitle_languages.as_str().into(),
        source_language: s.settings_source_language.as_str().into(),
        target_language: s.settings_target_language.as_str().into(),
        vad: s.settings_vad.as_str().into(),
        vad_hint: s.settings_vad_hint.as_str().into(),
        enabled: s.settings_enabled.as_str().into(),
        disabled: s.settings_disabled.as_str().into(),
        auto_hide: s.settings_auto_hide.as_str().into(),
        language: s.settings_language.as_str().into(),
        close: s.settings_close.as_str().into(),
        asr: s.settings_asr.as_str().into(),
        translation: s.settings_translation.as_str().into(),
        download: s.settings_download.as_str().into(),
        downloading: s.settings_downloading.as_str().into(),
        paused_download: s.settings_paused_download.as_str().into(),
        pause_download: s.settings_pause_download.as_str().into(),
        resume_download: s.settings_resume_download.as_str().into(),
        custom_mirror: s.settings_custom_mirror.as_str().into(),
        clean_downloads: s.settings_clean_downloads.as_str().into(),
        cuda_plugin: s.settings_cuda_plugin.as_str().into(),
        cuda_plugin_hint: s.settings_cuda_plugin_hint.as_str().into(),
        use_model: s.settings_use_model.as_str().into(),
        selected: s.settings_selected.as_str().into(),
        automatic: s.settings_automatic.as_str().into(),
        next_video: model_hint,
        unavailable: s.settings_unavailable.as_str().into(),
        model_setup: s.settings_model_setup.as_str().into(),
        model_details: s.settings_model_details.as_str().into(),
        model_details_close: s.settings_model_details_close.as_str().into(),
        summary_device: s.settings_summary_device.as_str().into(),
        summary_recommendation: s.settings_summary_recommendation.as_str().into(),
        summary_storage: s.settings_summary_storage.as_str().into(),
        summary_hardware: s.settings_summary_hardware.as_str().into(),
        summary_backend: s.settings_summary_backend.as_str().into(),
        summary_tier: s.settings_summary_tier.as_str().into(),
        summary_asr_model: s.settings_summary_asr_model.as_str().into(),
        summary_translation_model: s.settings_summary_translation_model.as_str().into(),
        summary_cache: s.settings_summary_cache.as_str().into(),
        summary_partial_downloads: s.settings_summary_partial_downloads.as_str().into(),
    });
}

#[cfg(all(test, feature = "gpu-rendering"))]
pub(crate) mod tests;

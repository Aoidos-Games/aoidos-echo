//! 国际化（i18n）语言包加载器，按“一语言一对照表（`i18n/<locale>.toml`）”维护，
//! 并以 `i18n/en.toml` 作为唯一规范锚点与按词条回退兜底。

use std::collections::BTreeMap;

const EN_TOML: &str = include_str!("../i18n/en.toml");
const ZH_HANS_TOML: &str = include_str!("../i18n/zh-Hans.toml");
const ZH_HANT_TOML: &str = include_str!("../i18n/zh-Hant.toml");

/// 支持的界面语言（默认与规范锚点为 [`Locale::En`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Locale {
    /// English（规范锚点 `i18n/en.toml`）。
    #[default]
    En,
    /// 简体中文（`i18n/zh-Hans.toml`）。
    ZhHans,
    /// 繁體中文（`i18n/zh-Hant.toml`）。
    ZhHant,
}

impl Locale {
    /// 返回 BCP-47 语言标签（同时对应 `i18n/<tag>.toml` 文件名）。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhHans => "zh-Hans",
            Self::ZhHant => "zh-Hant",
        }
    }

    /// 返回内置语言列表。
    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::En, Self::ZhHans, Self::ZhHant]
    }

    /// 从环境变量或用户配置字符串（如 `"zh_TW.UTF-8"`、`"zh-Hant"`、`"zh_CN.UTF-8"`、`"en-US"`）解析语言，
    /// 未识别时回退至规范锚点 [`Locale::En`]。
    #[must_use]
    pub fn from_tag(raw: &str) -> Self {
        let lower = raw.trim().to_ascii_lowercase().replace('_', "-");
        if !lower.starts_with("zh") {
            return Self::En;
        }
        if lower.contains("hant")
            || lower.contains("-tw")
            || lower.contains("-hk")
            || lower.contains("-mo")
        {
            Self::ZhHant
        } else {
            Self::ZhHans
        }
    }

    /// 在内置语言之间循环切换（`EN` -> `简中` -> `繁中` -> `EN`）。
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::En => Self::ZhHans,
            Self::ZhHans => Self::ZhHant,
            Self::ZhHant => Self::En,
        }
    }

    fn raw_table(self) -> &'static str {
        match self {
            Self::En => EN_TOML,
            Self::ZhHans => ZH_HANS_TOML,
            Self::ZhHant => ZH_HANT_TOML,
        }
    }
}

/// 桌面播放器界面全部可见文本（加载自独立语言包并按词条锚定 `en.toml` 兜底）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiStrings {
    pub window_title: String,
    pub no_media_title: String,
    pub status_badge: String,
    pub status_ai_degraded: String,
    pub status_asr_issue: String,
    pub status_asr_vad_unsupported: String,
    pub status_translation_issue: String,
    pub status_full_translation_running: String,
    pub status_full_translation_applied: String,
    pub status_full_translation_empty: String,
    pub status_full_translation_error: String,
    pub status_subtitle_cache_issue: String,
    pub state_playing: String,
    pub state_paused: String,
    pub btn_play: String,
    pub btn_pause: String,
    pub btn_seek_back: String,
    pub btn_seek_forward: String,
    pub btn_sound: String,
    pub btn_muted: String,
    pub locale_badge: String,
    pub welcome_title: String,
    pub open_label: String,
    pub drop_label: String,
    pub recent_label: String,
    pub file_unavailable: String,
    pub video_unavailable: String,
    pub media_opening: String,
    pub media_open_recovery: String,
    pub btn_back_to_welcome: String,
    pub btn_fullscreen: String,
    pub btn_change_rate: String,
    pub btn_change_language: String,
    pub btn_window_minimize: String,
    pub btn_window_maximize: String,
    pub btn_window_close: String,
    pub tracks_title: String,
    pub tracks_audio: String,
    pub tracks_subtitles: String,
    pub tracks_decode: String,
    pub tracks_ai: String,
    pub tracks_auto: String,
    pub tracks_live: String,
    pub tracks_full_translation: String,
    pub tracks_srt: String,
    pub tracks_ass: String,
    pub tracks_off: String,
    pub tracks_inactive: String,
    pub tracks_no_audio: String,
    pub tracks_software: String,
    pub glossary_title: String,
    pub glossary_new_entry: String,
    pub glossary_source: String,
    pub glossary_global: String,
    pub glossary_series: String,
    pub glossary_video: String,
    pub glossary_search: String,
    pub glossary_translation: String,
    pub glossary_empty: String,
    pub glossary_save: String,
    pub glossary_remove: String,
    pub glossary_import: String,
    pub glossary_export: String,
    pub glossary_close: String,
    pub glossary_usage: String,
    pub glossary_env_override: String,
    pub glossary_failed: String,
    pub glossary_saved: String,
    pub glossary_removed: String,
    pub glossary_imported: String,
    pub glossary_exported: String,
    pub playlist_title: String,
    pub playlist_add: String,
    pub playlist_empty: String,
    pub playlist_close: String,
    pub playlist_remove: String,
    pub playlist_up: String,
    pub playlist_down: String,
    pub playlist_previous: String,
    pub playlist_next: String,
    pub playlist_skip_to_start: String,
    pub playback_volume: String,
    pub playback_captions: String,
    pub playback_bilingual: String,
    pub playback_translation_only: String,
    pub playback_original_only: String,
    pub playback_hidden: String,
    pub playback_offset_back: String,
    pub playback_offset_forward: String,
    pub playback_hover_pause: String,
    pub playback_backdrop: String,
    pub playback_copy: String,
    pub btn_full_translate: String,
    pub playback_copied: String,
    pub playback_seek: String,
    pub settings_subtitle_languages: String,
    pub settings_source_language: String,
    pub settings_target_language: String,
    pub settings_detect_language: String,
    pub playback_subtitle_progress: String,
    pub playback_cached: String,
    pub playback_recognizing: String,
    pub playback_translating: String,
    pub settings_ai_idle: String,
    pub settings_general: String,
    pub settings_offline_ai: String,
    pub settings_enabled: String,
    pub settings_disabled: String,
    pub settings_title: String,
    pub settings_auto_hide: String,
    pub settings_language: String,
    pub settings_close: String,
    pub settings_asr: String,
    pub settings_translation: String,
    pub settings_download: String,
    pub settings_downloading: String,
    pub settings_paused_download: String,
    pub settings_pause_download: String,
    pub settings_resume_download: String,
    pub settings_custom_mirror: String,
    pub settings_custom_mirror_prompt: String,
    pub settings_clean_downloads: String,
    pub settings_cuda_plugin: String,
    pub settings_cuda_plugin_hint: String,
    pub settings_use_model: String,
    pub settings_selected: String,
    pub settings_automatic: String,
    pub settings_next_video: String,
    pub settings_model_override: String,
    pub settings_vad: String,
    pub settings_vad_hint: String,
    pub settings_unavailable: String,
    pub settings_saved_error: String,
    pub settings_download_error: String,
    pub settings_download_complete: String,
    pub settings_model_error: String,
    pub settings_model_setup: String,
    pub settings_model_details: String,
    pub settings_model_details_close: String,
    pub settings_summary_hardware: String,
    pub settings_summary_device: String,
    pub settings_summary_backend: String,
    pub settings_summary_recommendation: String,
    pub settings_summary_tier: String,
    pub settings_summary_asr_model: String,
    pub settings_summary_translation_model: String,
    pub settings_summary_storage: String,
    pub settings_summary_cache: String,
    pub settings_summary_partial_downloads: String,
}

impl UiStrings {
    /// 加载指定语言的界面词条表；若某词条在目标语言包中缺失，自动回退至 `i18n/en.toml`。
    #[must_use]
    pub fn for_locale(locale: Locale) -> Self {
        let fallback = parse_locale_table(EN_TOML);
        let active = if locale == Locale::En {
            BTreeMap::new()
        } else {
            parse_locale_table(locale.raw_table())
        };
        Self::from_tables(&active, &fallback)
    }

    /// 从外部自定义语言表加载（按词条回退至英文规范锚点，便于未来支持用户自定义语言包）。
    #[must_use]
    pub fn from_custom_toml(custom_toml: &str) -> Self {
        let fallback = parse_locale_table(EN_TOML);
        let active = parse_locale_table(custom_toml);
        Self::from_tables(&active, &fallback)
    }

    fn from_tables(active: &BTreeMap<String, String>, fallback: &BTreeMap<String, String>) -> Self {
        let get = |key: &str| -> String {
            active
                .get(key)
                .or_else(|| fallback.get(key))
                .cloned()
                .unwrap_or_else(|| key.to_owned())
        };

        Self {
            window_title: get("window_title"),
            no_media_title: get("no_media_title"),
            status_badge: get("status_badge"),
            status_ai_degraded: get("status_ai_degraded"),
            status_asr_issue: get("status_asr_issue"),
            status_asr_vad_unsupported: get("status_asr_vad_unsupported"),
            status_translation_issue: get("status_translation_issue"),
            status_full_translation_running: get("status_full_translation_running"),
            status_full_translation_applied: get("status_full_translation_applied"),
            status_full_translation_empty: get("status_full_translation_empty"),
            status_full_translation_error: get("status_full_translation_error"),
            status_subtitle_cache_issue: get("status_subtitle_cache_issue"),
            state_playing: get("state_playing"),
            state_paused: get("state_paused"),
            btn_play: get("btn_play"),
            btn_pause: get("btn_pause"),
            btn_seek_back: get("btn_seek_back"),
            btn_seek_forward: get("btn_seek_forward"),
            btn_sound: get("btn_sound"),
            btn_muted: get("btn_muted"),
            locale_badge: get("locale_badge"),
            welcome_title: get("welcome_title"),
            open_label: get("open_label"),
            drop_label: get("drop_label"),
            recent_label: get("recent_label"),
            file_unavailable: get("file_unavailable"),
            video_unavailable: get("video_unavailable"),
            media_opening: get("media_opening"),
            media_open_recovery: get("media_open_recovery"),
            btn_back_to_welcome: get("btn_back_to_welcome"),
            btn_fullscreen: get("btn_fullscreen"),
            btn_change_rate: get("btn_change_rate"),
            btn_change_language: get("btn_change_language"),
            btn_window_minimize: get("btn_window_minimize"),
            btn_window_maximize: get("btn_window_maximize"),
            btn_window_close: get("btn_window_close"),
            tracks_title: get("tracks_title"),
            tracks_audio: get("tracks_audio"),
            tracks_subtitles: get("tracks_subtitles"),
            tracks_decode: get("tracks_decode"),
            tracks_ai: get("tracks_ai"),
            tracks_auto: get("tracks_auto"),
            tracks_live: get("tracks_live"),
            tracks_full_translation: get("tracks_full_translation"),
            tracks_srt: get("tracks_srt"),
            tracks_ass: get("tracks_ass"),
            tracks_off: get("tracks_off"),
            tracks_inactive: get("tracks_inactive"),
            tracks_no_audio: get("tracks_no_audio"),
            tracks_software: get("tracks_software"),
            glossary_title: get("glossary_title"),
            glossary_new_entry: get("glossary_new_entry"),
            glossary_source: get("glossary_source"),
            glossary_global: get("glossary_global"),
            glossary_series: get("glossary_series"),
            glossary_video: get("glossary_video"),
            glossary_search: get("glossary_search"),
            glossary_translation: get("glossary_translation"),
            glossary_empty: get("glossary_empty"),
            glossary_save: get("glossary_save"),
            glossary_remove: get("glossary_remove"),
            glossary_import: get("glossary_import"),
            glossary_export: get("glossary_export"),
            glossary_close: get("glossary_close"),
            glossary_usage: get("glossary_usage"),
            glossary_env_override: get("glossary_env_override"),
            glossary_failed: get("glossary_failed"),
            glossary_saved: get("glossary_saved"),
            glossary_removed: get("glossary_removed"),
            glossary_imported: get("glossary_imported"),
            glossary_exported: get("glossary_exported"),
            playlist_title: get("playlist_title"),
            playlist_add: get("playlist_add"),
            playlist_empty: get("playlist_empty"),
            playlist_close: get("playlist_close"),
            playlist_remove: get("playlist_remove"),
            playlist_up: get("playlist_up"),
            playlist_down: get("playlist_down"),
            playlist_previous: get("playlist_previous"),
            playlist_next: get("playlist_next"),
            playlist_skip_to_start: get("playlist_skip_to_start"),
            playback_volume: get("playback_volume"),
            playback_captions: get("playback_captions"),
            playback_bilingual: get("playback_bilingual"),
            playback_translation_only: get("playback_translation_only"),
            playback_original_only: get("playback_original_only"),
            playback_hidden: get("playback_hidden"),
            playback_offset_back: get("playback_offset_back"),
            playback_offset_forward: get("playback_offset_forward"),
            playback_hover_pause: get("playback_hover_pause"),
            playback_backdrop: get("playback_backdrop"),
            playback_copy: get("playback_copy"),
            btn_full_translate: get("btn_full_translate"),
            playback_copied: get("playback_copied"),
            playback_seek: get("playback_seek"),
            settings_subtitle_languages: get("settings_subtitle_languages"),
            settings_source_language: get("settings_source_language"),
            settings_target_language: get("settings_target_language"),
            settings_detect_language: get("settings_detect_language"),
            playback_subtitle_progress: get("playback_subtitle_progress"),
            playback_cached: get("playback_cached"),
            playback_recognizing: get("playback_recognizing"),
            playback_translating: get("playback_translating"),
            settings_ai_idle: get("settings_ai_idle"),
            settings_general: get("settings_general"),
            settings_offline_ai: get("settings_offline_ai"),
            settings_enabled: get("settings_enabled"),
            settings_disabled: get("settings_disabled"),
            settings_title: get("settings_title"),
            settings_auto_hide: get("settings_auto_hide"),
            settings_language: get("settings_language"),
            settings_close: get("settings_close"),
            settings_asr: get("settings_asr"),
            settings_translation: get("settings_translation"),
            settings_download: get("settings_download"),
            settings_downloading: get("settings_downloading"),
            settings_paused_download: get("settings_paused_download"),
            settings_pause_download: get("settings_pause_download"),
            settings_resume_download: get("settings_resume_download"),
            settings_custom_mirror: get("settings_custom_mirror"),
            settings_custom_mirror_prompt: get("settings_custom_mirror_prompt"),
            settings_clean_downloads: get("settings_clean_downloads"),
            settings_cuda_plugin: get("settings_cuda_plugin"),
            settings_cuda_plugin_hint: get("settings_cuda_plugin_hint"),
            settings_use_model: get("settings_use_model"),
            settings_selected: get("settings_selected"),
            settings_automatic: get("settings_automatic"),
            settings_next_video: get("settings_next_video"),
            settings_model_override: get("settings_model_override"),
            settings_vad: get("settings_vad"),
            settings_vad_hint: get("settings_vad_hint"),
            settings_unavailable: get("settings_unavailable"),
            settings_saved_error: get("settings_saved_error"),
            settings_download_error: get("settings_download_error"),
            settings_download_complete: get("settings_download_complete"),
            settings_model_error: get("settings_model_error"),
            settings_model_setup: get("settings_model_setup"),
            settings_model_details: get("settings_model_details"),
            settings_model_details_close: get("settings_model_details_close"),
            settings_summary_hardware: get("settings_summary_hardware"),
            settings_summary_device: get("settings_summary_device"),
            settings_summary_backend: get("settings_summary_backend"),
            settings_summary_recommendation: get("settings_summary_recommendation"),
            settings_summary_tier: get("settings_summary_tier"),
            settings_summary_asr_model: get("settings_summary_asr_model"),
            settings_summary_translation_model: get("settings_summary_translation_model"),
            settings_summary_storage: get("settings_summary_storage"),
            settings_summary_cache: get("settings_summary_cache"),
            settings_summary_partial_downloads: get("settings_summary_partial_downloads"),
        }
    }
}

/// 解析扁平 `key = "value"` 语言对照表（支持 `#` 注释与 `\"` / `\n` / `\\` 转义）。
#[must_use]
pub fn parse_locale_table(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key_raw, val_raw)) = line.split_once('=') else {
            continue;
        };
        let key = key_raw.trim();
        let val = val_raw.trim();
        if key.is_empty() || val.len() < 2 || !val.starts_with('"') || !val.ends_with('"') {
            continue;
        }
        let inner = &val[1..val.len() - 1];
        map.insert(key.to_owned(), unescape_toml_string(inner));
    }
    map
}

fn unescape_toml_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_locale_files_match_canonical_english_keys() {
        let en_table = parse_locale_table(EN_TOML);
        assert!(!en_table.is_empty());

        for locale in Locale::all() {
            let table = parse_locale_table(locale.raw_table());
            for key in en_table.keys() {
                assert!(
                    table.contains_key(key),
                    "语言包 i18n/{}.toml 缺少英文锚点词条：{key}",
                    locale.tag()
                );
            }
            for key in table.keys() {
                assert!(
                    en_table.contains_key(key),
                    "语言包 i18n/{}.toml 包含未在 en.toml 注册的多余词条：{key}",
                    locale.tag()
                );
            }
        }
    }

    #[test]
    fn missing_keys_fall_back_to_canonical_english() {
        let partial = UiStrings::from_custom_toml("btn_play = \"Jouer\"\n");
        assert_eq!(partial.btn_play, "Jouer");
        assert_eq!(partial.btn_pause, "Pause");
        assert_eq!(partial.no_media_title, "No media loaded");
    }

    #[test]
    fn locale_defaults_to_english_and_loads_zh_hans_and_zh_hant() {
        assert_eq!(Locale::default(), Locale::En);
        assert_eq!(Locale::from_tag("zh_CN.UTF-8"), Locale::ZhHans);
        assert_eq!(Locale::from_tag("zh-Hans"), Locale::ZhHans);
        assert_eq!(Locale::from_tag("zh_TW.UTF-8"), Locale::ZhHant);
        assert_eq!(Locale::from_tag("zh-Hant-HK"), Locale::ZhHant);
        assert_eq!(Locale::from_tag("fr_FR"), Locale::En);
        assert_eq!(UiStrings::for_locale(Locale::En).btn_pause, "Pause");
        assert_eq!(UiStrings::for_locale(Locale::ZhHans).btn_pause, "暂停");
        assert_eq!(UiStrings::for_locale(Locale::ZhHant).btn_pause, "暫停");
    }
}

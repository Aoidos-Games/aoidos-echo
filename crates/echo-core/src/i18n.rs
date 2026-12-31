//! 国际化（i18n）语言包加载器，按“一语言一对照表（`i18n/<locale>.toml`）”维护，
//! 并以 `i18n/en.toml` 作为唯一规范锚点与按词条回退兜底。

use std::collections::BTreeMap;
use std::sync::LazyLock;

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

// 字段名同时是语言包的键，避免新增词条时分别维护字段、加载代码和测试清单。
macro_rules! ui_strings {
    ($($key:ident),+ $(,)?) => {
        /// 桌面界面词条，语言包缺少的词条按英文原文回退。
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct UiStrings {
            $(pub $key: String,)+
        }

        impl UiStrings {
            #[cfg(test)]
            const KEYS: &'static [&'static str] = &[$(stringify!($key)),+];

            fn from_table(mut table: BTreeMap<String, String>, fallback: Option<&Self>) -> Self {
                Self {
                    $($key: match table.remove(stringify!($key)) {
                        Some(text) => text,
                        None => match fallback {
                            Some(english) => english.$key.clone(),
                            None => stringify!($key).to_owned(),
                        },
                    },)+
                }
            }
        }
    };
}

ui_strings! {
    window_title,
    no_media_title,
    status_badge,
    status_ai_degraded,
    status_asr_issue,
    status_asr_vad_unsupported,
    status_translation_issue,
    status_full_translation_running,
    status_full_translation_applied,
    status_full_translation_empty,
    status_full_translation_error,
    status_subtitle_cache_issue,
    state_playing,
    state_paused,
    btn_play,
    btn_pause,
    btn_seek_back,
    btn_seek_forward,
    btn_sound,
    btn_muted,
    locale_badge,
    welcome_title,
    open_label,
    drop_label,
    recent_label,
    file_unavailable,
    video_unavailable,
    media_opening,
    media_open_recovery,
    btn_back_to_welcome,
    btn_fullscreen,
    btn_change_rate,
    btn_change_language,
    btn_window_minimize,
    btn_window_maximize,
    btn_window_close,
    tracks_title,
    tracks_audio,
    tracks_subtitles,
    tracks_decode,
    tracks_ai,
    tracks_auto,
    tracks_live,
    tracks_full_translation,
    tracks_export_srt,
    tracks_export_hint,
    tracks_export_busy,
    tracks_export_waiting,
    tracks_export_saved,
    tracks_export_failed,
    tracks_srt,
    tracks_ass,
    tracks_off,
    tracks_inactive,
    tracks_no_audio,
    tracks_software,
    glossary_title,
    glossary_new_entry,
    glossary_source,
    glossary_global,
    glossary_series,
    glossary_video,
    glossary_search,
    glossary_translation,
    glossary_empty,
    glossary_save,
    glossary_remove,
    glossary_import,
    glossary_export,
    glossary_close,
    glossary_usage,
    glossary_env_override,
    glossary_failed,
    glossary_saved,
    glossary_removed,
    glossary_imported,
    glossary_exported,
    playlist_title,
    playlist_add,
    playlist_empty,
    playlist_close,
    playlist_remove,
    playlist_up,
    playlist_down,
    playlist_previous,
    playlist_next,
    playlist_skip_to_start,
    playback_volume,
    playback_captions,
    playback_bilingual,
    playback_translation_only,
    playback_original_only,
    playback_hidden,
    playback_offset_back,
    playback_offset_forward,
    playback_hover_pause,
    playback_backdrop,
    playback_copy,
    btn_full_translate,
    playback_copied,
    playback_seek,
    settings_subtitle_languages,
    settings_source_language,
    settings_target_language,
    settings_detect_language,
    playback_subtitle_progress,
    playback_cached,
    playback_recognizing,
    playback_translating,
    settings_ai_idle,
    settings_general,
    settings_offline_ai,
    settings_enabled,
    settings_disabled,
    settings_title,
    settings_auto_hide,
    settings_language,
    settings_close,
    settings_asr,
    settings_translation,
    settings_download,
    settings_downloading,
    settings_paused_download,
    settings_pause_download,
    settings_resume_download,
    settings_custom_mirror,
    settings_custom_mirror_prompt,
    settings_clean_downloads,
    settings_cuda_plugin,
    settings_cuda_plugin_hint,
    settings_use_model,
    settings_selected,
    settings_automatic,
    settings_next_video,
    settings_model_override,
    settings_vad,
    settings_vad_hint,
    settings_unavailable,
    settings_saved_error,
    settings_download_error,
    settings_download_complete,
    settings_model_error,
    settings_model_setup,
    settings_model_details,
    settings_model_details_close,
    settings_summary_hardware,
    settings_summary_device,
    settings_summary_backend,
    settings_summary_recommendation,
    settings_summary_tier,
    settings_summary_asr_model,
    settings_summary_translation_model,
    settings_summary_storage,
    settings_summary_cache,
    settings_summary_partial_downloads,
}

impl UiStrings {
    /// 按需加载并复用内置语言包。读取单个标签时可直接借用，不必重建整表。
    #[must_use]
    pub fn shared(locale: Locale) -> &'static Self {
        static EN: LazyLock<UiStrings> =
            LazyLock::new(|| UiStrings::from_table(parse_locale_table(EN_TOML), None));
        static HANS: LazyLock<UiStrings> =
            LazyLock::new(|| UiStrings::from_custom_toml(Locale::ZhHans.raw_table()));
        static HANT: LazyLock<UiStrings> =
            LazyLock::new(|| UiStrings::from_custom_toml(Locale::ZhHant.raw_table()));
        match locale {
            Locale::En => &EN,
            Locale::ZhHans => &HANS,
            Locale::ZhHant => &HANT,
        }
    }

    /// 为需要独立所有权的调用方返回一份语言包副本。
    #[must_use]
    pub fn for_locale(locale: Locale) -> Self {
        Self::shared(locale).clone()
    }

    /// 自定义语言表只在本次调用生效，缺失词条取自内置英文表。
    #[must_use]
    pub fn from_custom_toml(custom_toml: &str) -> Self {
        Self::from_table(
            parse_locale_table(custom_toml),
            Some(Self::shared(Locale::En)),
        )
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
    if !raw.contains('\\') {
        return raw.to_owned();
    }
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
        assert_eq!(en_table.len(), UiStrings::KEYS.len());
        for key in UiStrings::KEYS {
            assert!(en_table.contains_key(*key), "英文语言包缺少界面字段 {key}");
        }

        for locale in [Locale::ZhHans, Locale::ZhHant] {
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
        let english = UiStrings::shared(Locale::En);
        assert_eq!(english.btn_play, "Play");
        assert!(std::ptr::eq(english, UiStrings::shared(Locale::En)));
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
        for (locale, pause) in [
            (Locale::En, "Pause"),
            (Locale::ZhHans, "暂停"),
            (Locale::ZhHant, "暫停"),
        ] {
            let shared = UiStrings::shared(locale);
            assert!(std::ptr::eq(shared, UiStrings::shared(locale)));
            let mut owned = UiStrings::for_locale(locale);
            assert_eq!(owned.btn_pause, pause);
            owned.btn_pause.clear();
            assert_eq!(shared.btn_pause, pause);
        }
    }
}

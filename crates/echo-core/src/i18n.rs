//! 国际化（i18n）目录与语言解析，以英文（`Locale::En`）作为唯一规范锚点与兜底语言。
//!
//! 所有界面文本均通过强类型 [`UiStrings`] 字段提供，编译期确保各语言覆盖完整，
//! 避免运行期缺键或硬编码散落。

/// 支持的界面语言（默认与规范锚点为 [`Locale::En`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Locale {
    /// English（规范锚点与默认兜底语言）。
    #[default]
    En,
    /// 简体中文。
    ZhCn,
}

impl Locale {
    /// 返回 BCP-47 语言标签。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
        }
    }

    /// 从环境变量或用户配置字符串（如 `"zh_CN.UTF-8"`、`"zh-Hans"`、`"en-US"`）解析语言，
    /// 未识别时回退至规范锚点 [`Locale::En`]。
    #[must_use]
    pub fn from_tag(raw: &str) -> Self {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.starts_with("zh") {
            Self::ZhCn
        } else {
            Self::En
        }
    }

    /// 在内置语言之间循环切换（供界面快捷切换按钮使用）。
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::En => Self::ZhCn,
            Self::ZhCn => Self::En,
        }
    }
}

/// 桌面播放器界面全部可见文本（以英文规范锚点为基准）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiStrings {
    pub window_title: &'static str,
    pub no_media_title: &'static str,
    pub status_badge: &'static str,
    pub state_playing: &'static str,
    pub state_paused: &'static str,
    pub btn_play: &'static str,
    pub btn_pause: &'static str,
    pub btn_seek_back: &'static str,
    pub btn_seek_forward: &'static str,
    pub btn_sound: &'static str,
    pub btn_muted: &'static str,
    pub locale_badge: &'static str,
}

impl UiStrings {
    /// 英文规范锚点词条表。
    pub const EN: Self = Self {
        window_title: "Aoidos Echo",
        no_media_title: "No media loaded",
        status_badge: "Offline AI · Ready",
        state_playing: "Playing",
        state_paused: "Ready · Press Play",
        btn_play: "Play",
        btn_pause: "Pause",
        btn_seek_back: "-10s",
        btn_seek_forward: "+10s",
        btn_sound: "Sound",
        btn_muted: "Muted",
        locale_badge: "EN",
    };

    /// 简体中文词条表。
    pub const ZH_CN: Self = Self {
        window_title: "Aoidos Echo",
        no_media_title: "未加载媒体",
        status_badge: "离线 AI · 就绪",
        state_playing: "播放中",
        state_paused: "就绪 · 点击播放",
        btn_play: "播放",
        btn_pause: "暂停",
        btn_seek_back: "-10s",
        btn_seek_forward: "+10s",
        btn_sound: "声音",
        btn_muted: "静音",
        locale_badge: "中文",
    };

    /// 按语言返回对应词条表。
    #[must_use]
    pub const fn for_locale(locale: Locale) -> Self {
        match locale {
            Locale::En => Self::EN,
            Locale::ZhCn => Self::ZH_CN,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_defaults_to_english_and_parses_tags() {
        assert_eq!(Locale::default(), Locale::En);
        assert_eq!(Locale::from_tag("en_US.UTF-8"), Locale::En);
        assert_eq!(Locale::from_tag("fr_FR"), Locale::En);
        assert_eq!(Locale::from_tag("zh_CN.UTF-8"), Locale::ZhCn);
        assert_eq!(Locale::from_tag("zh-Hans"), Locale::ZhCn);
        assert_eq!(Locale::En.next(), Locale::ZhCn);
        assert_eq!(Locale::ZhCn.next(), Locale::En);
        assert_eq!(UiStrings::for_locale(Locale::En).btn_play, "Play");
        assert_eq!(UiStrings::for_locale(Locale::ZhCn).btn_play, "播放");
    }
}

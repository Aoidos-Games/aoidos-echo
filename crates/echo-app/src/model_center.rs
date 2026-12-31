//! 模型中心的硬件能力、建议档位与缓存状态展示模型。

use echo_core::Locale;
use echo_models::{HardwareProfile, ModelRecommendation, ModelTier};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelCenterSummary {
    pub hardware: String,
    pub backend: String,
    pub recommendation_tier: String,
    pub asr_recommendation: String,
    pub translation_recommendation: String,
    pub cache_bytes: u64,
    pub partial_download_bytes: u64,
}

impl ModelCenterSummary {
    pub fn from_profile(
        profile: HardwareProfile,
        vulkan_name: Option<&str>,
        recommendation: &ModelRecommendation,
        cache_bytes: u64,
        partial_download_bytes: u64,
        locale: Locale,
    ) -> Self {
        let memory = if profile.has_metal {
            format!(
                "{} {} GiB",
                tr(
                    locale,
                    "Apple Silicon unified memory",
                    "Apple Silicon 统一内存",
                    "Apple Silicon 統一記憶體"
                ),
                profile.system_ram_mb / 1024
            )
        } else if profile.vram_mb > 0 {
            format!(
                "{} {:.1} GiB",
                tr(locale, "Dedicated GPU memory", "专用显存", "專用顯示記憶體"),
                profile.vram_mb as f64 / 1024.0
            )
        } else if profile.has_vulkan || profile.has_cuda {
            format!(
                "{} · {}",
                tr(locale, "GPU detected", "检测到 GPU", "偵測到 GPU"),
                tr(
                    locale,
                    "memory unavailable",
                    "显存信息不可用",
                    "顯示記憶體資訊不可用"
                )
            )
        } else {
            tr(
                locale,
                "GPU memory unavailable",
                "显存信息不可用",
                "顯示記憶體資訊不可用",
            )
            .to_owned()
        };
        Self {
            hardware: memory,
            backend: backend_summary(
                profile,
                vulkan_name,
                locale,
                echo_models::cuda_plugin_dir().is_some(),
            ),
            recommendation_tier: tier_name(recommendation.tier, locale).to_owned(),
            asr_recommendation: recommendation.asr.id.clone(),
            translation_recommendation: recommendation.llm.id.clone(),
            cache_bytes,
            partial_download_bytes,
        }
    }
}

fn tr<'a>(locale: Locale, en: &'a str, hans: &'a str, hant: &'a str) -> &'a str {
    match locale {
        Locale::En => en,
        Locale::ZhHans => hans,
        Locale::ZhHant => hant,
    }
}

fn tier_name(tier: ModelTier, locale: Locale) -> &'static str {
    match tier {
        ModelTier::Lightweight => tr(locale, "Lightweight recommendation", "轻量推荐", "輕量推薦"),
        ModelTier::Standard => tr(locale, "Balanced recommendation", "均衡推荐", "均衡推薦"),
        ModelTier::Quality => tr(locale, "Quality recommendation", "高质量推荐", "高品質推薦"),
    }
}

fn backend_summary(
    profile: HardwareProfile,
    vulkan_name: Option<&str>,
    locale: Locale,
    cuda_installed: bool,
) -> String {
    let label = if profile.has_vulkan
        && let Some(name) = vulkan_name
    {
        format!("Vulkan · {name}")
    } else if profile.has_cuda {
        tr(
            locale,
            "NVIDIA GPU detected",
            "检测到 NVIDIA 显卡",
            "偵測到 NVIDIA 顯示卡",
        )
        .to_owned()
    } else if profile.has_metal {
        tr(locale, "Metal available", "Metal 可用", "Metal 可用").to_owned()
    } else if profile.has_vulkan {
        tr(locale, "Vulkan available", "Vulkan 可用", "Vulkan 可用").to_owned()
    } else {
        tr(
            locale,
            "Automatic · GPU unconfirmed",
            "自动选择 · GPU 未确认",
            "自動選擇 · GPU 未確認",
        )
        .to_owned()
    };
    // 插件存在与否独立于驱动工具。没有 NVIDIA 设备时不提示用户安装可选插件。
    let plugin = if cuda_installed {
        tr(
            locale,
            "CUDA installed",
            "已安装 CUDA 插件",
            "已安裝 CUDA 外掛",
        )
    } else if profile.has_cuda && cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        tr(
            locale,
            "Optional CUDA plugin not installed",
            "未安装可选 CUDA 插件",
            "未安裝可選 CUDA 外掛",
        )
    } else {
        return label;
    };
    format!("{label} · {plugin}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_capability_is_not_a_claim_about_the_active_worker() {
        let profile = HardwareProfile {
            vram_mb: 16_304,
            system_ram_mb: 0,
            has_vulkan: true,
            has_metal: false,
            has_cuda: false,
        };
        assert_eq!(
            backend_summary(
                profile,
                Some("AMD Radeon RX 9070 XT"),
                Locale::ZhHans,
                false
            ),
            "Vulkan · AMD Radeon RX 9070 XT"
        );
        let unknown = HardwareProfile {
            has_vulkan: false,
            vram_mb: 0,
            ..profile
        };
        assert_eq!(
            backend_summary(unknown, None, Locale::ZhHans, false),
            "自动选择 · GPU 未确认"
        );
        assert_eq!(
            backend_summary(unknown, None, Locale::ZhHans, true),
            "自动选择 · GPU 未确认 · 已安装 CUDA 插件"
        );
    }
}

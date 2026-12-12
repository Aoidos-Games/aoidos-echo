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
    pub cuda_plugin_available: bool,
}

impl ModelCenterSummary {
    pub fn from_profile(
        profile: HardwareProfile,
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
                "{} {} GiB",
                tr(locale, "Dedicated GPU memory", "专用显存", "專用顯示記憶體"),
                profile.vram_mb / 1024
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
                "CPU only · memory unavailable",
                "仅 CPU · 内存信息不可用",
                "僅 CPU · 記憶體資訊不可用",
            )
            .to_owned()
        };
        Self {
            hardware: memory,
            backend: backend_summary(profile, locale).to_owned(),
            recommendation_tier: tier_name(recommendation.tier, locale).to_owned(),
            asr_recommendation: recommendation.asr.id.clone(),
            translation_recommendation: recommendation.llm.id.clone(),
            cache_bytes,
            partial_download_bytes,
            cuda_plugin_available: echo_models::cuda_plugin_dir().is_some(),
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

fn backend_summary(profile: HardwareProfile, locale: Locale) -> &'static str {
    if profile.has_cuda {
        tr(
            locale,
            "NVIDIA GPU detected",
            "检测到 CUDA GPU",
            "偵測到 CUDA GPU",
        )
    } else if profile.has_metal {
        tr(locale, "Metal available", "Metal 可用", "Metal 可用")
    } else if profile.has_vulkan {
        tr(locale, "Vulkan available", "Vulkan 可用", "Vulkan 可用")
    } else {
        tr(locale, "CPU inference", "CPU 推理", "CPU 推論")
    }
}

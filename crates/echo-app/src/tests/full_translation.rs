//! 全片按钮重新解析模型后，保存其他偏好应与当前任务使用的路径比较。

#[path = "isolated.rs"]
mod isolated;

use super::{AppSettings, PlayerController, full_translation_options};

#[test]
fn resolved_model_paths_are_the_baseline_for_the_new_batch()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(root) = isolated::directory() else {
        let temp = tempfile::tempdir()?;
        isolated::run(
            "full_translation_tests::resolved_model_paths_are_the_baseline_for_the_new_batch",
            temp.path(),
            |child| {
                child
                    .env("AOIDOS_MODELS_DIR", temp.path())
                    .env_remove("AOIDOS_ASR_MODEL")
                    .env_remove("AOIDOS_LLM_MODEL")
                    .env_remove("AOIDOS_ASR_VAD_MODE")
                    .env_remove("AOIDOS_GLOSSARY");
            },
        )?;
        return Ok(());
    };
    let mut player = PlayerController::new();
    let current = AppSettings::default();
    let previous = root.join("removed.bin");
    player.apply_live_settings(
        Some(previous.clone()),
        None,
        current.source_language,
        current.target_language,
        current.vad_enabled,
    );
    let epoch = player.full_translation_epoch();
    let options = full_translation_options(&mut player, &current, root.join("episode.mkv"));
    assert!(
        options
            .asr_model
            .as_ref()
            .is_some_and(|path| path != &previous),
        "全片任务应使用最新解析的路径"
    );
    let save = |player: &mut PlayerController, asr| {
        player.apply_live_settings(
            asr,
            options.llm_model.clone(),
            current.source_language,
            current.target_language,
            current.vad_enabled,
        )
    };
    assert!(
        !save(&mut player, options.asr_model.clone()),
        "重复应用当前任务的模型不能取消翻译"
    );
    assert_eq!(player.full_translation_epoch(), epoch);
    assert!(
        save(&mut player, Some(previous)),
        "切回上一套模型应使任务失效"
    );
    assert_ne!(player.full_translation_epoch(), epoch);
    Ok(())
}

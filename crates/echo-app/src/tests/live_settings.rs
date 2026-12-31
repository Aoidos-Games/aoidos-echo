//! 桌面模型设置、实时字幕和整片翻译共用的会话边界。

use super::*;

fn synthetic_player(path: &str, track: SubtitleTrack) -> PlayerController {
    let mut player = PlayerController::new();
    player.current_video = Some(PathBuf::from(path));
    player.pipeline = Some(PlaybackPipeline::from_decoders(
        Box::new(echo_media::SyntheticMediaDecoder::new(
            DemuxRole::Playback,
            2,
            2,
            3_000,
        )),
        None,
        DualDemuxConfig::default(),
    ));
    player.subtitle_track = track;
    player
}

#[cfg(not(miri))]
#[test]
fn environment_models_do_not_invalidate_an_unchanged_translation()
-> Result<(), Box<dyn std::error::Error>> {
    if isolated::directory().is_none() {
        let temp = tempfile::tempdir()?;
        let asr = temp.path().join("custom-asr.bin");
        let llm = temp.path().join("custom-llm.gguf");
        std::fs::write(&asr, b"asr")?;
        std::fs::write(&llm, b"llm")?;
        isolated::run(
            "tests::live_settings::environment_models_do_not_invalidate_an_unchanged_translation",
            temp.path(),
            |child| {
                child
                    .env("AOIDOS_ASR_MODEL", &asr)
                    .env("AOIDOS_LLM_MODEL", &llm)
                    .env("AOIDOS_MODELS_DIR", temp.path())
                    .env("AOIDOS_ASR_SOURCE_LANGUAGE", "en")
                    .env("AOIDOS_TARGET_LANGUAGE", "zh")
                    .env_remove("AOIDOS_ASR_VAD_MODE");
            },
        )?;
        return Ok(());
    }

    let mut player = PlayerController::new();
    let asr = PathBuf::from(std::env::var_os("AOIDOS_ASR_MODEL").ok_or("缺少 ASR 环境路径")?);
    let llm = PathBuf::from(std::env::var_os("AOIDOS_LLM_MODEL").ok_or("缺少 LLM 环境路径")?);
    let before = player.full_translation_epoch();
    for (input, output) in [
        (Some(asr.clone()), Some(llm.clone())),
        (Some(asr.clone()), Some(llm.clone())),
        (
            Some(asr.with_extension("missing")),
            Some(llm.with_extension("missing")),
        ),
        (None, None),
    ] {
        assert!(
            !player.apply_live_settings(input, output, "ja", "en", true),
            "被环境变量覆盖的模型和语言不应影响当前批次"
        );
        assert_eq!(player.full_translation_epoch(), before);
    }
    assert!(
        player.apply_live_settings(None, None, "ja", "en", false),
        "未覆盖的 VAD 确实发生变化"
    );
    assert_ne!(player.full_translation_epoch(), before);
    Ok(())
}

#[test]
fn live_setting_changes_preserve_the_playback_clock() {
    let mut player = PlayerController::new();
    player.clock.play();
    player.clock.seek(4_321);
    player.clock.pause();
    player.clock.set_playback_rate(1.5);
    let generation = player.clock.generation();

    player.apply_live_settings(None, None, "ja", "en", false);

    assert_eq!(player.pts_ms(), 4_321, "更新配置不能 seek 播放时钟");
    assert_eq!(
        player.clock.generation(),
        generation,
        "更新配置不能改变播放代际"
    );
    assert_eq!(
        player.state(),
        PlaybackState::Paused,
        "更新配置不能改变播放状态"
    );
    assert_eq!(player.playback_rate(), 1.5, "更新配置不能改变播放速度");
    assert!(player.live_inference.is_none(), "未打开媒体时不启动 Worker");
    assert!(player.last_live_config.is_none());
}

#[test]
fn inactive_tracks_do_not_start_a_live_session() {
    for track in [
        SubtitleTrack::ExternalSrt,
        SubtitleTrack::Off,
        SubtitleTrack::FullTranslation,
    ] {
        let mut player = synthetic_player("non-live.mkv", track);
        player.apply_live_settings(Some(PathBuf::from("missing.bin")), None, "ja", "zh", false);
        assert_eq!(player.subtitle_track(), track);
        assert!(
            player.last_live_config.is_none(),
            "{track:?} 不启动实时推理"
        );
        assert!(
            player.inference_status.is_none(),
            "{track:?} 不报告模型错误"
        );
    }
}

#[cfg(not(miri))]
#[test]
fn installing_a_model_at_the_same_path_retries_the_session_once()
-> Result<(), Box<dyn std::error::Error>> {
    if isolated::directory().is_none() {
        let root = tempfile::tempdir()?;
        isolated::run(
            "tests::live_settings::installing_a_model_at_the_same_path_retries_the_session_once",
            root.path(),
            |child| {
                child
                    .env("AOIDOS_MODELS_DIR", root.path())
                    .env_remove("AOIDOS_ASR_MODEL")
                    .env_remove("AOIDOS_LLM_MODEL")
                    .env_remove("AOIDOS_ASR_VAD_MODE");
            },
        )?;
        return Ok(());
    }
    // 保持 ASR 模型缺失，在创建任何原生 Worker 前稳定失败。
    let temp = tempfile::tempdir()?;
    let asr = temp.path().join("missing-asr.bin");
    let llm = temp.path().join("custom-llm.gguf");
    let save = |player: &mut PlayerController| {
        player.apply_live_settings(Some(asr.clone()), Some(llm.clone()), "auto", "zh", true)
    };
    let mut player = synthetic_player("install.mkv", SubtitleTrack::Live);
    assert!(save(&mut player));
    let initial = player.last_live_config.as_ref().ok_or("应记录失败的启动")?;
    assert_eq!(initial.asr_available, Some(false));
    assert_eq!(initial.llm_available, Some(false));
    let epoch = player.full_translation_epoch();
    std::fs::write(&llm, b"model")?;
    assert!(!save(&mut player), "下载完成没有改变用户偏好");
    let retried = player
        .last_live_config
        .as_ref()
        .ok_or("应以新模型重新尝试")?;
    assert_eq!(retried.llm_available, Some(true));
    assert_eq!(player.full_translation_epoch(), epoch);
    player.inference_status = Some("保留会话诊断".into());
    assert!(!save(&mut player));
    assert_eq!(
        player.inference_status.as_deref(),
        Some("保留会话诊断"),
        "重复保存不应再次重置会话"
    );
    std::fs::remove_file(&llm)?;
    assert!(!save(&mut player));
    let removed = player.last_live_config.as_ref().ok_or("应记录模型移除")?;
    assert_eq!(removed.llm_available, Some(false));
    Ok(())
}

#[test]
fn full_translation_replaces_progressive_subtitles_survives_seek_and_rejects_stale_results()
-> Result<(), String> {
    let mut player = synthetic_player("full-translation.mkv", SubtitleTrack::Live);
    player.clock.play();
    player.clock.advance_to(1_000);
    let generation = player.clock.generation();
    assert!(player.push_subtitle(SubtitleSegment {
        start_ms: 900,
        end_ms: 1_100,
        source_text: "progressive".into(),
        translated_text: None,
        generation,
    }));

    let (epoch, path) = player.begin_full_translation()?;
    assert_eq!(path, PathBuf::from("full-translation.mkv"));
    assert!(player.live_inference.is_none());
    assert_eq!(player.pts_ms(), 1_000, "启动后台任务不能 seek");
    assert_eq!(
        player.state(),
        PlaybackState::Playing,
        "启动后台任务不能暂停"
    );
    assert_eq!(player.active_subtitles()[0].source_text, "progressive");

    // 连播时上一片可能还在收尾，本片在第一次启动实时会话前就进入了整片翻译。
    assert!(!player.apply_live_settings(None, None, "auto", "zh", true));
    assert_eq!(player.full_translation_epoch(), epoch);
    assert!(
        player.last_live_config.is_none(),
        "整片翻译时重复保存不能抢启实时推理"
    );
    assert_eq!(player.active_subtitles()[0].source_text, "progressive");

    assert!(player.apply_full_translation(
        epoch,
        vec![SubtitleSegment {
            start_ms: 500,
            end_ms: 1_500,
            source_text: "whole-film".into(),
            translated_text: Some("整片字幕".into()),
            generation,
        }],
    ));
    assert_eq!(player.subtitle_track(), SubtitleTrack::FullTranslation);
    let displayed = player.active_subtitles();
    assert_eq!(displayed.len(), 1, "完整结果替换渐进字幕");
    assert_eq!(displayed[0].source_text, "whole-film");
    assert_eq!(displayed[0].translated_text.as_deref(), Some("整片字幕"));

    player.seek_ms(750);
    let displayed_after_seek = player.active_subtitles();
    assert_eq!(
        displayed_after_seek.len(),
        1,
        "Seek 后完整字幕仍在当前时间轴显示"
    );
    assert_eq!(displayed_after_seek[0].source_text, "whole-film");

    let stale_epoch = player.full_translation_epoch();
    player.select_subtitle_track(SubtitleTrack::Off);
    assert!(!player.apply_full_translation(
        stale_epoch,
        vec![SubtitleSegment {
            start_ms: 0,
            end_ms: 2_000,
            source_text: "stale".into(),
            translated_text: None,
            generation,
        }],
    ));
    assert_eq!(player.subtitle_track(), SubtitleTrack::Off);
    Ok(())
}

#[test]
fn changing_to_live_subtitles_expires_a_pending_full_translation() -> Result<(), String> {
    for starting_track in [SubtitleTrack::Off, SubtitleTrack::ExternalSrt] {
        let mut player = synthetic_player("cancel-full-translation.mkv", starting_track);
        player.asr_model_override = Some(PathBuf::from(
            "/non-existent-full-translation-test-model.gguf",
        ));
        if starting_track == SubtitleTrack::ExternalSrt {
            player.file_subtitles.push(SubtitleSegment {
                start_ms: 0,
                end_ms: 1_000,
                source_text: "外部字幕".into(),
                translated_text: None,
                generation: player.clock.generation(),
            });
        }

        let (pending_epoch, _) = player.begin_full_translation()?;
        player.select_subtitle_track(SubtitleTrack::Live);
        assert_ne!(
            player.full_translation_epoch(),
            pending_epoch,
            "切换到 Live 必须使挂起的整片结果过期"
        );
        assert_eq!(player.subtitle_track(), SubtitleTrack::Live);
        assert!(
            !player.apply_full_translation(
                pending_epoch,
                vec![SubtitleSegment {
                    start_ms: 0,
                    end_ms: 2_000,
                    source_text: "过期整片结果".into(),
                    translated_text: Some("stale".into()),
                    generation: player.clock.generation(),
                }],
            ),
            "用户改选 Live 后不得应用旧批次结果"
        );
        assert!(player.full_translation_subtitles.is_empty());
    }
    Ok(())
}

#[test]
fn switching_between_live_and_automatic_resumes_live_after_batch_retirement() -> Result<(), String>
{
    let mut player = synthetic_player("resume-live-after-batch.mkv", SubtitleTrack::Live);
    player.asr_model_override = Some(PathBuf::from(
        "/non-existent-full-translation-test-model.gguf",
    ));

    let (pending_epoch, _) = player.begin_full_translation()?;
    player.select_subtitle_track(SubtitleTrack::Automatic);

    assert_ne!(player.full_translation_epoch(), pending_epoch);
    assert_eq!(player.subtitle_track(), SubtitleTrack::Automatic);
    assert!(
        player.last_live_config.is_some(),
        "Automatic 与 Live 同为实时来源时，已退休的 Worker 也要从当前位置重新启动"
    );
    assert!(!player.apply_full_translation(
        pending_epoch,
        vec![SubtitleSegment {
            start_ms: 0,
            end_ms: 2_000,
            source_text: "过期整片结果".into(),
            translated_text: Some("stale".into()),
            generation: player.clock.generation(),
        }],
    ));
    Ok(())
}

#[test]
fn model_path_overrides_are_retained_for_later_video_opens() {
    let mut player = PlayerController::new();
    let asr = PathBuf::from("models/asr.gguf");
    let llm = PathBuf::from("models/llm.gguf");
    player.set_model_paths(Some(asr.clone()), Some(llm.clone()));

    assert_eq!(player.asr_model_override, Some(asr));
    assert_eq!(player.llm_model_override, Some(llm));

    player.set_model_paths(None, None);
    assert_eq!(player.asr_model_override, None);
    assert_eq!(player.llm_model_override, None);
}

#[test]
fn delayed_hardware_only_resumes_live_for_current_media() -> Result<(), String> {
    let mut player = synthetic_player("first.mp4", SubtitleTrack::Live);
    player.defer_live_inference();
    player.start_live_subtitles(Path::new("first.mp4"));
    assert!(player.last_live_config.is_none(), "探测中不能启动推理");
    player.apply_live_settings(None, None, "ja", "zh", true);
    assert!(player.last_live_config.is_none(), "调整语种不能抢先启动");
    assert_eq!(player.deferred_live_start_ms, Some(0));
    player.seek_ms(1_200);
    assert_eq!(player.deferred_live_start_ms, Some(1_200));
    player.close_video();
    assert_eq!(player.deferred_live_start_ms, Some(0));
    player.hardware_ready(None, None, false);
    assert!(!player.hardware_pending());
    assert!(player.last_live_config.is_none(), "关闭后不能复活旧会话");

    let mut player = synthetic_player("second.mp4", SubtitleTrack::Live);
    player.defer_live_inference();
    let (epoch, _) = player.begin_full_translation()?;
    player.hardware_ready(Some("chosen.bin".into()), None, true);
    assert_eq!(player.full_translation_epoch(), epoch);
    assert!(player.last_live_config.is_none(), "不抢占正在翻译的任务");
    player.hardware_ready(None, None, false);
    assert_eq!(
        player.asr_model_override.as_deref(),
        Some(Path::new("chosen.bin"))
    );
    Ok(())
}

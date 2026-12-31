//! 使用真实 SDK、模型与有对白的音视频验证字幕的会话切换。

use super::*;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const CACHE_ONLY: &str = "AOIDOS_ECHO_TEST_CACHE_ONLY";

/// 只读取原样片和模型。实时导出与缓存均落入临时目录，整片回放只复用本次结果。
fn isolated_media(case: &str, replay: bool) -> Result<Option<PathBuf>> {
    let path =
        PathBuf::from(std::env::var_os("AOIDOS_SMOKE_MEDIA").ok_or("缺少 AOIDOS_SMOKE_MEDIA")?);
    if let Some(root) = isolated::directory() {
        assert!(path.starts_with(&root), "测试只对样片副本写入");
        return Ok(Some(path));
    }
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let input = root.join(path.file_name().ok_or("样片路径缺少文件名")?);
    std::fs::copy(&path, &input)?;
    let models = std::env::var_os("AOIDOS_MODELS_DIR")
        .map(PathBuf::from)
        .or_else(echo_models::default_models_dir);
    let run = |cache_only: bool| {
        isolated::run(&format!("tests::native_subtitles::{case}"), root, |child| {
            child
                .env("AOIDOS_SMOKE_MEDIA", &input)
                .env_remove(CACHE_ONLY);
            if let Some(dir) = &models {
                child.env("AOIDOS_MODELS_DIR", dir);
            }
            if cache_only {
                child
                    .env(CACHE_ONLY, "1")
                    .env("AOIDOS_ASR_WORKER", root.join("unavailable/asr"))
                    .env("AOIDOS_LLM_WORKER", root.join("unavailable/llm"));
            }
        })
    };
    run(false)?;
    if replay {
        run(true)?;
    }
    Ok(None)
}

fn wait_for_translation(
    player: &mut PlayerController,
    generation: u64,
    timeout: Duration,
) -> Result {
    let start = Instant::now();
    loop {
        let _ = player.step_playback_with(0, 320, 180, |_, _, _| Ok(()))?;
        if player.active_subtitles().iter().any(|subtitle| {
            subtitle.generation == generation
                && !subtitle.source_text.trim().is_empty()
                && subtitle
                    .translated_text
                    .as_ref()
                    .is_some_and(|s| !s.trim().is_empty())
        }) {
            assert!(
                player.inference_backends().iter().all(Option::is_some),
                "空缓存下两个 Worker 均应已完成握手"
            );
            eprintln!(
                "定位到 {} 毫秒，{} 毫秒后显示双语字幕，后端 {:?}",
                player.pts_ms(),
                start.elapsed().as_millis(),
                player.inference_backends()
            );
            return Ok(());
        }
        assert!(
            start.elapsed() < timeout,
            "未按时显示新代际的双语字幕，状态 {:?}，PTS {}",
            player.inference_status(),
            player.pts_ms()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "需要原生 SDK、已安装模型和 AOIDOS_SMOKE_MEDIA 指定的音视频样片"]
fn native_live_subtitles_recover_after_seeks() -> Result {
    let Some(path) = isolated_media("native_live_subtitles_recover_after_seeks", false)? else {
        return Ok(());
    };
    let mut player = PlayerController::new();
    player.enable_background_decode();
    player.open_video(path);
    player.toggle_play_pause();
    player.seek_ms(1_000);
    player.seek_ms(7_000);
    let generation = player.seek_ms(4_000);
    wait_for_translation(&mut player, generation, Duration::from_secs(15))
}

#[test]
#[ignore = "需要显式 ASR 和 LLM 模型、未锁定的 VAD 及第 4 秒有对白的原生样片"]
fn native_live_settings_preserve_position_and_restart_only_on_change() -> Result {
    let Some(path) = isolated_media(
        "native_live_settings_preserve_position_and_restart_only_on_change",
        false,
    )?
    else {
        return Ok(());
    };
    let asr = PathBuf::from(std::env::var_os("AOIDOS_ASR_MODEL").ok_or("缺少 ASR 环境路径")?);
    let llm = PathBuf::from(std::env::var_os("AOIDOS_LLM_MODEL").ok_or("缺少 LLM 环境路径")?);
    assert!(
        std::env::var_os("AOIDOS_ASR_VAD_MODE").is_none(),
        "该用例需要允许桌面切换 VAD"
    );
    let mut player = PlayerController::new();
    player.enable_background_decode();
    player.apply_live_settings(Some(asr.clone()), Some(llm.clone()), "en", "zh", true);
    player.open_video(path);
    player.toggle_play_pause();
    let generation = player.seek_ms(4_000);
    player.set_playback_rate(1.25);
    let timeout = Duration::from_secs(60);
    wait_for_translation(&mut player, generation, timeout)?;
    let epoch = player.full_translation_epoch();
    let before = player
        .active_subtitles()
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();

    assert!(
        !player.apply_live_settings(Some(asr), Some(llm), "en", "zh", true),
        "重复保存不重启"
    );
    assert!(
        !player.apply_live_settings(None, None, "en", "zh", true),
        "已指定环境路径时，切回自动不应重启"
    );
    assert_eq!(player.full_translation_epoch(), epoch);
    assert!(
        player.active_subtitles().into_iter().eq(&before),
        "重复保存应保留已显示的内容"
    );

    assert!(
        player.apply_live_settings(None, None, "en", "zh", false),
        "VAD 变化应重建会话"
    );
    assert_ne!(player.full_translation_epoch(), epoch);
    assert!(
        player.active_subtitles().is_empty(),
        "等待新配置的结果时不能显示旧字幕"
    );
    wait_for_translation(&mut player, generation, timeout)?;
    assert_eq!(player.pts_ms(), 4_000);
    assert_eq!(player.state(), PlaybackState::Paused);
    assert_eq!(player.playback_rate(), 1.25);
    assert_eq!(player.subtitle_track(), SubtitleTrack::Automatic);
    Ok(())
}

#[test]
#[ignore = "需要原生 SDK、已安装模型和至少两段可译对白的原生样片"]
fn native_full_translation_survives_seeks() -> Result {
    let Some(path) = isolated_media("native_full_translation_survives_seeks", true)? else {
        return Ok(());
    };
    let mut player = PlayerController::new();
    player.apply_live_settings(None, None, "en", "zh", true);
    player.open_video(path);
    player.toggle_play_pause();
    let (epoch, path) = player.begin_full_translation()?;
    assert!(!player.apply_live_settings(None, None, "en", "zh", true));
    assert!(
        player.live_inference.is_none(),
        "整片翻译期间不能启动实时会话"
    );
    let start = Instant::now();
    let lines = echo_cli::translate_full_video(
        echo_cli::FullTranslationOptions {
            input_video: path,
            source_language: "en".into(),
            target_language: "zh".into(),
            asr_model: None,
            llm_model: None,
            glossary: None,
            vad_enabled: true,
        },
        &echo_cli::FullTranslationCancellation::default(),
    )?;
    eprintln!(
        "整片翻译得到 {} 段，耗时 {} 毫秒",
        lines.len(),
        start.elapsed().as_millis()
    );
    assert!(lines.len() >= 2, "需要至少两段对白");
    assert!(
        lines.iter().all(|line| !line.source_text.trim().is_empty()
            && line
                .translated_text
                .as_ref()
                .is_some_and(|text| !text.trim().is_empty())),
        "每段都应包含原文和译文"
    );
    let expected = isolated::directory()
        .ok_or("需要临时缓存目录")?
        .join("expected-lines.json");
    let actual = serde_json::to_vec(
        &lines
            .iter()
            .map(|line| {
                (
                    line.start_ms,
                    line.end_ms,
                    &line.source_text,
                    &line.translated_text,
                )
            })
            .collect::<Vec<_>>(),
    )?;
    if std::env::var_os(CACHE_ONLY).is_some() {
        assert!(
            std::fs::read(expected)? == actual,
            "禁用两个 Worker 后应逐行恢复同一份整片字幕"
        );
    } else {
        std::fs::write(expected, actual)?;
    }
    let first = lines[0].clone();
    let last = lines[lines.len() - 1].clone();
    assert!(first.start_ms < last.start_ms, "首尾应为不同时间的字幕");
    assert!(player.apply_full_translation(epoch, lines));
    let exported = player
        .full_translation_export()
        .ok_or("缺少已应用的双语字幕")?
        .publish()?;
    let expected_name = if std::env::var_os(CACHE_ONLY).is_some() {
        "aoidos.srt"
    } else {
        "srt"
    };
    assert_eq!(
        exported,
        player
            .current_video()
            .ok_or("缺少视频路径")?
            .with_extension(expected_name)
    );
    let content = std::fs::read_to_string(exported)?;
    assert!(content.contains(&first.source_text), "缺少首句原文");
    assert!(
        content.contains(last.translated_text.as_deref().ok_or("缺少末句译文")?),
        "缺少末句翻译"
    );
    for expected in [&first, &last, &first] {
        let generation = player.seek_ms(expected.start_ms.midpoint(expected.end_ms));
        assert_eq!(player.state(), PlaybackState::Paused);
        assert_eq!(player.subtitle_track(), SubtitleTrack::FullTranslation);
        assert!(
            player
                .active_subtitles()
                .iter()
                .any(|s| s.generation == generation
                    && s.source_text == expected.source_text
                    && s.translated_text == expected.translated_text),
            "定位到 {} 毫秒后应重新显示整片结果",
            player.pts_ms()
        );
    }
    Ok(())
}

//! 使用正式 SDK 媒体库验证桌面控制器的后台解码、定位与恢复。

#![cfg(all(feature = "native-media", not(miri)))]

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use aoidos_media::{
    DemuxRole, FfmpegDecoder, HwAccelBackend, HwAccelPolicy, MediaDecoder, PixelFormat,
};
use echo_app::{PlayerController, SubtitleTrack};
use echo_core::PlaybackState;
use echo_render::ComposedRgbaFrame;

#[derive(Clone, Copy)]
struct Clip {
    name: &'static str,
    size: (u32, u32),
    dominant_channel: usize,
}

const H264: Clip = Clip {
    name: "h264.mkv",
    size: (96, 64),
    dominant_channel: 0,
};
const HEVC: Clip = Clip {
    name: "hevc.mkv",
    size: (80, 64),
    dominant_channel: 2,
};
const AV1: Clip = Clip {
    name: "av1.mkv",
    size: (64, 48),
    dominant_channel: 1,
};
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn step(
    player: &mut PlayerController,
    elapsed_ms: i64,
) -> Result<Option<ComposedRgbaFrame>, String> {
    player.step_playback_with(elapsed_ms, 2, 2, |composer, frame, overlay| {
        assert_eq!(frame.backend, HwAccelBackend::Software);
        assert_eq!(frame.format, PixelFormat::Rgba8);
        composer.compose(frame, overlay)
    })
}

fn wait_for_preview(player: &mut PlayerController) -> Result<ComposedRgbaFrame, String> {
    let deadline = Instant::now() + OPEN_TIMEOUT;
    loop {
        if let Some(frame) = step(player, 0)? {
            return Ok(frame);
        }
        if Instant::now() >= deadline {
            return Err("等待原生后台解码的预览帧超时".into());
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn assert_preview(clip: Clip, frame: &ComposedRgbaFrame, pts_ms: i64) {
    assert_eq!((frame.width, frame.height), clip.size, "{}", clip.name);
    assert_eq!(frame.pts.as_millis(), pts_ms, "{}", clip.name);
    assert_eq!(frame.rgba.len(), (clip.size.0 * clip.size.1 * 4) as usize);
    let center = ((clip.size.1 / 2) * clip.size.0 + clip.size.0 / 2) as usize * 4;
    let pixel = &frame.rgba[center..center + 4];
    assert_eq!(pixel[3], 255, "{}", clip.name);
    let dominant = pixel[clip.dominant_channel];
    for (channel, &value) in pixel[..3].iter().enumerate() {
        if channel != clip.dominant_channel {
            assert!(
                dominant > value.saturating_add(64),
                "{} 的中心像素为 {pixel:?}",
                clip.name
            );
        }
    }
}

#[test]
fn native_background_playback_steps_with_pcm_and_keeps_latest_paused_seek()
-> Result<(), Box<dyn std::error::Error>> {
    for clip in [H264, HEVC, AV1] {
        let path = fixture(clip.name);
        let mut audio =
            FfmpegDecoder::open(&path, DemuxRole::AiPrefetch, HwAccelPolicy::software_only())?;
        let first = audio.next_audio_chunk()?.ok_or("原生库没有解出 PCM")?;
        assert_eq!(
            (first.sample_rate, first.channels, first.pts.as_millis()),
            (8_000, 1, 0)
        );
        assert!(first.samples.iter().any(|sample| sample.abs() > 0.05));

        let mut player = PlayerController::new();
        player.enable_background_decode();
        player.open_video(path);
        assert_preview(clip, &wait_for_preview(&mut player)?, 0);
        assert!(player.pipeline_fallback_reason().is_none(), "{}", clip.name);
        assert_eq!(player.state(), PlaybackState::Playing);
        for (elapsed_ms, expected_pts) in [(100, 100), (400, 500)] {
            let frame = step(&mut player, elapsed_ms)?.ok_or("播放步进没有呈现目标帧")?;
            assert_preview(clip, &frame, expected_pts);
            assert_eq!(player.pts_ms(), expected_pts, "{}", clip.name);
        }

        // 音轨在 525 ms 结束，同一次刷新仍须用软时钟走完剩余时间。
        let _ = step(&mut player, 125)?;
        assert_eq!(player.pts_ms(), 625, "{}", clip.name);

        player.toggle_play_pause();
        assert_eq!(player.state(), PlaybackState::Paused);
        let old_generation = player.seek_ms(1_300);
        let newer_generation = player.seek_ms(200);
        let latest_generation = player.seek_ms(1_000);
        assert!(old_generation < newer_generation && newer_generation < latest_generation);
        assert!(player.needs_playback_preview());
        assert_preview(clip, &wait_for_preview(&mut player)?, 1_000);
        assert_eq!(player.state(), PlaybackState::Paused);
        assert_eq!(player.pts_ms(), 1_000);
        assert!(!player.needs_playback_preview());
    }
    Ok(())
}

#[test]
fn native_background_playback_switches_media_and_recovers_from_invalid_input()
-> Result<(), Box<dyn std::error::Error>> {
    let mut player = PlayerController::new();
    player.enable_background_decode();
    player.open_video(fixture(H264.name));
    assert_preview(H264, &wait_for_preview(&mut player)?, 0);
    player.seek_ms(1_300);
    player.open_video(fixture(HEVC.name));
    assert_preview(HEVC, &wait_for_preview(&mut player)?, 0);
    assert_eq!(player.pts_ms(), 0);

    player.open_video(fixture("invalid.mkv"));
    let Err(error) = wait_for_preview(&mut player) else {
        return Err("无效容器必须停止原生播放".into());
    };
    assert_eq!(player.state(), PlaybackState::Stopped);
    assert_eq!(player.playback_error(), Some(error.as_str()));
    assert!(!player.take_playback_finished(), "解码失败不触发连播");
    assert!(!player.needs_playback_preview());
    assert!(step(&mut player, 100)?.is_none());

    player.open_video(fixture(AV1.name));
    assert_preview(AV1, &wait_for_preview(&mut player)?, 0);
    assert_eq!(player.state(), PlaybackState::Playing);
    assert!(player.playback_error().is_none());

    // 关闭解码仍可能在途的控制器，再以新实例打开同一文件。
    player.seek_ms(1_300);
    drop(player);
    let mut reopened = PlayerController::new();
    reopened.enable_background_decode();
    reopened.open_video(fixture(AV1.name));
    assert_preview(AV1, &wait_for_preview(&mut reopened)?, 0);
    assert_eq!(reopened.pts_ms(), 0);
    Ok(())
}

#[test]
fn native_background_close_cancels_preview_and_can_reopen() -> Result<(), Box<dyn std::error::Error>>
{
    let mut player = PlayerController::new();
    player.enable_background_decode();
    player.open_video(fixture(H264.name));
    assert_preview(H264, &wait_for_preview(&mut player)?, 0);
    player.set_muted(true);
    player.seek_ms(1_300);

    player.close_video();
    assert_eq!(player.state(), PlaybackState::Stopped);
    assert!(!player.take_playback_finished(), "关闭视频不触发连播");
    assert_eq!(player.current_video(), None, "关闭后不再持有旧视频");
    assert_eq!(player.pts_ms(), 0);
    assert!(!player.needs_playback_preview(), "关闭后不再等待旧预览");
    assert_eq!(player.duration_ms(), None, "关闭后已释放旧媒体管线");

    player.open_video(fixture(HEVC.name));
    assert_preview(HEVC, &wait_for_preview(&mut player)?, 0);
    assert!(player.is_muted(), "重新打开媒体仍保留静音偏好");
    Ok(())
}

#[test]
fn native_background_seek_to_duration_end_shows_last_decoded_frame()
-> Result<(), Box<dyn std::error::Error>> {
    let path = fixture(H264.name);
    let mut decoder =
        FfmpegDecoder::open(&path, DemuxRole::Playback, HwAccelPolicy::software_only())?;
    let duration_ms = i64::try_from(
        decoder
            .info()
            .duration
            .ok_or("H.264 fixture must report a duration")?
            .as_millis(),
    )?;
    let mut last_frame_pts = None;
    while let Some(frame) = decoder.next_video_frame()? {
        last_frame_pts = Some(frame.pts.as_millis());
    }
    let last_frame_pts = last_frame_pts.ok_or("H.264 fixture must contain video frames")?;

    let mut player = PlayerController::new();
    player.enable_background_decode();
    player.open_video(path);
    let _ = wait_for_preview(&mut player)?;
    assert_eq!(player.duration_ms(), Some(duration_ms));
    player.toggle_play_pause();
    player.seek_ms(duration_ms.saturating_sub(1));

    let preview = wait_for_preview(&mut player)?;
    assert_preview(H264, &preview, last_frame_pts);
    assert_eq!(player.state(), PlaybackState::Paused);
    assert_eq!(player.pts_ms(), duration_ms - 1);
    assert!(!player.take_playback_finished(), "暂停定位到末帧不触发连播");
    Ok(())
}

#[test]
fn native_background_playback_finishes_once_and_can_replay()
-> Result<(), Box<dyn std::error::Error>> {
    let mut player = PlayerController::new();
    player.enable_background_decode();
    player.open_video(fixture(H264.name));
    assert_preview(H264, &wait_for_preview(&mut player)?, 0);
    let duration_ms = player.duration_ms().ok_or("媒体没有时长")?;

    let deadline = Instant::now() + OPEN_TIMEOUT;
    let mut last_pts = 0;
    while !player.take_playback_finished() {
        // 较大的步长让最后一帧迟到，验证 EOF 仍呈现这帧。
        if let Some(frame) = step(&mut player, 129)? {
            last_pts = frame.pts.as_millis();
        }
        assert!(Instant::now() < deadline, "未收到自然结束事件");
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(last_pts, 1_500, "结束前应呈现实际末帧");
    assert_eq!(player.pts_ms(), duration_ms, "播放进度应到达媒体结尾");
    assert_eq!(player.state(), PlaybackState::Paused);
    assert!(!player.take_playback_finished(), "结束事件只能消费一次");
    let _ = step(&mut player, 129)?;
    assert!(
        !player.take_playback_finished(),
        "暂停末帧不会重复发出结束事件"
    );

    player.toggle_play_pause();
    assert_eq!(player.state(), PlaybackState::Playing);
    assert_preview(H264, &wait_for_preview(&mut player)?, 0);
    assert!(!player.take_playback_finished(), "重播预览不会发出结束事件");
    Ok(())
}

#[test]
fn native_subtitle_tracks_switch_while_paused_without_seeking()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let video = directory.path().join(H264.name);
    std::fs::copy(fixture(H264.name), &video)?;
    std::fs::write(
        video.with_extension("srt"),
        "1\n00:00:00,000 --> 00:00:01,000\nExternal text\n",
    )?;
    std::fs::write(
        video.with_extension("ass"),
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 96\nPlayResY: 64\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:00.00,0:00:01.50,Default,,0,0,0,,ASS\n",
    )?;

    let mut player = PlayerController::new();
    player.enable_background_decode();
    player.open_video(video);
    let combined = wait_for_preview(&mut player)?;
    assert_eq!(
        player.subtitle_tracks(),
        [
            SubtitleTrack::Automatic,
            SubtitleTrack::Live,
            SubtitleTrack::ExternalSrt,
            SubtitleTrack::ExternalAss,
            SubtitleTrack::Off,
        ],
    );
    assert_eq!(player.active_subtitles().len(), 1);
    assert!(player.ass_vertical_bounds().is_some());

    player.toggle_play_pause();
    player.select_subtitle_track(SubtitleTrack::ExternalSrt);
    let plain = wait_for_preview(&mut player)?;
    assert_eq!(plain.pts, combined.pts);
    assert_ne!(plain.rgba, combined.rgba);
    assert_eq!(player.ass_vertical_bounds(), None);
    assert_eq!(player.active_subtitles().len(), 1);

    player.select_subtitle_track(SubtitleTrack::ExternalAss);
    let ass_only = wait_for_preview(&mut player)?;
    assert_eq!(ass_only.rgba, combined.rgba);
    assert!(player.active_subtitles().is_empty());

    player.select_subtitle_track(SubtitleTrack::Off);
    let off = wait_for_preview(&mut player)?;
    assert_eq!(off.rgba, plain.rgba);
    assert!(player.active_subtitles().is_empty());
    assert_eq!(player.state(), PlaybackState::Paused);
    assert_eq!(player.pts_ms(), 0);
    assert!(!player.take_playback_finished());
    Ok(())
}

//! 用户确认导出时固定视频与已应用的完整字幕，文件写入不依赖播放器当前状态。

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use echo_core::SubtitleSegment;

/// 可移交给后台线程的整片双语字幕快照。
#[derive(Clone)]
pub struct FullTranslationExport {
    pub(super) video: PathBuf,
    pub(super) segments: Arc<[SubtitleSegment]>,
}

impl FullTranslationExport {
    /// 同一视频的定位和切轨保留该结果。换片或应用新译文后，旧任务不得更新新页面。
    #[must_use]
    pub fn is_current(&self, player: &crate::PlayerController) -> bool {
        Arc::ptr_eq(&self.segments, &player.full_translation_subtitles)
    }

    /// 在原视频旁无覆盖地发布双语 SRT，返回最终路径。
    ///
    /// # Errors
    /// 视频已被移除、无有效字幕或目标目录无法写入时返回错误。
    pub fn publish(self) -> io::Result<PathBuf> {
        if !self.video.metadata()?.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "原视频不可用"));
        }
        // 正常批处理已按时间排序。其他调用者给出乱序结果时仅重排引用。
        let content = if self.segments.is_sorted_by_key(|line| line.start_ms) {
            echo_core::export_ordered_srt(self.segments.iter(), true)
        } else {
            let mut ordered: Vec<_> = self.segments.iter().collect();
            ordered.sort_by_key(|line| line.start_ms);
            echo_core::export_ordered_srt(ordered, true)
        };
        if content.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "没有可导出的字幕",
            ));
        }
        echo_models::publish_srt_without_replace(&self.video, &content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlayerController;
    use std::fs;

    fn line(start_ms: i64) -> SubtitleSegment {
        SubtitleSegment {
            start_ms,
            end_ms: start_ms + 700,
            source_text: "Good morning.".into(),
            translated_text: Some("早上好。".into()),
            generation: 1,
        }
    }

    #[test]
    fn applied_snapshot_preserves_video_timing_and_existing_files_after_switch() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let video = temp.path().join("片段 1.mp4");
        fs::write(&video, [])?;
        let existing = video.with_extension("srt");
        fs::write(&existing, "原字幕")?;
        let mut player = PlayerController::new();
        player.current_video = Some(video.clone());
        assert!(player.full_translation_export().is_none());
        assert!(
            player.apply_full_translation(
                player.full_translation_epoch(),
                vec![line(3100), line(800)]
            )
        );
        player.subtitle_offset_ms = 2_000;
        let snapshot = player
            .full_translation_export()
            .ok_or_else(|| io::Error::other("缺少完整字幕"))?;
        assert!(snapshot.is_current(&player));
        player.apply_live_settings(None, None, "ja", "zh", true);
        assert!(snapshot.is_current(&player), "偏好变化不会替换已显示的字幕");
        player.close_video();
        assert!(!snapshot.is_current(&player), "不能把导出提示带到下一片");
        assert!(player.full_translation_export().is_none());
        player.current_video = Some(temp.path().join("下一集.mp4"));
        let output = snapshot.publish()?;
        assert_eq!(output, video.with_extension("aoidos.srt"));
        assert_eq!(fs::read_to_string(existing)?, "原字幕");
        let text = fs::read_to_string(&output)?;
        assert!(
            text.starts_with("1\n00:00:00,800 --> 00:00:01,500\n早上好。\nGood morning.\n\n"),
            "{text}"
        );
        assert!(text.contains("2\n00:00:03,100 --> 00:00:03,800"), "{text}");
        assert!(!temp.path().join("下一集.srt").exists());
        Ok(())
    }

    #[test]
    fn replacing_the_translation_for_the_same_media_expires_the_receipt() -> io::Result<()> {
        let mut player = PlayerController::new();
        player.current_video = Some("episode.mkv".into());
        let epoch = player.full_translation_epoch();
        assert!(player.apply_full_translation(epoch, vec![line(0)]));
        let snapshot = player
            .full_translation_export()
            .ok_or_else(|| io::Error::other("缺少完整字幕"))?;
        assert!(player.apply_full_translation(epoch, vec![line(1)]));
        assert!(!snapshot.is_current(&player));
        Ok(())
    }

    #[test]
    fn failed_export_never_creates_an_empty_file() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let video = temp.path().join("missing.mp4");
        let snapshot = |line| FullTranslationExport {
            video: video.clone(),
            segments: Arc::from([line]),
        };
        let Err(missing) = snapshot(line(0)).publish() else {
            panic!("不存在的媒体不应生成字幕");
        };
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        fs::write(&video, [])?;
        let Err(invalid) = snapshot(SubtitleSegment {
            end_ms: 0,
            ..line(0)
        })
        .publish() else {
            panic!("无有效时间区间时不应生成字幕");
        };
        assert_eq!(invalid.kind(), io::ErrorKind::InvalidData);
        assert!(!video.with_extension("srt").exists());
        Ok(())
    }
}

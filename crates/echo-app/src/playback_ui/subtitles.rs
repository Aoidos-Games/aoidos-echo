//! 同一时刻的双语字幕只查一次索引，未变化的行继续使用现有 Slint 模型。

use echo_app::PlayerController;
use slint::{Model as _, ModelRc, SharedString, VecModel};

use crate::ui::EchoMainWindow;

type Lines = ModelRc<SharedString>;

pub(crate) fn sync_subtitles(controller: &PlayerController, window: &EchoMainWindow) {
    let (top, bottom) = controller.ass_vertical_bounds().unwrap_or_default();
    window.set_ass_top(top);
    window.set_ass_bottom(bottom);
    let (primary, secondary) = changed_models(
        controller,
        window.get_subtitle_mode(),
        window.get_primary_subtitle_lines(),
        window.get_secondary_subtitle_lines(),
    );
    if let Some(model) = primary {
        window.set_primary_subtitle_lines(model);
    }
    if let Some(model) = secondary {
        window.set_secondary_subtitle_lines(model);
    }
}

fn changed_models(
    controller: &PlayerController,
    mode: i32,
    primary: Lines,
    secondary: Lines,
) -> (Option<Lines>, Option<Lines>) {
    // 字幕隐藏或当前时刻没有活跃行时，只需清空旧模型。
    let mut active = matches!(mode, 0..=2)
        .then(|| controller.iter_active_subtitles_at(controller.subtitle_offset_ms()))
        .into_iter()
        .flatten()
        .peekable();
    if active.peek().is_none() {
        let clear = |lines: Lines| (lines.row_count() != 0).then(Lines::default);
        return (clear(primary), clear(secondary));
    }
    let mut translations = LineChanges::new(primary);
    let mut originals = LineChanges::new(secondary);
    for cue in active {
        if matches!(mode, 0 | 1)
            && let Some(text) = &cue.translated_text
        {
            translations.push(text);
        }
        if matches!(mode, 0 | 2) {
            originals.push(&cue.source_text);
        }
    }
    (translations.finish(), originals.finish())
}

/// 首次不一致时才复制已匹配的前缀，复用其中的 SharedString。
struct LineChanges {
    current: Lines,
    matched: usize,
    changed: Option<Vec<SharedString>>,
}

impl LineChanges {
    fn new(current: Lines) -> Self {
        Self {
            current,
            matched: 0,
            changed: None,
        }
    }

    fn push(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.changed.is_none()
            && self
                .current
                .row_data(self.matched)
                .is_some_and(|row| row == text)
        {
            self.matched += 1;
            return;
        }
        self.changed
            .get_or_insert_with(|| self.current.iter().take(self.matched).collect())
            .push(text.into());
    }

    fn finish(self) -> Option<Lines> {
        let rows = match self.changed {
            Some(rows) => rows,
            None if self.matched == self.current.row_count() => return None,
            None if self.matched == 0 => return Some(Lines::default()),
            // 仅截短了旧模型，前缀仍相同。
            None => self.current.iter().take(self.matched).collect(),
        };
        Some(ModelRc::new(VecModel::from(rows)))
    }
}

#[cfg(test)]
mod tests {
    use echo_core::SubtitleSegment;

    use super::*;

    fn texts(lines: &Lines) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn overlapping_lines_change_independently_with_display_mode_and_offset() -> Result<(), String> {
        let mut controller = PlayerController::new();
        for (start_ms, end_ms, source, translated) in [
            (0, 500, "a", Some("甲")),
            (0, 100, "b", Some("乙")),
            (0, 100, "c", None),
            (0, 500, "", Some("")),
            (100, 200, "d", Some("丁")),
            (300, 500, "e", None),
            (400, 500, "", Some("戊")),
        ] {
            assert!(controller.push_subtitle(SubtitleSegment {
                start_ms,
                end_ms,
                source_text: source.into(),
                translated_text: translated.map(str::to_owned),
                generation: 1,
            }));
        }
        let (primary, secondary) =
            changed_models(&controller, 0, Lines::default(), Lines::default());
        let primary = primary.ok_or("双语模式应有译文")?;
        let secondary = secondary.ok_or("双语模式应有原文")?;
        assert_eq!(texts(&primary), ["甲", "乙"]);
        assert_eq!(texts(&secondary), ["a", "b", "c"]);

        let display = |mode| changed_models(&controller, mode, primary.clone(), secondary.clone());
        let (p, s) = display(0);
        assert!(p.is_none());
        assert!(s.is_none());
        let (p, s) = display(1);
        assert!(p.is_none());
        assert_eq!(s.ok_or("仅译文时应清空原文")?.row_count(), 0);
        let (p, s) = display(2);
        assert_eq!(p.ok_or("仅原文时应清空译文")?.row_count(), 0);
        assert!(s.is_none());
        let (p, s) = display(3);
        let p = p.ok_or("隐藏时应清空译文")?;
        let s = s.ok_or("隐藏时应清空原文")?;
        assert_eq!(p.row_count(), 0);
        assert_eq!(s.row_count(), 0);
        let (p, s) = changed_models(&controller, 3, p, s);
        assert!(p.is_none());
        assert!(s.is_none());

        controller.set_subtitle_offset_ms(-100);
        let (p, s) = changed_models(&controller, 0, primary, secondary);
        let p = p.ok_or("重叠结束后应替换第二行")?;
        let s = s.ok_or("原文应替换第二行并移除第三行")?;
        assert_eq!(texts(&p), ["甲", "丁"]);
        assert_eq!(texts(&s), ["a", "d"]);
        controller.set_subtitle_offset_ms(-200);
        let (p, s) = changed_models(&controller, 0, p, s);
        let p = p.ok_or("仅保留首行译文")?;
        let s = s.ok_or("仅保留首行原文")?;
        assert_eq!(texts(&p), ["甲"]);
        assert_eq!(texts(&s), ["a"]);

        controller.set_subtitle_offset_ms(-300);
        let (same, s) = changed_models(&controller, 0, p.clone(), s);
        assert!(same.is_none(), "仅有新原文时应复用译文模型");
        let s = s.ok_or("应追加原文")?;
        assert_eq!(texts(&s), ["a", "e"]);
        controller.set_subtitle_offset_ms(-400);
        let (p, same) = changed_models(&controller, 0, p, s);
        assert_eq!(texts(&p.ok_or("应追加译文")?), ["甲", "戊"]);
        assert!(same.is_none(), "仅补上译文时应复用原文模型");
        Ok(())
    }
}

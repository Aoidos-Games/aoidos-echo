//! 桌面播控的界面状态、字幕显示与时间轴呈现。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use echo_app::PlayerController;
use echo_core::{Locale, UiStrings};
use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::ui::{EchoMainWindow, PlaybackLabels, TimelineRange};

pub(crate) fn bind(
    window: &EchoMainWindow,
    controller: &Rc<RefCell<PlayerController>>,
    osd: &Rc<Timer>,
) {
    window.on_format_timeline_time(|seconds| {
        let milliseconds = (f64::from(seconds.max(0.0)) * 1000.0).round() as i64;
        let time = format_hms(milliseconds);
        format!("{time}.{:03}", milliseconds % 1000).into()
    });
    window.on_change_rate({
        let weak = window.as_weak();
        let controller = Rc::clone(controller);
        move |rate| {
            let mut controller = controller.borrow_mut();
            controller.set_playback_rate(rate);
            let rate = controller.playback_rate();
            if let Some(window) = weak.upgrade() {
                window.set_playback_rate(rate);
                window.set_rate_label(format!("{rate:.2}×").into());
            }
        }
    });
    window.on_change_volume({
        let weak = window.as_weak();
        let controller = Rc::clone(controller);
        move |volume| {
            let mut controller = controller.borrow_mut();
            if volume.is_finite() {
                controller.set_volume(volume);
                controller.set_muted(false);
            }
            if let Some(window) = weak.upgrade() {
                window.set_volume(controller.volume());
                window.set_is_muted(controller.is_muted());
            }
        }
    });
    window.on_toggle_mute({
        let weak = window.as_weak();
        let controller = Rc::clone(controller);
        move || {
            let mut controller = controller.borrow_mut();
            let muted = !controller.is_muted();
            controller.set_muted(muted);
            if let Some(window) = weak.upgrade() {
                window.set_is_muted(muted);
            }
        }
    });
    window.on_set_subtitle_mode({
        let weak = window.as_weak();
        let controller = Rc::clone(controller);
        move |mode| {
            if let Some(window) = weak.upgrade() {
                window.set_subtitle_mode(mode.clamp(0, 3));
                sync_subtitles(&controller.borrow(), &window);
            }
        }
    });
    window.on_adjust_subtitle_offset({
        let weak = window.as_weak();
        let controller = Rc::clone(controller);
        move |delta| {
            if let Some(window) = weak.upgrade() {
                let mut controller = controller.borrow_mut();
                let offset = controller
                    .subtitle_offset_ms()
                    .saturating_add(i64::from(delta));
                controller.set_subtitle_offset_ms(offset);
                window
                    .set_subtitle_offset_label(format!("{:+.1} s", offset as f64 / 1000.0).into());
                sync_subtitles(&controller, &window);
            }
        }
    });
    window.on_toggle_subtitle_hover_pause({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                window.set_subtitle_hover_pause(!window.get_subtitle_hover_pause());
            }
        }
    });
    window.on_toggle_subtitle_backdrop({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                window.set_subtitle_backdrop(!window.get_subtitle_backdrop());
            }
        }
    });
    window.on_subtitle_hovered({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade()
                && window.get_subtitle_hover_pause()
                && window.get_is_playing()
                && !window.get_settings_open()
            {
                window.invoke_toggle_play();
            }
        }
    });
    window.on_copy_subtitle({
        let weak = window.as_weak();
        let osd = Rc::clone(osd);
        move |_| {
            if let Some(window) = weak.upgrade() {
                let locale = match window.get_locale_index() {
                    1 => Locale::ZhHans,
                    2 => Locale::ZhHant,
                    _ => Locale::En,
                };
                show_osd(
                    &window,
                    &osd,
                    "copy",
                    &UiStrings::for_locale(locale).playback_copied,
                );
            }
        }
    });
}

pub(crate) fn show_osd(window: &EchoMainWindow, timer: &Timer, icon: &str, text: &str) {
    window.set_osd_icon(icon.into());
    window.set_osd_text(text.into());
    window.set_osd_visible(true);
    let weak = window.as_weak();
    timer.start(
        TimerMode::SingleShot,
        Duration::from_millis(850),
        move || {
            if let Some(window) = weak.upgrade() {
                window.set_osd_visible(false);
            }
        },
    );
}

pub(crate) fn seek_target(target: i64, duration: Option<i64>) -> i64 {
    // 时间轴终点使用媒体范围内的最后一毫秒。
    target.clamp(
        0,
        duration.map_or(i64::MAX, |duration| duration.saturating_sub(1).max(0)),
    )
}

pub(crate) fn clear_media(window: &EchoMainWindow) {
    if window.get_glossary_open() && window.get_glossary_media_scope() {
        window.invoke_dismiss_glossary();
    }
    window.set_video_frame(slint::Image::default());
    window.set_duration_seconds(0.0);
    window.set_position_seconds(0.0);
    window.set_current_time_label("00:00:00".into());
    window.set_duration_label("".into());
    window.set_timeline_ranges(ModelRc::default());
    window.set_primary_subtitle_lines(ModelRc::default());
    window.set_secondary_subtitle_lines(ModelRc::default());
    window.set_subtitle_offset_label("+0.0 s".into());
    window.set_ass_top(0.0);
    window.set_ass_bottom(0.0);
    window.set_osd_visible(false);
    window.invoke_dismiss_playback_popup();
}

pub(crate) fn sync_position(controller: &PlayerController, window: &EchoMainWindow) {
    let duration = controller.duration_ms();
    window.set_duration_seconds(duration.unwrap_or_default() as f32 / 1000.0);
    window.set_duration_label(duration.map(format_hms).unwrap_or_default().into());
    window.set_position_seconds(controller.pts_ms() as f32 / 1000.0);
    window.set_current_time_label(format_hms(controller.pts_ms()).into());
}

fn format_hms(ms: i64) -> String {
    let total_secs = ms.max(0) / 1_000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3_600;
    format!("{hours:02}:{mins:02}:{secs:02}")
}

pub(crate) fn sync_subtitles(controller: &PlayerController, window: &EchoMainWindow) {
    let (top, bottom) = controller.ass_vertical_bounds().unwrap_or_default();
    window.set_ass_top(top);
    window.set_ass_bottom(bottom);
    let mode = window.get_subtitle_mode();
    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    if mode != 3 {
        for segment in controller.active_subtitles_at(controller.subtitle_offset_ms()) {
            if matches!(mode, 0 | 1)
                && let Some(translation) = segment
                    .translated_text
                    .as_deref()
                    .filter(|text| !text.is_empty())
            {
                primary.push(translation);
            }
            if matches!(mode, 0 | 2) && !segment.source_text.is_empty() {
                secondary.push(segment.source_text.as_str());
            }
        }
    }
    if !subtitle_lines_match(&window.get_primary_subtitle_lines(), &primary) {
        window.set_primary_subtitle_lines(subtitle_model(primary));
    }
    if !subtitle_lines_match(&window.get_secondary_subtitle_lines(), &secondary) {
        window.set_secondary_subtitle_lines(subtitle_model(secondary));
    }
}

fn subtitle_lines_match(model: &ModelRc<SharedString>, lines: &[&str]) -> bool {
    model.row_count() == lines.len()
        && model
            .iter()
            .zip(lines)
            .all(|(row, line)| row.as_str() == *line)
}

fn subtitle_model(lines: Vec<&str>) -> ModelRc<SharedString> {
    let rows: Vec<_> = lines.into_iter().map(SharedString::from).collect();
    ModelRc::new(VecModel::from(rows))
}

#[derive(Default)]
pub(crate) struct Timeline {
    last_refresh: Option<Instant>,
    displayed: Vec<TimelineRange>,
}

impl Timeline {
    pub(crate) fn refresh(&mut self, controller: &PlayerController, window: &EchoMainWindow) {
        let now = Instant::now();
        if self
            .last_refresh
            .is_some_and(|last| now - last < Duration::from_millis(250))
        {
            return;
        }
        self.last_refresh = Some(now);
        let Some(duration) = controller.duration_ms().filter(|duration| *duration > 0) else {
            return;
        };
        let mut ranges = Vec::new();
        let mut append = |(start, end), kind| {
            let fraction = |value: i64| (value as f64 / duration as f64).clamp(0.0, 1.0) as f32;
            let start = fraction(start);
            let end = fraction(end);
            if end > start {
                ranges.push(TimelineRange { start, end, kind });
            }
        };
        for range in controller.timeline_ranges() {
            append(*range, 0);
        }
        let [recognition, translation] = controller.timeline_work();
        if let Some(range) = recognition {
            append(range, 1);
        }
        if let Some(range) = translation {
            append(range, 2);
        }
        if ranges != self.displayed {
            window.set_timeline_ranges(ModelRc::new(VecModel::from(ranges.clone())));
            self.displayed = ranges;
        }
    }
}

pub(crate) fn apply_labels(window: &EchoMainWindow, labels: &UiStrings) {
    window.set_playback_labels(PlaybackLabels {
        volume: labels.playback_volume.as_str().into(),
        captions: labels.playback_captions.as_str().into(),
        bilingual: labels.playback_bilingual.as_str().into(),
        translation_only: labels.playback_translation_only.as_str().into(),
        original_only: labels.playback_original_only.as_str().into(),
        hidden: labels.playback_hidden.as_str().into(),
        offset_back: labels.playback_offset_back.as_str().into(),
        offset_forward: labels.playback_offset_forward.as_str().into(),
        hover_pause: labels.playback_hover_pause.as_str().into(),
        backdrop: labels.playback_backdrop.as_str().into(),
        copy: labels.playback_copy.as_str().into(),
        seek: labels.playback_seek.as_str().into(),
        subtitle_progress: labels.playback_subtitle_progress.as_str().into(),
        cached: labels.playback_cached.as_str().into(),
        recognizing: labels.playback_recognizing.as_str().into(),
        translating: labels.playback_translating.as_str().into(),
    });
}

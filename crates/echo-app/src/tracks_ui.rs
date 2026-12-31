//! 将当前媒体的字幕来源和解码状态呈现给设置中的轨道页。

mod export;

pub(crate) use export::Export;

use std::cell::RefCell;
use std::rc::Rc;

use aoidos_media::HwAccelBackend;
use echo_app::{PlayerController, SubtitleTrack};
use echo_core::UiStrings;
use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, VecModel};

use crate::playback_ui;
use crate::ui::{EchoMainWindow, TracksLabels};

pub(crate) fn bind(window: &EchoMainWindow, controller: &Rc<RefCell<PlayerController>>) {
    {
        let weak = window.as_weak();
        let controller = Rc::clone(controller);
        window.on_refresh_tracks(move || {
            if let Some(window) = weak.upgrade() {
                refresh(&window, &controller.borrow());
            }
        });
    }
    {
        let weak = window.as_weak();
        let controller = Rc::clone(controller);
        window.on_select_subtitle_track(move |index| {
            let mut controller = controller.borrow_mut();
            if let Some(window) = weak.upgrade()
                && let Ok(index) = usize::try_from(index)
                && let Some(&track) = controller.subtitle_tracks().get(index)
            {
                controller.select_subtitle_track(track);
                playback_ui::sync_subtitles(&controller, &window);
                refresh(&window, &controller);
            }
        });
    }
}

pub(crate) fn refresh(window: &EchoMainWindow, controller: &PlayerController) {
    let labels = window.get_tracks_labels();
    let tracks = controller.subtitle_tracks();
    window.set_export_available(tracks.contains(&SubtitleTrack::FullTranslation));
    let names: Vec<SharedString> = tracks
        .iter()
        .map(|track| match track {
            SubtitleTrack::Automatic => labels.automatic.clone(),
            SubtitleTrack::Live => labels.live.clone(),
            SubtitleTrack::FullTranslation => labels.full_translation.clone(),
            SubtitleTrack::ExternalSrt => labels.srt.clone(),
            SubtitleTrack::ExternalAss => labels.ass.clone(),
            SubtitleTrack::Off => labels.off.clone(),
        })
        .collect();
    if !window
        .get_subtitle_tracks()
        .iter()
        .eq(names.iter().cloned())
    {
        window.set_subtitle_tracks(ModelRc::new(VecModel::from(names)));
    }
    let selected = tracks
        .iter()
        .position(|track| *track == controller.subtitle_track());
    window.set_selected_subtitle_track(selected.map_or(-1, |index| index as i32));
    window.set_recognition_audio(
        controller
            .recognition_audio()
            .map_or(labels.no_audio, |track| {
                let summary = format!(
                    "#{} · {} · {} Hz / {} ch",
                    track.stream_index, track.codec_name, track.sample_rate, track.channels
                );
                match &track.language {
                    Some(language) => format!("{summary} · {language}").into(),
                    None => summary.into(),
                }
            }),
    );
    window.set_decoder_backend(match controller.active_backend() {
        HwAccelBackend::D3d11Va => "D3D11VA".into(),
        HwAccelBackend::VaApi => "VA-API".into(),
        HwAccelBackend::VulkanVideo => "Vulkan Video".into(),
        HwAccelBackend::VideoToolbox => "VideoToolbox".into(),
        HwAccelBackend::Software => labels.software,
    });
    let [asr, llm] = controller.inference_backends();
    window.set_ai_backends(if asr.is_none() && llm.is_none() {
        labels.inactive
    } else {
        format!(
            "ASR {} · LLM {}",
            asr.as_deref().unwrap_or(labels.inactive.as_str()),
            llm.as_deref().unwrap_or(labels.inactive.as_str()),
        )
        .into()
    });
}

pub(crate) fn set_labels(window: &EchoMainWindow, labels: &UiStrings) {
    window.set_tracks_labels(TracksLabels {
        title: labels.tracks_title.as_str().into(),
        audio: labels.tracks_audio.as_str().into(),
        subtitles: labels.tracks_subtitles.as_str().into(),
        decoder: labels.tracks_decode.as_str().into(),
        ai: labels.tracks_ai.as_str().into(),
        automatic: labels.tracks_auto.as_str().into(),
        live: labels.tracks_live.as_str().into(),
        srt: labels.tracks_srt.as_str().into(),
        ass: labels.tracks_ass.as_str().into(),
        off: labels.tracks_off.as_str().into(),
        no_audio: labels.tracks_no_audio.as_str().into(),
        software: labels.tracks_software.as_str().into(),
        inactive: labels.tracks_inactive.as_str().into(),
        full_translation: labels.tracks_full_translation.as_str().into(),
        export_srt: labels.tracks_export_srt.as_str().into(),
        export_hint: labels.tracks_export_hint.as_str().into(),
        export_busy: labels.tracks_export_busy.as_str().into(),
        export_waiting: labels.tracks_export_waiting.as_str().into(),
        export_saved: labels.tracks_export_saved.as_str().into(),
        export_failed: labels.tracks_export_failed.as_str().into(),
    });
}

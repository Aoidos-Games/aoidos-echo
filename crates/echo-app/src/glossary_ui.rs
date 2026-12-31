//! 将术语表抽屉的草稿、筛选与文件对话框接入本地术语表。

use std::cell::RefCell;
use std::rc::Rc;

use echo_app::PlayerController;
use echo_core::{Locale, UiStrings};
use slint::winit_030::WinitWindowAccessor as _;
use slint::{ComponentHandle as _, ModelRc, VecModel};

use crate::glossary::{GlossaryStore, paths};
use crate::ui::{DesktopDialog, EchoMainWindow, GlossaryLabels, GlossaryRow};

pub(crate) fn bind(window: &EchoMainWindow, controller: &Rc<RefCell<PlayerController>>) {
    let store = Rc::new(RefCell::new(GlossaryStore::load_at(None)));
    let scopes = Rc::new(RefCell::new(paths(None)));
    {
        let weak = window.as_weak();
        let controller = Rc::clone(controller);
        let scopes = Rc::clone(&scopes);
        window.on_open_glossary(move || {
            if let Some(window) = weak.upgrade()
                && !window.get_glossary_busy()
            {
                let controller = controller.borrow();
                let media = controller
                    .current_video()
                    .filter(|_| window.get_has_media());
                scopes.replace(paths(media.map(std::path::PathBuf::as_path)));
                window.set_glossary_media_scope(media.is_some());
                window.invoke_select_glossary_scope(0);
                window.set_dialog(DesktopDialog::Glossary);
            }
        });
    }
    {
        let weak = window.as_weak();
        let store = Rc::clone(&store);
        window.on_select_glossary_scope(move |scope| {
            if let Some(window) = weak.upgrade()
                && let Ok(index) = usize::try_from(scope)
                && let Some(path) = scopes.borrow().get(index)
            {
                let mut store = store.borrow_mut();
                *store = GlossaryStore::load_at(path.clone());
                window.set_glossary_scope(scope);
                window.set_glossary_search_text("".into());
                window.set_glossary_message("".into());
                set_draft(&window, "", "");
                if let Some(error) = store.load_error() {
                    report(&window, Err(error.to_owned()), "");
                }
                refresh_rows(&window, &store);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_dismiss_glossary(move || {
            if let Some(window) = weak.upgrade()
                && window.get_glossary_open()
            {
                window.set_dialog(DesktopDialog::None);
            }
        });
    }
    {
        let weak = window.as_weak();
        let store = Rc::clone(&store);
        window.on_search_glossary(move |_| {
            if let Some(window) = weak.upgrade() {
                refresh_rows(&window, &store.borrow());
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_new_glossary_entry(move || {
            if let Some(window) = weak.upgrade() {
                set_draft(&window, "", "");
                window.set_glossary_message("".into());
            }
        });
    }
    {
        let weak = window.as_weak();
        let store = Rc::clone(&store);
        window.on_select_glossary_source(move |source| {
            if let Some(window) = weak.upgrade()
                && let Some(translation) = store.borrow().terms().get(source.as_str())
            {
                set_draft(&window, source.as_str(), translation);
                window.set_glossary_message("".into());
            }
        });
    }
    {
        let weak = window.as_weak();
        let store = Rc::clone(&store);
        window.on_save_glossary_entry(move |original, source, translation| {
            if let Some(window) = weak.upgrade() {
                let mut store = store.borrow_mut();
                let result = store.save_term(
                    (!original.is_empty()).then_some(original.as_str()),
                    source.trim(),
                    translation.trim(),
                );
                if result.is_ok() {
                    set_draft(&window, source.trim(), translation.trim());
                    refresh_rows(&window, &store);
                }
                report(&window, result, strings(&window).glossary_saved.as_str());
            }
        });
    }
    {
        let weak = window.as_weak();
        let store = Rc::clone(&store);
        window.on_remove_glossary_entry(move |source| {
            if let Some(window) = weak.upgrade() {
                let mut store = store.borrow_mut();
                let result = store.remove_term(source.as_str());
                if result.is_ok() {
                    set_draft(&window, "", "");
                    refresh_rows(&window, &store);
                }
                report(&window, result, strings(&window).glossary_removed.as_str());
            }
        });
    }
    window.on_import_glossary(file_dialog(window, &store, true));
    window.on_export_glossary(file_dialog(window, &store, false));
}

fn set_draft(window: &EchoMainWindow, source: &str, translation: &str) {
    window.set_glossary_selected_source(source.into());
    window.set_glossary_source_text(source.into());
    window.set_glossary_translation_text(translation.into());
}

fn refresh_rows(window: &EchoMainWindow, store: &GlossaryStore) {
    let query = window.get_glossary_search_text().trim().to_lowercase();
    let rows: Vec<_> = store
        .terms()
        .iter()
        .filter(|(source, target)| {
            query.is_empty()
                || source.to_lowercase().contains(&query)
                || target.to_lowercase().contains(&query)
        })
        .map(|(source, target)| GlossaryRow {
            source: source.as_str().into(),
            translation: target.as_str().into(),
        })
        .collect();
    window.set_glossary_rows(ModelRc::new(VecModel::from(rows)));
}

fn file_dialog(
    window: &EchoMainWindow,
    store: &Rc<RefCell<GlossaryStore>>,
    import: bool,
) -> impl Fn() + 'static {
    let weak = window.as_weak();
    let store = Rc::clone(store);
    move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if window.get_glossary_busy() {
            return;
        }
        let labels = strings(&window);
        let dialog = rfd::AsyncFileDialog::new()
            .add_filter("JSON", &["json"])
            .set_title(if import {
                labels.glossary_import.as_str()
            } else {
                labels.glossary_export.as_str()
            });
        let dialog = if import {
            dialog
        } else {
            dialog.set_file_name("glossary.json")
        };
        let dialog = window
            .window()
            .with_winit_window(|native| dialog.clone().set_parent(native))
            .unwrap_or(dialog);

        window.set_glossary_busy(true);
        let weak = window.as_weak();
        let store = Rc::clone(&store);
        if let Err(error) = slint::spawn_local(async move {
            let file = if import {
                dialog.pick_file().await
            } else {
                dialog.save_file().await
            };
            if let Some(window) = weak.upgrade() {
                window.set_glossary_busy(false);
                if let Some(file) = file {
                    let mut store = store.borrow_mut();
                    let labels = strings(&window);
                    if import {
                        let result = store.import(file.path());
                        if result.is_ok() {
                            set_draft(&window, "", "");
                            refresh_rows(&window, &store);
                        }
                        report(&window, result, labels.glossary_imported.as_str());
                    } else {
                        report(
                            &window,
                            store.export(file.path()),
                            labels.glossary_exported.as_str(),
                        );
                    }
                }
            }
        }) {
            window.set_glossary_busy(false);
            report(&window, Err(error.to_string()), "");
        }
    }
}

fn strings(window: &EchoMainWindow) -> &'static UiStrings {
    UiStrings::shared(
        Locale::all()
            .get(window.get_locale_index() as usize)
            .copied()
            .unwrap_or(Locale::En),
    )
}

fn report(window: &EchoMainWindow, result: Result<(), String>, success: &str) {
    window.set_glossary_message_is_error(result.is_err());
    let message = match result {
        Ok(()) => success.into(),
        Err(error) => {
            eprintln!("术语表操作失败：{error}");
            format!("{} {error}", strings(window).glossary_failed).into()
        }
    };
    window.set_glossary_message(message);
}

pub(crate) fn set_labels(window: &EchoMainWindow, labels: &UiStrings) {
    let usage = if std::env::var_os("AOIDOS_GLOSSARY").is_some() {
        format!("{} {}", labels.glossary_usage, labels.glossary_env_override).into()
    } else {
        labels.glossary_usage.as_str().into()
    };
    window.set_glossary_labels(GlossaryLabels {
        title: labels.glossary_title.as_str().into(),
        new_entry: labels.glossary_new_entry.as_str().into(),
        source: labels.glossary_source.as_str().into(),
        translation: labels.glossary_translation.as_str().into(),
        search: labels.glossary_search.as_str().into(),
        global: labels.glossary_global.as_str().into(),
        series: labels.glossary_series.as_str().into(),
        video: labels.glossary_video.as_str().into(),
        empty: labels.glossary_empty.as_str().into(),
        save: labels.glossary_save.as_str().into(),
        remove: labels.glossary_remove.as_str().into(),
        import_label: labels.glossary_import.as_str().into(),
        export_label: labels.glossary_export.as_str().into(),
        close: labels.glossary_close.as_str().into(),
        usage,
    });
}

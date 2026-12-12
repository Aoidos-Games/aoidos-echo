//! 桌面播放列表的交互与视图映射。

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use echo_core::UiStrings;
use slint::{ComponentHandle as _, ModelRc, VecModel};

use crate::{playlist::Playlist, ui};

pub(crate) fn bind(
    window: &ui::EchoMainWindow,
    playlist: &Rc<RefCell<Playlist>>,
    selection: &Rc<RefCell<Option<PathBuf>>>,
) {
    {
        let weak = window.as_weak();
        let playlist = Rc::clone(playlist);
        let selection = Rc::clone(selection);
        window.on_open_playlist(move || {
            if let Some(window) = weak.upgrade() {
                prune_missing(&window, &playlist, &selection);
                window.set_dialog(ui::DesktopDialog::Playlist);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_dismiss_playlist(move || {
            if let Some(window) = weak.upgrade()
                && window.get_playlist_open()
            {
                window.set_dialog(ui::DesktopDialog::None);
            }
        });
    }
    {
        let selection = Rc::clone(selection);
        let playlist = Rc::clone(playlist);
        window.on_play_playlist_index(move |index| {
            if let Ok(index) = usize::try_from(index)
                && let Some(path) = playlist.borrow().entries().get(index)
            {
                selection.replace(Some(path.clone()));
            }
        });
    }
    {
        let selection = Rc::clone(selection);
        let playlist = Rc::clone(playlist);
        window.on_play_playlist_neighbor(move |next| {
            if let Some(path) = neighbor_path(&playlist.borrow(), next) {
                selection.replace(Some(path));
            }
        });
    }
    {
        let weak = window.as_weak();
        let selection = Rc::clone(selection);
        let playlist = Rc::clone(playlist);
        window.on_remove_playlist_index(move |index| {
            if let Ok(index) = usize::try_from(index)
                && let Some(window) = weak.upgrade()
            {
                let mut playlist = playlist.borrow_mut();
                let removes_pending = playlist
                    .entries()
                    .get(index)
                    .is_some_and(|path| selection.borrow().as_ref() == Some(path));
                if removes_pending {
                    selection.replace(None);
                }
                if let Some(was_current) = playlist.remove(index) {
                    if was_current {
                        let next = playlist.entries().get(index).cloned();
                        let has_next = next.as_ref().is_some_and(|path| path.is_file());
                        drop(playlist);
                        window.invoke_close_media(!has_next);
                        selection.replace(next);
                        return;
                    }
                    refresh_rows(&window, &playlist);
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let playlist = Rc::clone(playlist);
        window.on_move_playlist_index(move |from, to| {
            if let (Ok(from), Ok(to), Some(window)) =
                (usize::try_from(from), usize::try_from(to), weak.upgrade())
            {
                let mut playlist = playlist.borrow_mut();
                if playlist.move_entry(from, to) {
                    refresh_rows(&window, &playlist);
                }
            }
        });
    }
    refresh_rows(window, &playlist.borrow());
}

pub(crate) fn neighbor_path(playlist: &Playlist, next: bool) -> Option<PathBuf> {
    let index = playlist.neighbor(next)?;
    playlist.entries().get(index).cloned()
}

pub(crate) fn append_files(
    window: &ui::EchoMainWindow,
    playlist: &RefCell<Playlist>,
    selection: &RefCell<Option<PathBuf>>,
    paths: impl IntoIterator<Item = PathBuf>,
) {
    let mut playlist = playlist.borrow_mut();
    let paths = paths
        .into_iter()
        .filter_map(|path| std::path::absolute(path).ok())
        .filter(|path| path.is_file());
    if let Some(index) = playlist.append(paths) {
        if playlist.current().is_none() && selection.borrow().is_none() {
            selection.replace(playlist.entries().get(index).cloned());
        }
        refresh_rows(window, &playlist);
    }
}

pub(crate) fn prune_missing(
    window: &ui::EchoMainWindow,
    playlist: &RefCell<Playlist>,
    selection: &RefCell<Option<PathBuf>>,
) {
    let mut playlist = playlist.borrow_mut();
    let current = playlist.current();
    let successor = current
        .filter(|&index| !playlist.entries()[index].is_file())
        .and_then(|index| {
            playlist.entries()[index + 1..]
                .iter()
                .find(|path| path.is_file())
                .cloned()
        });
    if playlist.prune_missing() {
        if current.is_some() && playlist.current().is_none() {
            let request = selection.borrow_mut().take().or(successor);
            drop(playlist);
            window.invoke_close_media(request.is_none());
            selection.replace(request);
        } else {
            refresh_rows(window, &playlist);
        }
    }
}

pub(crate) fn refresh_rows(window: &ui::EchoMainWindow, playlist: &Playlist) {
    let current = playlist.current();
    let rows: Vec<_> = playlist
        .entries()
        .iter()
        .enumerate()
        .map(|(index, path)| ui::PlaylistRow {
            title: super::media_name(path),
            detail: path.to_string_lossy().as_ref().into(),
            active: current == Some(index),
        })
        .collect();
    window.set_playlist_rows(ModelRc::new(VecModel::from(rows)));
    window.set_playlist_has_previous(playlist.neighbor(false).is_some());
    window.set_playlist_has_next(playlist.neighbor(true).is_some());
}

pub(crate) fn set_labels(window: &ui::EchoMainWindow, strings: &UiStrings) {
    window.set_playlist_labels(ui::PlaylistLabels {
        title: strings.playlist_title.as_str().into(),
        add: strings.playlist_add.as_str().into(),
        empty: strings.playlist_empty.as_str().into(),
        close: strings.playlist_close.as_str().into(),
        remove: strings.playlist_remove.as_str().into(),
        up: strings.playlist_up.as_str().into(),
        down: strings.playlist_down.as_str().into(),
        previous: strings.playlist_previous.as_str().into(),
        next: strings.playlist_next.as_str().into(),
    });
}

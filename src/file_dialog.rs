//! Choosing files and folders in the desktop's own dialog.
//!
//! On Linux that is the one of the XDG portal. FLTK's chooser, which prefers zenity's GTK window whatever the
//! desktop, is used only where no portal answers, and on macOS and Windows, where it is the native one.

use fltk::dialog::{FileDialogType, NativeFileChooser};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
enum Kind<'a> {
    File,
    Files,
    Folder,
    Save(&'a str),
}

pub fn pick_file(title: &str) -> Option<PathBuf> {
    choose(title, Kind::File, None).pop()
}

pub fn pick_files(title: &str, start: Option<&Path>) -> Vec<PathBuf> {
    choose(title, Kind::Files, start)
}

pub fn pick_folder(title: &str, start: Option<&Path>) -> Option<PathBuf> {
    choose(title, Kind::Folder, start).pop()
}

pub fn save_file(title: &str, start: &Path, name: &str) -> Option<PathBuf> {
    choose(title, Kind::Save(name), Some(start)).pop()
}

fn choose(title: &str, kind: Kind, start: Option<&Path>) -> Vec<PathBuf> {
    let start = start.filter(|p| p.is_dir());
    #[cfg(not(any(windows, target_os = "macos")))]
    if let Ok(paths) = through_portal(title, kind, start) {
        return paths;
    }
    let mut chooser = NativeFileChooser::new(match kind {
        Kind::File => FileDialogType::BrowseFile,
        Kind::Files => FileDialogType::BrowseMultiFile,
        Kind::Folder => FileDialogType::BrowseDir,
        Kind::Save(_) => FileDialogType::BrowseSaveFile,
    });
    chooser.set_title(title);
    if let Some(dir) = start {
        let _ = chooser.set_directory(&dir);
    }
    if let Kind::Save(name) = kind {
        chooser.set_preset_file(name);
    }
    chooser.show();
    let mut paths = if kind == Kind::Files {
        chooser.filenames()
    } else {
        vec![chooser.filename()]
    };
    paths.retain(|p| !p.as_os_str().is_empty());
    paths
}

/// Waits for the dialog on a thread, while the windows here keep drawing but take no input.
#[cfg(not(any(windows, target_os = "macos")))]
fn through_portal(title: &str, kind: Kind, start: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    use crate::platform::portal;
    use fltk::{app, enums::Event};

    fn no_input(ev: Event, win: app::WindowPtr) -> bool {
        match ev {
            Event::Push
            | Event::Drag
            | Event::Released
            | Event::KeyDown
            | Event::KeyUp
            | Event::Shortcut
            | Event::MouseWheel
            | Event::Close
            | Event::DndEnter
            | Event::DndDrag
            | Event::DndRelease
            | Event::Paste => false,
            // SAFETY: FLTK's own pointer, passed on unchanged.
            _ => unsafe { app::handle_raw(ev, win) },
        }
    }
    fn all_input(ev: Event, win: app::WindowPtr) -> bool {
        // SAFETY: as above. This is what FLTK does when no handler is set.
        unsafe { app::handle_raw(ev, win) }
    }

    let req = portal::Request {
        title: title.into(),
        folder: kind == Kind::Folder,
        multiple: kind == Kind::Files,
        save_as: match kind {
            Kind::Save(name) => Some(name.into()),
            _ => None,
        },
        start: start.map(Path::to_path_buf),
    };
    let job = std::thread::spawn(move || {
        let answer = portal::choose(&req);
        app::awake();
        answer
    });
    // SAFETY: the handlers keep no window pointer.
    unsafe { app::event_dispatch(no_input) };
    while !job.is_finished() {
        app::wait_for(0.1).ok();
    }
    unsafe { app::event_dispatch(all_input) };
    job.join().map_err(|_| "the file dialog failed")?
}

//! Shell services: known folders and the file picker.

use std::path::PathBuf;

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Downloads, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
    FileOpenDialog, IFileOpenDialog, KF_FLAG_DEFAULT, SHGetKnownFolderPath, SIGDN_FILESYSPATH,
};
use windows::core::{HSTRING, PWSTR};

/// Copies a string allocated by the shell and frees it.
///
/// # Safety
/// `text` must be a NUL-terminated UTF-16 string allocated with
/// `CoTaskMemAlloc`, or null. It must not be used afterwards.
unsafe fn take_shell_string(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    unsafe {
        let copy = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast_const().cast()));
        copy
    }
}

/// The download folder of the user this process runs as.
pub fn downloads_dir() -> Option<PathBuf> {
    downloads_dir_with_token(None)
}

pub(crate) fn downloads_dir_with_token(
    token: Option<windows::Win32::Foundation::HANDLE>,
) -> Option<PathBuf> {
    // SAFETY: the folder id is a live constant; the returned string is
    // freed by `take_shell_string`.
    let path = unsafe {
        let text = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, token).ok()?;
        take_shell_string(text)?
    };
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Balances a successful `CoInitializeEx` on this thread.
struct ComApartment(bool);

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: this thread initialised COM in `pick_files`.
            unsafe { CoUninitialize() };
        }
    }
}

/// Shows the standard "Open" dialog for choosing one or more files and
/// returns their paths. Empty when the user cancelled or the dialog could
/// not be shown.
///
/// Blocks until the dialog is closed, so call it on a thread of its own.
pub fn pick_files(title: &str) -> Vec<PathBuf> {
    // SAFETY: plain COM calls on interfaces obtained here; every returned
    // string is freed by `take_shell_string`.
    unsafe {
        // The dialog needs a single-threaded apartment.
        let _apartment = ComApartment(CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok());
        let Ok(dialog) =
            CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
        else {
            return Vec::new();
        };
        let _ = dialog.SetTitle(&HSTRING::from(title));
        let _ = dialog.SetOptions(FOS_ALLOWMULTISELECT | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        // An error here is the user pressing Cancel.
        if dialog.Show(None).is_err() {
            return Vec::new();
        }
        let Ok(items) = dialog.GetResults() else {
            return Vec::new();
        };
        let count = items.GetCount().unwrap_or(0);
        (0..count)
            .filter_map(|index| {
                let item = items.GetItemAt(index).ok()?;
                let text = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                take_shell_string(text).map(PathBuf::from)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_download_folder_exists() {
        let dir = downloads_dir().expect("a download folder");
        assert!(dir.is_absolute(), "{}", dir.display());
        assert!(dir.is_dir(), "{}", dir.display());
    }
}

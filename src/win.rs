//! The few places that talk to Windows directly.
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use tao::platform::windows::WindowExtWindows;
use tao::window::Window;
use windows::core::{w, Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, MoveFileW};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Downloads, IShellLinkW, SHGetKnownFolderPath, ShellExecuteW, ShellLink, KNOWN_FOLDER_FLAG,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindow, HWND_NOTOPMOST,
    HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNA, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
};

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub fn downloads_dir() -> PathBuf {
    known_dir(&FOLDERID_Downloads, "Downloads")
}

pub fn desktop_dir() -> PathBuf {
    known_dir(&FOLDERID_Desktop, "Desktop")
}

/// Where the user has moved the folder to, or else its usual place.
fn known_dir(id: &GUID, usual: &str) -> PathBuf {
    let known = unsafe {
        SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok().and_then(|raw| {
            let path = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0 as *const _));
            path
        })
    };
    known.map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join(usual)
    })
}

/// Windows shows a shortcut by its name alone, without the `.lnk`. One of the same or the old
/// name is replaced.
pub fn create_shortcut(exe: &Path, folder: &Path, name: &str, old_name: &str) -> anyhow::Result<()> {
    let file = folder.join(format!("{name}.lnk"));
    unsafe {
        let started = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let saved = (|| {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(exe))?;
            if let Some(home) = exe.parent() {
                link.SetWorkingDirectory(&HSTRING::from(home))?;
            }
            link.cast::<IPersistFile>()?.Save(&HSTRING::from(file.as_path()), true)
        })();
        if started {
            CoUninitialize();
        }
        saved?;
    }
    // A replaced file keeps its old capital letters otherwise.
    std::fs::rename(&file, &file)?;
    let _ = std::fs::remove_file(folder.join(format!("{old_name}.lnk")));
    Ok(())
}

/// Moves a file, and fails with `AlreadyExists` instead of replacing one.
pub fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from), wide(to));
    unsafe { MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }
        .map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xffff))
}

pub fn free_space(folder: &Path) -> Option<u64> {
    let folder = wide(folder);
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(folder.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// WebView2 can't keep its files on a network drive, so there it uses the PC's own disk.
pub fn browser_dir(data: &Path) -> PathBuf {
    let root: PathBuf = data.components().take(2).collect();
    let remote = unsafe { GetDriveTypeW(PCWSTR(wide(&root).as_ptr())) } == 4;
    match std::env::var_os("LOCALAPPDATA").filter(|_| remote || data.to_string_lossy().starts_with(r"\\")) {
        Some(local) => PathBuf::from(local).join("NearQShare"),
        None => data.to_owned(),
    }
}

pub fn open_folder(folder: &Path) {
    let folder = wide(folder);
    unsafe {
        ShellExecuteW(None, w!("explore"), PCWSTR(folder.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

/// Two copies with separate `NEARQSHARE_DATA` folders don't count as the same program.
pub fn instance_name() -> String {
    let data: String = std::env::var("NEARQSHARE_DATA")
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    format!("NearQShare.{data}")
}

/// True for the first copy of the program. It counts as running until its process ends.
pub fn first_instance() -> bool {
    let name = HSTRING::from(format!("Local\\{}", instance_name()));
    unsafe {
        let held = CreateMutexW(None, false, &name);
        let taken = held.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS;
        std::mem::forget(held);
        !taken
    }
}

pub fn hide(window: &Window) {
    unsafe {
        let _ = ShowWindow(HWND(window.hwnd() as _), SW_HIDE);
    }
}

/// Brings a hidden window back on top, with the keyboard only if `focus`.
pub fn show(window: &Window, focus: bool) {
    let hwnd = HWND(window.hwnd() as _);
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    unsafe {
        // It may have been minimized on its way to the tray.
        let how = match (IsIconic(hwnd).as_bool(), focus) {
            (true, true) => SW_RESTORE,
            (true, false) => SW_SHOWNOACTIVATE,
            (false, true) => SW_SHOW,
            (false, false) => SW_SHOWNA,
        };
        let _ = ShowWindow(hwnd, how);
        // Up to the top and then no longer pinned there. Without the keyboard there is no other way.
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        if focus {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Brings up the window of the copy that is already running.
pub fn show_window(title: &str) {
    unsafe {
        if let Ok(window) = FindWindowW(None, &HSTRING::from(title)) {
            if IsIconic(window).as_bool() {
                let _ = ShowWindow(window, SW_RESTORE);
            } else if !IsWindowVisible(window).as_bool() {
                let _ = ShowWindow(window, SW_SHOW);
            }
            let _ = SetForegroundWindow(window);
        }
    }
}

pub fn set_clipboard(text: &str) -> windows::core::Result<()> {
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        OpenClipboard(None)?;
        let result = (|| {
            EmptyClipboard()?;
            let memory = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2)?;
            let target = GlobalLock(memory).cast::<u16>();
            if target.is_null() {
                return Err(windows::core::Error::from_thread());
            }
            target.copy_from_nonoverlapping(text.as_ptr(), text.len());
            let _ = GlobalUnlock(memory);
            // From here on the memory belongs to Windows. 13 is CF_UNICODETEXT.
            SetClipboardData(13, Some(HANDLE(memory.0)))?;
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::STGM_READ;

    #[test]
    fn a_shortcut_has_exactly_the_name_asked_for() {
        let dir = crate::files::test_dir();
        for old in ["nearqshare.lnk", "NearWave.lnk"] {
            std::fs::write(dir.join(old), b"an older one").unwrap();
        }
        let exe = std::env::current_exe().unwrap();
        create_shortcut(&exe, &dir, "NearQShare", "Nearwave").unwrap();
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|file| file.unwrap().file_name()).collect();
        assert_eq!(names, ["NearQShare.lnk"]);
        let (mut target, mut home) = ([0; 1024], [0; 1024]);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            let file = HSTRING::from(dir.join("NearQShare.lnk").as_path());
            link.cast::<IPersistFile>().unwrap().Load(&file, STGM_READ).unwrap();
            link.GetPath(&mut target, std::ptr::null_mut(), 0).unwrap();
            link.GetWorkingDirectory(&mut home).unwrap();
        }
        let read = |text: &[u16]| PathBuf::from(String::from_utf16_lossy(text.split(|&unit| unit == 0).next().unwrap()));
        assert_eq!((read(&target).as_path(), read(&home).as_path()), (exe.as_path(), exe.parent().unwrap()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

//! Starting with Windows, through the user's own list in the registry. Each PC has its own.
use std::path::{Path, PathBuf};

use windows_registry::{Result, CURRENT_USER};

use crate::settings::{APP_NAME, OLD_NAME};

const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion";
/// Tells a start by Windows from one by the user.
pub const FLAG: &str = "--startup";

/// The program's entry in the list. Copies with their own `NEARQSHARE_DATA` have their own.
fn name() -> String {
    crate::win::instance_name().trim_end_matches('.').to_owned()
}

fn this_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_default()
}

pub fn on() -> bool {
    on_in(EXPLORER, &name(), &this_exe())
}

pub fn set(on: bool) -> Result<()> {
    set_in(EXPLORER, &name(), &this_exe(), on)
}

/// Follows the program to a new folder or drive letter, once it is gone from the old place.
pub fn follow() {
    let name = name();
    if name == APP_NAME {
        if let Err(error) = inherit(EXPLORER, &this_exe()) {
            log::warn!("start with Windows: {error}");
        }
    }
    if entry(EXPLORER, &name).is_some_and(|exe| !exe.exists()) && !switched_off(EXPLORER, &name) {
        if let Err(error) = set(true) {
            log::warn!("start with Windows: {error}");
        }
    }
}

/// Replaces the entry from before the program was renamed, once that program is gone.
fn inherit(root: &str, exe: &Path) -> Result<()> {
    if entry(root, OLD_NAME).is_some_and(|old| !old.exists()) {
        let on = !switched_off(root, OLD_NAME);
        set_in(root, OLD_NAME, exe, false)?;
        if on {
            set_in(root, APP_NAME, exe, true)?;
        }
    }
    Ok(())
}

fn on_in(root: &str, name: &str, exe: &Path) -> bool {
    entry(root, name).is_some_and(|started| started == exe) && !switched_off(root, name)
}

fn set_in(root: &str, name: &str, exe: &Path, on: bool) -> Result<()> {
    let list = CURRENT_USER.create(format!(r"{root}\Run"))?;
    if on {
        list.set_string(name, format!("\"{}\" {FLAG}", exe.display()))?;
    } else if list.get_value(name).is_ok() {
        list.remove_value(name)?;
    }
    // What Task Manager noted about the entry before no longer counts.
    if let Ok(notes) = CURRENT_USER.options().read().write().open(notes(root)) {
        let _ = notes.remove_value(name);
    }
    Ok(())
}

fn entry(root: &str, name: &str) -> Option<PathBuf> {
    let command = CURRENT_USER.open(format!(r"{root}\Run")).ok()?.get_string(name).ok()?;
    command.strip_prefix('"')?.split_once('"').map(|(exe, _)| exe.into())
}

/// Task Manager leaves the entry in the list and notes beside it that it is off, with an odd first byte.
fn switched_off(root: &str, name: &str) -> bool {
    let note = CURRENT_USER.open(notes(root)).and_then(|notes| notes.get_value(name));
    note.is_ok_and(|note| note.first().is_some_and(|byte| byte % 2 == 1))
}

fn notes(root: &str) -> String {
    format!(r"{root}\Explorer\StartupApproved\Run")
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_registry::Type;

    #[test]
    fn the_entry_belongs_to_one_copy_and_heeds_task_manager() {
        let root = format!(r"Software\NearQShare-test-{:016x}", rand::random::<u64>());
        let (here, there) = (Path::new(r"C:\My Tools\NearQShare.exe"), Path::new(r"D:\NearQShare.exe"));
        assert!(!on_in(&root, "NearQShare", here));
        set_in(&root, "NearQShare", here, false).unwrap();

        set_in(&root, "NearQShare", here, true).unwrap();
        assert!(on_in(&root, "NearQShare", here) && !on_in(&root, "NearQShare", there));
        let list = CURRENT_USER.open(format!(r"{root}\Run")).unwrap();
        assert_eq!(list.get_string("NearQShare").unwrap(), r#""C:\My Tools\NearQShare.exe" --startup"#);

        let task_manager = CURRENT_USER.create(notes(&root)).unwrap();
        task_manager.set_bytes("NearQShare", Type::Bytes, &[3, 0, 0, 0]).unwrap();
        assert!(!on_in(&root, "NearQShare", here));
        set_in(&root, "NearQShare", here, true).unwrap();
        assert!(on_in(&root, "NearQShare", here));

        set_in(&root, "NearQShare", here, false).unwrap();
        assert!(!on_in(&root, "NearQShare", here) && list.get_value("NearQShare").is_err());

        // An entry from before the new name.
        set_in(&root, OLD_NAME, &std::env::current_exe().unwrap(), true).unwrap();
        inherit(&root, here).unwrap();
        assert!(!on_in(&root, APP_NAME, here));
        set_in(&root, OLD_NAME, Path::new(r"C:\gone\Nearwave.exe"), true).unwrap();
        inherit(&root, here).unwrap();
        assert!(on_in(&root, APP_NAME, here) && list.get_value(OLD_NAME).is_err());
        CURRENT_USER.remove_tree(&root).unwrap();
    }
}

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const APP_NAME: &str = "NearQShare";
/// The default save folder, in Downloads.
const SAVE_FOLDER: &str = "DodgeDrop";
/// The program's name up to version 0.6.
pub const OLD_NAME: &str = "Nearwave";
pub const DEFAULT_PORT: u16 = 53317;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `None` uses the PC's own name.
    #[serde(skip_serializing)]
    pub device_name: Option<String>,
    pub receive_on: bool,
    /// Stay visible until switched off, or only for ten minutes at a time.
    pub receive_always: bool,
    /// `None` uses the Downloads folder.
    #[serde(skip_serializing)]
    pub chosen_folder: Option<PathBuf>,
    /// The two above as set on each PC, by its name, for the program is carried from one to another.
    /// Version 0.1 had only one of each, which is why those are still read.
    pub computers: BTreeMap<String, Computer>,
    pub portal_on: bool,
    pub portal_port: u16,
    /// A start by Windows leads to the notification area instead of the screen.
    pub start_in_tray: bool,
    /// The window's X leads there too, instead of ending the program.
    pub close_to_tray: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Computer {
    pub device_name: Option<String>,
    pub chosen_folder: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device_name: None,
            receive_on: true,
            receive_always: true,
            chosen_folder: None,
            computers: BTreeMap::new(),
            portal_on: true,
            portal_port: DEFAULT_PORT,
            start_in_tray: true,
            close_to_tray: false,
        }
    }
}

impl Settings {
    /// A folder beside the program, so it can be carried around on a stick. Where that can't be
    /// written to, such as in Program Files, `%APPDATA%\NearQShare`. `NEARQSHARE_DATA` overrides both.
    pub fn dir() -> PathBuf {
        if let Some(dir) = std::env::var_os("NEARQSHARE_DATA") {
            return dir.into();
        }
        let beside = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join(format!("{APP_NAME}-data"))));
        if let Some(dir) = &beside {
            take_over(&dir.with_file_name(format!("{OLD_NAME}-data")), dir);
        }
        beside.filter(|dir| writable(dir)).unwrap_or_else(|| {
            let home = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
            take_over(&home.join(OLD_NAME), &home.join(APP_NAME));
            home.join(APP_NAME)
        })
    }

    pub fn load(file: &Path) -> Self {
        Self::load_on(file, &this_computer())
    }

    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        self.save_on(file, &this_computer())
    }

    fn load_on(file: &Path, computer: &str) -> Self {
        let mut settings: Self = match std::fs::read(file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                log::warn!("settings are unreadable, using defaults: {error}");
                Self::default()
            }),
            Err(_) => Self::default(),
        };
        let old = settings.device_name.is_some() || settings.chosen_folder.is_some();
        if let Some(own) = settings.computers.get(computer).cloned() {
            (settings.device_name, settings.chosen_folder) = (own.device_name, own.chosen_folder);
        } else if old {
            // Settled now, or the next PC would take them for its own.
            if let Err(error) = settings.save_on(file, computer) {
                log::warn!("could not save the settings: {error}");
            }
        }
        // A ten-minute window never carries over to the next start.
        settings.receive_on &= settings.receive_always;
        // On another PC the chosen folder may be on a drive that isn't there.
        if settings.chosen_folder.as_ref().is_some_and(|folder| std::fs::create_dir_all(folder).is_err()) {
            settings.chosen_folder = None;
        }
        settings
    }

    /// Written beside the old file and swapped in, so a crash can't leave half a file.
    fn save_on(&self, file: &Path, computer: &str) -> std::io::Result<()> {
        let mut all = self.clone();
        let own = Computer { device_name: self.device_name.clone(), chosen_folder: self.chosen_folder.clone() };
        all.computers.insert(computer.to_owned(), own);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let part = file.with_extension("json.new");
        std::fs::write(&part, serde_json::to_vec_pretty(&all)?)?;
        std::fs::rename(part, file)
    }

    pub fn folder(&self) -> PathBuf {
        self.chosen_folder.clone().unwrap_or_else(|| crate::win::downloads_dir().join(SAVE_FOLDER))
    }

    pub fn name(&self) -> String {
        self.device_name.clone().unwrap_or_else(rqs_lib::device_name)
    }
}

fn this_computer() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default().to_uppercase()
}

/// Goes on with the settings from before the program was renamed.
fn take_over(old: &Path, new: &Path) {
    if new.exists() || !old.is_dir() || std::fs::rename(old, new).is_ok() {
        return;
    }
    // The old program may be open.
    let copied = std::fs::create_dir_all(new)
        .and_then(|()| std::fs::copy(old.join("settings.json"), new.join("settings.json")));
    if let Err(error) = copied {
        log::warn!("could not take over the settings of {OLD_NAME}: {error}");
    }
}

fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".{:016x}", rand::random::<u64>()));
    let written = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&probe, b""));
    let _ = std::fs::remove_file(probe);
    written.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_cannot_be_written_is_noticed() {
        let dir = crate::files::test_dir();
        assert!(writable(&dir.join("new")));
        std::fs::write(dir.join("file"), b"").unwrap();
        assert!(!writable(&dir.join("file")));
        assert_eq!(std::fs::read_dir(dir.join("new")).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_from_before_the_new_name_are_kept() {
        let dir = crate::files::test_dir();
        let (old, new) = (dir.join("Nearwave-data"), dir.join("NearQShare-data"));
        take_over(&old, &new);
        assert!(!new.exists());
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("settings.json"), b"old").unwrap();
        take_over(&old, &new);
        assert_eq!(std::fs::read(new.join("settings.json")).unwrap(), b"old");
        assert!(!old.exists());

        // Newer settings are never replaced.
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("settings.json"), b"older").unwrap();
        take_over(&old, &new);
        assert_eq!(std::fs::read(new.join("settings.json")).unwrap(), b"old");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn each_pc_keeps_its_own_name_and_folder() {
        let dir = crate::files::test_dir();
        let file = dir.join("settings.json");
        // As version 0.1 wrote it.
        std::fs::write(&file, br#"{"device_name": "My_Asus_PC", "portal_port": 50000, "files_received": 7}"#).unwrap();
        assert_eq!(Settings::load_on(&file, "ASUS").device_name.as_deref(), Some("My_Asus_PC"));

        let mut msi = Settings::load_on(&file, "MSI");
        assert_eq!((&msi.device_name, &msi.chosen_folder, msi.portal_port), (&None, &None, 50000));
        msi.device_name = Some("Laptop".into());
        msi.chosen_folder = Some(dir.join("msi"));
        msi.save_on(&file, "MSI").unwrap();

        let asus = Settings::load_on(&file, "ASUS");
        assert_eq!((asus.device_name.as_deref(), &asus.chosen_folder), (Some("My_Asus_PC"), &None));
        let msi = Settings::load_on(&file, "MSI");
        assert_eq!((msi.device_name.as_deref(), &msi.chosen_folder), (Some("Laptop"), &Some(dir.join("msi"))));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_survive_a_restart_but_a_timed_window_does_not() {
        let dir = crate::files::test_dir();
        let file = dir.join("settings.json");
        let mut settings = Settings { device_name: Some("Masa üstü".into()), ..Default::default() };
        settings.save(&file).unwrap();
        assert_eq!(Settings::load(&file).device_name, settings.device_name);

        settings.receive_always = false;
        settings.save(&file).unwrap();
        assert!(!Settings::load(&file).receive_on);

        settings.chosen_folder = Some(dir.join("a:b/not possible"));
        settings.save(&file).unwrap();
        assert_eq!(Settings::load(&file).chosen_folder, None);

        std::fs::write(&file, b"{ broken").unwrap();
        assert_eq!(Settings::load(&file), Settings::default());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

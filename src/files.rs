//! File names from other devices, and putting received files in place.
use std::io;
use std::path::{Path, PathBuf};

/// A name that is safe to create in the save folder, whatever the sender called it.
pub fn safe_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut clean: String = name
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    clean.truncate(clean.trim_end_matches(['.', ' ']).len());
    let clean = clean.trim_start();
    if clean.is_empty() {
        return "file".into();
    }
    let (stem, ext) = split_ext(clean);
    let device = stem.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (device.chars().count() == 4
            && (device.starts_with("COM") || device.starts_with("LPT"))
            && device.ends_with(|c: char| c.is_ascii_digit() || "¹²³".contains(c)));
    let ext: String = ext.chars().take(20).collect();
    let stem: String = stem.chars().take(180).collect();
    format!("{}{stem}{ext}", if reserved { "_" } else { "" })
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

/// Moves a finished file to its name in `folder`: `a.jpg`, or `a (2).jpg` when that is taken.
pub fn publish(partial: &Path, folder: &Path, name: &str) -> io::Result<PathBuf> {
    let (stem, ext) = split_ext(name);
    let mut number = 1;
    loop {
        let target = match number {
            1 => folder.join(name),
            _ => folder.join(format!("{stem} ({number}){ext}")),
        };
        match crate::win::move_no_replace(partial, &target) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error),
            Ok(()) => return Ok(target),
        }
    }
}

/// Marks a file as coming from another device, as a browser does, so Windows checks it before
/// running it. Drives without support for the mark, such as FAT sticks, go without.
pub fn mark_downloaded(path: &Path) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    if let Err(error) = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n") {
        log::debug!("no download mark on {}: {error}", path.display());
    }
}

/// The files in a selection. A folder stands for everything inside it. Links are not followed.
pub fn expand(paths: Vec<PathBuf>) -> Vec<(PathBuf, u64)> {
    const LIMIT: usize = 2000;
    let mut found = Vec::new();
    let mut todo: Vec<PathBuf> = paths.into_iter().rev().collect();
    while let Some(path) = todo.pop() {
        if found.len() >= LIMIT {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.is_dir() {
            let mut inside: Vec<_> = std::fs::read_dir(&path)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .collect();
            inside.sort();
            todo.extend(inside.into_iter().rev());
        } else if let Ok(meta) = std::fs::metadata(&path) {
            // Follows a link picked by hand, and cloud files, which carry a reparse point.
            if meta.is_file() {
                found.push((path, meta.len()));
            }
        }
    }
    found
}

#[cfg(test)]
pub fn test_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nearqshare-test-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_leave_the_folder_or_name_a_device() {
        for (given, safe) in [
            ("Tatil fotoğrafı.jpg", "Tatil fotoğrafı.jpg"),
            ("../../Windows/evil.exe", "evil.exe"),
            ("C:\\Windows\\evil.exe", "evil.exe"),
            ("a.txt:hidden", "a.txt_hidden"),
            ("..", "file"),
            ("", "file"),
            ("name. . ", "name"),
            ("con.txt", "_con.txt"),
            ("COM1", "_COM1"),
            ("nul.tar.gz", "_nul.tar.gz"),
            ("console.log", "console.log"),
            ("line\nbreak?.txt", "line_break_.txt"),
            (".gitignore", ".gitignore"),
        ] {
            assert_eq!(safe_name(given), safe, "for {given:?}");
        }
        let long = safe_name(&format!("{}.jpeg", "ş".repeat(400)));
        assert!(long.ends_with(".jpeg") && long.chars().count() <= 200);
    }

    #[test]
    fn a_second_file_with_the_same_name_keeps_both() {
        let dir = test_dir();
        for text in ["one", "two", "three"] {
            let partial = dir.join("x.partial");
            std::fs::write(&partial, text).unwrap();
            publish(&partial, &dir, "a.b.jpg").unwrap();
        }
        assert_eq!(std::fs::read(dir.join("a.b.jpg")).unwrap(), b"one");
        assert_eq!(std::fs::read(dir.join("a.b (2).jpg")).unwrap(), b"two");
        assert_eq!(std::fs::read(dir.join("a.b (3).jpg")).unwrap(), b"three");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_dropped_folder_becomes_its_files() {
        let dir = test_dir();
        std::fs::create_dir_all(dir.join("in/deep")).unwrap();
        std::fs::write(dir.join("in/deep/b.txt"), "bb").unwrap();
        std::fs::write(dir.join("in/a.txt"), "a").unwrap();
        let found = expand(vec![dir.join("in"), dir.join("missing")]);
        assert_eq!(found, [(dir.join("in/a.txt"), 1), (dir.join("in/deep/b.txt"), 2)].map(|(p, n)| {
            (p.components().collect::<PathBuf>(), n)
        }));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

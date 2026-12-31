//! Where the app keeps its files, and how it writes them.

use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

/// Folder of all files: `$XDG_CONFIG_HOME/milliways`, by default under `~/.config`.
pub fn config_dir() -> Result<PathBuf> {
    let config = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => std::env::home_dir().context("no home directory")?.join(".config"),
    };
    Ok(config.join("milliways"))
}

/// Takes over the files from when the app was called Terminus, unless there are newer ones. They are
/// copied, as the old app may still be used.
pub fn adopt_old_files(folder: &Path) -> Result<()> {
    let old = folder.with_file_name("terminus");
    if folder.exists() || !old.is_dir() {
        return Ok(());
    }
    // Complete or not there at all, also after a crash.
    let temp = folder.with_file_name(format!("milliways.{}.tmp", uuid::Uuid::new_v4().simple()));
    let copied = copy_files(&old, &temp).and_then(|()| fs::rename(&temp, folder));
    if copied.is_err() {
        let _ = fs::remove_dir_all(&temp);
    }
    // Another process may have been faster.
    if folder.exists() {
        Ok(())
    } else {
        copied.with_context(|| format!("copying {}", old.display()))
    }
}

fn copy_files(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        // Locks and the exit node to restore belong to the old app, which may be running.
        let is_its_own = name == "exit-node.json"
            || Path::new(&name).extension().is_some_and(|e| e == "lock" || e == "tmp");
        if !is_its_own && entry.path().is_file() {
            fs::copy(entry.path(), to.join(name))?;
        }
    }
    Ok(())
}

/// Replaces a file that only the user can read, or creates it along with its folder. A crash
/// leaves either the old or the new contents, never half of them.
pub fn write_atomically(path: &Path, contents: &[u8]) -> Result<()> {
    fs::create_dir_all(path.parent().context("no parent directory")?)?;
    // Not shared with another process that writes the same file.
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let written = write_new(&temp, contents).and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(written?)
}

fn write_new(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::core::ssh::tests::TempDir;

    #[test]
    fn takes_over_the_files_of_terminus_once() {
        let dir = TempDir::new("adopt");
        let (old, new) = (dir.file("terminus"), dir.file("milliways"));
        adopt_old_files(&new).unwrap();
        assert!(!new.exists());

        write_atomically(&old.join("hosts.json"), b"servers").unwrap();
        for name in ["settings.json", "hosts.lock", "exit-node.json"] {
            fs::write(old.join(name), "x").unwrap();
        }
        adopt_old_files(&new).unwrap();
        let mut names: Vec<_> =
            fs::read_dir(&new).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["hosts.json", "settings.json"]);
        assert_eq!(fs::read(new.join("hosts.json")).unwrap(), b"servers");
        let mode = fs::metadata(new.join("hosts.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(old.join("hosts.json").exists());

        // Later changes stay.
        fs::write(new.join("hosts.json"), "newer").unwrap();
        adopt_old_files(&new).unwrap();
        assert_eq!(fs::read(new.join("hosts.json")).unwrap(), b"newer");
        assert_eq!(fs::read_dir(dir.file("")).unwrap().count(), 2);
    }

    #[test]
    fn writers_do_not_disturb_each_other() {
        let dir = TempDir::new("storage");
        let file = dir.file("settings.json");
        let text = |i: usize| i.to_string().repeat(10_000 * (i + 1));
        std::thread::scope(|scope| {
            for i in 0..8 {
                let file = &file;
                scope.spawn(move || write_atomically(file, text(i).as_bytes()).unwrap());
            }
        });
        let found = fs::read_to_string(&file).unwrap();
        assert!((0..8).any(|i| found == text(i)));

        // A folder is in the way.
        assert!(write_atomically(&dir.file(""), b"x").is_err());
        assert_eq!(fs::read_dir(dir.file("")).unwrap().count(), 1);
    }
}

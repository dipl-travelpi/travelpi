//! Where the profiles are kept: one file per profile, readable only by root.
//!
//! The files are not encrypted yet. The encrypted storage of the module `config` (boot lock)
//! replaces this file; nothing else in the module knows where profiles are.

use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

/// Folder of the profiles on the device.
const FOLDER: &str = "/etc/travelpi/tunnel";
/// Holds the name of the profile that was used last.
const LAST_USED: &str = "last-used";
const LONGEST_NAME: usize = 32;

pub struct Store {
    folder: PathBuf,
}

impl Default for Store {
    fn default() -> Self {
        Store {
            folder: FOLDER.into(),
        }
    }
}

/// A name becomes a file name, so only harmless characters are allowed.
pub fn valid_name(name: &str) -> bool {
    let harmless = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.');
    !name.is_empty()
        && name.len() <= LONGEST_NAME
        && !name.starts_with(['.', ' '])
        && !name.ends_with(' ')
        && name.chars().all(harmless)
}

impl Store {
    #[cfg(test)]
    pub fn in_folder(folder: PathBuf) -> Self {
        Store { folder }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{name}.conf"))
    }

    /// Text of the profile. `None` if there is no profile with this name.
    pub fn read(&self, name: &str) -> io::Result<Option<String>> {
        if !valid_name(name) {
            return Ok(None);
        }
        found(std::fs::read_to_string(self.path(name)))
    }

    /// Names of all profiles, in alphabetical order.
    pub fn names(&self) -> io::Result<Vec<String>> {
        let Some(entries) = found(std::fs::read_dir(&self.folder))? else {
            return Ok(Vec::new());
        };
        let mut names = Vec::new();
        for entry in entries {
            let file = entry?.file_name();
            let name = file.to_str().and_then(|file| file.strip_suffix(".conf"));
            names.extend(name.filter(|name| valid_name(name)).map(String::from));
        }
        names.sort();
        Ok(names)
    }

    /// Stores a profile. An existing one with the same name is replaced.
    pub fn write_profile(&self, name: &str, text: &str) -> io::Result<()> {
        if !valid_name(name) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.write(self.path(name), text)
    }

    /// Deletes a profile, and forgets it if it was used last.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        if self.last_used()?.as_deref() == Some(name) {
            found(std::fs::remove_file(self.folder.join(LAST_USED)))?;
        }
        if valid_name(name) {
            found(std::fs::remove_file(self.path(name)))?;
        }
        Ok(())
    }

    /// Name of the profile that was used last.
    pub fn last_used(&self) -> io::Result<Option<String>> {
        let name = found(std::fs::read_to_string(self.folder.join(LAST_USED)))?;
        Ok(name.map(|name| name.trim().to_string()))
    }

    pub fn set_last_used(&self, name: &str) -> io::Result<()> {
        self.write(self.folder.join(LAST_USED), name)
    }

    /// Writes a new file and then puts it in place, so that a power loss leaves no half file.
    fn write(&self, path: PathBuf, text: &str) -> io::Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.folder)?;
        let new = self.folder.join("new");
        // A leftover could have other permissions.
        found(std::fs::remove_file(&new))?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(new, path)
    }
}

/// Turns "file not found" into `None`.
fn found<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A store in a new, empty folder.
    pub fn empty_store() -> Store {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("travelpid-test-{}-{count}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&folder);
        Store::in_folder(folder)
    }

    /// A store with one profile.
    pub fn store_with(name: &str, text: &str) -> Store {
        let store = empty_store();
        store.write_profile(name, text).unwrap();
        store
    }

    #[test]
    fn last_used_is_remembered_and_private() {
        let store = empty_store();
        assert_eq!(store.last_used().unwrap(), None);
        store.set_last_used("Home").unwrap();
        store.set_last_used("Example VPN").unwrap();
        assert_eq!(store.last_used().unwrap().as_deref(), Some("Example VPN"));

        let mode = |path: &PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&store.folder), 0o700);
        assert_eq!(mode(&store.folder.join(LAST_USED)), 0o600);
        std::fs::remove_dir_all(&store.folder).unwrap();
    }

    #[test]
    fn profiles_are_listed_and_removed() {
        let store = store_with("Home", "text");
        store.write_profile("Example VPN", "other").unwrap();
        store.set_last_used("Home").unwrap();
        assert_eq!(store.names().unwrap(), ["Example VPN", "Home"]);
        assert_eq!(store.read("Home").unwrap().as_deref(), Some("text"));

        store.remove("Home").unwrap();
        store.remove("Never there").unwrap();
        assert_eq!(store.names().unwrap(), ["Example VPN"]);
        assert_eq!(store.last_used().unwrap(), None);
        assert!(store.write_profile("../x", "text").is_err());
        std::fs::remove_dir_all(&store.folder).unwrap();
    }

    #[test]
    fn names_cannot_leave_the_folder() {
        for name in ["Home", "Example VPN", "de-1.example"] {
            assert!(valid_name(name), "{name}");
        }
        for name in ["", "../x", "a/b", ".hidden", " x", "x ", "a\nb", "ü"] {
            assert!(!valid_name(name), "{name}");
        }
        assert!(!valid_name(&"x".repeat(33)));
        assert_eq!(empty_store().read("../../etc/passwd").unwrap(), None);
    }
}

//! Atomic JSON writes shared by the player and the command-line importer.
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Serialize, de::DeserializeOwned};

#[derive(Debug)]
pub struct Store {
    path: PathBuf,
    revision: Mutex<Option<u64>>,
    pub warning: Option<String>,
    writable: bool,
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Never replace a previous recovery copy, including after a second bad import.
fn preserve(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    for i in 0..1000 {
        let ext = if i == 0 { "json.broken".into() } else { format!("json.broken.{i}") };
        let backup = path.with_extension(ext);
        match File::create_new(&backup) {
            Ok(mut file) => {
                file.write_all(bytes)?;
                file.sync_all()?;
                return Ok(backup);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if fs::read(&backup).is_ok_and(|old| old == bytes) {
                    return Ok(backup);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("No available recovery file name"))
}

impl Store {
    pub fn load<T: DeserializeOwned + Default>(path: &Path) -> (T, Store) {
        let mut store = Store { path: path.into(), revision: Mutex::new(None), warning: None, writable: true };
        let data = match read(path) {
            Ok(Some(bytes)) => {
                store.revision = Mutex::new(Some(fingerprint(&bytes)));
                serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                    match preserve(path, &bytes) {
                        Ok(backup) => store.warning = Some(format!("Unreadable data saved as {}", backup.display())),
                        Err(e) => {
                            store.writable = false;
                            store.warning = Some(format!("Couldn't back up {}: {e}", path.display()));
                        }
                    }
                    T::default()
                })
            }
            Ok(None) => T::default(),
            Err(e) => {
                store.writable = false;
                store.warning = Some(format!("Couldn't read {}: {e}", path.display()));
                T::default()
            }
        };
        (data, store)
    }

    pub fn save(&self, value: &impl Serialize) -> Result<(), String> {
        let path = &self.path;
        if !self.writable {
            return Err(format!("Cannot save {} until it can be read", path.display()));
        }
        let body = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        let mut revision = self.revision.lock().unwrap();
        let write = || -> io::Result<()> {
            if let Some(d) = path.parent() {
                fs::create_dir_all(d)?;
            }
            // Lock a stable sibling. Renaming the JSON swaps its file handle.
            let lock = File::options().read(true).write(true).create(true).truncate(false).open(path.with_extension("json.lock"))?;
            lock.try_lock().map_err(|_| io::Error::other("another save is in progress"))?;
            if read(path)?.as_deref().map(fingerprint) != *revision {
                return Err(io::Error::other("file changed in another window"));
            }
            write_atomic(path, &body)
        };
        write().map_err(|e| format!("Couldn't save {}: {e}", path.display()))?;
        *revision = Some(fingerprint(&body));
        Ok(())
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    let (tmp, mut file) = loop {
        let n = SERIAL.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.{}.{n}.tmp", std::process::id()));
        match File::create_new(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_writer_cannot_erase_an_import_or_a_recovery_copy() {
        let dir = std::env::temp_dir().join(format!(
            "siege-music-storage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let path = dir.join("library.json");
        let (_, a) = Store::load::<Vec<u32>>(&path);
        let (_, b) = Store::load::<Vec<u32>>(&path);
        a.save(&vec![1, 2]).unwrap();
        assert!(b.save(&vec![3]).is_err());
        assert_eq!(Store::load::<Vec<u32>>(&path).0, [1, 2]);
        for bad in ["first", "second", "second"] {
            fs::write(&path, bad).unwrap();
            let (_, store) = Store::load::<Vec<u32>>(&path);
            assert!(store.warning.is_some());
        }
        assert_eq!(fs::read(path.with_extension("json.broken")).unwrap(), b"first");
        assert_eq!(fs::read(path.with_extension("json.broken.1")).unwrap(), b"second");
        assert!(!path.with_extension("json.broken.2").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}

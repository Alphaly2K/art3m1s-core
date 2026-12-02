// SPDX-License-Identifier: MPL-2.0

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use art3m1s_ethornell::{ArchiveSource, ResourceFiles, UserStore};

pub(crate) struct GameFiles {
    root: PathBuf,
    entries: Vec<(String, u64)>,
}

impl GameFiles {
    pub fn mount(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let entries = inventory(&root)?;
        Ok(Self { root, entries })
    }
}

impl ResourceFiles for GameFiles {
    fn list(&self) -> Vec<(String, u64)> {
        self.entries.clone()
    }

    fn open(&self, name: &str) -> io::Result<Box<dyn ArchiveSource>> {
        let path = self.root.join(relative_file(name)?).canonicalize()?;
        if !path.starts_with(&self.root) || !path.is_file() {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        Ok(Box::new(File::open(path)?))
    }
}

pub(crate) struct Saves {
    root: PathBuf,
    _lock: File,
}

impl Saves {
    pub fn mount(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        let lock_path = root.join(".ethornell-host-lock");
        if fs::symlink_metadata(&lock_path).is_ok_and(|meta| !meta.is_file()) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.try_lock()
            .map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Self { root, _lock: lock })
    }

    pub fn load(&self) -> io::Result<Vec<(String, Vec<u8>)>> {
        const MAX_FILE: u64 = 64 * 1024 * 1024;
        const MAX_TOTAL: u64 = 256 * 1024 * 1024;
        let mut remaining = MAX_TOTAL;
        let mut result = Vec::new();
        for (name, length) in inventory(&self.root)? {
            if name.starts_with(".ethornell-") || length > MAX_FILE {
                continue;
            }
            let limit = remaining.min(MAX_FILE);
            let mut bytes = Vec::new();
            let file = File::open(self.target(&name, false)?)?;
            file.take(limit + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > limit {
                return Err(io::Error::other(
                    "Ethornell save data exceeds the load budget",
                ));
            }
            remaining -= bytes.len() as u64;
            result.push((name, bytes));
        }
        Ok(result)
    }

    fn target(&self, name: &str, create: bool) -> io::Result<PathBuf> {
        let relative = relative_file(name)?;
        let mut parent = self.root.clone();
        for component in relative
            .parent()
            .expect("relative path has a parent")
            .components()
        {
            parent.push(component);
            match fs::symlink_metadata(&parent) {
                Ok(meta) if meta.is_dir() => {}
                Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&parent)?;
                }
                Err(error) => return Err(error),
                Ok(_) => return Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            }
        }
        let target = parent.join(relative.file_name().expect("validated file name"));
        if fs::symlink_metadata(&target).is_ok_and(|meta| !meta.is_file()) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        Ok(target)
    }
}

impl UserStore for Saves {
    fn persist(&self, name: &str, bytes: Option<&[u8]>) {
        if let Err(error) = self.try_persist(name, bytes) {
            crate::report_error(&error.to_string());
        }
    }

    fn rename(&self, from: &str, to: &str, _bytes: &[u8]) -> io::Result<()> {
        fs::rename(self.target(from, false)?, self.target(to, true)?)
    }

    fn try_persist(&self, name: &str, bytes: Option<&[u8]>) -> io::Result<()> {
        let target = self.target(name, bytes.is_some())?;
        let Some(bytes) = bytes else {
            return fs::remove_file(target);
        };
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        let temp = target.with_file_name(format!(
            ".ethornell-save-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let result = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| fs::rename(&temp, target));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

fn relative_file(name: &str) -> io::Result<&Path> {
    let path = Path::new(name);
    if path.file_name().is_none()
        || name.contains('\\')
        || name.starts_with(".ethornell-")
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(path)
}

fn inventory(root: &Path) -> io::Result<Vec<(String, u64)>> {
    let mut directories = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file()
                && let Ok(name) = path.strip_prefix(root)
                && let Some(name) = name.to_str()
                && relative_file(name).is_ok()
            {
                files.push((name.to_owned(), entry.metadata()?.len()));
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

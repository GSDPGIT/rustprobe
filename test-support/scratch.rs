//! Workspace test directories are exclusively created, never adopted.
use std::{env, fs, io::ErrorKind, path::PathBuf, process};

pub(crate) struct TempDir(pub PathBuf);

impl TempDir {
    pub(crate) fn write(&self, file: &str, data: impl AsRef<[u8]>) {
        let path = std::path::Path::new(file);
        assert!(path.components().all(|p| matches!(p, std::path::Component::Normal(_))));
        let dest = self.0.join(path);
        fs::create_dir_all(dest.parent().unwrap_or(&self.0))
            .and_then(|()| fs::write(&dest, data))
            .unwrap_or_else(|e| panic!("writing {}: {e}", dest.display()));
    }

    pub(crate) fn new(label: &str) -> Self {
        let root = env::temp_dir();
        let pid = process::id();
        for sequence in 0_u64.. {
            let path = root.join(format!("rustprobe-{label}-{pid}-{sequence}"));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("creating {}: {e}", path.display()),
            }
        }
        unreachable!("test directory counter exhausted")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

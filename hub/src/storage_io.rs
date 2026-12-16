//! Filesystem policy for private state and public theme assets.
//! Always set the initial mode before creating a credential or restore file.
use std::{fs, io, path::Path};

pub(crate) use platform::{private_dir, private_options, sync_directory};
use platform::set_mode;

const OWNER: u32 = 0o600;
const PUBLIC: u32 = 0o644;

pub(crate) fn private_file(path: impl AsRef<Path>) -> io::Result<fs::File> {
    private_options().write(true).create_new(true).open(path)
}

pub(crate) fn restrict_owner_file(path: &str) {
    let _ = set_mode(Path::new(path), OWNER);
}

pub(crate) fn write_asset(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::write(path, bytes)?;
    set_mode(path, PUBLIC)
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

    pub(crate) fn private_options() -> fs::OpenOptions {
        let mut options = fs::File::options();
        options.mode(OWNER);
        options
    }

    pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
        fs::DirBuilder::new().mode(0o700).create(path)
    }

    pub(super) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }

    pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
        fs::File::open(path)?.sync_all()
    }
}

#[cfg(not(unix))]
mod platform {
    use super::*;

    pub(crate) fn private_options() -> fs::OpenOptions {
        fs::File::options()
    }

    pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    pub(super) fn set_mode(_: &Path, _: u32) -> io::Result<()> {
        Ok(())
    }

    pub(crate) fn sync_directory(_: &Path) -> io::Result<()> {
        Ok(())
    }
}

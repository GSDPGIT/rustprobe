//! Real gzip/tar archives shared by installation and asset-serving tests.
use flate2::{write::GzEncoder, Compression};
use tar::{Builder, EntryType, Header};

pub(super) fn app_at(root: &std::path::Path) -> crate::Shared {
    let mut app = crate::App::for_test(crate::db::Db::open(":memory:").unwrap());
    app.web.themes = root.to_owned();
    std::sync::Arc::new(app)
}

pub(super) fn manifest(name: &str, short: &str, version: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "name": name, "short": short, "description": "", "version": version, "author": "a", "url": ""
    })).unwrap()
}

pub(super) struct Package(Builder<GzEncoder<Vec<u8>>>);

impl Package {
    pub(super) fn new() -> Self {
        Self(Builder::new(GzEncoder::new(Vec::new(), Compression::fast())))
    }

    pub(super) fn theme(manifest: &[u8], index: &[u8], mode: u32) -> Self {
        let mut archive = Self::new();
        archive.file("theme.json", manifest, mode);
        archive.file("dist/index.html", index, mode);
        archive
    }

    pub(super) fn file(&mut self, path: &str, bytes: &[u8], mode: u32) {
        self.append(path, bytes, bytes.len() as u64, mode);
    }

    pub(super) fn zeros(&mut self, path: &str, size: u64) {
        use std::io::Read;
        self.append(path, std::io::repeat(0).take(size), size, 0o644);
    }

    fn header(kind: EntryType, size: u64, mode: u32) -> Header {
        let mut header = Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_size(size);
        header
    }

    fn append(&mut self, path: &str, data: impl std::io::Read, size: u64, mode: u32) {
        let mut header = Self::header(EntryType::Regular, size, mode);
        self.0.append_data(&mut header, path, data).expect("append test file");
    }

    pub(super) fn directory(&mut self, path: &str) {
        let mut header = Self::header(EntryType::Directory, 0, 0o755);
        self.0.append_data(&mut header, path, std::io::empty()).expect("append test directory");
    }

    pub(super) fn symlink(&mut self, path: &str, target: &str) {
        let mut header = Self::header(EntryType::Symlink, 0, 0o777);
        self.0.append_link(&mut header, path, target).expect("append test symlink");
    }

    pub(super) fn finish(self) -> Vec<u8> {
        self.0.into_inner().expect("terminate test tar").finish().expect("finish test gzip")
    }
}

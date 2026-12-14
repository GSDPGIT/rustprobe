//! Theme catalog listing, safe tar.gz installation with size/entry budgets,
//! preview lookup, and deletion.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};

use crate::auth::random_token;
use crate::App;

pub const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_ENTRIES: usize = 2_000;
const MAX_SINGLE_FILE: u64 = 8 << 20;
const MAX_TOTAL_EXPANDED: u64 = 64 << 20;
const MAX_TRAILER_PAD: u64 = 1 << 20;
const MAX_DECOMPRESSED_STREAM: u64 = MAX_TOTAL_EXPANDED + MAX_TRAILER_PAD + (8 << 20);
const PREVIEW_FILE: &str = "preview.png";

const ERR_CORRUPT: &str = "主题包损坏或不完整（可能没下载完），重新下载 theme.tar.gz 再试";
const ERR_CONFLICT: &str = "主题包里有同名的文件和目录，或者文件名过长，包本身有问题，请联系主题作者";
const ERR_NOT_GZIP: &str = "选的不是主题包：到主题仓库的 Releases 下载 theme.tar.gz，不要选 Source code";

#[derive(RustEmbed)]
#[folder = "../web-theme"]
#[include = "preview.png"]
struct EmbeddedPreview;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Theme {
    pub name: String, pub short: String, pub description: String,
    pub version: String, pub author: String, pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub config: Option<serde_json::Value>,
    #[serde(default)] pub selected: bool,
    #[serde(skip_deserializing)] pub builtin: bool,
    #[serde(skip_deserializing)] pub preview: bool,
}

pub fn valid_short(short: &str) -> bool {
    !short.is_empty()
        && short
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

// A canonical root lives for one request/catalog scan. Every file, including
// a compressed sidecar, must independently resolve inside its own root.
pub(super) struct ThemeDir(PathBuf);

impl ThemeDir {
    fn resolve(&self, rel: &str) -> Option<PathBuf> {
        let path = self.0.join(rel).canonicalize().ok()?;
        path.starts_with(&self.0).then_some(path)
    }

    fn directory(&self, rel: &str) -> Option<Self> {
        self.resolve(rel).filter(|p| p.is_dir()).map(Self)
    }

    pub(super) fn file(&self, rel: &str) -> Option<PathBuf> {
        self.resolve(rel).filter(|p| p.is_file())
    }

    pub(super) fn read(&self, rel: &str) -> Option<Vec<u8>> {
        fs::read(self.file(rel)?).ok()
    }

    fn dist(&self) -> Option<Self> {
        self.directory("dist").filter(|dir| dir.0.join("index.html").is_file())
    }
}

fn read_inside(root: &Path, rel: &str) -> Option<Vec<u8>> {
    ThemeDir(root.canonicalize().ok()?).read(rel)
}

pub(super) fn external_theme_dist(themes_dir: &Path, short: &str) -> Option<ThemeDir> {
    let key = if short.is_empty() { "default" } else { short };
    if !valid_short(key) {
        return None;
    }
    ThemeDir(themes_dir.canonicalize().ok()?).directory(key)?.dist()
}

fn decode_manifest(raw: &[u8]) -> Result<Theme> {
    if raw.len() > MAX_MANIFEST_BYTES {
        refuse!("theme.json 过大");
    }
    serde_json::from_slice(raw).context(crate::Shown("theme.json 格式不对".into()))
}

fn load_manifest(pkg_dir: &ThemeDir, short: &str) -> Option<Theme> {
    let mut meta = decode_manifest(&pkg_dir.read("theme.json")?)
        .inspect_err(|err| {
            tracing::warn!("{short}/theme.json is not a valid manifest; the theme is left out: {err:#}");
        })
        .ok()?;
    let trimmed = meta.url.trim();
    if !trimmed.is_empty() && !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
        meta.url.clear();
    }
    (meta.short == short).then_some(meta)
}

fn builtin_theme() -> Theme {
    let mut theme = serde_json::from_str(include_str!("../../../web-theme/theme.json"))
        .unwrap_or_else(|_| Theme {
            name: "Default".into(),
            short: "default".into(),
            version: "1.0.0".into(),
            ..Theme::default()
        });
    theme.builtin = true;
    theme
}

// Keep directory-entry matching (including case and symlink handling) identical
// for selection and listing, but load only the requested manifest on lookups.
fn catalog(app: &App, only: Option<&str>) -> std::io::Result<Vec<Theme>> {
    let mut catalog = Vec::new();
    if only.is_none_or(|short| short == "default") {
        catalog.push(builtin_theme());
    }
    let Ok(base) = app.themes.canonicalize().map(ThemeDir) else { return Ok(catalog) };
    for entry in fs::read_dir(&base.0)?.flatten() {
        let name = entry.file_name();
        let Some(short) = name.to_str() else { continue };
        if only.is_some_and(|wanted| wanted != short) || !valid_short(short) {
            continue;
        }
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let Some(pkg) = base.directory(short) else { continue };
        if pkg.dist().is_none() {
            continue;
        }
        if let Some(meta) = load_manifest(&pkg, short) {
            if short == "default" { catalog[0] = meta; } else { catalog.push(meta); }
        }
    }
    Ok(catalog)
}

pub fn themes(app: &App) -> std::io::Result<Vec<Theme>> {
    let mut catalog = catalog(app, None)?;
    let wanted = app.db.get("theme").unwrap_or_default();
    let active = if catalog.iter().any(|t| t.short == wanted) { wanted.as_str() } else { "default" };
    for item in &mut catalog {
        item.selected = item.short == active;
        item.preview = open_preview(&app.themes, &item.short).is_some();
    }
    catalog[1..].sort_by(|a, b| a.name.cmp(&b.name));
    Ok(catalog)
}

pub fn installed_theme(app: &App, short: &str) -> std::io::Result<Option<Theme>> {
    Ok(catalog(app, Some(short))?.pop())
}

pub fn selectable(app: &App, short: &str) -> bool {
    short.is_empty() || short == "default" || installed_theme(app, short).is_ok_and(|t| t.is_some())
}

pub fn install<R: Read>(themes_dir: &Path, archive: R, expect: Option<&str>) -> Result<Theme> {
    let staging = themes_dir.join(format!(".staging-{}", &random_token()[..16]));
    let outcome = extract_tar_gz(archive, &staging).and_then(|()| promote_theme(themes_dir, &staging, expect));
    if outcome.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    outcome
}

fn classify_io_err(err: std::io::Error) -> anyhow::Error {
    use std::io::ErrorKind::*;
    let msg = match err.kind() {
        UnexpectedEof | InvalidInput | InvalidData => ERR_CORRUPT,
        NotADirectory | IsADirectory | AlreadyExists | InvalidFilename => ERR_CONFLICT,
        _ => return err.into(),
    };
    anyhow::Error::from(err).context(crate::Shown(msg.into()))
}

fn extract_tar_gz<R: Read>(reader: R, dest: &Path) -> Result<()> {
    let mut buffered = BufReader::new(reader);
    if !buffered.fill_buf()?.starts_with(&GZIP_MAGIC) {
        refuse!("{ERR_NOT_GZIP}");
    }
    fs::create_dir(dest)?;

    let decoder = flate2::read::GzDecoder::new(buffered).take(MAX_DECOMPRESSED_STREAM);
    let mut tar = tar::Archive::new(decoder);
    tar.set_mask(0o022);

    let unpacked = unpack_bounded(&mut tar, dest);
    let mut stream = tar.into_inner();
    let mut extra_byte = 0usize;
    if unpacked.is_ok() {
        std::io::copy(&mut (&mut stream).take(MAX_TRAILER_PAD), &mut std::io::sink())
            .map_err(classify_io_err)?;
        extra_byte = stream.read(&mut [0u8; 1]).map_err(classify_io_err)?;
    }

    if stream.limit() == 0 {
        refuse!("主题包解压后超过 {} MiB", MAX_TOTAL_EXPANDED >> 20);
    }
    unpacked?;
    if extra_byte != 0 {
        refuse!("主题包在 tar 结尾之后还有超过 1 MiB 的数据，包本身有问题，请联系主题作者");
    }
    Ok(())
}

fn unpack_bounded<R: Read>(archive: &mut tar::Archive<R>, dest: &Path) -> Result<()> {
    let mut total_bytes = 0u64;
    let mut file_count = 0usize;
    let mut dir_set: HashSet<PathBuf> = HashSet::new();

    for (idx, raw_entry) in archive.entries()?.enumerate() {
        let mut entry = raw_entry.context(crate::Shown(ERR_CORRUPT.into()))?;
        if idx >= MAX_ENTRIES {
            refuse!("主题包里的条目超过 {MAX_ENTRIES} 个");
        }
        let kind = entry.header().entry_type();
        let is_pax_global = kind.is_pax_global_extensions();
        if !kind.is_file() && !kind.is_dir() && !is_pax_global {
            refuse!("主题包里有不支持的条目：{}", entry.path()?.display());
        }
        let len = entry.size();
        if len > MAX_SINGLE_FILE {
            refuse!("{} 超过单个文件 {} MiB 的上限", entry.path()?.display(), MAX_SINGLE_FILE >> 20);
        }
        if total_bytes > MAX_TOTAL_EXPANDED - len {
            refuse!("主题包解压后超过 {} MiB", MAX_TOTAL_EXPANDED >> 20);
        }
        total_bytes += len;
        if is_pax_global {
            continue;
        }

        let rel_path = entry.path()?.into_owned();
        if rel_path.as_os_str().len() > 4096 {
            refuse!("主题包里的路径过长");
        }
        if kind.is_file() {
            file_count += 1;
        }
        // A file contributes its parents; a directory also counts itself.
        for dir in rel_path.ancestors().skip(usize::from(kind.is_file())) {
            if dir.file_name().is_none() || !dir_set.insert(dir.to_owned()) {
                break;
            }
        }
        if file_count + dir_set.len() > MAX_ENTRIES {
            refuse!("主题包里的文件和目录超过 {MAX_ENTRIES} 个");
        }
        if !entry.unpack_in(dest).map_err(classify_io_err)? {
            refuse!("主题包里的路径越出了主题目录");
        }
    }
    Ok(())
}

fn generate_gzip_sidecars(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            generate_gzip_sidecars(&entry.path());
        } else if kind.is_file() {
            let _ = compress_asset(&entry.path());
        }
    }
}

fn compress_asset(path: &Path) -> Option<()> {
    let name = path.file_name()?.to_str()?;
    if name.ends_with(".gz") || name.ends_with(".br") {
        return None;
    }
    let raw = fs::read(path).ok().filter(|bytes| !bytes.is_empty())?;
    let gzip = crate::api::gzip_bytes(&raw).filter(|bytes| bytes.len() < raw.len())?;
    let output = path.with_file_name(format!("{name}.gz"));
    fs::write(&output, gzip).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(output, fs::Permissions::from_mode(0o644)).ok()?;
    }
    Some(())
}

fn promote_theme(themes_dir: &Path, staging: &Path, expect: Option<&str>) -> Result<Theme> {
    let Some(raw) = read_inside(staging, "theme.json") else {
        refuse!("主题包里没有 theme.json，下载的若是 Source code，换成 Releases 里的 theme.tar.gz");
    };
    let meta = decode_manifest(&raw)?;
    if !valid_short(&meta.short) {
        refuse!("theme.json 里的 short 不能作为目录名：{:?}", meta.short);
    }
    if let Some(wanted) = expect.filter(|&e| e != meta.short) {
        refuse!("这个包里是主题 {:?}，不是 {wanted:?}", meta.short);
    }
    if !staging.join("dist").join("index.html").is_file() {
        refuse!("主题包里没有 dist/index.html");
    }

    generate_gzip_sidecars(&staging.join("dist").join("assets"));

    let final_dir = themes_dir.join(&meta.short);
    let backup_dir = themes_dir.join(format!(".replaced-{}", &random_token()[..16]));
    let had_existing = final_dir.exists();
    if had_existing {
        fs::rename(&final_dir, &backup_dir)?;
    }
    match fs::rename(staging, &final_dir) {
        Ok(()) => {
            if had_existing {
                let _ = fs::remove_dir_all(&backup_dir);
            }
            Ok(meta)
        }
        Err(move_err) => {
            if had_existing {
                if let Err(rb_err) = fs::rename(&backup_dir, &final_dir) {
                    return Err(anyhow::anyhow!(
                        "theme publish failed ({move_err}); rollback from {} also failed ({rb_err})",
                        backup_dir.display()
                    ));
                }
            }
            Err(move_err.into())
        }
    }
}

enum Preview {
    Disk(fs::File),
    Embedded(std::borrow::Cow<'static, [u8]>),
}

fn open_preview(themes_dir: &Path, short: &str) -> Option<Preview> {
    if !valid_short(short) {
        return None;
    }
    let pkg = themes_dir.join(short);
    if let Ok(stat) = fs::metadata(pkg.join(PREVIEW_FILE)) {
        if stat.len() > MAX_SINGLE_FILE {
            return None;
        }
        let file = ThemeDir(pkg.canonicalize().ok()?).file(PREVIEW_FILE)?;
        return fs::File::open(file).ok().map(Preview::Disk);
    }
    if short != "default" {
        return None;
    }
    Some(Preview::Embedded(EmbeddedPreview::get(PREVIEW_FILE)?.data))
}

pub fn preview(themes_dir: &Path, short: &str) -> Option<Vec<u8>> {
    match open_preview(themes_dir, short)? {
        Preview::Embedded(bytes) => Some(bytes.into_owned()),
        Preview::Disk(mut file) => {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).ok()?;
            Some(bytes)
        }
    }
}

pub fn remove(themes_dir: &Path, short: &str) -> Result<()> {
    if !valid_short(short) {
        refuse!("没有这个主题");
    }
    let base = ThemeDir(themes_dir.canonicalize()?);
    let Some(target) = base.directory(short) else {
        refuse!("没有这个主题");
    };
    fs::remove_dir_all(target.0)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::fixture::Package;

    fn shown(result: Result<Theme>) -> String {
        result.unwrap_err().downcast::<crate::Shown>().unwrap().0
    }

    #[test]
    fn path_containment_blocks_traversal_and_symlinks() {
        let tmp = crate::TempDir::new("theme-containment");
        let base = tmp.0.clone();
        let dist = base.join("pkg/dist");
        fs::create_dir_all(dist.join("assets")).unwrap();
        fs::write(dist.join("assets/ok.js"), "ok").unwrap();
        fs::write(base.join("secret"), "nope").unwrap();

        assert_eq!(read_inside(&dist, "assets/ok.js").unwrap(), b"ok");
        assert!(read_inside(&dist, "../../secret").is_none());
        assert!(read_inside(&dist, "/etc/passwd").is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("secret"), dist.join("assets/sym")).unwrap();
            assert!(read_inside(&dist, "assets/sym").is_none());
        }
    }

    #[test]
    fn size_and_entry_ceilings_are_enforced_at_boundary() {
        let tmp = crate::TempDir::new("theme-limits");
        let base = tmp.0.clone();
        let manifest = br#"{"name":"x","short":"x","description":"","version":"1","author":"a","url":""}"#;

        let install_sizes = |sizes: &[u64]| {
            let mut archive = Package::theme(manifest, b"x", 0o644);
            archive.directory("dist/");
            for (i, &size) in sizes.iter().enumerate() {
                archive.file(&format!("dist/{i}.bin"), &vec![0; size as usize], 0o644);
            }
            install(&base, archive.finish().as_slice(), None)
        };

        let headroom = MAX_TOTAL_EXPANDED - (manifest.len() as u64 + 1);
        assert!(install_sizes(&[MAX_SINGLE_FILE]).is_ok());
        assert!(install_sizes(&[MAX_SINGLE_FILE + 1]).is_err());
        let mut sizes = vec![MAX_SINGLE_FILE; 7];
        sizes.push(headroom - 7 * MAX_SINGLE_FILE);
        assert!(install_sizes(&sizes).is_ok());
        sizes.push(1);
        assert!(install_sizes(&sizes).is_err());

        let pack_entries = |total: usize| {
            let extra = (total - 3) % 2 == 1;
            let spread = (total - 3 - usize::from(extra)) / 2;
            let mut archive = Package::theme(manifest, b"x", 0o644);
            archive.directory("dist/");
            if extra {
                archive.file("dist/extra", b"x", 0o644);
            }
            for i in 0..spread {
                if i % 2 == 0 {
                    archive.directory(&format!("d{i}/"));
                }
                archive.file(&format!("d{i}/f"), b"x", 0o644);
            }
            install(&base, archive.finish().as_slice(), None)
        };
        assert!(pack_entries(MAX_ENTRIES).is_ok());
        assert_eq!(
            shown(pack_entries(MAX_ENTRIES + 1)),
            format!("主题包里的文件和目录超过 {MAX_ENTRIES} 个")
        );
    }

    #[test]
    fn install_replace_reject_corrupt_and_remove_lifecycle() {
        let tmp = crate::TempDir::new("theme-lifecycle");
        let base = tmp.0.clone();
        let manifest = r#"{"name":"RustProbe","short":"sample","description":"","version":"1","author":"a","url":""}"#.as_bytes();

        let load = |bytes: &[u8]| install(&base, bytes, None);
        let sample = |index: &[u8]| Package::theme(manifest, index, 0o666);
        let publish = |archive: Package| load(&archive.finish()).unwrap();
        assert_eq!(publish(sample(b"v1")).short, "sample");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(base.join("sample/dist/index.html")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644);
        }

        let mut second = sample(b"v2");
        second.file("dist/old.js", b"x", 0o666);
        publish(second);
        publish(sample(b"v3"));
        assert!(!base.join("sample/dist/old.js").exists());

        let mut incomplete = Package::new();
        incomplete.file("theme.json", manifest, 0o666);
        assert!(load(&incomplete.finish()).is_err());
        let mut linked = sample(b"x");
        linked.symlink("dist/l", "/etc/passwd");
        assert!(load(&linked.finish()).is_err());
        assert!(install(&base, sample(b"v4").finish().as_slice(), Some("other")).is_err());
        assert_eq!(shown(load(b"PK\x03\x04")), ERR_NOT_GZIP);

        let mut damaged = sample(b"v9").finish();
        assert_eq!(shown(load(&damaged[..damaged.len() / 2])), ERR_CORRUPT);
        let crc = damaged.len() - 8;
        damaged[crc] ^= 1;
        assert_eq!(shown(load(&damaged)), ERR_CORRUPT);
        assert_eq!(fs::read(base.join("sample/dist/index.html")).unwrap(), b"v3");

        let mut previewed = sample(b"v3");
        previewed.file("preview.png", b"PNG", 0o666);
        publish(previewed);
        assert_eq!(preview(&base, "sample").unwrap(), b"PNG");

        let def_m = r#"{"name":"默认主题","short":"default","description":"","version":"9","author":"a","url":""}"#.as_bytes();
        let mut replacement = Package::theme(def_m, b"d1", 0o666);
        replacement.file("preview.png", b"DISK", 0o666);
        publish(replacement);
        assert_eq!(preview(&base, "default").unwrap(), b"DISK");
        let app = crate::frontend::fixture::app_at(&base);
        let list = themes(&app).unwrap();
        assert_eq!(list.iter().filter(|t| t.short == "default").count(), 1);
        assert!(!list[0].builtin && list[0].version == "9");
        remove(&base, "default").unwrap();
        assert!(themes(&app).unwrap()[0].builtin);

        assert!(valid_short("my-theme_2") && !valid_short("../x") && !valid_short("a/b"));
        assert!(selectable(&app, "") && selectable(&app, "default") && selectable(&app, "sample"));
        remove(&base, "sample").unwrap();
        assert!(!selectable(&app, "sample"));
        assert!(remove(&base, "sample").is_err());
    }
}

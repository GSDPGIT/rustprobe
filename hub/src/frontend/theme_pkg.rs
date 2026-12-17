//! Theme catalog listing, safe tar.gz installation with size/entry budgets,
//! preview lookup, and deletion.

use std::{
    collections::HashSet,
    fs::{self, DirEntry},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
};
use anyhow::{Context, Result};
use crate::api::endpoint::{Deserialize, Serialize};
use crate::{App, auth::random_token};

pub(crate) const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_ENTRIES: usize = 2_000;
const MAX_SINGLE_FILE: u64 = 8 << 20;
const MAX_TOTAL_EXPANDED: u64 = 64 << 20;
const MAX_TRAILER_PAD: u64 = 1 << 20;
const MAX_DECOMPRESSED_STREAM: u64 = MAX_TOTAL_EXPANDED + MAX_TRAILER_PAD + (8 << 20);
const PREVIEW_FILE: &str = "preview.png";
const BUILTIN: &str = "default";

const ERR_CORRUPT: &str = "主题包损坏或不完整（可能没下载完），重新下载 theme.tar.gz 再试";
const ERR_CONFLICT: &str = "主题包里有同名的文件和目录，或者文件名过长，包本身有问题，请联系主题作者";
const ERR_NOT_GZIP: &str = "选的不是主题包：到主题仓库的 Releases 下载 theme.tar.gz，不要选 Source code";

// Only the update service needs to consume manifest values directly. Catalog
// flags are maintained here; a package never controls builtin or preview.
#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct Theme {
    name: String,
    pub(super) short: String,
    description: String,
    pub(crate) version: String,
    author: String,
    pub(crate) url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) selected: bool,
    #[serde(skip_deserializing)]
    builtin: bool,
    #[serde(skip_deserializing)]
    preview: bool,
}

impl Theme {
    pub(crate) fn extra_config_keys(&self) -> HashSet<String> {
        if self.builtin {
            return HashSet::new();
        }
        self.config
            .as_ref()
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("key").and_then(serde_json::Value::as_str))
            .filter(|k| {
                !k.is_empty()
                    && k.len() <= 64
                    && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .take(64)
            .map(str::to_owned)
            .collect()
    }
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
    fn open(path: &Path) -> Option<Self> {
        path.canonicalize().ok().map(Self)
    }

    fn package(&self, short: &str) -> Option<Self> {
        valid_short(short).then_some(short).and_then(|key| self.directory(key))
    }

    fn inspect(&self, entry: DirEntry, only: Option<&str>) -> Option<Theme> {
        let name = entry.file_name();
        let short = name.to_str()?;
        if only.is_some_and(|wanted| wanted != short) || !entry.file_type().ok()?.is_dir() {
            return None;
        }
        let root = self.package(short)?;
        root.dist()?;
        let manifest = root.read("theme.json")?;
        match decode_manifest(&manifest) {
            Ok(mut meta) if meta.short == short => {
                let url = meta.url.trim();
                if !url.is_empty() && !url.starts_with("https://") && !url.starts_with("http://") {
                    meta.url.clear();
                }
                Some(meta)
            }
            Ok(_) => None,
            Err(err) => {
                tracing::warn!("{short}/theme.json is not a valid manifest; the theme is left out: {err:#}");
                None
            }
        }
    }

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
    ThemeDir::open(root)?.read(rel)
}

pub(super) fn external_theme_dist(themes_dir: &Path, short: &str) -> Option<ThemeDir> {
    let key = if short.is_empty() { BUILTIN } else { short };
    ThemeDir::open(themes_dir)?.package(key)?.dist()
}

fn decode_manifest(raw: &[u8]) -> Result<Theme> {
    require!(raw.len() <= MAX_MANIFEST_BYTES, "theme.json 过大");
    serde_json::from_slice(raw).context(crate::Shown("theme.json 格式不对".into()))
}

fn builtin_theme() -> Theme {
    let mut theme = serde_json::from_str(include_str!("../../../web-theme/theme.json"))
        .unwrap_or_else(|_| Theme {
            name: "Default".into(),
            short: BUILTIN.into(),
            version: "1.0.0".into(),
            ..Theme::default()
        });
    theme.builtin = true;
    theme
}

// Share directory-entry matching (case and symlinks included). Point lookups
// stop at the first match and do not parse unrelated manifests or previews.
fn catalog<'a>(app: &App, only: Option<&'a str>) -> io::Result<impl Iterator<Item = Theme> + 'a> {
    let base = ThemeDir::open(&app.web.themes);
    let entries = base.as_ref().map(|root| fs::read_dir(&root.0)).transpose()?;
    Ok(entries.into_iter().flatten().filter_map(move |item| base.as_ref()?.inspect(item.ok()?, only)))
}

pub fn themes(app: &App) -> io::Result<Vec<Theme>> {
    let mut list = Vec::new();
    let mut replacement = None;
    for theme in catalog(app, None)? {
        match theme.short.as_str() {
            BUILTIN => replacement = Some(theme),
            _ => list.push(theme),
        }
    }
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list.insert(0, replacement.unwrap_or_else(builtin_theme));
    let wanted = app.db.get("theme").unwrap_or_default();
    let mut selected = 0;
    for (position, item) in list.iter_mut().enumerate() {
        if item.short == wanted {
            selected = position;
        }
        item.selected = false;
        item.preview = open_preview(&app.web.themes, &item.short).is_some();
    }
    list[selected].selected = true;
    Ok(list)
}

pub fn installed_theme(app: &App, short: &str) -> io::Result<Option<Theme>> {
    Ok(catalog(app, Some(short))?.next().or_else(|| (short == BUILTIN).then(builtin_theme)))
}

pub(crate) fn selectable(app: &App, short: &str) -> bool {
    short.is_empty() || short == BUILTIN || installed_theme(app, short).is_ok_and(|t| t.is_some())
}

pub fn install<R: Read>(themes_dir: &Path, archive: R, expect: Option<&str>) -> Result<Theme> {
    let staging = themes_dir.join(format!(".staging-{}", &random_token()[..16]));
    extract_tar_gz(archive, &staging)
        .and_then(|()| promote_theme(themes_dir, &staging, expect))
        .inspect_err(|_| { let _ = fs::remove_dir_all(staging); })
}

fn classify_io_err(err: std::io::Error) -> anyhow::Error {
    use io::ErrorKind::*;
    let msg = match err.kind() {
        UnexpectedEof | InvalidInput | InvalidData => ERR_CORRUPT,
        NotADirectory | IsADirectory | AlreadyExists | InvalidFilename => ERR_CONFLICT,
        _ => return err.into(),
    };
    anyhow::Error::from(err).context(crate::Shown(msg.into()))
}

fn extract_tar_gz<R: Read>(reader: R, dest: &Path) -> Result<()> {
    let mut buffered = BufReader::new(reader);
    require!(buffered.fill_buf()?.starts_with(&GZIP_MAGIC), "{ERR_NOT_GZIP}");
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

    require!(stream.limit() > 0, "主题包解压后超过 {} MiB", MAX_TOTAL_EXPANDED >> 20);
    unpacked?;
    validate!(extra_byte == 0, "主题包在 tar 结尾之后还有超过 1 MiB 的数据，包本身有问题，请联系主题作者")
}

fn unpack_bounded<R: Read>(archive: &mut tar::Archive<R>, dest: &Path) -> Result<()> {
    let mut total_bytes = 0u64;
    let mut file_count = 0usize;
    let mut dir_set: HashSet<PathBuf> = HashSet::new();

    for (idx, raw_entry) in archive.entries()?.enumerate() {
        let mut entry = raw_entry.context(crate::Shown(ERR_CORRUPT.into()))?;
        require!(idx < MAX_ENTRIES, "主题包里的条目超过 {MAX_ENTRIES} 个");
        let kind = entry.header().entry_type();
        let is_pax_global = kind.is_pax_global_extensions();
        require!(kind.is_file() || kind.is_dir() || is_pax_global, "主题包里有不支持的条目：{}", entry.path()?.display());
        let len = entry.size();
        require!(len <= MAX_SINGLE_FILE, "{} 超过单个文件 {} MiB 的上限", entry.path()?.display(), MAX_SINGLE_FILE >> 20);
        require!(total_bytes <= MAX_TOTAL_EXPANDED - len, "主题包解压后超过 {} MiB", MAX_TOTAL_EXPANDED >> 20);
        total_bytes += len;
        if is_pax_global {
            continue;
        }

        let rel_path = entry.path()?;
        require!(rel_path.as_os_str().len() <= 4096, "主题包里的路径过长");
        file_count += usize::from(kind.is_file());
        // A file contributes its parents; a directory also counts itself.
        for dir in rel_path.ancestors().skip(usize::from(kind.is_file())) {
            if dir.file_name().is_none() || !dir_set.insert(dir.to_owned()) {
                break;
            }
        }
        require!(file_count + dir_set.len() <= MAX_ENTRIES, "主题包里的文件和目录超过 {MAX_ENTRIES} 个");
        require!(entry.unpack_in(dest).map_err(classify_io_err)?, "主题包里的路径越出了主题目录");
    }
    Ok(())
}

fn generate_gzip_sidecars(dir: &Path) {
    for asset in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = asset.path();
        match asset.file_type() {
            Ok(kind) if kind.is_dir() => generate_gzip_sidecars(&path),
            Ok(kind) if kind.is_file() => { let _ = compress_asset(&path); }
            _ => {}
        }
    }
}

fn compress_asset(path: &Path) -> Option<()> {
    let name = path.file_name()?.to_str()
        .filter(|value| !value.ends_with(".gz") && !value.ends_with(".br"))?;
    let raw = fs::read(path).ok().filter(|bytes| !bytes.is_empty())?;
    let gzip = crate::api::gzip_bytes(&raw).filter(|bytes| bytes.len() < raw.len())?;
    let output = path.with_file_name(format!("{name}.gz"));
    crate::storage_io::write_asset(&output, &gzip).ok()
}

fn promote_theme(themes_dir: &Path, staging: &Path, expect: Option<&str>) -> Result<Theme> {
    let Some(raw) = read_inside(staging, "theme.json") else {
        refuse!("主题包里没有 theme.json，下载的若是 Source code，换成 Releases 里的 theme.tar.gz");
    };
    let meta = decode_manifest(&raw)?;
    require!(valid_short(&meta.short), "theme.json 里的 short 不能作为目录名：{:?}", meta.short);
    if let Some(wanted) = expect.filter(|&e| e != meta.short) {
        refuse!("这个包里是主题 {:?}，不是 {wanted:?}", meta.short);
    }
    let dist = staging.join("dist");
    require!(dist.join("index.html").is_file(), "主题包里没有 dist/index.html");

    generate_gzip_sidecars(&dist.join("assets"));

    let final_dir = themes_dir.join(&meta.short);
    let backup_dir = themes_dir.join(format!(".replaced-{}", &random_token()[..16]));
    if !final_dir.exists() {
        fs::rename(staging, final_dir)?;
        return Ok(meta);
    }
    fs::rename(&final_dir, &backup_dir)?;
    if let Err(move_err) = fs::rename(staging, &final_dir) {
        if let Err(rb_err) = fs::rename(&backup_dir, &final_dir) {
            anyhow::bail!(
                "theme publish failed ({move_err}); rollback from {} also failed ({rb_err})",
                backup_dir.display()
            );
        }
        return Err(move_err.into());
    }
    let _ = fs::remove_dir_all(backup_dir);
    Ok(meta)
}

// Catalog probes do not read a PNG. Keep dev reloads from the source
// tree, but embed just the single known file in production.
enum Preview {
    Disk(fs::File),
    #[cfg(not(debug_assertions))]
    Builtin,
}

fn open_preview(themes_dir: &Path, short: &str) -> Option<Preview> {
    let pkg = themes_dir.join(valid_short(short).then_some(short)?);
    match fs::metadata(pkg.join(PREVIEW_FILE)) {
        Ok(stat) if stat.len() <= MAX_SINGLE_FILE => {
            let path = ThemeDir::open(&pkg)?.file(PREVIEW_FILE)?;
            fs::File::open(path).ok().map(Preview::Disk)
        }
        #[cfg(debug_assertions)]
        Err(_) if short == BUILTIN => {
            let image = concat!(env!("CARGO_MANIFEST_DIR"), "/../web-theme/preview.png");
            fs::File::open(image).ok().map(Preview::Disk)
        }
        #[cfg(not(debug_assertions))]
        Err(_) if short == BUILTIN => Some(Preview::Builtin),
        _ => None,
    }
}

pub fn preview(themes_dir: &Path, short: &str) -> Option<Vec<u8>> {
    match open_preview(themes_dir, short)? {
        #[cfg(not(debug_assertions))]
        Preview::Builtin => Some(include_bytes!("../../../web-theme/preview.png").to_vec()),
        Preview::Disk(mut file) => {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).ok()?;
            Some(bytes)
        }
    }
}

pub fn remove(themes_dir: &Path, short: &str) -> Result<()> {
    let missing = || crate::Shown("没有这个主题".into());
    let key = valid_short(short).then_some(short).with_context(missing)?;
    let target = ThemeDir(themes_dir.canonicalize()?).directory(key).with_context(missing)?;
    fs::remove_dir_all(target.0).map_err(Into::into)
}

scenarios! {
    shared {
        use crate::frontend::fixture::{Package, manifest};

        fn shown(result: Result<Theme>) -> String {
            result.unwrap_err().downcast::<crate::Shown>().unwrap().0
        }
    }

    @check(tmp = crate::scratch::TempDir::new("theme-containment")) {
        path_containment_blocks_traversal_and_symlinks {
            let base = &tmp.0;
            let dist = base.join("pkg/dist");
            tmp.write("pkg/dist/assets/ok.js", b"ok");
            tmp.write("secret", b"nope");

            assert_eq!(read_inside(&dist, "assets/ok.js").unwrap(), b"ok");
            for outside in ["../../secret", "/etc/passwd"] {
                assert!(read_inside(&dist, outside).is_none(), "{outside}");
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(base.join("secret"), dist.join("assets/sym")).unwrap();
                assert!(read_inside(&dist, "assets/sym").is_none());
            }
        }
    }

    @check(tmp = crate::scratch::TempDir::new("theme-limits")) {
        size_and_entry_ceilings_are_enforced_at_boundary {
            let base = &tmp.0;
            let spec = manifest("x", "x", "1");
            let package = |fill: &dyn Fn(&mut Package)| {
                let mut archive = Package::theme(&spec, b"x", 0o644);
                archive.directory("dist/");
                fill(&mut archive);
                install(base, archive.finish().as_slice(), None)
            };
            let install_sizes = |sizes: &[u64]| package(&|archive| {
                for (index, bytes) in sizes.iter().copied().enumerate() {
                    archive.zeros(&format!("dist/{index}.bin"), bytes);
                }
            });

            let headroom = MAX_TOTAL_EXPANDED - (spec.len() as u64 + 1);
            assert!(install_sizes(&[MAX_SINGLE_FILE]).is_ok());
            assert!(install_sizes(&[MAX_SINGLE_FILE + 1]).is_err());
            let mut sizes = vec![MAX_SINGLE_FILE; 7];
            sizes.push(headroom - 7 * MAX_SINGLE_FILE);
            assert!(install_sizes(&sizes).is_ok());
            sizes.push(1);
            assert!(install_sizes(&sizes).is_err());

            let pack_entries = |total: usize| package(&|archive| {
                // Three fixed entries, then pairs (directory + file). Alternate
                // explicit and implicit directories; both count against the limit.
                let remaining = total - 3;
                for index in 0..remaining / 2 {
                    if index & 1 == 0 {
                        archive.directory(&format!("d{index}/"));
                    }
                    archive.file(&format!("d{index}/f"), b"x", 0o644);
                }
                if remaining & 1 != 0 {
                    archive.file("dist/extra", b"x", 0o644);
                }
            });
            assert!(pack_entries(MAX_ENTRIES).is_ok());
            assert_eq!(
                shown(pack_entries(MAX_ENTRIES + 1)),
                format!("主题包里的文件和目录超过 {MAX_ENTRIES} 个")
            );
        }
    }

    @check(tmp = crate::scratch::TempDir::new("theme-lifecycle")) {
        install_replace_reject_corrupt_and_remove_lifecycle {
            let base = &tmp.0;
            let sample_meta = manifest("RustProbe", "sample", "1");

            let load = |bytes: &[u8]| install(base, bytes, None);
            let sample = |index: &[u8]| Package::theme(&sample_meta, index, 0o666);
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
            incomplete.file("theme.json", &sample_meta, 0o666);
            assert!(load(&incomplete.finish()).is_err());
            let mut linked = sample(b"x");
            linked.symlink("dist/l", "/etc/passwd");
            assert!(load(&linked.finish()).is_err());
            assert!(install(base, sample(b"v4").finish().as_slice(), Some("other")).is_err());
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
            assert_eq!(preview(base, "sample").unwrap(), b"PNG");

            let mut replacement = Package::theme(&manifest("默认主题", "default", "9"), b"d1", 0o666);
            replacement.file("preview.png", b"DISK", 0o666);
            publish(replacement);
            let app = crate::frontend::fixture::app_at(base);
            let check_default = |builtin: bool| {
                let catalog = themes(&app).unwrap();
                let defaults: Vec<_> = catalog.iter().filter(|item| item.short == "default").collect();
                assert_eq!(defaults.len(), 1);
                assert_eq!(catalog[0].short, "default");
                assert_eq!(catalog[0].builtin, builtin);
                let current = installed_theme(&app, "default").unwrap().unwrap();
                assert_eq!(catalog[0].version, current.version);
                assert_eq!(current.builtin, builtin);
                if !builtin {
                    assert_eq!(current.version, "9");
                    assert_eq!(preview(base, "default").as_deref(), Some(b"DISK".as_slice()));
                }
            };
            check_default(false);
            remove(base, "default").unwrap();
            check_default(true);

            assert!(valid_short("my-theme_2") && !valid_short("../x") && !valid_short("a/b"));
            assert!(selectable(&app, "") && selectable(&app, "default") && selectable(&app, "sample"));
            remove(base, "sample").unwrap();
            assert!(!selectable(&app, "sample"));
            assert!(remove(base, "sample").is_err());
        }
    }
}

//! Build script: watches monorepo frontend artifacts and precompresses hashed
//! release assets into `OUT_DIR/packed.rs` (Brotli q11 + Gzip level 9).

use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const ASSET_TABLES: [(&str, &str); 2] = [
    ("ADMIN", "../web-admin/dist"),
    ("THEME", "../web-theme/dist"),
];

fn main() -> io::Result<()> {
    for asset in ["../web-theme/theme.json", "../web-theme/preview.png"] {
        println!("cargo:rerun-if-changed={asset}");
    }
    println!("cargo:rustc-check-cfg=cfg(packed_assets)");
    let pack = env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_none();
    if pack {
        println!("cargo:rustc-cfg=packed_assets");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("missing OUT_DIR"));
    let mut generated = Vec::new();
    for (symbol, dist) in ASSET_TABLES {
        println!("cargo:rerun-if-changed={dist}");
        let root = Path::new(dist);
        let table = out.join(symbol);
        let _ = fs::remove_dir_all(&table);
        writeln!(generated, "pub static {symbol}: &[(&str, Body)] = &[")?;
        if pack {
            let mut paths = Vec::new();
            walk_assets(root, "assets", &mut paths);
            paths.sort_unstable();
            for rel in paths {
                let source = root.join(&rel).canonicalize()?;
                let body = compress_asset(&source, &table.join(&rel))?;
                writeln!(generated, "    ({rel:?}, {body}),")?;
            }
        }
        writeln!(generated, "];")?;
    }
    fs::write(out.join("packed.rs"), generated)
}

fn walk_assets(root: &Path, prefix: &str, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(root.join(prefix)) else {
        return;
    };
    for item in entries {
        let item = item.expect("dir entry");
        let file_name = item.file_name().into_string().expect("utf-8 asset filename");
        let rel = format!("{prefix}/{file_name}");
        if item.file_type().expect("entry file type").is_dir() {
            walk_assets(root, &rel, out);
        } else {
            out.push(rel);
        }
    }
}

fn verify_roundtrip(original: &[u8], gzip: &[u8], brotli: &[u8], src: &Path) -> io::Result<()> {
    let mut decoded = Vec::with_capacity(original.len());
    let mut verify = |codec: &str, stream: &mut dyn Read| {
        decoded.clear();
        stream.read_to_end(&mut decoded)?;
        assert_eq!(decoded, original, "{codec} mismatch for {}", src.display());
        Ok::<_, io::Error>(())
    };
    verify("gzip", &mut flate2::read::GzDecoder::new(gzip))?;
    verify("brotli", &mut brotli::Decompressor::new(brotli, 4096))
}

fn compress_asset(src: &Path, dest_base: &Path) -> io::Result<String> {
    let raw = fs::read(src)?;

    let mut gz_enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz_enc.write_all(&raw)?;
    let gz_bytes = gz_enc.finish()?;
    if gz_bytes.len() >= raw.len() {
        return Ok(format!("Body::Raw(include_bytes!({src:?}))"));
    }

    let mut br_enc = brotli::CompressorWriter::new(Vec::new(), 4096, 11, 22);
    br_enc.write_all(&raw)?;
    let br_bytes = br_enc.into_inner();

    verify_roundtrip(&raw, &gz_bytes, &br_bytes, src)?;

    let br_file = PathBuf::from(format!("{}.br", dest_base.display()));
    let gz_file = PathBuf::from(format!("{}.gz", dest_base.display()));
    fs::create_dir_all(dest_base.parent().expect("asset parent dir"))?;
    fs::write(&br_file, br_bytes)?;
    fs::write(&gz_file, gz_bytes)?;

    Ok(format!("Body::Compressed {{ br: include_bytes!({br_file:?}), gzip: include_bytes!({gz_file:?}) }}"))
}

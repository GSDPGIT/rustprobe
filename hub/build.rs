//! Build script: watches monorepo frontend artifacts and precompresses hashed
//! release assets into `OUT_DIR/packed.rs` (Brotli q11 + Gzip level 9).

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::{env, fs};

const WATCH_PATHS: [&str; 4] = [
    "../web-admin/dist",
    "../web-theme/dist",
    "../web-theme/theme.json",
    "../web-theme/preview.png",
];

const ASSET_TABLES: [(&str, &str); 2] = [
    ("ADMIN", "../web-admin/dist"),
    ("THEME", "../web-theme/dist"),
];

fn main() {
    for rel in WATCH_PATHS {
        println!("cargo:rerun-if-changed={rel}");
    }
    println!("cargo:rustc-check-cfg=cfg(packed_assets)");

    let is_release = env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_none();
    if is_release {
        println!("cargo:rustc-cfg=packed_assets");
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("missing OUT_DIR"));
    let mut generated = String::new();

    for (symbol, dist_dir) in ASSET_TABLES {
        let mut rel_paths = Vec::new();
        if is_release {
            walk_assets(Path::new(dist_dir), "assets", &mut rel_paths);
        }
        rel_paths.sort();

        let table_dir = out_dir.join(symbol);
        let _ = fs::remove_dir_all(&table_dir);

        let _ = writeln!(generated, "pub static {symbol}: &[(&str, Body)] = &[");
        for rel in rel_paths {
            let abs_src = Path::new(dist_dir)
                .join(&rel)
                .canonicalize()
                .expect("canonicalize asset path");
            let entry_expr = compress_asset(&abs_src, &table_dir.join(&rel));
            let _ = writeln!(generated, "    ({rel:?}, {entry_expr}),");
        }
        let _ = writeln!(generated, "];");
    }

    fs::write(out_dir.join("packed.rs"), generated).expect("write packed.rs");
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

fn verify_roundtrip(original: &[u8], gz_bytes: &[u8], br_bytes: &[u8], src: &Path) {
    let mut decoded = Vec::with_capacity(original.len());
    flate2::read::GzDecoder::new(gz_bytes)
        .read_to_end(&mut decoded)
        .expect("verify gzip decode");
    assert_eq!(decoded, original, "gzip mismatch for {}", src.display());

    decoded.clear();
    brotli::Decompressor::new(br_bytes, 4096)
        .read_to_end(&mut decoded)
        .expect("verify brotli decode");
    assert_eq!(decoded, original, "brotli mismatch for {}", src.display());
}

fn compress_asset(src: &Path, dest_base: &Path) -> String {
    let raw = fs::read(src).expect("read frontend asset");

    let mut gz_enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz_enc.write_all(&raw).expect("encode gzip");
    let gz_bytes = gz_enc.finish().expect("finish gzip");
    if gz_bytes.len() >= raw.len() {
        return format!("Body::Plain(include_bytes!({src:?}))");
    }

    let mut br_enc = brotli::CompressorWriter::new(Vec::new(), 4096, 11, 22);
    br_enc.write_all(&raw).expect("encode brotli");
    let br_bytes = br_enc.into_inner();

    verify_roundtrip(&raw, &gz_bytes, &br_bytes, src);

    let br_file = PathBuf::from(format!("{}.br", dest_base.display()));
    let gz_file = PathBuf::from(format!("{}.gz", dest_base.display()));
    fs::create_dir_all(dest_base.parent().expect("asset parent dir")).expect("mkdir asset dir");
    fs::write(&br_file, br_bytes).expect("write brotli file");
    fs::write(&gz_file, gz_bytes).expect("write gzip file");

    format!("Body::Packed {{ br: include_bytes!({br_file:?}), gzip: include_bytes!({gz_file:?}) }}")
}

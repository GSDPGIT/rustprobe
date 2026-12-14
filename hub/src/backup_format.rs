//! Streaming, authenticated backup envelopes. V2 encrypts the database key
//! alongside the SQLite snapshot and authenticates an explicit end marker.

use anyhow::{anyhow, bail, Result};
use flate2::{bufread::GzDecoder, write::GzEncoder, Compression};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;

pub const LEGACY: &[u8; 5] = b"RPBK1";
pub const MAGIC: &[u8; 5] = b"RPBK2";
const BLOCK: usize = 256 * 1024;
const TAG: usize = 16;
const MAX_ARCHIVE: u64 = crate::api::MAX_RESTORE;
const MAX_COMPRESSED: u64 = MAX_ARCHIVE + 1024 * 1024;

pub fn private_file(path: impl AsRef<Path>) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

pub fn validate_passphrase(value: &str) -> Result<()> {
    if value.trim().chars().count() < 16 || value.len() > 1024 {
        bail!("异地备份口令需要至少 16 个字符，最多 1024 字节");
    }
    Ok(())
}

fn v2_key(passphrase: &str, salt: &[u8; 16]) -> Result<LessSafeKey> {
    // Fixed v2 parameters for portability across Argon2 library upgrades.
    let params =
        argon2::Params::new(32 * 1024, 3, 1, Some(32)).map_err(|e| anyhow!("backup KDF parameters: {e}"))?;
    let mut bytes = [0; 32];
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(passphrase.trim().as_bytes(), salt, &mut bytes)
        .map_err(|e| anyhow!("backup KDF failed: {e}"))?;
    let key = UnboundKey::new(&CHACHA20_POLY1305, &bytes).map_err(|_| anyhow!("invalid encryption key"))?;
    Ok(LessSafeKey::new(key))
}

fn nonce(prefix: [u8; 4], index: u64) -> Nonce {
    let mut bytes = [0; 12];
    bytes[..4].copy_from_slice(&prefix);
    bytes[4..].copy_from_slice(&index.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}

struct FrameWriter<W> {
    output: W,
    key: LessSafeKey,
    prefix: [u8; 4],
    index: u64,
    chunk: Vec<u8>,
}

impl<W: Write> FrameWriter<W> {
    fn frame(&mut self) -> io::Result<()> {
        let len = (self.chunk.len() as u32).to_be_bytes();
        self.key
            .seal_in_place_append_tag(nonce(self.prefix, self.index), Aad::from(len), &mut self.chunk)
            .map_err(|_| io::Error::other("backup encryption failed"))?;
        self.output.write_all(&len)?;
        self.output.write_all(&self.chunk)?;
        self.chunk.clear();
        self.index += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        if !self.chunk.is_empty() {
            self.frame()?;
        }
        self.frame()?;
        self.output.flush()
    }
}

impl<W: Write> Write for FrameWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = data.len().min(BLOCK - self.chunk.len());
        self.chunk.extend_from_slice(&data[..n]);
        if self.chunk.len() == BLOCK {
            self.frame()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

pub fn seal(snapshot: &Path, archive: &Path, passphrase: &str, db_key: &[u8; 32]) -> Result<()> {
    validate_passphrase(passphrase)?;
    let mut input = File::open(snapshot)?.take(MAX_ARCHIVE + 1);
    let salt = rand::random::<[u8; 16]>();
    let prefix = rand::random::<[u8; 4]>();
    let key = v2_key(passphrase, &salt)?;
    let mut output = BufWriter::new(private_file(archive)?);
    output.write_all(MAGIC)?;
    output.write_all(&salt)?;
    output.write_all(&prefix)?;
    let mut gzip = GzEncoder::new(
        FrameWriter { output, key, prefix, index: 0, chunk: Vec::with_capacity(BLOCK + TAG) },
        Compression::default(),
    );
    gzip.write_all(db_key)?;
    if io::copy(&mut input, &mut gzip)? > MAX_ARCHIVE {
        bail!("数据库超过支持的备份大小");
    }
    gzip.finish()?.finish()?;
    Ok(())
}

fn copy_sqlite(input: impl Read, out: &mut File) -> Result<()> {
    let mut input = input.take(MAX_ARCHIVE + 1);
    if io::copy(&mut input, out)? > MAX_ARCHIVE {
        bail!("数据库超过支持的恢复大小");
    }
    out.sync_all()?;
    Ok(())
}

struct FrameReader<R> {
    input: R,
    key: LessSafeKey,
    prefix: [u8; 4],
    index: u64,
    total: u64,
    chunk: Vec<u8>,
    consumed: usize,
    short_frame: bool,
    finished: bool,
}

impl<R: Read> FrameReader<R> {
    fn next_frame(&mut self) -> io::Result<()> {
        let invalid = |msg| io::Error::new(io::ErrorKind::InvalidData, msg);
        let mut len_bytes = [0; 4];
        self.input.read_exact(&mut len_bytes)?;
        let len = u32::from_be_bytes(len_bytes) as usize;
        self.total += len as u64;
        if len > BLOCK || self.total > MAX_COMPRESSED || (len != 0 && self.short_frame) {
            return Err(invalid("备份分块大小无效"));
        }
        self.chunk.resize(len + TAG, 0);
        self.input.read_exact(&mut self.chunk)?;
        self.key
            .open_in_place(nonce(self.prefix, self.index), Aad::from(len_bytes), &mut self.chunk)
            .map_err(|_| invalid("备份认证失败，请检查恢复口令和文件完整性"))?;
        self.chunk.truncate(len);
        self.consumed = 0;
        self.index += 1;
        self.short_frame = len < BLOCK;
        if len == 0 {
            if self.input.read(&mut [0])? != 0 {
                return Err(invalid("备份结束标记之后有额外数据"));
            }
            self.finished = true;
        }
        Ok(())
    }
}

impl<R: Read> Read for FrameReader<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.finished {
            return Ok(0);
        }
        if self.consumed == self.chunk.len() {
            self.next_frame()?;
        }
        let remaining = &self.chunk[self.consumed..];
        let count = output.len().min(remaining.len());
        output[..count].copy_from_slice(&remaining[..count]);
        self.consumed += count;
        Ok(count)
    }
}

pub fn unseal_v2(mut input: impl Read, out: &mut File, passphrase: &str) -> Result<[u8; 32]> {
    validate_passphrase(passphrase)?;
    let mut salt = [0; 16];
    let mut prefix = [0; 4];
    input.read_exact(&mut salt)?;
    input.read_exact(&mut prefix)?;
    let frames = FrameReader {
        input,
        key: v2_key(passphrase, &salt)?,
        prefix,
        index: 0,
        total: 0,
        chunk: Vec::with_capacity(BLOCK + TAG),
        consumed: 0,
        short_frame: false,
        finished: false,
    };
    let mut gzip = GzDecoder::new(BufReader::new(frames));
    let mut key = [0; 32];
    gzip.read_exact(&mut key)?;
    copy_sqlite(&mut gzip, out)?;
    // The gzip end can precede the authenticated archive end. Require both.
    if !gzip.into_inner().fill_buf()?.is_empty() {
        bail!("备份 Gzip 数据之后有额外数据");
    }
    Ok(key)
}

pub fn unseal_legacy(
    mut input: impl Read,
    out: &mut File,
    secret: &[u8],
    header: &[u8; 5],
) -> Result<()> {
    // The legacy format authenticates a single buffer. Keep its recovery on
    // the offline CLI, where it does not compete with the live process.
    let mut salt = [0; 16];
    let mut nonce = [0; 12];
    input.read_exact(&mut salt)?;
    input.read_exact(&mut nonce)?;
    let mut sealed = Vec::new();
    input.take(MAX_COMPRESSED + 1).read_to_end(&mut sealed)?;
    if sealed.len() as u64 > MAX_COMPRESSED {
        bail!("旧版备份超过支持的恢复大小");
    }
    let legacy = super::derive_backup_key(secret, &salt, header)?;
    let compressed = legacy
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(header), &mut sealed)
        .map_err(|_| anyhow!("旧版备份认证失败"))?;
    let mut gzip = GzDecoder::new(&*compressed);
    copy_sqlite(&mut gzip, out)?;
    if !gzip.into_inner().is_empty() {
        bail!("旧版备份 Gzip 数据之后有额外数据");
    }
    Ok(())
}

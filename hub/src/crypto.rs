//! Envelope AEAD encryption (`ChaCha20-Poly1305`) for secrets stored at rest in
//! SQLite (`node.token`, `notify_channel.{target,secret}`, and credential
//! settings).
//!
//! Master key resolution order:
//! 1. `RUSTPROBE_SECRET_KEY` environment variable (SHA-256 hashed to 32 bytes);
//! 2. `<db_path>.key` beside the SQLite file (64-char hex of 32 random bytes,
//!    created automatically with `0600` permissions on Unix);
//! 3. Ephemeral 32 random bytes for `:memory:` databases.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};

use anyhow::{anyhow, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use sha2::{Digest, Sha256};
use tracing::warn;

pub const ENC_PREFIX: &str = "enc:v1:";

pub struct Keyring {
    key: LessSafeKey,
    raw: [u8; 32],
}

impl Keyring {
    pub fn from_bytes(raw: [u8; 32]) -> Result<Self> {
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, &raw)
            .map_err(|_| anyhow!("invalid ChaCha20-Poly1305 key"))?;
        Ok(Self { key: LessSafeKey::new(unbound), raw })
    }

    pub fn raw_bytes(&self) -> &[u8; 32] {
        &self.raw
    }

    pub fn load_or_create(db_path: &str, ensure_new_key_safe: impl FnOnce() -> Result<()>) -> Result<Self> {
        if let Ok(env_secret) = std::env::var("RUSTPROBE_SECRET_KEY") {
            let trimmed = env_secret.trim();
            if !trimmed.is_empty() {
                let raw: [u8; 32] = sha256_bytes(trimmed);
                return Self::from_bytes(raw);
            }
        }
        if db_path.is_empty() || db_path == ":memory:" || db_path.starts_with("file::memory:") {
            return Self::from_bytes(rand::random::<[u8; 32]>());
        }
        let key_path = format!("{db_path}.key");
        let raw = load_or_write_key_file(&key_path, ensure_new_key_safe)?;
        Self::from_bytes(raw)
    }

    /// Encrypts `plaintext` as `"enc:v1:<nonce_b64url>:<ct_tag_b64url>"`.
    /// Empty strings remain empty so "unset" predicates stay unchanged.
    pub fn seal(&self, plaintext: &str) -> Result<String> {
        if plaintext.is_empty() {
            return Ok(String::new());
        }
        let nonce_bytes = rand::random::<[u8; 12]>();
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let mut buf = plaintext.as_bytes().to_vec();
        self.key
            .seal_in_place_append_tag(nonce, Aad::empty(), &mut buf)
            .map_err(|_| anyhow!("ChaCha20-Poly1305 seal failed"))?;
        Ok(format!("{ENC_PREFIX}{}:{}", URL_SAFE_NO_PAD.encode(nonce_bytes), URL_SAFE_NO_PAD.encode(&buf)))
    }

    /// Decrypts a `"enc:v1:..."` value, returning `""` if authentication fails
    /// (e.g. key rotated or mismatched backup) so startup never panics. Values
    /// without the prefix are returned unchanged for seamless migration.
    pub fn open(&self, stored: &str) -> String {
        self.open_checked(stored).unwrap_or_else(|error| {
            warn!("{error}; check RUSTPROBE_SECRET_KEY or the .key file");
            String::new()
        })
    }

    pub fn open_checked(&self, stored: &str) -> Result<String> {
        let Some(rest) = stored.strip_prefix(ENC_PREFIX) else {
            return Ok(stored.to_owned());
        };
        let invalid = || anyhow!("invalid encrypted database credential");
        let (nonce_b64, ct_b64) = rest.split_once(':').ok_or_else(invalid)?;
        let nonce: [u8; 12] = URL_SAFE_NO_PAD.decode(nonce_b64)?.try_into().map_err(|_| invalid())?;
        let mut buf = URL_SAFE_NO_PAD.decode(ct_b64)?;
        let plain = self
            .key
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
            .map_err(|_| anyhow!("decrypting secret at rest failed"))?;
        Ok(std::str::from_utf8(plain)?.to_owned())
    }
}

pub(crate) fn decode_key_text(text: &str) -> [u8; 32] {
    let trimmed = text.trim();
    if let Ok(decoded) = hex::decode(trimmed) {
        if let Ok(arr) = <[u8; 32]>::try_from(decoded.as_slice()) {
            return arr;
        }
    }
    sha256_bytes(trimmed)
}

/// Both digests have a fixed length; compare every byte, including on mismatch.
pub(crate) fn equal_digest(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter().zip(right).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

pub(crate) fn sha256_bytes(input: impl AsRef<[u8]>) -> [u8; 32] {
    Sha256::digest(input).into()
}

// New keys, restores and upload chunks must be owner-only from creation.
pub(crate) fn private_options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts
}

pub(crate) fn private_file(path: impl AsRef<std::path::Path>) -> std::io::Result<fs::File> {
    private_options().write(true).create_new(true).open(path)
}

// Apply the same owner-only policy to the key, database and WAL sidecars.
pub(crate) fn restrict_owner_file(path: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn load_or_write_key_file(path: &str, ensure_new_key_safe: impl FnOnce() -> Result<()>) -> Result<[u8; 32]> {
    match fs::read_to_string(path) {
        Ok(existing) if !existing.trim().is_empty() => {
            restrict_owner_file(path);
            return Ok(decode_key_text(&existing));
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }

    ensure_new_key_safe()?;
    let generated = rand::random::<[u8; 32]>();
    let hex_text = hex::encode(generated);
    match private_file(path) {
        Ok(mut file) => {
            file.write_all(hex_text.as_bytes())?;
            file.sync_all()?;
            restrict_owner_file(path);
            Ok(generated)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let content = fs::read_to_string(path)?;
            if content.trim().is_empty() {
                fs::write(path, hex_text.as_bytes())?;
                restrict_owner_file(path);
                Ok(generated)
            } else {
                restrict_owner_file(path);
                Ok(decode_key_text(&content))
            }
        }
        Err(e) => Err(e.into()),
    }
}

scenarios! {
    shared {
        storage_case!(key_file_is_persisted_beside_database_and_reused_across_reopens, "keyring", |dir| {
            let db_path = dir.0.join("rustprobe.db").to_string_lossy().into_owned();
            let k1 = Keyring::load_or_create(&db_path, || Ok(())).unwrap();
            let ct = k1.seal("persisted-secret").unwrap();
            assert!(std::path::Path::new(&format!("{db_path}.key")).is_file());

            let k2 = Keyring::load_or_create(&db_path, || Ok(())).unwrap();
            assert_eq!(k2.open(&ct), "persisted-secret");
        });
    }

    @check {
        seal_and_open_round_trip_passthrough_and_fail_gracefully_on_wrong_key {
            let k1 = Keyring::from_bytes([0x11; 32]).unwrap();
            let k2 = Keyring::from_bytes([0x22; 32]).unwrap();

            assert_eq!(k1.seal("").unwrap(), "");
            assert_eq!(k1.open(""), "");
            assert_eq!(k1.open("legacy-plaintext-token"), "legacy-plaintext-token");

            let sealed_a = k1.seal("secret-node-token-123").unwrap();
            let sealed_b = k1.seal("secret-node-token-123").unwrap();
            assert!(sealed_a.starts_with(ENC_PREFIX));
            assert_ne!(sealed_a, sealed_b, "random 96-bit nonce per encryption");
            assert_eq!(k1.open(&sealed_a), "secret-node-token-123");
            assert_eq!(k1.open(&sealed_b), "secret-node-token-123");
            assert_eq!(k2.open(&sealed_a), "", "wrong key yields empty string instead of panicking");
            assert_eq!(k1.open("enc:v1:broken"), "");
        }
    }
}

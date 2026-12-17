//! Bounded, authenticated off-site SQLite backups and offline recovery.

use crate::api::endpoint::*;
use std::{
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
};

#[path = "backup_format.rs"]
mod format;

use anyhow::{anyhow, bail, Context as _, Result};
use chrono::Datelike;
use ring::aead::{LessSafeKey, UnboundKey, CHACHA20_POLY1305};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::hmac;
use sha2::{Digest as _, Sha256};
use crate::api::{answer, Shared};
use crate::auth::Admin;

const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const BACKUP_RETRY_DELAY: i64 = 900;
static BACKUP_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub use format::validate_passphrase;
use crate::storage_io::{private_dir, private_file, sync_directory};

struct HkdfLen32;

impl KeyType for HkdfLen32 {
    fn len(&self) -> usize {
        32
    }
}

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(parent: &Path) -> Result<Self> {
        let nonce = hex::encode(rand::random::<[u8; 16]>());
        let path = parent.join(format!(".rustprobe-backup-{nonce}"));
        private_dir(&path).context("无法创建备份工作目录")?;
        Ok(Self(path))
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) { self.cleanup(); }
}

impl ScratchDir {
    fn cleanup(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("could not remove backup scratch directory {}: {error}", self.0.display());
            }
        }
    }
}

fn parent_directory(file: &Path) -> &Path {
    file.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."))
}

fn derive_backup_key(secret_material: &[u8], salt: &[u8; 16], header: &[u8; 5]) -> Result<LessSafeKey> {
    let prk = Salt::new(HKDF_SHA256, salt).extract(secret_material);
    // The original v1 HKDF label is a format parameter, not a password.
    // Authenticate the original header and never retry after AEAD failure.
    let context = match header == format::LEGACY {
        true => "rustprobe-backup-v1".to_owned(),
        false => std::env::var("RUSTPROBE_BACKUP_V1_CONTEXT")
            .ok()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or_else(|| {
                anyhow!("旧版 v1 归档需要 RUSTPROBE_BACKUP_V1_CONTEXT，或使用归档生成时的 Hub 离线恢复")
            })?,
    };
    let info = [context.as_bytes()];
    let mut key_bytes = [0u8; 32];
    prk.expand(&info, HkdfLen32)
        .map_err(|_| anyhow!("HKDF expand failed"))?
        .fill(&mut key_bytes)
        .map_err(|_| anyhow!("HKDF fill failed"))?;
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, &key_bytes)
        .map_err(|_| anyhow!("ChaCha20-Poly1305 key init failed"))?;
    Ok(LessSafeKey::new(unbound))
}

// ---- Pure-Rust AWS Signature Version 4 (`s3` `PUT`) ----
fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&k, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

pub struct AwsSigV4Headers {
    pub authorization: String,
    pub amz_date: String,
    pub content_sha256: String,
}

fn sign_aws_v4_put(
    url: &reqwest::Url,
    region: &str,
    access_key: &str,
    secret_key: &str,
    content_sha256: String,
    amz_date: &str,
    date_stamp: &str,
) -> Result<AwsSigV4Headers> {
    let host = url.host_str().ok_or_else(|| anyhow!("S3 endpoint URL missing host"))?;
    let host_hdr = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    };
    let canonical_uri = url.path();
    let canonical_headers =
        format!("host:{host_hdr}\nx-amz-content-sha256:{content_sha256}\nx-amz-date:{amz_date}\n");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request =
        format!("PUT\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{content_sha256}");
    let credential_scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    );

    let k_secret = format!("AWS4{secret_key}");
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    Ok(AwsSigV4Headers { authorization, amz_date: amz_date.to_owned(), content_sha256 })
}

async fn upload_s3(app: &Shared, filename: &str, backup: &BackupFile) -> Result<()> {
    let endpoint = app.db.get("backup_s3_endpoint").unwrap_or_default();
    let endpoint = endpoint.trim().trim_end_matches('/');
    let bucket = app.db.get("backup_s3_bucket").unwrap_or_default();
    let bucket = bucket.trim().trim_matches('/');
    let access_key = app.db.get("backup_s3_access_key").unwrap_or_default();
    let secret_key = app.db.get("backup_s3_secret_key").unwrap_or_default();
    let region =
        app.db.get("backup_s3_region").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "auto".into());
    let prefix = app.db.get("backup_s3_prefix").unwrap_or_default();
    let prefix = prefix.trim().trim_matches('/');

    if endpoint.is_empty()
        || bucket.is_empty()
        || access_key.trim().is_empty()
        || secret_key.trim().is_empty()
    {
        bail!("请先完整填写 S3 / R2 Endpoint、Bucket、AccessKey 与 SecretKey");
    }
    let key_path = if prefix.is_empty() { filename.to_owned() } else { format!("{prefix}/{filename}") };
    let full_url = format!("{endpoint}/{bucket}/{key_path}");
    let parsed = crate::egress::public_https_url(&full_url)
        .ok_or_else(|| anyhow!("S3 Endpoint 必须为合法的公网 HTTPS 地址"))?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("S3 Endpoint 不允许查询参数或片段");
    }
    let clock = Utc::now();
    let amz_date = clock.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = clock.format("%Y%m%d").to_string();
    let sig = sign_aws_v4_put(
        &parsed,
        region.trim(),
        access_key.trim(),
        secret_key.trim(),
        backup.sha256.clone(),
        &amz_date,
        &date_stamp,
    )?;

    let request = crate::egress::backup_client()?
        .put(parsed)
        .header(header::AUTHORIZATION, sig.authorization)
        .header("x-amz-date", sig.amz_date)
        .header("x-amz-content-sha256", sig.content_sha256);
    backup.put(request, "S3").await
}

async fn upload_webdav(app: &Shared, filename: &str, backup: &BackupFile) -> Result<()> {
    let base = app.db.get("backup_webdav_url").unwrap_or_default();
    let base = base.trim().trim_end_matches('/');
    let user = app.db.get("backup_webdav_user").unwrap_or_default();
    let pass = app.db.get("backup_webdav_password").unwrap_or_default();

    if base.is_empty() {
        bail!("请先填写 WebDAV 目录 URL");
    }
    let put_url = format!("{base}/{filename}");
    let url = crate::egress::public_https_url(&put_url)
        .ok_or_else(|| anyhow!("WebDAV 地址必须为合法的公网 HTTPS 地址"))?;
    if url.query().is_some() || url.fragment().is_some() {
        bail!("WebDAV 目录不允许查询参数或片段");
    }
    let request = crate::egress::backup_client()?.put(url);
    let request = match user.trim() {
        "" => request,
        login => request.basic_auth(login, Some(pass.as_str())),
    };
    backup.put(request, "WebDAV").await
}

async fn upload_telegram(app: &Shared, filename: &str, backup: &BackupFile) -> Result<()> {
    if backup.len > 50_000_000 {
        bail!("备份超过 Telegram Bot API 文件大小上限");
    }
    let (token, chat_id) = app.db.read_settings(|settings| {
        let resolve = |key: &str, fallback: &str| {
            settings
                .get(key)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| settings.get(fallback))
                .map_or_else(String::new, String::clone)
        };
        (
            resolve("backup_telegram_token", "notify_telegram_token"),
            resolve("backup_telegram_chat_id", "notify_telegram_chat"),
        )
    });

    if token.trim().is_empty() || chat_id.trim().is_empty() {
        bail!("请先填写 Telegram Bot Token 与 Chat ID");
    }
    let token_clean = token.trim();
    if !token_clean.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_')) {
        bail!("Telegram Bot Token 格式无效");
    }

    let site_title = app.db.get("site_name").filter(|s| !s.is_empty()).unwrap_or_else(|| "RustProbe".into());
    let caption = format!("🔒 {site_title} 加密异地灾备 ({:.1} KiB)", backup.len as f64 / 1024.0);
    let file = reqwest::multipart::Part::stream_with_length(backup.body().await?, backup.len)
        .file_name(filename.to_owned())
        .mime_str("application/octet-stream")?;
    let form = reqwest::multipart::Form::new()
        .text("chat_id", chat_id.trim().to_owned())
        .text("caption", caption)
        .part("document", file);
    let url = format!("https://api.telegram.org/bot{token_clean}/sendDocument");
    // reqwest errors include request URLs; keep the bot token out of status logs.
    let request = crate::egress::backup_client()?.post(&url).multipart(form);
    let resp = upload(request, "Telegram", "Telegram API 返回").await?;
    // Refuse an application-level failure even when HTTP reports success.
    let mut resp = resp;
    let confirmed = async {
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|error| error.without_url())? {
            if body.len() + chunk.len() > 64 * 1024 {
                bail!("Telegram 确认响应超出大小限制");
            }
            body.extend_from_slice(&chunk);
        }
        let value: serde_json::Value = serde_json::from_slice(&body)?;
        if value["ok"].as_bool() != Some(true) || value["result"]["document"]["file_id"].as_str().is_none() {
            bail!("Telegram 未确认文档上传");
        }
        anyhow::Ok(())
    };
    let waited = tokio::time::timeout(UPLOAD_TIMEOUT, confirmed).await;
    waited.map_err(|_| anyhow!("Telegram 等待文档上传确认超时"))?
}

async fn upload(request: reqwest::RequestBuilder, provider: &str, service: &str) -> Result<reqwest::Response> {
    let resp = crate::egress::send_private(request, UPLOAD_TIMEOUT, || format!("{provider} 上传超时")).await?;
    crate::egress::require_success(resp.status(), service)?;
    Ok(resp)
}

struct BackupFile {
    scratch: ScratchDir,
    len: u64,
    sha256: String,
}

impl BackupFile {
    async fn put(&self, destination: reqwest::RequestBuilder, provider: &str) -> Result<()> {
        let request = destination
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, self.len)
            .body(self.body().await?);
        upload(request, provider, &format!("{provider} 服务返回")).await.map(drop)
    }

    async fn body(&self) -> Result<reqwest::Body> {
        let file = tokio::fs::File::open(self.scratch.0.join("archive.rpbk")).await?;
        Ok(reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file)))
    }
}

#[derive(Debug, serde::Serialize)]
struct BackupReceipt {
    #[serde(rename = "target")]
    dest: String,
    filename: String,
    bytes: u64,
    sha256: String,
    uploaded_at: i64,
}

struct ArchiveDigest<R> {
    input: R,
    bytes: u64,
    hash: Sha256,
}

impl<R: Read> ArchiveDigest<R> {
    fn new(input: R) -> Self {
        Self { input, bytes: 0, hash: Sha256::new() }
    }
}

impl<R: Read> Read for ArchiveDigest<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let count = self.input.read(out)?;
        self.bytes += count as u64;
        self.hash.update(&out[..count]);
        Ok(count)
    }
}

async fn create_and_upload(app: &Shared) -> Result<BackupReceipt> {
    let target = app.db.get("backup_target").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "s3".into());
    if !matches!(target.as_str(), "s3" | "webdav" | "telegram") {
        bail!("不支持的异地备份目标");
    }

    let db_file = app.db.file();
    if db_file.is_empty() {
        bail!("内存模式数据库不支持导出异地备份");
    }
    let passphrase = app.db.get("backup_passphrase").unwrap_or_default();
    validate_passphrase(&passphrase)?;
    let task = app.db_task(move |database| {
        let scratch = ScratchDir::new(parent_directory(Path::new(&db_file)))?;
        let snapshot = scratch.0.join("snapshot.db");
        let archive = scratch.0.join("archive.rpbk");
        database.backup_into(snapshot.to_str().ok_or_else(|| anyhow!("备份路径不是 UTF-8"))?)?;
        format::seal(&snapshot, &archive, &passphrase, database.keyring().raw_bytes())?;
        std::fs::remove_file(snapshot)?;
        let mut digest = ArchiveDigest::new(std::fs::File::open(&archive)?);
        std::io::copy(&mut digest, &mut std::io::sink())?;
        Ok(BackupFile { scratch, len: digest.bytes, sha256: hex::encode(digest.hash.finalize()) })
    });
    let backup = task.await?;

    let filename = format!(
        "rustprobe-{}-{}.db.gz.rpbk",
        Utc::now().format("%Y%m%d-%H%M%SZ"),
        hex::encode(rand::random::<[u8; 4]>())
    );
    match target.as_str() {
        "s3" => upload_s3(app, &filename, &backup).await?,
        "webdav" => upload_webdav(app, &filename, &backup).await?,
        "telegram" => upload_telegram(app, &filename, &backup).await?,
        _ => bail!("不支持的备份目标"),
    }
    Ok(BackupReceipt {
        dest: target,
        filename,
        bytes: backup.len,
        sha256: backup.sha256,
        uploaded_at: crate::unix_now(),
    })
}

async fn run_remote_backup(app: &Shared, slot: Option<String>) -> Result<BackupReceipt> {
    let permit = BACKUP_GATE.try_acquire().map_err(|_| anyhow!("已有备份正在运行"))?;
    let hub = app.clone();
    // The operation can outlive the HTTP request that started it. Keep its
    // concurrency permit and status update with the operation in that case.
    let handle = spawn_reserved(permit, async move {
        let outcome = create_and_upload(&hub).await;
        let (finished_at, status, receipt) = match &outcome {
            Ok(receipt) => (
                receipt.uploaded_at,
                format!("ok:{}:{}", receipt.dest, receipt.bytes),
                Some(serde_json::to_string(receipt)?),
            ),
            Err(error) => (crate::unix_now(), format!("error: {error}"), None),
        };
        if let Err(error) = hub.db.record_backup_attempt(finished_at, &status, receipt.as_deref(), slot.as_deref()) {
            tracing::warn!("recording backup result failed: {error}");
        }
        outcome
    });
    handle.await?
}

pub async fn trigger_backup_remote(Admin(app): Admin) -> Response {
    run_remote_backup(&app, None).await.map_or_else(
        |error| answer(StatusCode::BAD_GATEWAY, error.to_string()),
        |receipt| {
            let mut body = json!(receipt);
            body["ok"] = Value::Bool(true);
            Json(body).into_response()
        },
    )
}

pub async fn schedule_backups(app: Shared) {
    let runner = crate::runtime::poll_while(Duration::from_secs(60), || async {
        let slot = due_slot(&app.db, Utc::now()).filter(|_| BACKUP_GATE.available_permits() > 0);
        if let Some(key) = slot {
            let _ = run_remote_backup(&app, Some(key)).await;
        }
        true
    });
    runner.await
}

// Weekly backups catch up any time after Monday, unlike weekly digests.
fn due_slot(db: &crate::db::Db, now: chrono::DateTime<Utc>) -> Option<String> {
    let (weekly, hour, last_attempt, done) = db.read_settings(|settings| {
        let weekly = match settings.get("backup_schedule")?.as_str() {
            "daily" => false,
            "weekly" => true,
            _other => return Option::None,
        };
        let hour = settings.get("backup_hour").and_then(|v| v.parse::<u32>().ok()).unwrap_or(3).min(23);
        let last = settings.get("backup_last_at").and_then(|v| v.parse::<i64>().ok()).unwrap_or_default();
        Some((weekly, hour, last, settings.get("backup_last_slot").cloned()))
    })?;
    (now.timestamp().saturating_sub(last_attempt) >= BACKUP_RETRY_DELAY).then_some(())?;
    let zone = db.hub_zone();
    let mut day = zone.date(now);
    if weekly {
        day = day.checked_sub_days(chrono::Days::new(u64::from(day.weekday().num_days_from_monday())))?;
    }
    let scheduled = zone.instant(day.and_hms_opt(hour, 0, 0)?);
    let key = format!("{day}-{hour}");
    (scheduled <= now && done.as_ref() != Some(&key)).then_some(key)
}

struct RecoveryCredentials {
    passphrase: Option<String>,
    legacy_key: Option<PathBuf>,
}

impl RecoveryCredentials {
    fn from_environment() -> Self {
        let creds = Self {
            passphrase: std::env::var("RUSTPROBE_BACKUP_PASSPHRASE")
                .ok()
                .filter(|value| !value.trim().is_empty()),
            legacy_key: std::env::var_os("RUSTPROBE_BACKUP_KEY_FILE").map(PathBuf::from),
        };
        creds
    }
}

#[derive(Debug, serde::Serialize)]
struct VerifiedBackup {
    format: &'static str,
    bytes: u64,
    sha256: String,
    chunks_checked: u64,
    corrupt_chunks: u64,
}

fn open_backup(
    archive: &Path,
    staged: &Path,
    passphrase: Option<&str>,
    legacy_key: Option<&Path>,
) -> Result<(VerifiedBackup, [u8; 32])> {
    anyhow::ensure!(std::fs::metadata(archive)?.is_file(), "备份归档必须是普通文件");
    let mut input = BufReader::new(ArchiveDigest::new(std::fs::File::open(archive)?));
    let mut magic = [0; 5];
    input.read_exact(&mut magic).context("读取备份归档头失败")?;
    let mut output = private_file(staged)?;
    let (version, key) = match crate::storage_header::version(&magic, b"BK") {
        Some(2) => (
            "RPBK2",
            format::unseal_v2(
                &mut input,
                &mut output,
                passphrase.ok_or_else(|| anyhow!("请设置 RUSTPROBE_BACKUP_PASSPHRASE"))?,
            )?,
        ),
        Some(1) => {
            let path = legacy_key
                .ok_or_else(|| anyhow!("恢复旧版备份需要 RUSTPROBE_BACKUP_KEY_FILE 指向源机密钥"))?;
            let key_text = std::fs::read_to_string(path)?;
            anyhow::ensure!(!key_text.trim().is_empty(), "旧版备份的源机密钥文件为空");
            let key = crate::crypto::decode_key_text(&key_text);
            let secret = passphrase.map_or(key.as_slice(), |value| value.trim().as_bytes());
            format::unseal_legacy(&mut input, &mut output, secret, &magic)?;
            ("RPBK1", key)
        }
        _ => bail!("不支持的备份格式"),
    };
    drop(output);
    crate::db::Db::check_offline_backup(staged, key)?;
    let digest = input.into_inner();
    let verification = VerifiedBackup {
        format: version,
        bytes: digest.bytes,
        sha256: hex::encode(digest.hash.finalize()),
        chunks_checked: 0,
        corrupt_chunks: 0,
    };
    Ok((verification, key))
}

pub fn verify_offline(archive: &Path) -> Result<()> {
    let credentials = RecoveryCredentials::from_environment();
    let verification = verify_in(
        archive,
        &std::env::temp_dir(),
        credentials.passphrase.as_deref(),
        credentials.legacy_key.as_deref(),
    )?;
    println!("{}", serde_json::to_string(&verification)?);
    anyhow::Ok(())
}

fn verify_in(
    archive: &Path,
    temp: &Path,
    passphrase: Option<&str>,
    legacy_key: Option<&Path>,
) -> Result<VerifiedBackup> {
    let scratch = ScratchDir::new(temp)?;
    let staged = scratch.0.join("verify.db");
    let (mut verification, _) = open_backup(archive, &staged, passphrase, legacy_key)?;
    let conn = rusqlite::Connection::open(&staged)?;
    let sql = "SELECT node_id, hour_ts, samples, data FROM metric_chunk ORDER BY node_id, hour_ts";
    let mut query = conn.prepare(sql)?;
    let mut cursor = query.query([])?;
    let mut bad_locs = Vec::new();
    while let Some(rec) = cursor.next()? {
        let node_id: i64 = rec.get(0)?;
        let hour_ts: i64 = rec.get(1)?;
        let samples: i64 = rec.get(2)?;
        let blob = rec.get_ref(3)?.as_blob()?;
        verification.chunks_checked += 1;
        if crate::db::verify_metric_chunk(hour_ts, samples, blob).is_err() {
            verification.corrupt_chunks += 1;
            if bad_locs.len() < 10 {
                bad_locs.push(format!("node={node_id} hour={hour_ts}"));
            }
        }
    }
    if verification.corrupt_chunks > 0 {
        let summary = format!(
            "备份归档检测到 {}/{} 个损坏的 TSDB 块（样本定位：{}）",
            verification.corrupt_chunks,
            verification.chunks_checked,
            bad_locs.join(", ")
        );
        return Err(anyhow!(summary));
    }
    Ok(verification)
}

/// Recovers to a new file. Both the DB and the key must be moved together.
pub fn recover_offline(archive: &Path, database: &Path) -> Result<()> {
    let credentials = RecoveryCredentials::from_environment();
    recover_to(archive, database, credentials.passphrase.as_deref(), credentials.legacy_key.as_deref())
}

fn appended_path(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

fn require_absent(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => bail!("恢复目标已有文件或链接：{}", path.display()),
    }
}

fn recover_to(
    archive: &Path,
    database: &Path,
    passphrase: Option<&str>,
    legacy_key: Option<&Path>,
) -> anyhow::Result<()> {
    let key_path = appended_path(database, ".key");
    for path in [
        database.to_path_buf(),
        key_path.clone(),
        appended_path(database, "-journal"),
        appended_path(database, "-wal"),
        appended_path(database, "-shm"),
    ] {
        require_absent(&path)?;
    }
    let parent = parent_directory(database);
    let scratch = ScratchDir::new(parent)?;
    let staged = scratch.0.join("restore.db");
    let (_, key) = open_backup(archive, &staged, passphrase, legacy_key)?;
    {
        let db = rusqlite::Connection::open(&staged)?;
        let mode: String = db.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
        anyhow::ensure!(mode == "delete", "恢复文件不能切换为单文件日志模式");
        db.execute_batch(
            "PRAGMA synchronous=FULL;
             BEGIN; DELETE FROM session; DELETE FROM webpush_subscription WHERE scope = 'admin'; COMMIT;",
        )?;
    }
    // Windows requires a writable handle to flush a file to disk.
    std::fs::OpenOptions::new().write(true).open(&staged)?.sync_all()?;
    let stage_key = scratch.0.join("restore.db.key");
    let mut output_key = private_file(&stage_key)?;
    output_key.write_all(hex::encode(key).as_bytes())?;
    output_key.sync_all()?;
    drop(output_key);

    // Link within the destination filesystem without replacing any name. The
    // staged key itself survives only in the new key path after cleanup.
    std::fs::hard_link(&stage_key, &key_path).context("发布数据库密钥失败")?;
    let publish_db = (|| -> Result<()> {
        sync_directory(parent)?;
        for suffix in ["-journal", "-wal", "-shm"] {
            require_absent(&appended_path(database, suffix))?;
        }
        std::fs::hard_link(&staged, database).context("发布恢复数据库失败")
    })();
    if let Err(error) = publish_db {
        std::fs::remove_file(&key_path).context("撤回未发布数据库的密钥失败")?;
        return Err(error);
    }
    sync_directory(parent).context("数据库和密钥已发布，但无法确认目录持久化")
}

scenarios! {
    shared {
        use flate2::{write::GzEncoder, Compression};
        use ring::aead::{Aad, Nonce};
        use super::format::LEGACY as BACKUP_MAGIC;

        /// Compresses `raw_db` with gzip and seals it into an `RPBK1` AEAD blob:
        /// `b"RPBK1" (5) || salt (16) || nonce (12) || ciphertext || poly1305_tag (16)`.
        fn encrypt_backup_blob(raw_db: &[u8], secret_material: &[u8]) -> Result<Vec<u8>> {
            let mut gz = GzEncoder::new(Vec::new(), Compression::default());
            gz.write_all(raw_db)?;
            let compressed = gz.finish()?;

            let salt = rand::random::<[u8; 16]>();
            let nonce_bytes = rand::random::<[u8; 12]>();
            let key = derive_backup_key(secret_material, &salt, BACKUP_MAGIC)?;

            let mut payload = compressed;
            key.seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::from(BACKUP_MAGIC),
                &mut payload,
            )
            .map_err(|_| anyhow!("ChaCha20-Poly1305 backup encryption failed"))?;

            let mut sealed = Vec::with_capacity(5 + 16 + 12 + payload.len());
            sealed.extend_from_slice(BACKUP_MAGIC);
            sealed.extend_from_slice(&salt);
            sealed.extend_from_slice(&nonce_bytes);
            sealed.extend_from_slice(&payload);
            Ok(sealed)
        }

        fn decrypt_backup_blob(blob: &[u8], secret_material: &[u8]) -> Result<Vec<u8>> {
            use std::io::Read as _;
            if blob.len() < 5 + 16 + 12 + 16 || &blob[..5] != BACKUP_MAGIC {
                bail!("invalid RPBK1 backup header");
            }
            let mut salt = [0u8; 16];
            salt.copy_from_slice(&blob[5..21]);
            let mut nonce_bytes = [0u8; 12];
            nonce_bytes.copy_from_slice(&blob[21..33]);
            let key = derive_backup_key(secret_material, &salt, BACKUP_MAGIC)?;
            let mut ct = blob[33..].to_vec();
            let plain_gz = key
                .open_in_place(Nonce::assume_unique_for_key(nonce_bytes), Aad::from(BACKUP_MAGIC), &mut ct)
                .map_err(|_| anyhow!("RPBK1 authentication failed"))?;
            let mut plain = Vec::with_capacity(plain_gz.len());
            flate2::read::GzDecoder::new(&*plain_gz).read_to_end(&mut plain)?;
            Ok(plain)
        }

        storage_case!(streaming_backup_preserves_snapshot_and_key, "backup-v2", |tmp| {
            let snapshot = tmp.0.join("snapshot");
            let packed = tmp.0.join("archive");
            let opened = tmp.0.join("opened");
            let input: Vec<u8> = (0..700_000).map(|_| rand::random::<u8>()).collect();
            std::fs::write(&snapshot, &input).unwrap();
            let key = [42; 32];
            let pass = "a long test passphrase";
            format::seal(&snapshot, &packed, pass, &key).unwrap();
            let mut archive = BufReader::new(std::fs::File::open(&packed).unwrap());
            let mut magic = [0; 5];
            archive.read_exact(&mut magic).unwrap();
            assert_eq!(&magic, format::MAGIC);
            let mut recovered = private_file(&opened).unwrap();
            assert_eq!(format::unseal_v2(&mut archive, &mut recovered, pass).unwrap(), key);
            assert_eq!(std::fs::read(&opened).unwrap(), input);
        });

        storage_case!(offline_recovery_reopens_sealed_credentials_and_discards_sessions, "recover-v2", |tmp| {
            let source = tmp.0.join("source.db");
            let snapshot = tmp.0.join("snapshot.db");
            let archive = tmp.0.join("snapshot.rpbk");
            let recovered = tmp.0.join("recovered.db");
            let source = crate::db::Db::open(source.to_str().unwrap())?;
            source.set("backup_s3_secret_key", "test-provider-credential")?;
            source.create_session("inactive", crate::unix_now() + 3600)?;
            source.backup_into(snapshot.to_str().unwrap())?;
            let passphrase = "valid test backup password";
            format::seal(&snapshot, &archive, passphrase, source.keyring().raw_bytes()).unwrap();
            let contents = std::fs::read(&archive)?;
            let verified = verify_in(&archive, &tmp.0, Some(passphrase), None)?;
            assert_eq!(verified.format, "RPBK2");
            assert_eq!(verified.bytes, contents.len() as u64);
            assert_eq!(verified.sha256, hex::encode(Sha256::digest(&contents)));
            assert!(!recovered.exists());
            assert!(!appended_path(&recovered, ".key").exists());
            recover_to(&archive, &recovered, Some(passphrase), None)?;
            let database = crate::db::Db::open(recovered.to_str().unwrap())?;
            assert_eq!(database.get("backup_s3_secret_key").as_deref(), Some("test-provider-credential"));
            assert!(!database.session_valid("inactive"));
            assert!(source.session_valid("inactive"));
            let original = std::fs::read(&recovered)?;
            assert!(recover_to(&archive, &recovered, Some(passphrase), None).is_err());
            assert_eq!(std::fs::read(&recovered).unwrap(), original);
            #[cfg(target_family = "unix")]
            for path in [recovered.clone(), appended_path(&recovered, ".key")] {
                use std::os::unix::fs::PermissionsExt as _;
                assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            }
        });

        storage_case!(offline_recovery_rejects_wrong_password_truncation_and_trailing_data, "recover-damaged", |tmp| {
            let source = crate::db::Db::open(tmp.0.join("source.db").to_str().unwrap())?;
            let snapshot = tmp.0.join("snapshot");
            source.backup_into(snapshot.to_str().unwrap())?;
            let archive = tmp.0.join("archive");
            let recovered = tmp.0.join("restored.db");
            let passphrase = "valid test backup password";
            format::seal(&snapshot, &archive, passphrase, source.keyring().raw_bytes()).unwrap();
            assert!(recover_to(&archive, &recovered, Some("another valid password"), None).is_err());

            let original = std::fs::read(&archive)?;
            std::fs::write(&archive, &original[..original.len() - 1])?;
            assert!(verify_in(&archive, &tmp.0, Some(passphrase), None).is_err());
            let mut trailing = original.clone();
            trailing.push(1);
            std::fs::write(&archive, &trailing)?;
            assert!(verify_in(&archive, &tmp.0, Some(passphrase), None).is_err());
            let mut modified = original;
            modified[40] ^= 1;
            std::fs::write(&archive, &modified)?;
            assert!(recover_to(&archive, &recovered, Some(passphrase), None).is_err());
            assert!(!recovered.exists());
            assert!(!appended_path(&recovered, ".key").exists());
            assert!(!std::fs::read_dir(&tmp.0)?
                .any(|entry| { entry.unwrap().file_name().to_string_lossy().starts_with(".rustprobe-backup-") }));
        });

        storage_case!(offline_recovery_refuses_target_sidecars_and_links, "recover-sidecars", |tmp| {
            let archive = tmp.0.join("missing-archive");
            let recovered = tmp.0.join("restored.db");
            for suffix in ["", ".key", "-journal", "-wal", "-shm"] {
                let path = appended_path(&recovered, suffix);
                std::fs::write(&path, "existing file")?;
                let error = recover_to(&archive, &recovered, None, None).unwrap_err();
                assert!(error.to_string().contains("恢复目标已有文件或链接"));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), "existing file");
                std::fs::remove_file(path)?;
            }
            #[cfg(target_family = "unix")]
            {
                let key = appended_path(&recovered, ".key");
                std::os::unix::fs::symlink(&archive, &key).unwrap();
                let err_msg = recover_to(&archive, &recovered, None, None).unwrap_err().to_string();
                assert!(err_msg.contains("恢复目标已有文件或链接"));
                assert!(std::fs::symlink_metadata(key).unwrap().is_symlink());
            }
        });

        storage_case!(offline_legacy_verification_requires_the_original_database_key, "recover-legacy", |tmp| {
            let db_path = tmp.0.join("source.db");
            let source = crate::db::Db::open(db_path.to_str().unwrap())?;
            source.set("github_client_secret", "legacy-provider-credential")?;
            let snapshot = tmp.0.join("snapshot");
            source.backup_into(snapshot.to_str().unwrap())?;
            let archive = tmp.0.join("legacy.rpbk");
            let passphrase = "legacy archive password";
            let sealed = encrypt_backup_blob(&std::fs::read(&snapshot)?, passphrase.as_bytes())?;
            std::fs::write(&archive, sealed)?;
            let wrong_key = tmp.0.join("wrong.key");
            std::fs::write(&wrong_key, hex::encode([0u8; 32]))?;
            let verify_err = verify_in(&archive, &tmp.0, Some(passphrase), Some(&wrong_key))
                .unwrap_err()
                .to_string();
            assert!(verify_err.contains("加密凭据无法验证"));
            let key_path = appended_path(&db_path, ".key");
            assert_eq!(verify_in(&archive, &tmp.0, Some(passphrase), Some(&key_path)).unwrap().format, "RPBK1");

            let raw_key_archive = tmp.0.join("legacy-key-only.rpbk");
            let raw_db = std::fs::read(&snapshot)?;
            std::fs::write(&raw_key_archive, encrypt_backup_blob(&raw_db, source.keyring().raw_bytes())?)?;
            let restored = tmp.0.join("legacy-restored.db");
            recover_to(&raw_key_archive, &restored, None, Some(&key_path))?;
            let recovered = crate::db::Db::open(restored.to_str().unwrap())?;
            assert_eq!(recovered.get("github_client_secret").as_deref(), Some("legacy-provider-credential"));
        });

        storage_case!(database_startup_refuses_missing_and_wrong_keys, "check-startup-key", |tmp| {
            let db_path = tmp.0.join("db");
            let db_name = db_path.to_str().unwrap();
            let store = crate::db::Db::open(db_name)?;
            store.set("backup_passphrase", "sample recovery passphrase")?;
            drop(store);
            let key_path = appended_path(&db_path, ".key");
            let raw = std::fs::read(&key_path)?;
            std::fs::remove_file(&key_path)?;
            let error = crate::db::Db::open(db_name).err().unwrap();
            assert!(error.to_string().contains("数据库已有加密凭据"));
            assert!(!key_path.exists());
            std::fs::write(&key_path, hex::encode([0u8; 32]))?;
            let error = crate::db::Db::open(db_name).err().unwrap();
            assert!(error.to_string().contains("加密凭据无法验证"));
            std::fs::write(&key_path, &raw)?;
            let reopened = crate::db::Db::open(db_name)?;
            assert_eq!(reopened.get("backup_passphrase").as_deref(), Some("sample recovery passphrase"));
        });

        storage_case!(schema_22_seals_existing_github_oauth_secret, "migrate-github-secret", |tmp| {
            let path = tmp.0.join("db");
            let name = path.to_str().unwrap();
            drop(crate::db::Db::open(name).unwrap());
            let sql = rusqlite::Connection::open(&path)?;
            sql.execute_batch(
                "PRAGMA user_version = 21;
            INSERT INTO setting (key, value) VALUES ('github_client_secret', 'legacy-oauth-value');",
            )?;
            drop(sql);
            let store = crate::db::Db::open(name)?;
            assert_eq!(store.get("github_client_secret").as_deref(), Some("legacy-oauth-value"));
            let sql = rusqlite::Connection::open(&path)?;
            let stored: String = sql
                .query_row("SELECT value FROM setting WHERE key = 'github_client_secret'", [], |row| row.get(0))?;
            assert!(stored.starts_with(crate::crypto::ENC_PREFIX));
            assert!(!stored.contains("legacy-oauth-value"));
        });
    }

    @check {
        rpbk1_chacha20_poly1305_envelope_and_aws_sigv4_put_work {
            let raw = b"SQLite format 3\0synthetic-snapshot-pages-for-v5-test";
            let pass = b"correct-horse-battery-staple";
            let sealed = encrypt_backup_blob(raw, pass)?;
            assert_eq!(&sealed[..5], b"RPBK1");
            assert!(!sealed.windows(15).any(|w| w == b"SQLite format 3"));

            let opened = decrypt_backup_blob(&sealed, pass)?;
            assert_eq!(opened, raw);
            assert!(decrypt_backup_blob(&sealed, b"wrong-passphrase").is_err());

            let url = reqwest::Url::parse("https://s3.us-east-1.amazonaws.com/my-bucket/backups/test.rpbk")?;
            let sig = sign_aws_v4_put(
                &url,
                "us-east-1",
                "AKIAIOSFODNN7EXAMPLE",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                hex::encode(Sha256::digest(b"hello-backup")),
                "20261202T030000Z",
                "20261202",
            )?;
            assert!(sig
                .authorization
                .starts_with("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20261202/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="));
            assert_eq!(sig.authorization.split("Signature=").nth(1).unwrap().len(), 64);
        }
    }
}

//! v4.0 Zero-Trust Ed25519 Signed Remote Operations (`ops_exec` / `ops_result`).
//!
//! Security model:
//! - The Hub NEVER holds the admin's Ed25519 private key.
//! - Each Agent verifies every incoming `OpsExecParams` directly against its
//!   locally pinned 32-byte `RUSTPROBE_ADMIN_PUBKEY` (`--admin-pubkey`), enforcing
//!   that the request is bound to this node and deployment. A local journal
//!   records an operation before executing it and answers retries by request ID.
//! - The agent can inspect processes or restart a resource on its local allowlist.

use crate::transport::*;
#[cfg(target_os = "linux")]
use std::process::Stdio;
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
#[cfg(target_os = "linux")]
use tokio::process::Command;

const JOURNAL_LIMIT: usize = 4096;
const JOURNAL_RETENTION_SECS: i64 = 86_400;
const MAX_CLOCK_SKEW_SECS: i64 = 30;
const MAX_TTL_SECS: i64 = 300;
const MAX_BINARY_BYTES: usize = 16 * 1024 * 1024;
const UPGRADE_FETCH_DEADLINE: Duration = Duration::from_secs(45);
#[cfg(any(target_os = "linux", windows))]
const SELF_RESTART_ERR: &str = "The RustProbe Agent cannot restart its own service through this connection";

/// Pinned Ed25519 Release Signing Key (identical to Hub `AGENT_SIGNING_KEY` and CI signer).
/// An agent will NEVER install an update whose binary and release manifest do not verify
/// cryptographically under this embedded key.
const RELEASE_SIGNING_KEY: [u8; 32] = [
    0x5c, 0x09, 0x70, 0x7d, 0x14, 0x8f, 0x3c, 0xe0, 0x9a, 0x90, 0xf7, 0xbb, 0x05, 0xfd, 0x2d, 0xcb, 0xf5,
    0x2c, 0x77, 0x84, 0x70, 0x55, 0xfe, 0x2f, 0x79, 0x2c, 0xfe, 0x14, 0x57, 0xeb, 0x1b, 0xa5,
];

#[derive(Debug, Clone)]
pub struct UpgradeContext {
    pub host: String,
    pub port: u16,
    pub is_tls: bool,
    pub base_path: String,
    pub tls_cfg: ClientTls,
}

pub(crate) use wire_codec::{OpsIdentity, SignedCommand as OpsExecParams};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct OpsPayload {
    v: u8,
    req_id: String,
    node: String,
    deployment: String,
    #[serde(rename = "action")]
    op: String,
    #[serde(default, rename = "target")]
    subject: String,
    exp: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct OpsProcess {
    pid: u32,
    #[serde(rename = "name")]
    title: String,
    #[serde(rename = "cpu")]
    cpu_pct: f64,
    mem: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct OpsPort {
    proto: String,
    local: String,
    pid: u32,
    #[serde(rename = "name")]
    proc_name: String,
}

impl OpsProcess {
    fn sample(pid: u32, title: impl Into<String>, usage: f64, mem: u64) -> Self {
        let cpu_pct = (usage * 10.0).round() / 10.0;
        Self { pid, title: title.into(), cpu_pct, mem }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct OpsData {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    processes: Vec<OpsProcess>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ports: Vec<OpsPort>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    message: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OpsResult {
    req_id: String,
    ok: bool,
    error: String,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<Box<OpsData>>,
}

impl OpsResult {
    fn outcome(req_id: impl Into<String>, status: &str, error: String, data: Option<OpsData>) -> Self {
        let ok = data.is_some();
        let boxed = data.map(Box::new);
        OpsResult { req_id: req_id.into(), ok, error, status: status.into(), data: boxed }
    }

    fn err(req_id: impl Into<String>, msg: impl Into<String>) -> Self {
        Self::outcome(req_id, "rejected", msg.into(), None)
    }

    fn unknown(req_id: &str, reason: &str) -> Self {
        Self::outcome(req_id, "unknown", reason.into(), None)
    }

    // A failed command is a finished operation, not a rejected request.
    fn completed(id: &str, run: Result<(OpsData, bool), RestartFailure>) -> (Self, bool) {
        match run {
            Ok((data, restart)) => (Self::outcome(id, "finished", String::new(), Some(data)), restart),
            Err(RestartFailure::Failed(msg)) => (Self::outcome(id, "finished", msg, None), false),
            Err(RestartFailure::Unknown(msg)) => (Self::unknown(id, &msg), false),
        }
    }
}

/// Parses a 32-byte Ed25519 public key from 64-char hex or base64/base64url.
pub fn parse_admin_pubkey(raw: &str) -> Result<[u8; 32], String> {
    let clean = raw.trim();
    if clean.is_empty() {
        return Err("admin pubkey is empty".into());
    }
    if clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = [0u8; 32];
        for (i, slot) in out.iter_mut().enumerate() {
            let byte_str = &clean[i * 2..i * 2 + 2];
            *slot = u8::from_str_radix(byte_str, 16).map_err(|_| "invalid hex in admin pubkey")?;
        }
        return Ok(out);
    }
    let decoded = decode_b64_flexible(clean).ok_or_else(|| {
        "invalid --admin-pubkey: expected 64-char hex or 43-char Base64URL Ed25519 public key".to_owned()
    })?;
    <[u8; 32]>::try_from(decoded.as_slice())
        .map_err(|_| format!("invalid Ed25519 public key length: got {} bytes, expected 32", decoded.len()))
}

fn decode_b64_flexible(raw: &str) -> Option<Vec<u8>> {
    let encoded = raw.trim();
    (!encoded.is_empty()).then_some(())?;
    let unpadded = encoded.trim_end_matches('=');
    if let Ok(bytes) = URL_SAFE_NO_PAD.decode(unpadded) {
        return Some(bytes);
    }
    let url = unpadded.replace('+', "-").replace('/', "_");
    URL_SAFE_NO_PAD.decode(url).or_else(|_| B64_STD.decode(encoded)).ok()
}

fn audience(label: &[u8], value: &str) -> String {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(b"rustprobe/ops/v2/");
    context.update(label);
    context.update(b"\0");
    context.update(value.as_bytes());
    URL_SAFE_NO_PAD.encode(context.finish().as_ref())
}

pub(crate) fn identity_for(token: &str, connection_url: &str, installation: &str) -> OpsIdentity {
    OpsIdentity {
        node: audience(b"node", &format!("{installation}:{token}")),
        deployment: audience(b"deployment", connection_url),
    }
}

// Only the journal lock may reuse an existing inode. All other state
// and staged binaries are created exclusively, with their final mode.
mod state_io {
    use super::{fs, OpenOptions, Path};
    use std::io;

    pub(super) use platform::{replace, sync_parent};

    pub(super) fn writer(mode: u32) -> OpenOptions {
        let mut options = OpenOptions::new();
        options.write(true);
        platform::mode(&mut options, mode);
        options
    }

    pub(super) fn create(path: &Path) -> io::Result<fs::File> {
        writer(0o600).create_new(true).open(path)
    }

    // Close before publication and remove only staging files we created.
    pub(super) fn publish<E>(
        staging: &Path,
        file: fs::File,
        write: impl FnOnce(fs::File) -> Result<(), E>,
        commit: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        write(file).and_then(|()| commit()).inspect_err(|_| {
            let _ = fs::remove_file(staging);
        })
    }

    #[cfg(target_family = "unix")]
    mod platform {
        use super::{fs, io, OpenOptions, Path};
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        pub(super) fn mode(file: &mut OpenOptions, bits: u32) {
            file.mode(bits);
        }

        pub(in crate::ops) fn sync_parent(path: &Path) -> io::Result<()> {
            let parent = path.parent().ok_or_else(|| io::Error::other("invalid state directory"))?;
            fs::File::open(parent)?.sync_all()
        }

        pub(in crate::ops) fn replace(staging: &Path, exe: &Path) -> Result<(), String> {
            fs::set_permissions(staging, fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("设置可执行权限失败: {e}"))?;
            fs::rename(staging, exe).map_err(|e| format!("原子替换可执行文件失败: {e}"))?;
            let _ = sync_parent(exe);
            Result::Ok(())
        }
    }

    #[cfg(windows)]
    mod platform {
        use super::{fs, io, OpenOptions, Path};

        pub(super) fn mode(_: &mut OpenOptions, _: u32) {}

        pub(in crate::ops) fn sync_parent(_: &Path) -> io::Result<()> {
            Result::Ok(())
        }

        pub(in crate::ops) fn replace(staging: &Path, exe: &Path) -> Result<(), String> {
            let mut backup = exe.as_os_str().to_owned();
            backup.push(".old");
            let _ = fs::remove_file(&backup);
            fs::rename(exe, &backup).map_err(|e| format!("备份旧版可执行文件失败: {e}"))?;
            fs::rename(staging, exe).map_err(|e| {
                let _ = fs::rename(&backup, exe);
                format!("替换新版可执行文件失败: {e}")
            })
        }
    }
}

pub fn installation_id(dir: &Path, create: bool) -> anyhow::Result<String> {
    if !dir.is_absolute() || !dir.is_dir() {
        anyhow::bail!("operations state directory must exist and be absolute");
    }
    let id_path = dir.join("ops-node-id");
    let id = match fs::read_to_string(&id_path) {
        Ok(existing) => existing,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && create => {
            let mut random = [0u8; 32];
            SystemRandom::new().fill(&mut random).map_err(|_| anyhow::anyhow!("cannot generate node ID"))?;
            let id = URL_SAFE_NO_PAD.encode(random);
            match state_io::create(&id_path) {
                Ok(mut file) => {
                    file.write_all(id.as_bytes())?;
                    file.sync_all()?;
                    state_io::sync_parent(&id_path)?;
                    id
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => fs::read_to_string(&id_path)?,
                Err(err) => return Err(err.into()),
            }
        }
        Err(err) => return Err(err.into()),
    };
    let id = id.trim();
    anyhow::ensure!(valid_audience(id), "operations installation ID is invalid");
    Ok(id.to_owned())
}

fn valid_identity(identity: &OpsIdentity) -> bool {
    valid_audience(&identity.node) && valid_audience(&identity.deployment)
}

fn valid_audience(value: &str) -> bool {
    value.len() == 43 && URL_SAFE_NO_PAD.decode(value).is_ok_and(|bytes| bytes.len() == 32)
}

#[derive(Deserialize, Serialize)]
struct JournalEntry {
    payload: OpsPayload,
    result: Option<OpsResult>,
}

pub struct OpsVerifier {
    pinned_pubkey: Option<[u8; 32]>,
    identity: OpsIdentity,
    state_dir: Option<PathBuf>,
    restart_allowlist: Vec<String>,
}

impl OpsVerifier {
    pub fn new(
        pinned_pubkey: Option<[u8; 32]>,
        identity: OpsIdentity,
        state_dir: Option<PathBuf>,
        restart_allowlist: Vec<String>,
    ) -> Self {
        Self { pinned_pubkey, identity, state_dir, restart_allowlist }
    }

    pub fn mark_connected(&self) {
        if let Some(dir) = self.state_dir.as_ref().filter(|dir| dir.is_absolute()) {
            let _ = fs::write(dir.join("ready.pid"), format!("{}\n", std::process::id()));
        }
    }

    pub fn available(&self) -> bool {
        self.pinned_pubkey.is_some()
            && valid_audience(&self.identity.node)
            && self.state_dir.as_ref().is_some_and(|p| p.is_absolute() && p.is_dir())
    }

    fn verify(&self, params: &OpsExecParams, now_unix: i64) -> Result<OpsPayload, OpsResult> {
        if params.payload_b64.len() > 4096 {
            return Err(OpsResult::err("", "Signed operation is too large"));
        }
        let payload_bytes = decode_b64_flexible(&params.payload_b64)
            .ok_or_else(|| OpsResult::err("", "无法解码签名载荷 payload_b64"))?;

        let parsed = serde_json::from_slice::<serde_json::Value>(&payload_bytes).ok();
        let req_id_opt = parsed.and_then(|v| v.get("req_id").and_then(|r| r.as_str()).map(str::to_owned));
        let untrusted_req_id = req_id_opt.unwrap_or_default();

        if !valid_identity(&self.identity) {
            return Err(OpsResult::err(untrusted_req_id, "Agent signing identity is unavailable"));
        }
        let Some(pubkey) = self.pinned_pubkey else {
            return Err(OpsResult::err(
                untrusted_req_id,
                "该节点未配置管理员公钥 (--admin-pubkey / RUSTPROBE_ADMIN_PUBKEY)，零信任运维默认关闭",
            ));
        };

        if !params.pubkey_b64.trim().is_empty() {
            let caller_pub = parse_admin_pubkey(&params.pubkey_b64).map_err(|_| {
                OpsResult::err(untrusted_req_id.clone(), "浏览器签名公钥格式无效")
            })?;
            if caller_pub != pubkey {
                return Err(OpsResult::err(
                    untrusted_req_id,
                    "浏览器签名公钥与该节点锁定的 RUSTPROBE_ADMIN_PUBKEY 不匹配",
                ));
            }
        }

        let sig_bytes = decode_b64_flexible(&params.sig_b64).filter(|b| b.len() == 64).ok_or_else(|| {
            OpsResult::err(untrusted_req_id.clone(), "Ed25519 签名格式无效（需为 64 字节）")
        })?;

        UnparsedPublicKey::new(&ED25519, &pubkey)
            .verify(&payload_bytes, &sig_bytes)
            .map_err(|_| OpsResult::err(untrusted_req_id.clone(), "Ed25519 签名验证失败，指令已被拒绝"))?;

        let payload: OpsPayload = serde_json::from_slice(&payload_bytes)
            .map_err(|_| OpsResult::err(untrusted_req_id, "指令载荷 JSON 结构无效"))?;

        if payload.v != 2 {
            return Err(OpsResult::err(&payload.req_id, "不支持的指令协议版本"));
        }
        if payload.req_id.is_empty()
            || payload.req_id.len() > 64
            || !payload.req_id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            return Err(OpsResult::err(&payload.req_id, "无效的请求 req_id"));
        }
        if payload.node != self.identity.node || payload.deployment != self.identity.deployment {
            return Err(OpsResult::err(
                &payload.req_id,
                "Signed operation is for a different node or deployment",
            ));
        }
        if payload.exp > now_unix.saturating_add(MAX_TTL_SECS) {
            return Err(OpsResult::err(&payload.req_id, "指令有效期超出安全上限 (300s)"));
        }
        Ok(payload)
    }
}

pub(crate) fn read_state<T: serde::de::DeserializeOwned>(path: &Path) -> std::io::Result<T> {
    serde_json::from_reader(fs::File::open(path)?).map_err(std::io::Error::other)
}

fn read_journal(path: &Path) -> std::io::Result<BTreeMap<String, JournalEntry>> {
    match read_state(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        loaded => loaded,
    }
}

pub(crate) fn write_state(path: &Path, state: &impl Serialize) -> std::io::Result<()> {
    let tmp = path.with_extension("new");
    // Recover a temporary file left by a crash. This service owns the state directory.
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let persist = |mut file: fs::File| {
        serde_json::to_writer(&mut file, state).map_err(std::io::Error::other)?;
        file.flush()?;
        file.sync_all()
    };
    state_io::publish(&tmp, state_io::create(&tmp)?, persist, || {
        fs::rename(&tmp, path)?;
        state_io::sync_parent(path)
    })
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

pub fn generate_signing_key(path: &Path) -> anyhow::Result<()> {
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
        .map_err(|_| anyhow::anyhow!("could not generate Ed25519 key"))?;
    let pair = Ed25519KeyPair::from_pkcs8(key.as_ref())
        .map_err(|_| anyhow::anyhow!("could not read generated key"))?;
    let mut file = state_io::create(path)?;
    writeln!(file, "-----BEGIN PRIVATE KEY-----")?;
    writeln!(file, "{}", B64_STD.encode(key.as_ref()))?;
    writeln!(file, "-----END PRIVATE KEY-----")?;
    file.sync_all()?;
    println!("{}", URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()));
    anyhow::Ok(())
}

fn supported_operation(action: &str, target: &str) -> bool {
    match (action, target) {
        ("inspect_top", "") => true,
        ("restart_unit", spec) => matches!(
            spec.split_once(':'),
            Some(("docker" | "systemd" | "win_svc", name)) if valid_unit_token(name)
        ),
        ("upgrade_agent", spec) => spec.is_empty() || parse_semver(spec).is_some(),
        (_, _) => false,
    }
}

pub fn sign_operation(key: &Path, identity_path: &Path, action: &str, target: &str) -> anyhow::Result<()> {
    use anyhow::ensure;
    let identity = serde_json::from_reader(fs::File::open(identity_path)?)?;
    ensure!(valid_identity(&identity), "invalid node or deployment audience in the trusted identity file");
    ensure!(supported_operation(action, target), "unsupported operation or target");
    let text = fs::read_to_string(key)?;
    let encoded: String = text.lines().filter(|line| !line.starts_with("-----")).map(str::trim).collect();
    let pkcs8 = B64_STD.decode(encoded)?;
    let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&pkcs8)
        .map_err(|_| anyhow::anyhow!("could not load PKCS#8 Ed25519 PEM key"))?;
    let mut req_id = [0u8; 16];
    SystemRandom::new().fill(&mut req_id).map_err(|_| anyhow::anyhow!("could not generate request ID"))?;
    let payload = serde_json::to_vec(&OpsPayload {
        v: 2,
        req_id: URL_SAFE_NO_PAD.encode(req_id),
        node: identity.node,
        deployment: identity.deployment,
        op: action.to_owned(),
        subject: target.to_owned(),
        exp: unix_now().saturating_add(120),
    })?;
    let signed = OpsExecParams {
        sig_b64: URL_SAFE_NO_PAD.encode(pair.sign(&payload).as_ref()),
        payload_b64: URL_SAFE_NO_PAD.encode(payload),
        pubkey_b64: URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()),
    };
    println!("{}", serde_json::to_string(&signed)?);
    anyhow::Ok(())
}

pub fn busy_result(params: &OpsExecParams) -> OpsResult {
    if params.payload_b64.len() > 4096 {
        return OpsResult::unknown("", "Another operation is running");
    }
    let decoded = decode_b64_flexible(&params.payload_b64);
    let parsed = decoded.and_then(|data| serde_json::from_slice::<OpsPayload>(&data).ok());
    let req_id = parsed.map(|payload| payload.req_id).unwrap_or_default();
    OpsResult::unknown(&req_id, "Another operation is running. Retry the same signed request")
}

struct JournalLockGuard(fs::File);

impl Drop for JournalLockGuard {
    fn drop(&mut self) {
        // Explicit unlock releases Unix flock(2) on the open file description
        // immediately even if another thread concurrently forked a child before exec.
        let _ = self.0.unlock();
    }
}

pub async fn handle_ops_exec_with_upgrade(
    verifier: &OpsVerifier,
    params: OpsExecParams,
    upgrade_ctx: Option<&UpgradeContext>,
) -> (OpsResult, bool) {
    match record_operation(verifier, params, upgrade_ctx).await {
        Ok(outcome) => outcome,
        Err(reply) => (reply, false),
    }
}

// A replay, verification failure or journal error returns a reply but never
// schedules a restart. Keep the journal lock through execution and the final write.
async fn record_operation(
    verifier: &OpsVerifier,
    params: OpsExecParams,
    upgrade_ctx: Option<&UpgradeContext>,
) -> Result<(OpsResult, bool), OpsResult> {
    let now_unix = unix_now();
    let payload = verifier.verify(&params, now_unix)?;
    let id = payload.req_id.as_str();
    let reject = |reason| OpsResult::err(id, reason);
    let dir = verifier.state_dir.as_deref().filter(|p| p.is_absolute() && p.is_dir());
    let dir = dir.ok_or_else(|| reject("Agent operation state directory is unavailable"))?;
    let lock = state_io::writer(0o600)
        .create(true)
        .truncate(false)
        .open(dir.join("ops-journal.lock"))
        .map_err(|e| OpsResult::err(id, format!("cannot open operation lock: {e}")))?;
    lock.try_lock()
        .map_err(|_| OpsResult::unknown(id, "Another operation is updating the journal. Retry the same request"))?;
    let _lock_guard = JournalLockGuard(lock);
    let journal_path = dir.join("ops-journal.json");
    let mut journal = read_journal(&journal_path)
        .map_err(|e| OpsResult::err(id, format!("cannot read operations journal: {e}")))?;
    journal.retain(|_, entry| entry.payload.exp.saturating_add(JOURNAL_RETENTION_SECS) >= now_unix);
    if let Some(entry) = journal.get(id) {
        if entry.payload != payload {
            return Err(reject("Request ID already belongs to a different operation"));
        }
        let fallback = || OpsResult::unknown(id, "Operation was recorded, outcome is unknown");
        return Err(entry.result.clone().unwrap_or_else(fallback));
    }
    if payload.exp < now_unix.saturating_sub(MAX_CLOCK_SKEW_SECS) {
        return Err(reject("Signed operation expired"));
    }
    if journal.len() >= JOURNAL_LIMIT {
        return Err(reject("Operations journal is full"));
    }

    let req_id = payload.req_id.clone();
    journal.insert(req_id.clone(), JournalEntry { payload, result: None });
    write_state(&journal_path, &journal)
        .map_err(|e| OpsResult::err(&req_id, format!("cannot persist operation: {e}")))?;

    let saved = &journal[&req_id].payload;
    let outcome = execute_ops(&saved.op, &saved.subject, &verifier.restart_allowlist, upgrade_ctx).await;
    let (result, should_restart) = OpsResult::completed(&req_id, outcome);
    if let Some(entry) = journal.get_mut(&req_id) {
        entry.result = Some(result.clone());
    }
    write_state(&journal_path, &journal).map_err(|_| {
        OpsResult::unknown(&req_id, "Operation result could not be saved. Check the node state before retrying")
    })?;
    Ok((result, should_restart))
}

async fn execute_ops(
    action: &str,
    target: &str,
    restart_allowlist: &[String],
    upgrade_ctx: Option<&UpgradeContext>,
) -> Result<(OpsData, bool), RestartFailure> {
    let mut data = OpsData::default();
    let mut restart = false;
    match action {
        "inspect_top" => (data.processes, data.ports) = inspect_top_and_ports().await,
        "restart_unit" => data.message = restart_whitelisted_unit(target, restart_allowlist).await?,
        "upgrade_agent" => {
            let ctx = upgrade_ctx.ok_or("当前连接上下文不支持远程自升级")?;
            (data.message, restart) = perform_signed_self_upgrade(ctx, target).await?;
        }
        other => return Err(format!("未知的受控动作: {other}").into()),
    }
    Ok((data, restart))
}

fn current_agent_target() -> Option<(&'static str, &'static str)> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return Some(("x86_64", "rustprobe-agent-x86_64-unknown-linux-musl"));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return Some(("aarch64", "rustprobe-agent-aarch64-unknown-linux-musl"));
    #[cfg(all(target_os = "linux", target_arch = "arm"))]
    return Some(("armv7", "rustprobe-agent-armv7-unknown-linux-musleabihf"));
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return Some(("darwin-x86_64", "rustprobe-agent-x86_64-apple-darwin"));
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return Some(("darwin-aarch64", "rustprobe-agent-aarch64-apple-darwin"));
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return Some(("windows-x86_64", "rustprobe-agent-x86_64-pc-windows-msvc.exe"));
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    return Some(("windows-aarch64", "rustprobe-agent-aarch64-pc-windows-msvc.exe"));
    #[allow(unreachable_code)]
    None
}

fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let version = raw.trim();
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.');
    let mut component = || {
        let part = parts.next()?;
        let digits = part.bytes().all(|b| b.is_ascii_digit());
        (digits && (part == "0" || !part.starts_with('0'))).then(|| part.parse::<u32>().ok())?
    };
    let result = (component()?, component()?, component()?);
    parts.next().is_none().then_some(result)
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, data);
    let mut out = String::with_capacity(64);
    for b in digest.as_ref() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn verify_signed_release(
    key: &[u8; 32],
    binary: &[u8],
    sig: &[u8],
    manifest: &[u8],
    manifest_sig: &[u8],
    expected_asset: &str,
) -> Result<(String, (u32, u32, u32)), String> {
    let pubkey = UnparsedPublicKey::new(&ED25519, key);
    pubkey.verify(binary, sig).map_err(|_| "Agent 二进制 Ed25519 发布签名校验失败".to_owned())?;
    pubkey
        .verify(manifest, manifest_sig)
        .map_err(|_| "Agent 发布清单 (.release) Ed25519 签名校验失败".to_owned())?;
    let text = std::str::from_utf8(manifest).map_err(|_| "发布清单编码无效".to_owned())?;
    let mut lines = text.lines();
    let ver_line = lines.next().ok_or_else(|| "发布清单缺少版本号".to_owned())?;
    let version = ver_line.strip_prefix('v').ok_or_else(|| "发布清单版本格式无效".to_owned())?;
    let semver = parse_semver(version).ok_or_else(|| "发布清单语义版本号无效".to_owned())?;
    let expected_digest = format!("{}  {expected_asset}", sha256_hex(binary));
    if lines.next() != Some(expected_digest.as_str()) || lines.next().is_some() {
        return Err("Agent 二进制 SHA-256 与签名清单不匹配".to_owned());
    }
    Ok((version.to_owned(), semver))
}

fn decode_chunked_body(raw: &[u8], max_len: usize) -> Result<Vec<u8>, String> {
    let mut decoded = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let crlf = raw[i..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "分块响应缺少长度换行".to_owned())?;
        let line = std::str::from_utf8(&raw[i..i + crlf]).map_err(|_| "分块长度非法".to_owned())?;
        let size_hex = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16).map_err(|_| "分块大小解析失败".to_owned())?;
        i += crlf + 2;
        if size == 0 {
            return Ok(decoded);
        }
        if decoded.len().saturating_add(size) > max_len {
            return Err("下载体积超过安全上限 (16 MiB)".to_owned());
        }
        if i.saturating_add(size + 2) > raw.len() || &raw[i + size..i + size + 2] != b"\r\n" {
            return Err("分块响应被提前截断或格式异常".to_owned());
        }
        decoded.extend_from_slice(&raw[i..i + size]);
        i += size + 2;
    }
    Err("分块响应未正常结束".to_owned())
}

async fn release_response(
    mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    request: &str,
) -> Result<Vec<u8>, String> {
    stream.write_all(request.as_bytes()).await.map_err(|e| format!("发送下载请求失败: {e}"))?;
    let _ = stream.flush().await;
    // A one-byte sentinel distinguishes a complete frame from a truncated oversized response.
    let cap = MAX_BINARY_BYTES + 32 * 1024;
    let mut response = Vec::with_capacity(64 * 1024);
    let mut bounded = stream.take(cap as u64 + 1);
    bounded.read_to_end(&mut response).await.map_err(|e| format!("读取升级包网络流失败: {e}"))?;
    if response.len() > cap {
        return Err("下载体积超过安全上限 (16 MiB)".to_owned());
    }
    Ok(response)
}

async fn fetch_hub_agent_release(
    ctx: &UpgradeContext,
    route_arch: &str,
) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>), String> {
    let host_hdr = authority(&ctx.host, ctx.port, ctx.is_tls);
    let base_prefix = ctx.base_path.trim_end_matches('/');
    let agent_ver = env!("CARGO_PKG_VERSION");
    let req = format!(
        "GET {base_prefix}/agent/{route_arch} HTTP/1.1\r\nHost: {host_hdr}\r\nUser-Agent: rustprobe-agent/{agent_ver}\r\nConnection: close\r\n\r\n"
    );

    let fetch = async {
        let dial = TcpStream::connect((ctx.host.as_str(), ctx.port));
        let tcp = dial.await.map_err(|e| format!("连接 Hub 下载升级包失败: {e}"))?;
        if !ctx.is_tls {
            return release_response(tcp, &req).await;
        }
        let server_name =
            ServerName::try_from(ctx.host.clone()).map_err(|_| "Hub 主机名无法用于 TLS 校验".to_owned())?;
        let connector = TlsConnector::from(Arc::clone(&ctx.tls_cfg));
        let tls = connector.connect(server_name, tcp).await.map_err(|e| format!("Hub TLS 握手失败: {e}"))?;
        release_response(tls, &req).await
    };
    let raw = tokio::time::timeout(UPGRADE_FETCH_DEADLINE, fetch)
        .await
        .map_err(|_| "从 Hub 拉取签名升级包超时 (45s)".to_owned())??;

    let sep =
        raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| "Hub 升级响应头格式无效".to_owned())?;
    let head = std::str::from_utf8(&raw[..sep]).map_err(|_| "Hub 响应头编码无效".to_owned())?;
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status_code = status_line.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
    if status_code != 200 {
        return Err(format!("Hub 返回异常状态码 HTTP {status_code}"));
    }

    let mut chunked = false;
    let mut content_length: Option<usize> = None;
    let mut sig_b64 = None;
    let mut rel_b64 = None;
    let mut rel_sig_b64 = None;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        let val = v.trim();
        if k.eq_ignore_ascii_case("transfer-encoding") && val.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        } else if k.eq_ignore_ascii_case("content-length") {
            content_length = val.parse::<usize>().ok();
        } else if k.eq_ignore_ascii_case("x-rustprobe-signature") {
            sig_b64 = Some(val.to_owned());
        } else if k.eq_ignore_ascii_case("x-rustprobe-release") {
            rel_b64 = Some(val.to_owned());
        } else if k.eq_ignore_ascii_case("x-rustprobe-release-signature") {
            rel_sig_b64 = Some(val.to_owned());
        }
    }

    let body_raw = &raw[sep + 4..];
    let binary = match chunked {
        true => decode_chunked_body(body_raw, MAX_BINARY_BYTES)?,
        false => {
            if body_raw.len() > MAX_BINARY_BYTES {
                return Err("下载体积超过安全上限 (16 MiB)".to_owned());
            }
            if let Some(expected_len) = content_length.filter(|&len| body_raw.len() != len) {
                return Err(format!("下载被截断：期望 {expected_len} 字节，实际收到 {} 字节", body_raw.len()));
            }
            body_raw.to_vec()
        }
    };

    let decode_hdr = |opt: Option<String>, name: &str| -> Result<Vec<u8>, String> {
        let raw = opt.ok_or_else(|| format!("Hub 响应缺少签名头 {name}"))?;
        B64_STD.decode(raw.as_bytes()).map_err(|_| format!("Hub 响应签名头 {name} Base64 无效"))
    };
    let sig = decode_hdr(sig_b64, "x-rustprobe-signature")?;
    let manifest = decode_hdr(rel_b64, "x-rustprobe-release")?;
    let manifest_sig = decode_hdr(rel_sig_b64, "x-rustprobe-release-signature")?;
    Ok((binary, sig, manifest, manifest_sig))
}

fn install_binary_atomically(binary: &[u8]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法定位当前可执行文件: {e}"))?;
    let parent = exe.parent().ok_or_else(|| "可执行文件缺少父目录".to_owned())?;
    let fname = exe.file_name().and_then(|s| s.to_str()).ok_or_else(|| "可执行文件名无效".to_owned())?;
    let staging = parent.join(format!(".{fname}.new"));
    let _ = fs::remove_file(&staging);

    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    let file = state_io::writer(0o755).create_new(true).open(&staging).map_err(|e| match e.kind() {
        PermissionDenied | ReadOnlyFilesystem =>
            format!("当前 Agent 运行在只读/降权目录，无权自替换二进制（请给目录写权限或用安装脚本升级）: {e}"),
        _ => format!("无法写入临时升级文件: {e}"),
    })?;
    let persist = |mut file: fs::File| {
        file.write_all(binary).and_then(|()| file.sync_all())
            .map_err(|e| format!("写入新版本二进制失败: {e}"))
    };
    state_io::publish(&staging, file, persist, || state_io::replace(&staging, &exe))
}

fn preflight_upgrade_writable() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法定位当前可执行文件: {e}"))?;
    let parent = exe.parent().ok_or_else(|| "可执行文件缺少父目录".to_owned())?;
    let fname = exe.file_name().and_then(|s| s.to_str()).ok_or_else(|| "可执行文件名无效".to_owned())?;
    let probe = parent.join(format!(".{fname}.probe-{}", std::process::id()));
    let _ = fs::remove_file(&probe);
    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    match state_io::writer(0o600).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            Result::Ok(())
        }
        Err(e) if matches!(e.kind(), PermissionDenied | ReadOnlyFilesystem) => Err(format!(
            "当前 Agent 运行在只读/降权目录（例如 systemd ProtectSystem=strict），无权自替换二进制；请改用官方安装脚本 install.sh / install.ps1 升级: {e}"
        )),
        Err(e) => Err(format!("无法校验升级目录写权限: {e}")),
    }
}

async fn perform_signed_self_upgrade(ctx: &UpgradeContext, target: &str) -> Result<(String, bool), String> {
    let (route_arch, expected_asset) =
        current_agent_target().ok_or_else(|| "当前平台架构暂不支持远程自升级".to_owned())?;
    preflight_upgrade_writable()?;
    let (binary, sig, manifest, manifest_sig) = fetch_hub_agent_release(ctx, route_arch).await?;
    let (new_ver_str, new_semver) =
        verify_signed_release(&RELEASE_SIGNING_KEY, &binary, &sig, &manifest, &manifest_sig, expected_asset)?;

    let wanted = target.trim();
    if !wanted.is_empty() {
        let wanted_ver =
            parse_semver(wanted).ok_or_else(|| "期望目标版本号格式无效（应为如 0.1.0）".to_owned())?;
        if wanted_ver != new_semver {
            let wanted_clean = wanted.strip_prefix('v').unwrap_or(wanted);
            return Err(format!("Hub 中继的签名版本为 v{new_ver_str}，与目标版本 v{wanted_clean} 不一致"));
        }
    }

    let cur_ver_str = env!("CARGO_PKG_VERSION");
    let cur_semver = parse_semver(cur_ver_str).unwrap_or((0, 0, 0));
    if new_semver < cur_semver {
        return Err(format!("拒绝降级：远端版本 v{new_ver_str} 低于当前 v{cur_ver_str}"));
    }
    if new_semver == cur_semver {
        return Ok((format!("当前已是最新签名版本 v{cur_ver_str}，无需重启"), false));
    }

    install_binary_atomically(&binary)?;
    Ok((format!("已验证 Ed25519 签名并升级至 v{new_ver_str}，Agent 将在 1 秒后自动重启生效"), true))
}

// ---- Action 1: Read-Only Top 15 Processes & Listening Ports ----

async fn inspect_top_and_ports() -> (Vec<OpsProcess>, Vec<OpsPort>) {
    #[cfg(any(target_os = "linux", windows))]
    async fn blocking<T: Default + Send + 'static>(
        label: &str,
        read: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        tokio::task::spawn_blocking(read).await.unwrap_or_else(|e| {
            eprintln!("{label} task failed: {e}");
            T::default()
        })
    }
    #[cfg(target_os = "linux")]
    {
        blocking("inspect_top_and_ports", || (linux_top_processes(), linux_listening_sockets())).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(windows)]
        let list = blocking("windows_top_processes", windows_top_processes).await;
        #[cfg(not(windows))]
        let list = bsd_top_processes().await;
        (list, netstat().await)
    }
}

fn top_by_memory(mut rows: Vec<OpsProcess>) -> Vec<OpsProcess> {
    #[cfg(target_os = "linux")]
    rows.sort_by(|a, b| {
        b.mem.cmp(&a.mem).then_with(|| b.cpu_pct.partial_cmp(&a.cpu_pct).unwrap_or(std::cmp::Ordering::Equal))
    });
    #[cfg(not(target_os = "linux"))]
    rows.sort_by_key(|row| std::cmp::Reverse(row.mem));
    rows.truncate(15);
    rows
}

#[cfg(target_os = "linux")]
fn linux_top_processes() -> Vec<OpsProcess> {
    let page_size =
        u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok().filter(|&v| v > 0).unwrap_or(4096);
    let clk_tck = f64::from(
        u32::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|&v| v > 0).unwrap_or(100),
    );
    let uptime_sec = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_ascii_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(1.0)
        .max(1.0);

    let rows = crate::inspect::processes().filter_map(|(pid, path)| {
        let stat = fs::read_to_string(path.join("stat")).ok()?;
        let (_, tail) = stat.split_once('(')?;
        let (name, fields) = tail.rsplit_once(')')?;
        let mut columns = fields.split_ascii_whitespace();
        let mut counter = |skip| columns.nth(skip).map(|raw| raw.parse::<u64>().unwrap_or_default());
        let ticks = counter(11)?.saturating_add(counter(0)?);
        let start = counter(6)?;
        let mem = counter(1)?.saturating_mul(page_size);
        let seconds = (uptime_sec - start as f64 / clk_tck).max(1.0);
        let usage = (ticks as f64 / clk_tck / seconds * 100.0).clamp(0.0, 999.0);
        Some(OpsProcess::sample(pid, name, usage, mem))
    });
    top_by_memory(rows.collect())
}

const PORT_ROWS: usize = 24;

impl OpsPort {
    fn listener(proto: &str, local: String, pid: u32) -> Self {
        Self { proto: proto.into(), local, pid, proc_name: String::new() }
    }
}

#[cfg(target_os = "linux")]
fn linux_listening_sockets() -> Vec<OpsPort> {
    let mut rows = Vec::with_capacity(PORT_ROWS);
    crate::inspect::visit_listeners(|v6, address| {
        if let Some(local) = format_proc_hex_addr(address, v6) {
            let proto = if v6 { "tcp6" } else { "tcp" };
            rows.push(OpsPort::listener(proto, local, 0));
        }
        rows.len() < PORT_ROWS
    });
    rows
}

#[cfg(target_os = "linux")]
fn format_proc_hex_addr(raw: &str, is_v6: bool) -> Option<String> {
    let (hex_ip, hex_port) = raw.split_once(':')?;
    let port = u16::from_str_radix(hex_port, 16).ok()?;
    if is_v6 || hex_ip.len() != 8 {
        return Some(format!("[::]:{port}"));
    }
    let n = u32::from_str_radix(hex_ip, 16).ok()?;
    let ip = std::net::Ipv4Addr::from(n.swap_bytes());
    Some(format!("{ip}:{port}"))
}

#[cfg(windows)]
fn windows_top_processes() -> Vec<OpsProcess> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };
    let mut entries = Vec::new();
    crate::inspect::visit_processes(|pid, name| {
        if pid > 0 {
            let mut mem = 0;
            unsafe {
                let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if !handle.is_null() {
                    let mut usage: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
                    usage.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
                    if GetProcessMemoryInfo(handle, &raw mut usage, usage.cb) != 0 {
                        mem = usage.WorkingSetSize as u64;
                    }
                    let _ = CloseHandle(handle);
                }
            }
            entries.push(OpsProcess::sample(pid, name, 0.0, mem));
        }
    });
    top_by_memory(entries)
}

#[cfg(not(target_os = "linux"))]
async fn diagnostic_rows<T>(
    program: &str,
    args: &[&str],
    limit: usize,
    parse: fn(&str) -> Option<T>,
) -> Vec<T> {
    let Some(output) = crate::inspect::output(program, args, Duration::from_secs(3)).await else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout).lines().filter_map(parse).take(limit).collect()
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
async fn bsd_top_processes() -> Vec<OpsProcess> {
    let parse_row = |row: &str| {
        let mut fields = row.split_ascii_whitespace();
        let pid = fields.next()?.parse().ok()?;
        let usage = fields.next()?.parse::<f64>().ok()?;
        let mem = fields.next()?.parse::<u64>().ok()?.saturating_mul(1024);
        let name = fields.collect::<Vec<_>>().join(" ");
        (!name.is_empty()).then(|| OpsProcess::sample(pid, name, usage, mem))
    };
    let rows = diagnostic_rows("ps", &["-axo", "pid=,pcpu=,rss=,comm="], usize::MAX, parse_row).await;
    top_by_memory(rows)
}

#[cfg(not(target_os = "linux"))]
async fn netstat() -> Vec<OpsPort> {
    #[cfg(windows)]
    let args = ["-ano", "-p", "TCP"];
    #[cfg(not(windows))]
    let args = ["-an", "-p", "tcp"];
    let parse_row = |row: &str| {
        let mut fields = row.split_ascii_whitespace();
        let proto = fields.next()?;
        #[cfg(windows)]
        {
            let local = fields.next()?;
            (proto.eq_ignore_ascii_case("TCP") && fields.nth(1)? == "LISTENING").then_some(())?;
            let pid = fields.next()?.parse().unwrap_or_default();
            Some(OpsPort::listener("tcp", local.to_owned(), pid))
        }
        #[cfg(not(windows))]
        {
            row.contains("LISTEN").then_some(())?;
            Some(OpsPort::listener(proto, fields.nth(2)?.to_owned(), 0))
        }
    };
    diagnostic_rows("netstat", &args, PORT_ROWS, parse_row).await
}

// ---- Action 2: Safe Whitelisted Unit / Container Restart ----

fn valid_unit_token(s: &str) -> bool {
    !matches!(s, "." | "..") && crate::inspect::is_safe_identifier(s)
}

enum RestartFailure {
    Failed(String),
    Unknown(String),
}

impl From<String> for RestartFailure {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for RestartFailure {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

async fn restart_whitelisted_unit(raw_target: &str, allowlist: &[String]) -> Result<String, RestartFailure> {
    let trimmed = raw_target.trim();
    if !allowlist.iter().any(|allowed| allowed == trimmed) {
        return Err("Restart target is not in the node's RUSTPROBE_OPS_RESTART_ALLOWLIST".into());
    }
    let (kind, name) = trimmed
        .split_once(':')
        .ok_or_else(|| "重启目标格式须为 docker:<容器名>、systemd:<服务名> 或 win_svc:<服务名>".to_owned())?;

    let unit_name = name.trim();
    if !valid_unit_token(unit_name) {
        return Err("目标名称包含非法字符".into());
    }

    match kind.trim() {
        "docker" => restart_container_socket(unit_name).await,
        "systemd" => {
            #[cfg(target_os = "linux")]
            {
                let unit = if unit_name.ends_with(".service") {
                    unit_name.to_owned()
                } else {
                    format!("{unit_name}.service")
                };
                if unit == "rustprobe-agent.service" {
                    return Err(SELF_RESTART_ERR.into());
                }
                let mut cmd = Command::new("systemctl");
                cmd.args(["restart", "--", &unit])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                let run = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await;
                let out = run
                    .map_err(|_| {
                        RestartFailure::Unknown("systemctl restart timed out; check the service state".into())
                    })?
                    .map_err(|e| format!("无法执行 systemctl: {e}"))?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(format!("重启 {unit} 失败: {}", stderr.trim()).into());
                }
                Ok(format!("systemd 服务 {unit} 已重启"))
            }
            #[cfg(not(target_os = "linux"))]
            {
                Err("当前节点并非 Linux 系统，不支持 systemd 服务重启".into())
            }
        }
        "win_svc" => {
            #[cfg(windows)]
            {
                if unit_name.eq_ignore_ascii_case("RustProbeAgent") {
                    return Err(SELF_RESTART_ERR.into());
                }
                let service = unit_name.to_owned();
                let worker = tokio::task::spawn_blocking(move || crate::service_win::restart(&service));
                worker
                    .await
                    .map_err(|e| format!("Windows service restart worker: {e}"))?
                    .map(|()| format!("Windows 服务 {unit_name} 已重启"))
                    .map_err(|e| {
                        RestartFailure::Unknown(format!(
                            "Windows service {unit_name}: {e}. Check the current service state"
                        ))
                    })
            }
            #[cfg(not(windows))]
            {
                Err("当前节点并非 Windows 系统".into())
            }
        }
        other => Err(format!("不支持的目标前缀: {other}").into()),
    }
}

async fn restart_container_socket(name: &str) -> Result<String, RestartFailure> {
    #[cfg(target_family = "unix")]
    {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixStream;

        let sockets = ["/var/run/docker.sock", "/run/docker.sock", "/run/podman/podman.sock"];
        for sock_path in sockets {
            let Ok(mut stream) = UnixStream::connect(sock_path).await else { continue };
            let req = format!(
                "POST /containers/{name}/restart?t=5 HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let send = tokio::time::timeout(Duration::from_secs(3), stream.write_all(req.as_bytes())).await;
            send.map_err(|_| RestartFailure::Unknown("Container restart request timed out".into()))?
                .map_err(|err| {
                    RestartFailure::Unknown(format!("Container request could not be sent: {err}"))
                })?;
            let mut response = BufReader::new(stream.take(256));
            let mut head = String::new();
            let recv = tokio::time::timeout(Duration::from_secs(10), response.read_line(&mut head)).await;
            recv.map_err(|_| {
                RestartFailure::Unknown("Container restart timed out; check the container state".into())
            })?
            .map_err(|err| {
                RestartFailure::Unknown(format!("Container status could not be read: {err}"))
            })?;
            if head.starts_with("HTTP/1.1 204") || head.starts_with("HTTP/1.0 204") {
                return Ok(format!("容器 {name} 已成功重启"));
            }
            return Err(RestartFailure::Unknown(format!(
                "Unexpected container restart response: {}",
                head.trim()
            )));
        }
        Err("未能连接 Docker/Podman Socket（请确认 Agent 拥有 Socket 权限）".into())
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = name;
        Err("当前系统暂不支持 Unix Socket 容器重启".into())
    }
}

scenarios! {
    #[allow(clippy::unwrap_used)]
    shared {
        fn test_key() -> (Ed25519KeyPair, [u8; 32]) {
            let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
            let key = Ed25519KeyPair::from_pkcs8(der.as_ref()).unwrap();
            let public = key.public_key().as_ref().try_into().unwrap();
            (key, public)
        }

        fn signed(key: &Ed25519KeyPair, public: &str, payload: &OpsPayload) -> OpsExecParams {
            let bytes = serde_json::to_vec(payload).unwrap();
            OpsExecParams {
                payload_b64: URL_SAFE_NO_PAD.encode(&bytes),
                sig_b64: URL_SAFE_NO_PAD.encode(key.sign(&bytes).as_ref()),
                pubkey_b64: public.to_owned(),
            }
        }

        async fn handle_ops_exec(verifier: &OpsVerifier, params: OpsExecParams) -> OpsResult {
            handle_ops_exec_with_upgrade(verifier, params, None).await.0
        }
    }

    @task {
        a_recorded_request_can_be_retried_after_agent_restart {
            let dir = crate::scratch::TempDir::new("ops-test");
            let (pair, public_key) = test_key();
            let identity = identity_for("node-token", "wss://example.com/api/agent/ws", "install-fixture");
            let verifier = || OpsVerifier::new(Some(public_key), identity.clone(), Some(dir.0.clone()), vec![]);
            let payload = OpsPayload {
                v: 2,
                req_id: "durable-fixture".into(),
                node: identity.node.clone(),
                deployment: identity.deployment.clone(),
                op: "restart_unit".into(),
                subject: "systemd:fixture.service".into(),
                exp: unix_now() + 120,
            };
            let sign = |payload: &OpsPayload| signed(&pair, "", payload);
            let first = handle_ops_exec(&verifier(), sign(&payload)).await;
            assert_eq!(first.status, "finished");
            assert!(first.error.contains("ALLOWLIST"));
            let retry = handle_ops_exec(&verifier(), sign(&payload)).await;
            assert_eq!(retry.error, first.error);
            let different = OpsPayload { subject: "systemd:other.service".into(), ..payload };
            let rejected = handle_ops_exec(&verifier(), sign(&different)).await;
            assert_eq!(rejected.status, "rejected");
        }
    }

    @check {
        ed25519_ops_verifies_signature_audience_and_max_ttl {
            let (kp, pub_bytes) = test_key();
            let pub_b64 = URL_SAFE_NO_PAD.encode(pub_bytes);

            let parsed_pub = parse_admin_pubkey(&pub_b64).unwrap();
            assert_eq!(parsed_pub, pub_bytes);

            // 1. Unconfigured agent refuses by default (zero backdoor).
            let identity = identity_for("test-token", "wss://example.com/api/agent/ws", "install-fixture");
            let unpinned = OpsVerifier::new(None, identity.clone(), None, vec![]);
            let now = 1_764_615_000i64;
            let payload = OpsPayload {
                v: 2,
                req_id: "req-001".into(),
                node: identity.node.clone(),
                deployment: identity.deployment.clone(),
                op: "inspect_top".into(),
                subject: String::new(),
                exp: now + 60,
            };
            let valid_env = signed(&kp, &pub_b64, &payload);
            assert!(unpinned.verify(&valid_env, now).is_err());

            let verifier = OpsVerifier::new(Some(pub_bytes), identity, None, vec![]);
            let verified = verifier.verify(&valid_env, now).unwrap();
            assert_eq!(verified, payload);
            let other = OpsVerifier::new(
                Some(pub_bytes),
                identity_for("test-token", "wss://example.com/api/agent/ws", "other-install-fixture"),
                None,
                vec![],
            );
            assert!(other.verify(&valid_env, now).is_err());

            // 3. Tampered action with original signature is cryptographically rejected.
            let tampered = OpsPayload {
                req_id: "req-002".into(),
                op: "upgrade_agent".into(),
                ..payload.clone()
            };
            let tampered_bytes = serde_json::to_vec(&tampered).unwrap();
            let tampered_env = OpsExecParams {
                payload_b64: URL_SAFE_NO_PAD.encode(&tampered_bytes),
                sig_b64: valid_env.sig_b64.clone(),
                pubkey_b64: pub_b64.clone(),
            };
            assert!(verifier.verify(&tampered_env, now).is_err());

            // Old signatures can retrieve journal entries after expiration, but future TTL is bounded.
            let expired = OpsPayload { req_id: "req-003".into(), exp: now + 600, ..payload };
            let expired_env = signed(&kp, &pub_b64, &expired);
            let exp_err = verifier.verify(&expired_env, now).unwrap_err();
            assert!(exp_err.error.contains("300s"), "{}", exp_err.error);
        }

        valid_unit_token_rejects_dot_segments {
            assert!(valid_unit_token("nginx.service"));
            assert!(!valid_unit_token(""));
            assert!(!valid_unit_token("."));
            assert!(!valid_unit_token(".."));
            for name in ["-n", "x/y", "x:y", "x ", "服务"] {
                assert!(!valid_unit_token(name), "{name}");
            }
            assert!(supported_operation("restart_unit", "systemd:proxy@1.service"));
            assert!(!supported_operation("restart_unit", "systemd:-n"));
        }

        signed_release_verifier_enforces_ed25519_sha256_and_semver {
            let (kp, pub_bytes) = test_key();

            let binary = b"\x7fELFfake-rustprobe-agent-binary";
            let asset = "rustprobe-agent-x86_64-unknown-linux-musl";
            let manifest = format!("v9.9.9\n{}  {asset}\n", sha256_hex(binary));
            let bin_sig = kp.sign(binary);
            let man_sig = kp.sign(manifest.as_bytes());

            let verify = |bytes: &[u8], name: &str| {
                verify_signed_release(&pub_bytes, bytes, bin_sig.as_ref(), manifest.as_bytes(), man_sig.as_ref(), name)
            };
            let (ver, semver) = verify(binary, asset).unwrap();
            assert_eq!(ver, "9.9.9");
            assert_eq!(semver, (9, 9, 9));
            for (bytes, name) in [
                (&binary[..], "rustprobe-agent-aarch64-unknown-linux-musl"),
                (b"tampered", asset),
            ] {
                assert!(verify(bytes, name).is_err(), "unexpected match: {name}");
            }
            assert_eq!(parse_semver("v5.7.0"), Some((5, 7, 0)));
            assert_eq!(parse_semver("invalid"), None);
        }
    }
}

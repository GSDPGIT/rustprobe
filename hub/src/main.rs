//! RustProbe Hub: lightweight single-binary telemetry collector and panel server.

#[derive(Debug)]
pub struct Shown(pub String);

impl std::fmt::Display for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

macro_rules! refuse {
    ($($arg:tt)*) => {
        return Err(anyhow::Error::msg($crate::Shown(format!($($arg)*))))
    };
}

mod agent_ws; mod api; mod auth; mod backup_remote; mod cbor_wire; mod crypto; mod db;
mod ddns; mod egress; mod frontend; mod gitops; mod mcp; mod netdiag; mod notify;
mod path_probe; mod failure_log; mod relay; mod runtime; mod storage_header; mod tsdb; mod webpush; mod calendar_zone;

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc, Mutex, RwLock},
    time::Duration,
};

use anyhow::Result;
use axum::http::HeaderMap;
use chrono::Utc;
use tracing::{info, warn};

use agent_ws::Agent;
use db::Db;

pub use relay::{agent_repo, hub_repo, proxied};
pub use runtime::{cycle_months, cycle_name};
#[cfg(test)]
pub(crate) use runtime::router;

pub type Shared = Arc<App>;
const DEFAULT_LISTEN: &str = "127.0.0.1:28080";

#[derive(Default, Clone)]
pub struct FxRatesCache { pub fetched_at: i64, pub next_retry_at: i64, pub source: String, pub rates: HashMap<String, f64> }

#[derive(Default, Clone)]
pub struct Releases { pub read_at: i64, pub hub: String, pub agent: String }

pub struct App {
    pub db: Db, pub ddns_peers: Mutex<HashMap<i64, ddns::ObservedPeer>>,
    pub agents: RwLock<HashMap<i64, Agent>>, pub readings: Mutex<HashMap<i64, agent_ws::Reading>>,
    pub snapshot: RwLock<[api::Frame; 2]>, pub scoped_frames: RwLock<HashMap<String, api::Frame>>,
    pub sla_cache: api::SlaCache, pub live_tick: tokio::sync::watch::Sender<u64>,
    pub live_running: AtomicBool, pub throttle: auth::Throttle, pub challenges: auth::Challenges,
    pub totp_step_lock: Mutex<()>,
    pub ops_waiters: Mutex<HashMap<(i64, u64, String), tokio::sync::oneshot::Sender<agent_ws::OpsReply>>>,
    pub path_probes: Arc<path_probe::Probes>, pub registrations: auth::Throttle,
    pub(crate) proxy_ip_secret: Option<String>, pub http: reqwest::Client,
    pub site: String, pub themes: PathBuf, pub notes: tokio::sync::mpsc::Sender<notify::Note>,
    pub releases: Mutex<Releases>, pub fx_rates: Mutex<FxRatesCache>,
    pub fx_fetch_lock: tokio::sync::Mutex<()>, pub github_callbacks: failure_log::Recurring,
    pub mcp: mcp::Config,
}

impl App {
    // Queue SQLite work outside async workers and keep the owner alive until
    // the job completes. A task failure follows the same path as a DB error.
    pub(crate) async fn db_task<T: Send + 'static>(
        self: &Shared,
        work: impl FnOnce(&Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let owner = self.clone();
        tokio::task::spawn_blocking(move || work(&owner.db)).await?
    }

    pub(crate) fn agents(&self) -> std::sync::RwLockReadGuard<'_, HashMap<i64, Agent>> {
        self.agents.read().unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn agents_mut(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<i64, Agent>> {
        self.agents.write().unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn new_for_site(db: Db, site: String, themes: PathBuf, notes: tokio::sync::mpsc::Sender<notify::Note>) -> Self {
        let (live_tick, _) = tokio::sync::watch::channel(0_u64);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .https_only(true)
            .dns_resolver(Arc::new(egress::PublicDns))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let prev = attempt.previous().last().unwrap_or_else(|| attempt.url());
                match relay::allow_redirect(prev, attempt.url(), attempt.previous().len()) {
                    Ok(()) => attempt.follow(),
                    Err(reason) => attempt.error(reason),
                }
            }))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            db, ddns_peers: Mutex::default(), agents: RwLock::default(), readings: Mutex::default(),
            snapshot: RwLock::default(), scoped_frames: RwLock::default(), sla_cache: api::SlaCache::default(),
            live_tick, live_running: AtomicBool::new(false), throttle: auth::Throttle::default(),
            challenges: auth::Challenges::default(), totp_step_lock: Mutex::default(),
            ops_waiters: Mutex::default(), path_probes: Arc::default(),
            registrations: auth::Throttle::default(), proxy_ip_secret: auth::proxy_ip_secret_from_env(),
            http, site, themes, notes, releases: Mutex::default(), fx_rates: Mutex::default(),
            fx_fetch_lock: tokio::sync::Mutex::new(()),
            github_callbacks: failure_log::Recurring::new("checking a GitHub sign-in callback"),
            mcp: mcp::Config::from_env(),
        }
    }

    #[cfg(test)]
    pub fn for_test(db: Db) -> Self {
        let mut app = Self::new_for_site(
            db,
            String::new(),
            PathBuf::from("themes"),
            tokio::sync::mpsc::channel(1).0,
        );
        app.proxy_ip_secret = None;
        app
    }

    pub fn public_page(&self) -> bool {
        self.db.get("public_page").as_deref() != Some("off")
    }

    pub fn bust_snapshot(&self) {
        api::invalidate_snapshot(self);
    }

    pub fn secure_cookies(&self, headers: &HeaderMap) -> bool {
        if !self.site.is_empty() {
            return !self.site.starts_with("http://");
        }
        let header_str = |key| headers.get(key).and_then(|v| v.to_str().ok());
        let first_proto = header_str("x-forwarded-proto")
            .and_then(|chain| chain.split(',').next())
            .map(str::trim);
        header_str("origin").is_some_and(|o| o.starts_with("https://"))
            || first_proto == Some("https")
            || header_str("cf-visitor")
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                .is_some_and(|v| v["scheme"] == "https")
    }
}

enum RunMode {
    Serve,
    Healthcheck,
    ResetPassword,
    VerifyBackup(PathBuf),
    UnsealBackup(PathBuf),
}

struct CliOpts {
    listen: SocketAddr,
    database: String,
    site: String,
    themes: PathBuf,
    mode: RunMode,
}

fn parse_cli() -> Result<CliOpts> {
    let (mut listen_raw, mut db_raw, mut site, mut themes_dir) = (None, None, String::new(), None);
    let mut mode: Option<RunMode> = None;
    let set_mode = |slot: &mut Option<RunMode>, next: RunMode| -> Result<()> {
        anyhow::ensure!(slot.is_none(), "choose one operational mode");
        *slot = Some(next);
        Ok(())
    };

    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut take_val = || args.next().unwrap_or_default();
        match flag.as_str() {
            "--listen" => listen_raw = Some(take_val()),
            "--db" => db_raw = Some(take_val()),
            "--site" => site = take_val(),
            "--themes" => themes_dir = Some(PathBuf::from(take_val())),
            "--healthcheck" => set_mode(&mut mode, RunMode::Healthcheck)?,
            "--reset-password" => set_mode(&mut mode, RunMode::ResetPassword)?,
            "--version" => { println!("{}", env!("CARGO_PKG_VERSION")); std::process::exit(0); }
            "--verify-backup" | "--unseal-backup" => {
                let archive = take_val();
                anyhow::ensure!(!archive.is_empty(), "{flag} requires an archive path");
                let target = PathBuf::from(archive);
                let next = if flag == "--verify-backup" { RunMode::VerifyBackup(target) } else { RunMode::UnsealBackup(target) };
                set_mode(&mut mode, next)?;
            }
            "-h" | "--help" => {
                println!(
                    "RustProbe hub {}\n\nUsage: rustprobe-hub [--listen {DEFAULT_LISTEN}] [--db rustprobe.db] [--themes themes] [--site https://hub.example.com]\n       rustprobe-hub --healthcheck [--listen {DEFAULT_LISTEN}]\n       rustprobe-hub --db rustprobe.db --reset-password\n       rustprobe-hub --verify-backup ARCHIVE\n       rustprobe-hub --unseal-backup ARCHIVE --db NEW_DB",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }

    let listen: SocketAddr = listen_raw.unwrap_or_else(|| DEFAULT_LISTEN.to_owned()).parse()?;
    let mode = mode.unwrap_or(RunMode::Serve);
    anyhow::ensure!(
        !matches!(mode, RunMode::UnsealBackup(_)) || db_raw.as_ref().is_some_and(|p| !p.is_empty()),
        "--unseal-backup requires an explicit new --db path"
    );
    let database = db_raw.unwrap_or_else(|| "rustprobe.db".to_owned());
    let themes = themes_dir.unwrap_or_else(|| {
        std::path::Path::new(&database).parent().unwrap_or_else(|| std::path::Path::new(".")).join("themes")
    });
    Ok(CliOpts { listen, database, site: site.trim_end_matches('/').to_owned(), themes, mode })
}

fn probe_local_health(mut addr: SocketAddr) -> Result<()> {
    if addr.ip().is_unspecified() {
        addr.set_ip(if addr.is_ipv4() { Ipv4Addr::LOCALHOST.into() } else { Ipv6Addr::LOCALHOST.into() });
    }
    anyhow::ensure!(addr.ip().is_loopback(), "healthcheck requires a loopback address");
    let wait = Duration::from_secs(2);
    let mut stream = TcpStream::connect_timeout(&addr, wait)?;
    stream.set_read_timeout(Some(wait))?;
    stream.set_write_timeout(Some(wait))?;
    write!(stream, "GET /healthz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")?;
    let mut status_line = String::new();
    BufReader::new(stream.take(128)).read_line(&mut status_line)?;
    anyhow::ensure!(status_line.split_ascii_whitespace().take(2).eq(["HTTP/1.1", "204"]), "Hub readiness probe failed");
    Ok(())
}

fn main() -> Result<()> {
    let opts = parse_cli()?;
    match &opts.mode {
        RunMode::Healthcheck => return probe_local_health(opts.listen),
        RunMode::VerifyBackup(archive) => return backup_remote::verify_offline(archive),
        _ => {}
    }
    #[cfg(unix)]
    let _ = rustix::thread::disable_transparent_huge_pages(true);
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(boot(opts))
}

async fn boot(opts: CliOpts) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_env("RUSTPROBE_LOG")
        .unwrap_or_else(|_| "rustprobe_hub=info,tower_http=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();

    match opts.mode {
        RunMode::UnsealBackup(archive) => {
            backup_remote::recover_offline(&archive, std::path::Path::new(&opts.database))?;
            println!("Recovered database and key to {} and {}.key", opts.database, opts.database);
            return Ok(());
        }
        RunMode::ResetPassword => {
            anyhow::ensure!(std::path::Path::new(&opts.database).is_file(), "no database at {}", opts.database);
            println!("Emergency password: {}", runtime::rotate_emergency_password(&Db::open(&opts.database)?)?);
            return Ok(());
        }
        RunMode::Serve | RunMode::Healthcheck | RunMode::VerifyBackup(_) => {}
    }

    runtime::raise_open_files();
    std::fs::create_dir_all(&opts.themes)?;
    if let Err(err) = db::temp_files_beside(&opts.database) {
        warn!("SQLite keeps its temporary files in its default directory: {err:#}");
    }

    let (notes_tx, notes_rx) = tokio::sync::mpsc::channel(notify::QUEUE);
    let app = Arc::new(App::new_for_site(
        Db::open(&opts.database)?,
        opts.site.clone(),
        opts.themes,
        notes_tx,
    ));
    let advertised = runtime::advertised_url(&opts.site, opts.listen);
    runtime::init_first_run_password(&app, &advertised)?;
    if let Err(err) = app.db.record_hub_restart(Utc::now().timestamp()) {
        warn!("recording hub restart window failed: {err:#}");
    }

    let port = opts.listen.port();
    let bind_hint = if runtime::running_in_container() {
        format!(
            "publish it on the host's loopback only (-p 127.0.0.1:HOST_PORT:{port}) or not at all when \
             the proxy shares the container's network; under host networking, --listen 127.0.0.1:{port} instead"
        )
    } else {
        format!("--listen 127.0.0.1:{port}")
    };
    if runtime::is_plain_http_exposed(&advertised) {
        warn!(
            "this hub answers plain HTTP at {advertised}; sessions and agent tokens travel in the clear. \
             Put it behind a TLS reverse proxy and close this port: {bind_hint}"
        );
    } else if !opts.listen.ip().is_loopback() {
        warn!(
            "listening on {} in the clear. Close it so a TLS proxy is the only way in: {bind_hint}",
            opts.listen
        );
    }
    if !opts.site.is_empty() && api::https_domain(&opts.site).is_none() {
        warn!(
            "--site {} is not an https domain entry, so adding and installing nodes will be refused",
            opts.site
        );
    }

    // Do not start recurring jobs if the listener is already in use.
    let listener = tokio::net::TcpListener::bind(opts.listen).await?;
    if let Err(err) = notify::unpin_default_text(&app) {
        warn!("clearing a Telegram text stored as the default failed: {err:#}");
    }

    tokio::spawn(runtime::housekeeping(app.clone()));
    tokio::spawn(netdiag::watch_domains(app.clone()));
    tokio::spawn(ddns::reconcile(app.clone()));
    tokio::spawn(backup_remote::schedule_backups(app.clone()));
    tokio::spawn(runtime::commit_batches(app.clone()));
    tokio::spawn(notify::deliver(app.clone(), notes_rx));
    tokio::spawn(notify::watch(app.clone()));
    tokio::spawn(agent_ws::backfill_rir_countries(app.clone()));

    info!("listening on {} ({advertised})", listener.local_addr()?);
    let hub_tz = app.db.hub_zone().describe();
    info!("dates follow {hub_tz}");
    for (zone_name, owner) in api::unresolved_zones(&app) {
        match owner {
            None => warn!("time zone {zone_name} is missing from host zoneinfo; falling back to {hub_tz}"),
            Some(node) => warn!("node {node}: billing zone {zone_name} missing from host zoneinfo; falling back to {hub_tz}"),
        }
    }

    runtime::serve(listener, runtime::router(app.clone())).await;
    agent_ws::book_held(&app, None);
    if let Err(err) = app.db.record_hub_stop(Utc::now().timestamp()) {
        warn!("recording hub stop timestamp failed: {err:#}");
    }
    app.db.commit_batch();
    Ok(())
}

#[cfg(test)]
pub(crate) struct TempDir(pub PathBuf);

#[cfg(test)]
impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rustprobe-{prefix}-{:016x}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

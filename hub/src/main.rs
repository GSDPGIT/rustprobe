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
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

use anyhow::Result;
use axum::http::HeaderMap;
use chrono::Utc;
use tracing::{info, warn};

use agent_ws::Agent;
use db::Db;

pub use relay::{agent_repo, hub_repo, proxied};
use runtime::attempt;
#[cfg(test)]
pub(crate) use runtime::router;

pub type Shared = Arc<App>;
const DEFAULT_LISTEN: &str = "127.0.0.1:28080";

#[derive(Default, Clone)]
pub struct Releases { pub read_at: i64, pub hub: String, pub agent: String }

// Live readings and their owners have the same lifetime, but independent
// locks. Never take the ledger lock while holding the agent registry.
#[derive(Default)]
struct Fleet {
    active: RwLock<HashMap<i64, Agent>>,
    pending: Mutex<HashMap<i64, agent_ws::Reading>>,
    peers: Mutex<HashMap<i64, ddns::ObservedPeer>>,
    replies: Mutex<HashMap<(i64, u64, String), tokio::sync::oneshot::Sender<agent_ws::OpsReply>>>,
}

impl Fleet {
    fn registry(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<i64, Agent>> {
        self.active.write().unwrap_or_else(|p| p.into_inner())
    }

    fn discard(&self, ids: &[i64]) {
        {
            let mut registry = self.registry();
            ids.iter().for_each(|id| { registry.remove(id); });
        }
        let mut ledger = db::lock(&self.pending);
        for &id in ids {
            ledger.remove(&id);
            agent_ws::forget_locate(id);
        }
    }
}

#[derive(Default)]
struct RemoteCache {
    versions: RemoteValue<Releases>,
    rates: RemoteValue<api::RateBook>,
}

// One independent async lock per upstream. A cancelled loader releases
// its slot without publishing a partially built value.
#[derive(Default)]
struct RemoteValue<T>(tokio::sync::Mutex<T>);

impl<T: Clone> RemoteValue<T> {
    async fn current(&self, fresh: fn(&T, i64) -> bool, load: impl std::future::Future<Output = T>) -> T {
        let mut slot = self.0.lock().await;
        if !fresh(&slot, chrono::Utc::now().timestamp()) {
            *slot = load.await;
        }
        slot.clone()
    }
}

pub struct App {
    pub db: Db,
    fleet: Fleet,
    cache: RemoteCache,
    pub views: api::ViewCache,
    pub throttle: auth::Throttle,
    pub challenges: auth::Challenges,
    pub totp_step_lock: Mutex<()>,
    pub path_probes: Arc<path_probe::Probes>,
    pub registrations: auth::Throttle,
    pub(crate) proxy_ip_secret: Option<String>,
    pub http: reqwest::Client,
    pub site: String,
    pub themes: PathBuf,
    pub notes: tokio::sync::mpsc::Sender<notify::Note>,
    pub github_callbacks: failure_log::Recurring,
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
        self.fleet.active.read().unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn agents_mut(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<i64, Agent>> {
        self.fleet.registry()
    }

    pub(crate) fn new_for_site(db: Db, site: String, themes: PathBuf, notes: tokio::sync::mpsc::Sender<notify::Note>) -> Self {
        Self {
            db,
            fleet: Fleet::default(),
            cache: RemoteCache::default(),
            views: api::ViewCache::default(),
            throttle: auth::Throttle::default(),
            challenges: auth::Challenges::default(),
            totp_step_lock: Mutex::default(),
            path_probes: Arc::default(),
            registrations: auth::Throttle::default(),
            proxy_ip_secret: auth::proxy_ip_secret_from_env(),
            http: runtime::public_client(),
            site,
            themes,
            notes,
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
        self.db.enabled_by_default("public_page")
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
}

// Help and version finish before runtime initialization. Keep the operation
// separate from the server options so the server never re-dispatches a mode.
fn parse_cli(mut args: impl Iterator<Item = String>) -> Result<Option<(RunMode, CliOpts)>> {
    let (mut listen_raw, mut db_raw, mut themes_dir) = (None, None, None);
    let mut site = String::new();
    let mut operation = None;
    while let Some(flag) = args.next() {
        let mut value = || args.next().unwrap_or_default();
        match flag.as_str() {
            "--listen" => listen_raw = Some(value()),
            "--db" => db_raw = Some(value()),
            "--site" => site = value(),
            "--themes" => themes_dir = Some(PathBuf::from(value())),
            "-h" | "--help" | "--version" => {
                let version = env!("CARGO_PKG_VERSION");
                match flag.as_str() {
                    "--version" => println!("{version}"),
                    _ => println!("RustProbe hub {version}\n\nUsage: rustprobe-hub [--listen {DEFAULT_LISTEN}] [--db rustprobe.db] [--themes themes] [--site https://hub.example.com]\n       rustprobe-hub --healthcheck [--listen {DEFAULT_LISTEN}]\n       rustprobe-hub --db rustprobe.db --reset-password\n       rustprobe-hub --verify-backup ARCHIVE\n       rustprobe-hub --unseal-backup ARCHIVE --db NEW_DB"),
                }
                return Ok(None);
            }
            mode => {
                let archive = |text: String| {
                    anyhow::ensure!(!text.is_empty(), "{mode} requires an archive path");
                    Ok::<_, anyhow::Error>(PathBuf::from(text))
                };
                let next = match mode {
                    "--healthcheck" => RunMode::Healthcheck,
                    "--reset-password" => RunMode::ResetPassword,
                    "--verify-backup" => RunMode::VerifyBackup(archive(value())?),
                    "--unseal-backup" => RunMode::UnsealBackup(archive(value())?),
                    _ => anyhow::bail!("unknown argument: {mode}"),
                };
                anyhow::ensure!(operation.replace(next).is_none(), "choose one operational mode");
            }
        }
    }
    let listen: SocketAddr = listen_raw.unwrap_or_else(|| DEFAULT_LISTEN.to_owned()).parse()?;
    let mode = operation.unwrap_or(RunMode::Serve);
    anyhow::ensure!(
        !matches!(mode, RunMode::UnsealBackup(_)) || db_raw.as_ref().is_some_and(|p| !p.is_empty()),
        "--unseal-backup requires an explicit new --db path"
    );
    let database = db_raw.unwrap_or_else(|| "rustprobe.db".to_owned());
    let themes = themes_dir.unwrap_or_else(|| {
        Path::new(&database).parent().unwrap_or_else(|| Path::new(".")).join("themes")
    });
    site.truncate(site.trim_end_matches('/').len());
    Ok(Some((mode, CliOpts { listen, database, site, themes })))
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
    let Some((mode, options)) = parse_cli(std::env::args().skip(1))? else { return Ok(()) };
    match mode {
        RunMode::Healthcheck => probe_local_health(options.listen),
        RunMode::VerifyBackup(archive) => backup_remote::verify_offline(&archive),
        command => {
            #[cfg(unix)]
            let _ = rustix::thread::disable_transparent_huge_pages(true);
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
            rt.block_on(dispatch(command, options))
        }
    }
}

async fn dispatch(command: RunMode, options: CliOpts) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_env("RUSTPROBE_LOG")
        .unwrap_or_else(|_| "rustprobe_hub=info,tower_http=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let file = &options.database;
    match command {
        RunMode::UnsealBackup(archive) => {
            backup_remote::recover_offline(&archive, Path::new(file))?;
            println!("Recovered database and key to {file} and {file}.key");
        }
        RunMode::ResetPassword => {
            anyhow::ensure!(Path::new(file).is_file(), "no database at {file}");
            let password = runtime::rotate_emergency_password(&Db::open(file)?)?;
            println!("Emergency password: {password}");
        }
        RunMode::Serve => return boot(options).await,
        RunMode::VerifyBackup(_) | RunMode::Healthcheck => unreachable!("handled before runtime startup"),
    }
    Ok(())
}

async fn boot(opts: CliOpts) -> Result<()> {
    runtime::raise_open_files();
    std::fs::create_dir_all(&opts.themes)?;
    if let Err(err) = db::temp_files_beside(&opts.database) {
        warn!("SQLite keeps its temporary files in its default directory: {err:#}");
    }

    let (notes_tx, notes_rx) = tokio::sync::mpsc::channel(notify::QUEUE);
    let app = Arc::new(App::new_for_site(
        Db::open(&opts.database)?,
        opts.site,
        opts.themes,
        notes_tx,
    ));
    let advertised = runtime::advertised_url(&app.site, opts.listen);
    runtime::init_first_run_password(&app, &advertised)?;
    attempt("recording hub restart window", app.db.record_hub_restart(Utc::now().timestamp()));

    runtime::warn_exposure(opts.listen, &advertised);
    if !app.site.is_empty() && api::https_domain(&app.site).is_none() {
        warn!(
            "--site {} is not an https domain entry, so adding and installing nodes will be refused",
            app.site
        );
    }

    // Do not start recurring jobs if the listener is already in use.
    let listener = tokio::net::TcpListener::bind(opts.listen).await?;
    attempt("clearing a Telegram text stored as the default", notify::unpin_default_text(&app));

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
    attempt("recording hub stop timestamp", app.db.record_hub_stop(Utc::now().timestamp()));
    app.db.commit_batch();
    Ok(())
}

#[cfg(test)]
#[path = "../../test-support/scratch.rs"]
mod scratch;
#[cfg(test)]
pub(crate) use scratch::TempDir;

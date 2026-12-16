//! RustProbe Hub: lightweight single-binary telemetry collector and panel server.

#[derive(Debug)]
struct Shown(String);

impl fmt::Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

macro_rules! refuse {
    ($($message:tt)+) => {
        anyhow::bail!($crate::Shown(format!($($message)+)))
    };
}

// Validation errors that may be shown verbatim to the caller. Keep
// formatting lazy: some messages describe the rejected input with I/O.
macro_rules! validate {
    ($valid:expr, $($message:tt)+) => {
        if $valid {
            Ok::<(), anyhow::Error>(())
        } else {
            Err(anyhow::Error::msg($crate::Shown(format!($($message)+))))
        }
    };
}

macro_rules! require {
    ($($check:tt)+) => { validate!($($check)+)? };
}

// Decode-only by default: never derive Debug or Serialize on credentials.
// Missing fields stay errors unless explicitly optional/defaulted. Keep
// field-specific aliases together with the decoder they belong to.
macro_rules! input_models {
    // Lifetimes on borrowed payloads need an explicit serde borrow even
    // when the field sits inside an Option or Cow.
    (@borrowed $vis:vis $name:ident<$life:lifetime> $(+ $extra:ident)* {
        $($field:ident: $kind:ty,)+
    }) => {
        #[derive(serde::Deserialize $(, $extra)*)]
        $vis struct $name<$life> {
            $(#[serde(borrow)] $field: $kind,)+
        }
    };
    // Query parameters are independently optional. Preserve missing values
    // until the endpoint applies its own defaults and retention limits.
    (@query $($vis:vis $name:ident { $($key:ident: $ty:ty,)+ })+) => {
        input_models! {
            $($vis $name + Default { $($key: Option<$ty>,)+ })+
        }
    };
    // Extractor types can be public without exporting every field.
    (@local $($(#[$meta:meta])* $vis:vis $name:ident $(+ $extra:ident)* $(=> ($($policy:tt)*))? {
        $($members:tt)*
    })+) => {
        $(
            #[derive(serde::Deserialize $(, $extra)*)]
            $(#[$meta])*
            $(#[serde($($policy)*)])?
            $vis struct $name { $($members)* }
        )+
    };
    ($($vis:vis $record:ident $(+ $extra:ident)* {
        $($field:ident: $value:ty $(=> ($($policy:tt)*))?,)+
    })+) => {
        $(
            #[derive(serde::Deserialize $(, $extra)*)]
            $vis struct $record {
                $(
                    $(#[serde($($policy)*)])?
                    $vis $field: $value,
                )+
            }
        )+
    };
}

#[macro_use]
#[path = "../../test-support/scenarios.rs"]
mod scenarios;

#[cfg(test)]
#[path = "../../test-support/scratch.rs"]
mod scratch;

// Only Hub storage tests open a temporary Db. Both fixture types
// use the same isolated check runner as the scenario suites.
#[cfg(test)]
macro_rules! storage_case {
    ($case:ident, |$db:ident| $steps:block $(,)?) => {
        scenarios!(@group check ($db = $crate::db::Db::open(":memory:")?) { $case $steps });
    };
    ($case:ident, $label:literal, |$dir:ident| $steps:block $(,)?) => {
        scenarios!(@group check ($dir = $crate::scratch::TempDir::new($label)) { $case $steps });
    };
}

mod agent_ws; mod api; mod auth; mod backup_remote; mod cbor_wire; mod crypto; mod db;
mod ddns; mod egress; mod frontend; mod gitops; mod mcp; mod netdiag; mod notify;
mod path_probe; mod failure_log; mod relay; mod runtime; mod storage_header;
mod storage_io;
mod tsdb; mod webpush; mod calendar_zone;

use std::{
    collections::HashMap,
    fmt,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

use anyhow::{ensure, Result};
use axum::http::HeaderMap;
use tokio::sync::{mpsc, oneshot};

use crate::{agent_ws::Agent, db::Db};

pub(crate) use relay::{agent_repo, hub_repo, proxied};
#[cfg(test)]
pub(crate) use runtime::router;

pub(crate) type Shared = Arc<App>;

// Unquoted configuration lists preserve order and duplicates. Callers
// decide whether to validate, normalize case or deduplicate individual items.
fn csv_items(raw: &str) -> impl Iterator<Item = &str> {
    nonempty_items(raw.split(','))
}

fn nonempty_items<'a>(items: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    items.map(str::trim).filter(|item| !item.is_empty())
}

fn format_csv(items: impl Iterator<Item = impl fmt::Display>) -> String {
    use fmt::Write;
    let mut csv = String::new();
    for (index, value) in items.enumerate() {
        if index > 0 {
            csv.push(',');
        }
        write!(csv, "{value}").expect("writing into String");
    }
    csv
}

fn normalized_groups(raw: &str) -> String {
    format_csv(csv_items(raw))
}

// Parse each policy independently: forwarded addresses and DDNS have
// separate allowlists, even when the deployment uses the same proxy.
fn proxy_addresses(key: &str) -> Vec<std::net::IpAddr> {
    let raw = std::env::var(key).unwrap_or_default();
    csv_items(&raw).filter_map(|ip| ip.parse::<std::net::IpAddr>().ok())
        .map(|ip| ip.to_canonical()).collect()
}

/// Persisted seconds only; deadlines and backoff always use a monotonic clock.
pub(crate) fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

const DEFAULT_LISTEN: &str = "127.0.0.1:28080";

#[derive(Default, Clone)]
struct Releases {
    read_at: i64,
    hub: String,
    agent: String,
}

// Live readings and their owners have the same lifetime, but independent
// locks. Never take the ledger lock while holding the agent registry.
#[derive(Default)]
struct Fleet {
    active: RwLock<HashMap<i64, Agent>>,
    pending: Mutex<HashMap<i64, agent_ws::Reading>>,
    peers: Mutex<HashMap<i64, ddns::ObservedPeer>>,
    replies: Mutex<HashMap<(i64, u64, String), oneshot::Sender<agent_ws::OpsReply>>>,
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
        ids.iter().for_each(|id| {
            ledger.remove(id);
            agent_ws::forget_locate(*id);
        });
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

pub(crate) struct App {
    db: Db,
    fleet: Fleet,
    cache: RemoteCache,
    views: api::ViewCache,
    login: auth::LoginState,
    path_probes: Arc<path_probe::Probes>,
    registrations: auth::Throttle,
    http: reqwest::Client,
    web: WebRoot,
    notes: mpsc::Sender<notify::Note>,
    github_callbacks: failure_log::Recurring,
    mcp: mcp::Config,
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

    fn assemble(
        db: Db,
        web: WebRoot,
        capacity: usize,
    ) -> (Self, mpsc::Receiver<notify::Note>) {
        let (notes, inbox) = mpsc::channel(capacity);
        let hub = Self {
            db,
            fleet: Fleet::default(),
            cache: RemoteCache::default(),
            views: api::ViewCache::default(),
            login: auth::LoginState::default(),
            path_probes: Arc::default(),
            registrations: Default::default(),
            web,
            http: egress::relay_client(),
            notes,
            github_callbacks: failure_log::Recurring::new("checking a GitHub sign-in callback"),
            mcp: mcp::Config::from_env(),
        };
        (hub, inbox)
    }

    #[cfg(test)]
    fn isolated() -> Self {
        Self::for_test(Db::memory())
    }

    #[cfg(test)]
    fn for_test(db: Db) -> Self {
        let web = WebRoot { site: String::new(), themes: "themes".into(), proxy_secret: None };
        Self::assemble(db, web, 1).0
    }

    fn public_page(&self) -> bool {
        self.db.enabled_by_default("public_page")
    }

    fn bust_snapshot(&self) {
        api::invalidate_snapshot(self);
    }

    fn secure_cookies(&self, headers: &HeaderMap) -> bool {
        match self.web.site.as_str() {
            "" => auth::secure_request(headers),
            configured => !configured.starts_with("http://"),
        }
    }
}

enum RunMode {
    Serve,
    Healthcheck,
    ResetPassword,
    VerifyBackup(PathBuf),
    UnsealBackup(PathBuf),
}

struct WebRoot {
    site: String,
    themes: PathBuf,
    proxy_secret: Option<String>,
}

struct CliOpts {
    listen: SocketAddr,
    database: String,
    web: WebRoot,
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
                    ensure!(!text.is_empty(), "{mode} requires an archive path");
                    Ok::<_, anyhow::Error>(PathBuf::from(text))
                };
                let next = match mode {
                    "--healthcheck" => RunMode::Healthcheck,
                    "--reset-password" => RunMode::ResetPassword,
                    "--verify-backup" => RunMode::VerifyBackup(archive(value())?),
                    "--unseal-backup" => RunMode::UnsealBackup(archive(value())?),
                    _ => anyhow::bail!("unknown argument: {mode}"),
                };
                ensure!(operation.replace(next).is_none(), "choose one operational mode");
            }
        }
    }
    let listen: SocketAddr = listen_raw.as_deref().unwrap_or(DEFAULT_LISTEN).parse()?;
    let mode = operation.unwrap_or(RunMode::Serve);
    if matches!(mode, RunMode::UnsealBackup(_)) {
        ensure!(db_raw.as_ref().is_some_and(|path| !path.is_empty()), "--unseal-backup requires an explicit new --db path");
    }
    let database = db_raw.unwrap_or_else(|| "rustprobe.db".to_owned());
    let themes = themes_dir.unwrap_or_else(|| {
        Path::new(&database).parent().unwrap_or_else(|| Path::new(".")).join("themes")
    });
    site.truncate(site.trim_end_matches('/').len());
    let web = WebRoot { site, themes, proxy_secret: None };
    Ok(Some((mode, CliOpts { listen, database, web })))
}

fn probe_local_health(mut addr: SocketAddr) -> Result<()> {
    if addr.ip().is_unspecified() {
        addr.set_ip(if addr.is_ipv4() { Ipv4Addr::LOCALHOST.into() } else { Ipv6Addr::LOCALHOST.into() });
    }
    ensure!(addr.ip().is_loopback(), "healthcheck requires a loopback address");
    let wait = Duration::from_secs(2);
    let mut stream = TcpStream::connect_timeout(&addr, wait)?;
    stream.set_read_timeout(Some(wait))?;
    stream.set_write_timeout(Some(wait))?;
    write!(stream, "GET /healthz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")?;
    let mut status_line = String::new();
    BufReader::new(stream.take(128)).read_line(&mut status_line)?;
    let mut status = status_line.split_ascii_whitespace();
    match (status.next(), status.next()) {
        (Some("HTTP/1.1"), Some("204")) => Ok(()),
        _ => anyhow::bail!("Hub readiness probe failed"),
    }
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
            ensure!(Path::new(file).is_file(), "no database at {file}");
            let password = runtime::rotate_emergency_password(&Db::open(file)?)?;
            println!("Emergency password: {password}");
        }
        RunMode::Serve => return runtime::launch(options).await,
        RunMode::VerifyBackup(_) | RunMode::Healthcheck => unreachable!("handled before runtime startup"),
    }
    Ok(())
}

#[cfg(test)]
pub(crate) use scratch::TempDir;

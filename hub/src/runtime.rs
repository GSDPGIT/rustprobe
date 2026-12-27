//! HTTP router assembly, HTTP/1 server lifecycle, billing renewal, and background housekeeping.

use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use anyhow::Result as AnyResult;
use axum::{
    extract::ConnectInfo,
    http::{header, Extensions, HeaderMap, StatusCode, Version},
    routing::{delete, get, post, put},
    Router,
};
use chrono::{DateTime, Months, NaiveDate, Utc as ChronoUtc};
use tokio::{net::{TcpListener, TcpStream}, select, signal, spawn, sync::watch, time};
use tower::ServiceExt as _;
use tower_http::{
    compression::{predicate::{DefaultPredicate, NotForContentType}, Predicate},
    limit::RequestBodyLimitLayer,
};
use tracing::{info as log_info, warn as log_warn};
use crate::failure_log::Recurring;

use crate::{
    agent_ws, api, auth, backup_remote, db::{self, Db}, ddns, gitops, mcp, netdiag, notify,
    path_probe, relay, webpush, App, Shared, WebRoot,
};

pub(super) fn start(command: impl std::future::Future<Output = AnyResult<()>>) -> AnyResult<()> {
    platform::prepare_threads();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let filter = tracing_subscriber::EnvFilter::try_from_env("RUSTPROBE_LOG")
        .unwrap_or_else(|_| "rustprobe_hub=info,tower_http=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
    runtime.block_on(command)
}

pub(crate) async fn launch(listen: SocketAddr, database: &str, mut web: WebRoot) -> AnyResult<()> {
    platform::raise_open_files();
    std::fs::create_dir_all(&web.themes)?;
    if let Err(err) = db::temp_files_beside(database) {
        log_warn!("SQLite keeps its temporary files in its default directory: {err:#}");
    }
    let db = Db::open(database)?;
    web.proxy_secret = auth::proxy_ip_secret_from_env();
    let (hub, inbox) = App::assemble(db, web, notify::QUEUE);
    let app = Shared::new(hub);
    let site = &app.web.site;
    let address = advertised_url(site, listen);
    init_first_run_password(&app, &address)?;
    attempt("recording hub restart window", app.db.record_hub_restart(crate::unix_now()));
    warn_exposure(listen, &address);
    if !site.is_empty() && api::https_domain(site).is_none() {
        log_warn!("--site {site} is not an https domain entry, so adding and installing nodes will be refused");
    }

    // A failed bind must never start the recurring jobs.
    let listener = TcpListener::bind(listen).await?;
    start_jobs(&app, inbox);
    log_info!("listening on {} ({address})", listener.local_addr()?);
    log_time_zones(&app);
    serve(listener, router(app.clone())).await;

    app.flush_traffic(None);
    attempt("recording hub stop timestamp", app.db.record_hub_stop(crate::unix_now()));
    let _ = app.db.commit_batch();
    anyhow::Ok(())
}

// Poll immediately, skip missed slots, and never overlap two runs of
// the same job. The caller can stop the loop by closing its resource.
pub(crate) async fn poll_while<F>(period: Duration, mut job: impl FnMut() -> F)
where
    F: std::future::Future<Output = bool>,
{
    let mut clock = time::interval(period);
    clock.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    clock.tick().await;
    while job().await {
        clock.tick().await;
    }
}

fn start_jobs(hub: &Shared, inbox: tokio::sync::mpsc::Receiver<notify::Note>) {
    attempt("clearing a Telegram text stored as the default", notify::unpin_default_text(hub));
    spawn(housekeeping(hub.clone()));
    spawn(netdiag::watch_domains(hub.clone()));
    spawn(ddns::reconcile(hub.clone()));
    spawn(backup_remote::schedule_backups(hub.clone()));
    spawn(commit_batches(hub.clone()));
    spawn(notify::deliver(hub.clone(), inbox));
    spawn(notify::watch(hub.clone()));
    spawn(agent_ws::backfill_rir_countries(hub.clone()));
}

fn log_time_zones(app: &App) {
    let hub_tz = app.db.hub_zone().describe();
    log_info!("dates follow {hub_tz}");
    for (zone, host_owner) in api::unresolved_zones(app) {
        match host_owner {
            Some(node) => log_warn!("node {node}: billing zone {zone} missing from host zoneinfo; falling back to {hub_tz}"),
            None => log_warn!("time zone {zone} is missing from host zoneinfo; falling back to {hub_tz}"),
        }
    }
}

const SHUTDOWN_DRAIN: Duration = Duration::from_secs(5);

// Canonical renewal names and historical digest labels are deliberately
// different. Keep their duration in one place without broadening either set.
const TERMS: &[(u32, &str, &[&str])] = &[
    (1, "monthly", &[]),
    (3, "quarterly", &["quarterly"]),
    (6, "semiannual", &["semiannually", "semi-annual", "half-yearly"]),
    (12, "yearly", &["annually", "yearly"]),
    (24, "biennial", &["biennially"]),
    (36, "triennial", &["triennially"]),
];

pub(crate) fn monthly_equivalent(price: f64, cycle: &str) -> f64 {
    let label = cycle.trim();
    if let Some(months) = cycle_months(label) {
        return price / f64::from(months);
    }
    let matched = TERMS.iter().find(|(_, _, names)| names.iter().any(|s| label.eq_ignore_ascii_case(s)));
    matched.map_or(price, |t| price / f64::from(t.0))
}

fn cycle_months(label: &str) -> Option<u32> {
    TERMS
        .iter()
        .find(|t| t.1 == label)
        .map(|t| t.0)
        .or_else(|| label.strip_suffix('m')?.parse().ok().filter(|n| (1..=1_200).contains(n)))
}

pub(crate) fn canonical_cycle(label: &str) -> Option<String> {
    let months = cycle_months(label)?;
    let term = TERMS.iter().find(|t| t.0 == months);
    Some(term.map_or_else(|| format!("{months}m"), |t| t.1.to_owned()))
}

fn roll_expiry(current: NaiveDate, cycle: &str, today: NaiveDate) -> Option<NaiveDate> {
    let step = Months::new(cycle_months(cycle)?);
    let mut candidate = current;
    while candidate < today {
        candidate = candidate.checked_add_months(step)?;
    }
    (candidate != current).then_some(candidate)
}

pub(crate) fn renew_online_nodes(app: &App) -> AnyResult<()> {
    let hub_zone = app.db.hub_zone();
    let snapshot = ChronoUtc::now();
    let connected: HashSet<_> = app.agents().keys().copied().collect();
    let nodes = app.db.watch_nodes()?;
    let due = nodes.iter().filter(|node| connected.contains(&node.id)).filter_map(|node| {
        let (expiry, today) = node.expiry_dates(snapshot, &hub_zone)?;
        Some((node, expiry, roll_expiry(expiry, &node.billing_cycle, today)?))
    });
    let mut renewed = Vec::new();
    for (node, expiry, next) in due {
        let next_date = next.to_string();
        let expected_expiry = node.expires_at.as_deref().unwrap_or("");
        if app.db.set_expiry_if(node.id, &next_date, expected_expiry, &node.billing_cycle)? {
            log_info!("node {} is still up past {expiry}, expiry rolled to {next}", node.name);
            renewed.push((node.name.as_str(), node.group.as_str(), format!("{expiry} → {next}")));
        }
    }
    notify::renewed(app, renewed);
    anyhow::Ok(())
}

pub(crate) fn next_quarter_delay(now: DateTime<ChronoUtc>) -> Duration {
    Duration::from_secs((900 - now.timestamp().rem_euclid(900)) as u64)
}

// Skip missed ticks and wait for each blocking writer before scheduling another.
async fn commit_batches(hub: Shared) {
    let runner = poll_while(db::BATCH, || async {
        let _ = hub.db_task(Db::commit_batch).await;
        true
    });
    runner.await;
}

// Background maintenance is best-effort. Keep errors independent so one
// failed step never suppresses a later digest or an hourly prune.
pub(crate) fn attempt<T>(job: &str, outcome: AnyResult<T>) -> Option<T> {
    outcome.map_err(|err| log_warn!("{job} failed: {err:#}")).ok()
}

fn maintain_history(db: &Db) -> AnyResult<usize> {
    let now = crate::unix_now();
    let keep = db.retention_days();
    if let Some(hours) = attempt("folding history", db.roll_up(now, keep)).filter(|&n| n > 1) {
        log_info!("folded {hours} hours of history into the hourly tier");
    }
    if db.enabled_by_default("tsdb_compact") {
        attempt("compacting gorilla metric chunks", db.compact_chunks(now, 7_200));
    }
    db.prune(keep)
}

async fn housekeeping(hub: Shared) {
    let mut last_folded_hour = None;
    'housekeep: loop {
        attempt("rolling expiry dates", renew_online_nodes(&hub));
        attempt("expiring sessions", hub.db.expire_sessions());
        attempt("expiry digest", notify::dispatch_expiry_digest(&hub, ChronoUtc::now()));
        attempt("fleet digest", notify::dispatch_fleet_digest(&hub, ChronoUtc::now()));
        let current = crate::unix_now().div_euclid(3_600);
        if last_folded_hour.replace(current) != Some(current) {
            attempt("maintaining history", hub.db_task(maintain_history).await);
            netdiag::sweep_rbl(&hub).await;
        }
        time::sleep(next_quarter_delay(ChronoUtc::now())).await;
        if false { break 'housekeep; }
    }
}

pub(crate) fn directives(headers: &HeaderMap, key: header::HeaderName) -> impl Iterator<Item = &str> {
    headers.get_all(key).iter().filter_map(|s| s.to_str().ok()).flat_map(|s| s.split(','))
}

pub(crate) fn compressible() -> impl Predicate {
    DefaultPredicate::new()
        .and(NotForContentType::const_new("application/octet-stream"))
        .and(|status: StatusCode, _: Version, headers: &HeaderMap, _: &Extensions| {
            let block_transform = directives(headers, header::CACHE_CONTROL)
                .any(|dir| dir.trim().eq_ignore_ascii_case("no-transform"));
            status != StatusCode::SWITCHING_PROTOCOLS && !block_transform
        })
}

macro_rules! mount_routes {
    ($router:expr, $( $path:literal => $handler:expr ),* $(,)?) => {
        $router $( .route($path, $handler) )*
    };
}

pub(crate) fn router(app: Shared) -> Router {
    let health = get(|| async { ([(header::CACHE_CONTROL, "no-store")], StatusCode::NO_CONTENT) });
    let public_and_panel = mount_routes!(
        Router::new(),
        "/healthz" => health,
        "/api/me" => get(api::me),
        "/api/nodes" => get(api::nodes).post(api::create_node),
        "/api/nodes/focus-probes" => get(api::focus_probes),
        "/api/nodes/{id}/metrics" => get(api::metrics),
        "/api/latency-matrix" => get(api::latency_matrix),
        "/api/rates" => get(api::fx_rates),
        "/api/push-checks/public" => get(api::public_push_checks),
        "/api/push-checks/{id}/history" => get(api::push_check_history),
        "/api/incidents" => get(api::public_incidents),
        "/api/status-pages/_host" => get(api::status_page_by_host),
        "/api/status-pages/{slug}" => get(api::public_status_page),
        "/api/status-pages/{slug}/rss.xml" => get(api::status_page_rss),
        "/api/webpush/vapid-public-key" => get(webpush::vapid_public_key),
        "/api/webpush/subscribe" => post(webpush::subscribe),
        "/api/webpush/subscription" => post(webpush::subscription),
        "/api/webpush/test" => post(webpush::test_webpush),
        "/api/v1/scriptable.js" => get(webpush::scriptable_widget),
        "/metrics" => get(api::prometheus_metrics),
        "/api/metrics" => get(api::prometheus_metrics),
        "/api/v1/fleet" => get(api::fleet_overview),
        "/api/v1/widget" => get(api::widget_overview),
        "/api/badge/summary.svg" => get(api::badge_summary),
        "/api/badge/node/{tail}" => get(api::badge_node),
        "/api/ws" => get(api::live_ws),
        "/api/themes/{short}/config" => get(api::theme_config).put(api::save_theme_config),
        "/api/auth/login" => post(auth::login),
        "/api/auth/logout" => post(auth::logout),
        "/api/auth/github" => get(auth::github_start),
        "/api/auth/github/callback" => get(auth::github_callback),
        "/api/auth/oidc" => get(auth::oidc_start),
        "/api/auth/oidc/callback" => get(auth::oidc_callback),
        "/api/auth/totp/setup" => post(auth::totp_setup),
        "/api/auth/totp/enable" => post(auth::totp_enable),
        "/api/auth/totp/disable" => post(auth::totp_disable),
        "/api/auth/passkey/register/start" => post(auth::passkey_register_start),
        "/api/auth/passkey/register/finish" => post(auth::passkey_register_finish),
        "/api/auth/passkeys" => get(auth::list_passkeys),
        "/api/auth/passkeys/{id}" => delete(auth::delete_passkey),
        "/api/auth/passkey/login/start" => post(auth::passkey_login_start),
        "/api/auth/passkey/login/finish" => post(auth::passkey_login_finish),
        "/api/users" => get(auth::list_users).post(auth::save_user),
        "/api/users/{id}" => put(auth::save_user).delete(auth::delete_user),
        "/api/path-probes" => get(path_probe::list).post(path_probe::run),
        "/api/register-window" => post(api::open_register).delete(api::close_register),
        "/api/nodes/order" => put(api::reorder_nodes),
        "/api/nodes/batch" => put(api::update_nodes).post(api::batch_nodes_as),
        "/api/nodes/ops-batch" => post(api::exec_batch_ops),
        "/api/nodes/{id}" => put(api::update_node_as).delete(api::delete_node),
        "/api/nodes/{id}/ops" => get(api::ops_identity).post(api::exec_node_ops),
        "/api/nodes/{id}/rbl-check" => post(netdiag::check_node_rbl_now),
        "/api/nodes/{id}/reprobe" => post(api::reprobe_node),
        "/api/nodes/{id}/token" => get(api::node_token).post(api::reset_token),
        "/api/nodes/{id}/traffic" => put(api::patch_traffic),
        "/api/nodes/{id}/ping-tasks" => put(api::set_node_ping_tasks),
        "/api/ping-tasks" => get(api::ping_tasks_view).post(api::save_ping_task).put(api::save_ping_task),
        "/api/ping-tasks/order" => put(api::reorder_ping_tasks),
        "/api/ping-tasks/{id}" => put(api::update_ping_task).delete(api::delete_ping_task),
        "/api/domain-watches" => get(netdiag::list_domain_watches).post(netdiag::save_domain_watch),
        "/api/domain-watches/{id}" => put(netdiag::save_domain_watch).delete(netdiag::delete_domain_watch),
        "/api/domain-watches/{id}/check" => post(netdiag::check_domain_watch_now),
        "/api/push-checks" => get(api::list_push_checks).post(api::save_push_check),
        "/api/push-checks/{id}" => put(api::save_push_check).delete(api::delete_push_check),
        "/api/ddns-rules" => get(ddns::list_ddns_rules).post(ddns::save_ddns_rule),
        "/api/ddns-rules/{id}" => put(ddns::save_ddns_rule).delete(ddns::delete_ddns_rule),
        "/api/ddns-rules/{id}/sync" => post(ddns::sync_ddns_rule_now),
        "/api/admin/status-pages" => get(api::admin_list_status_pages).post(api::admin_save_status_page),
        "/api/admin/status-pages/{id}" => put(api::admin_save_status_page).delete(api::admin_delete_status_page),
        "/api/admin/status-subscribers" => get(api::admin_list_status_subscribers),
        "/api/admin/status-subscribers/{id}" => delete(api::admin_delete_status_subscriber),
        "/api/admin/incidents" => get(api::admin_list_incidents).post(api::admin_save_incident),
        "/api/admin/incidents/{id}" => put(api::admin_save_incident).delete(api::admin_delete_incident),
        "/api/admin/gitops/export" => get(gitops::export_gitops),
        "/api/api-keys" => get(api::list_api_keys).post(api::create_api_key),
        "/api/api-keys/{id}" => delete(api::delete_api_key),
        "/api/sessions" => get(api::sessions),
        "/api/sessions/{id}" => delete(api::delete_session),
        "/api/settings" => get(api::settings).put(api::save_settings),
        "/api/version" => get(api::versions),
        "/api/notify/test" => post(notify::test),
        "/api/notify/digest-test" => post(notify::digest_test),
        "/api/notify-logs" => get(notify::list_logs).delete(notify::clear_logs),
        "/api/notify-logs/{id}/retry" => post(notify::retry_log),
        "/api/notify-channels" => get(notify::list_channels).post(notify::save_channel),
        "/api/notify-channels/{id}" => put(notify::save_channel).delete(notify::delete_channel),
        "/api/notify-channels/{id}/test" => post(notify::test_channel),
        "/api/themes" => get(api::themes),
        "/api/themes/{short}" => delete(api::delete_theme),
        "/api/themes/{short}/preview" => get(api::theme_preview),
        "/api/themes/{short}/update" => post(api::update_theme),
        "/api/theme-install" => post(api::install_theme),
        "/api/db" => get(api::db_stats),
        "/api/db/backup" => get(api::db_backup),
        "/api/db/backup-remote" => post(backup_remote::trigger_backup_remote),
        "/api/db/vacuum" => post(api::db_vacuum),
    )
    .fallback(crate::frontend::serve)
    .layer(RequestBodyLimitLayer::new(64 * 1024));

    let gitops_upload = mount_routes!(Router::new(), "/api/admin/gitops/import" => post(gitops::import_gitops))
        .layer(RequestBodyLimitLayer::new(600 * 1024));

    let chunked_uploads = mount_routes!(
        Router::new(),
        "/api/db/restore" => post(api::db_restore),
        "/api/themes" => post(api::upload_theme),
    )
    .layer(RequestBodyLimitLayer::new(api::MAX_CHUNK));

    let public_subscribe = mount_routes!(
        Router::new(),
        "/api/status-pages/{slug}/subscribe" => post(api::subscribe_status_page).options(api::subscribe_status_page_preflight),
    )
    .layer(RequestBodyLimitLayer::new(64 * 1024));

    let agent_and_machine = mount_routes!(
        Router::new(),
        "/api/agent/ws" => get(agent_ws::upgrade_agent::<false>),
        "/api/agent/echo" => get(agent_ws::upgrade_agent::<true>),
        "/api/agent/register" => post(api::agent_register),
        "/api/push/{token}" => get(api::push_heartbeat).post(api::push_heartbeat),
        "/install.sh" => get(relay::installer::<false>),
        "/install.ps1" => get(relay::installer::<true>),
        "/install.sh.sig" => get(relay::signature::<false>),
        "/install.ps1.sig" => get(relay::signature::<true>),
        "/mcp" => post(mcp::handle),
        "/agent/{arch}" => get(relay::agent_binary),
    )
    .layer(RequestBodyLimitLayer::new(64 * 1024));

    // Keep subscription preflight outside the browser write guard and
    // machine endpoints outside the browser response mapper.
    let writes = axum::middleware::from_fn(api::same_origin_writes);
    let errors = axum::middleware::map_response(api::plain_errors);
    let encoding = tower_http::compression::CompressionLayer::new().compress_when(compressible());
    let routes = public_and_panel
        .merge(gitops_upload)
        .merge(chunked_uploads)
        .layer(writes)
        .merge(public_subscribe)
        .layer(errors)
        .merge(agent_and_machine)
        .layer(encoding);
    routes.with_state(app)
}

async fn wait_shutdown() {
    select! {
        _ = signal::ctrl_c() => (),
        () = platform::terminated() => (),
    }
    log_info!("shutting down");
    crate::db::halt();
}

// Collect every in-flight HTTP connection under the same drain signal.
// Each task holds its receiver until the upgraded connection is handed off.
struct Connections {
    http: hyper::server::conn::http1::Builder,
    routes: Router,
    stop: watch::Receiver<()>,
}

impl Connections {
    fn accept(&self, stream: TcpStream, peer: SocketAddr) {
        use hyper_util::{rt::TokioIo, service::TowerToHyperService};

        platform::set_timeout(&stream);
        let service = self.routes.clone().map_request(move |mut req: axum::http::Request<hyper::body::Incoming>| {
            req.extensions_mut().insert(ConnectInfo(peer));
            req
        });
        let io = TokioIo::new(stream);
        let connection = self.http.serve_connection(io, TowerToHyperService::new(service));
        let mut draining = self.stop.clone();
        spawn(async move {
            let mut active = std::pin::pin!(connection.with_upgrades());
            select! {
                _ = active.as_mut() => (),
                _ = draining.changed() => {
                    active.as_mut().graceful_shutdown();
                    let _ = active.await;
                }
            }
        });
    }
}

async fn serve(listener: TcpListener, routes: Router) {
    let (drain, stop) = watch::channel(());
    let mut http = hyper::server::conn::http1::Builder::new();
    http.timer(hyper_util::rt::TokioTimer::new());
    let connections = Connections { http, routes, stop };
    let accept_errs = Recurring::new("accepting a connection");
    let mut shutdown = std::pin::pin!(wait_shutdown());
    use std::io::ErrorKind as Io;
    'accept: loop {
        let accepted = select! {
            () = &mut shutdown => break 'accept,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, peer)) => {
                accept_errs.succeeded();
                connections.accept(stream, peer);
            }
            Err(err) if matches!(err.kind(), Io::ConnectionAborted | Io::ConnectionRefused | Io::ConnectionReset) => (),
            Err(err) => {
                accept_errs.failed(err.raw_os_error(), &err);
                time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
    drop((listener, connections));
    let _ = drain.send(());
    let _ = time::timeout(SHUTDOWN_DRAIN, drain.closed()).await;
}

#[cfg(not(target_family = "unix"))]
mod platform {
    pub(super) fn prepare_threads() {}
    pub(super) fn raise_open_files() {}
    pub(super) fn set_timeout(_: &tokio::net::TcpStream) {}
    pub(super) async fn terminated() { std::future::pending::<()>().await }
}

#[cfg(target_family = "unix")]
mod platform {
    use rustix::{net::sockopt, process::{self, Resource::Nofile}};
    use tokio::{net::TcpStream, signal::unix::{signal, SignalKind}};

    pub(super) fn prepare_threads() {
        let _ = rustix::thread::disable_transparent_huge_pages(true);
    }

    pub(super) async fn terminated() {
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => { stream.recv().await; }
            Err(_) => std::future::pending::<()>().await,
        }
    }

    pub(super) fn set_timeout(stream: &TcpStream) {
        let _ = sockopt::set_tcp_user_timeout(stream, 60_000);
    }

    pub(super) fn raise_open_files() {
        const GOAL: u64 = 65_536;
        let mut rlim = process::getrlimit(Nofile);
        let Some(current) = rlim.current else { return };
        let wanted = rlim.maximum.unwrap_or(GOAL).min(GOAL);
        let mut effective = current;
        if wanted > current {
            rlim.current = Some(wanted);
            match process::setrlimit(Nofile, rlim) {
                Ok(()) => effective = wanted,
                Err(err) => tracing::warn!("open-file limit could not be raised from {current}: {err}"),
            }
        }
        if effective < GOAL {
            tracing::warn!("open-file limit is {effective}, and the hub stops accepting connections near it. Raise LimitNOFILE for the service, or --ulimit nofile for the container");
        } else if effective > current {
            tracing::info!("open-file limit raised from {current} to {effective}");
        }
    }
}

pub(crate) fn detect_outbound_ip() -> Option<IpAddr> {
    let probes = [("0.0.0.0:0", "1.1.1.1:80"), ("[::]:0", "[2606:4700:4700::1111]:80")];
    probes.into_iter().find_map(|(bind_addr, remote)| {
        let sock = std::net::UdpSocket::bind(bind_addr).ok()?;
        sock.connect(remote).ok()?;
        sock.local_addr().ok().map(|a| a.ip())
    })
}

pub(crate) fn advertised_url(site: &str, listen: SocketAddr) -> String {
    match site {
        "" => {
            let mut address = listen;
            if address.ip().is_unspecified() {
                address.set_ip(detect_outbound_ip().unwrap_or(listen.ip()));
            }
            format!("http://{address}")
        }
        configured => configured.to_owned(),
    }
}

pub(crate) fn warn_exposure(listen: SocketAddr, advertised: &str) {
    let plain_http = is_plain_http_exposed(advertised);
    if plain_http || !listen.ip().is_loopback() {
        let port = listen.port();
        let local = format!("--listen 127.0.0.1:{port}");
        let bind_hint = match running_in_container() {
            true => format!("publish it on the host's loopback only (-p 127.0.0.1:HOST_PORT:{port}) or not at all when the proxy shares the container's network; under host networking, {local} instead"),
            false => local,
        };
        match plain_http {
            true => log_warn!("this hub answers plain HTTP at {advertised}; sessions and agent tokens travel in the clear. Put it behind a TLS reverse proxy and close this port: {bind_hint}"),
            false => log_warn!("listening on {listen} in the clear. Close it so a TLS proxy is the only way in: {bind_hint}"),
        }
    }
}

fn authority_is_loopback(authority: &str) -> bool {
    let head = authority.split('/').next().unwrap_or("");
    let host_port = head.rsplit('@').next().unwrap_or("");
    let host = match host_port.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or(""),
        None => host_port.split(':').next().unwrap_or(""),
    };
    host.is_empty() || host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub(crate) fn is_plain_http_exposed(url: &str) -> bool {
    url.strip_prefix("http://").is_some_and(|authority| !authority_is_loopback(authority))
}

pub(crate) fn running_in_container() -> bool {
    ["/.dockerenv", "/run/.containerenv"]
        .into_iter()
        .any(|marker| std::path::Path::new(marker).exists())
}

pub(crate) fn rotate_emergency_password(db: &Db) -> AnyResult<String> {
    let secret = auth::random_token()[..24].to_owned();
    db.replace_password(&auth::hash_password(&secret)?)?;
    Ok(secret)
}

pub(crate) fn init_first_run_password(app: &App, url: &str) -> AnyResult<()> {
    if !app.db.read_settings(|s| s.contains_key("admin_password_hash")) {
        let secret = rotate_emergency_password(&app.db)?;
        let advice = "This is shown once. Change it, and set up GitHub sign-in, under Security.";
        println!("\n  RustProbe hub is ready.\n\n  Sign in at {url}/admin\n  Emergency password: {secret}\n\n  {advice}\n");
    }
    anyhow::Ok(())
}

scenarios! {
    shared {
        use axum::{body::Body, http::{Request, Uri}, response::Response};
        use chrono::{FixedOffset, Local, TimeZone};
        use crate::{agent_ws::Agent, frontend, TempDir};

        fn mk_app(site: &str) -> App {
            let mut app = App::isolated();
            app.web.site = site.to_owned();
            app
        }

        fn json_request(method: &str, uri: &str, site: &str) -> axum::http::request::Builder {
            let builder = Request::builder().uri(uri).method(method);
            builder.header(header::CONTENT_TYPE, "application/json").header("sec-fetch-site", site)
        }
    }

    @paused {
        batch_committer_flushes_metrics_on_tick {
            let dir = TempDir::new("rt-batch");
            let path = dir.0.join("hub.db").to_string_lossy().into_owned();
            let app = Shared::new(App::for_test(Db::open(&path).unwrap()));
            let nid = app.db.seed_node("n1", false, "tok");
            let observer = db::open_read_only(&path).unwrap();
            let count_rows = || observer.query_row("SELECT count(*) FROM metric", [], |r| r.get::<_, i64>(0)).unwrap();
            spawn(commit_batches(app.clone()));
            time::sleep(db::BATCH / 2).await;
            let sample = crate::tsdb::MetricSample { ts: 60, cpu: 2.5, ..Default::default() };
            app.db.insert_metric(nid, &sample).unwrap();
            assert_eq!(count_rows(), 0);
            time::sleep(db::BATCH).await;
            assert_eq!(count_rows(), 1);
        }

        idle_http1_connection_times_out {
            use tokio::io::AsyncReadExt;
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let endpoint = listener.local_addr().expect("test address");
            let server = spawn(serve(listener, Router::new()));
            let mut conn = TcpStream::connect(endpoint).await.unwrap();
            let mut sink = Vec::new();
            let closed = time::timeout(Duration::from_secs(31), conn.read_to_end(&mut sink)).await;
            server.abort();
            assert!(matches!(closed, Ok(Ok(_))));
        }
    }

    @task {
        admin_writes_require_the_right_session_and_distinguish_missing_from_invalid_ids {
            let app = Shared::new(App::isolated());
            let routes = router(app.clone());
            let staff = crate::auth::sha256("staff");
            let manager = crate::auth::sha256("manager");
            app.db.create_user_session(&staff, i64::MAX, 3, "test", "operator", "").unwrap();
            app.db.create_session(&manager, i64::MAX).unwrap();
            let request = |method: &str, path: &str, session: &str, body: &'static str| {
                let req = json_request(method, path, "same-origin")
                    .header(header::COOKIE, format!("{}={session}", crate::auth::COOKIE))
                    .body(Body::from(body))
                    .expect("valid incident request");
                routes.clone().oneshot(req)
            };
            let collection = "/api/admin/incidents";
            let payload = r#"{"title":"test incident","node_ids":[2]}"#;
            for (session, expected) in [("expired", 401), ("staff", 403)] {
                let response = request("POST", collection, session, payload).await?;
                assert_eq!(response.status().as_u16(), expected);
            }
            assert!(app.db.incidents()?.is_empty());
            let created_resp = request("POST", collection, "manager", payload).await?;
            assert_eq!(created_resp.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(created_resp.into_body(), 1024).await?;
            let reply: serde_json::Value = serde_json::from_slice(&bytes)?;
            let id = app.db.incidents()?[0].id;
            assert_eq!(reply, serde_json::json!({"ok": true, "id": id}));

            for (suffix, expected) in [("xyz", 400), ("999", 404)] {
                let url = format!("{collection}/{suffix}");
                let response = request("PUT", &url, "manager", payload).await?;
                assert_eq!(response.status().as_u16(), expected);
            }
            let url = format!("{collection}/{id}");
            let edit = request("PUT", &url, "manager", r#"{"title":"updated"}"#).await?;
            assert_eq!(edit.status(), StatusCode::OK);
            let items = app.db.incidents()?;
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].title, "updated");
            assert_eq!(items[0].node_ids, vec![2]);
            let removed = request("DELETE", &url, "manager", "").await?;
            assert_eq!(removed.status(), StatusCode::OK);
            assert!(app.db.incidents()?.is_empty());
        }

        router_applies_body_limits_csrf_and_compression_correctly {
            let routes = router(Shared::new(App::isolated()));
            let local = ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1)));
            let make_req = |method: &str, uri: &str, size: usize, site: &str| {
                json_request(method, uri, site)
                    .extension(local)
                    .header(header::CONTENT_LENGTH, size)
                    .body(Body::from(vec![b' '; size]))
            };
            let login = "/api/auth/login";
            let too_large = StatusCode::PAYLOAD_TOO_LARGE;
            let denied = StatusCode::UNAUTHORIZED;
            let limit = 65 * 1024;
            for (method, uri, len, site, expected, message) in [
                ("POST", login, limit, "same-origin", too_large, Some("提交的内容过大")),
                ("POST", login, 1024, "same-site", StatusCode::FORBIDDEN, Some("请求来自其他网站，已拒绝")),
                ("GET", "/api/badge/summary.svg", 0, "none", StatusCode::OK, None),
                ("GET", "/api/incidents", 0, "none", StatusCode::OK, None),
                ("GET", "/api/metrics", 0, "same-origin", denied, None),
                ("POST", "/api/db/restore", limit, "same-origin", denied, None),
                ("POST", "/api/db/restore", api::MAX_CHUNK + 1, "same-origin", too_large, None),
                ("POST", "/api/themes", limit, "same-origin", denied, None),
                ("POST", "/api/themes", api::MAX_CHUNK + 1, "same-origin", too_large, None),
            ] {
                let request = make_req(method, uri, len, site)?;
                let reply = routes.clone().oneshot(request).await?;
                assert_eq!(reply.status(), expected, "{method} {uri}, {site}, {len}");
                let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX).await?;
                if let Some(text) = message {
                    assert_eq!(String::from_utf8_lossy(&bytes), text, "{uri}, {site}");
                }
            }

            let health = routes.clone().oneshot(make_req("GET", "/healthz", 0, "none")?).await?;
            assert_eq!(health.status(), StatusCode::NO_CONTENT);
            assert_eq!(health.headers()[header::CACHE_CONTROL], "no-store");

            let mut sh_req = make_req("GET", "/install.sh", 0, "none")?;
            sh_req.headers_mut().insert(header::ACCEPT_ENCODING, "gzip".parse().unwrap());
            let sh_resp = routes.clone().oneshot(sh_req).await?;
            assert_eq!(sh_resp.headers().get(header::CONTENT_ENCODING).map(|v| v.as_bytes()), Some(&b"gzip"[..]));
        }

        spa_fallback_rejects_unknown_api_and_stale_assets {
            let app = Shared::new(mk_app("http://localhost:8080"));
            let hit = |p: &str| frontend::serve((axum::extract::State(app.clone()), HeaderMap::new()), p.parse::<Uri>().unwrap());
            assert_eq!(hit("/api/missing").await.status(), StatusCode::NOT_FOUND);
            assert_eq!(hit("/assets/missing-hash.js").await.status(), StatusCode::NOT_FOUND);
            assert_eq!(hit("/admin/nodes").await.status(), StatusCode::OK);
            assert_eq!(hit("/").await.status(), StatusCode::OK);
        }
    }

    @check {
        billing_rollover_and_quarter_hour_schedule {
            let date = |text: &str| text.parse::<NaiveDate>().unwrap();
            for (start, cycle, now, expected) in [
                ("2026-01-31", "monthly", "2026-02-01", Some("2026-02-28")),
                ("2026-03-10", "60m", "2026-08-28", Some("2031-03-10")),
                ("2026-08-28", "monthly", "2026-08-28", None),
                ("2020-01-01", "once", "2026-08-28", None),
            ] {
                let actual = roll_expiry(date(start), cycle, date(now));
                assert_eq!(actual, expected.map(date), "{start} {cycle} {now}");
            }

            let app = mk_app("");
            let yesterday = Local::now().date_naive().pred_opt().unwrap().to_string();
            let expired = |name: &str, token| -> AnyResult<_> {
                let node = db::Node { name: name.into(), billing_cycle: "monthly".into(), ..db::Node::default() };
                let nid = app.db.create_node(&node, token)?;
                app.db.set_expiry(nid, &yesterday)?;
                Ok(nid)
            };
            let up_id = expired("up", "u")?;
            let dn_id = expired("dn", "d")?;
            let _rx = Agent::attach(&app, up_id, 1, 1, None);
            renew_online_nodes(&app)?;
            assert!(app.db.node(up_id).unwrap().unwrap().expires_at.unwrap() > yesterday);
            assert_eq!(app.db.node(dn_id).unwrap().unwrap().expires_at.unwrap(), yesterday);

            let nepal = FixedOffset::east_opt(345 * 60).unwrap();
            let dt = nepal.with_ymd_and_hms(2026, 9, 23, 23, 59, 30).unwrap().with_timezone(&ChronoUtc);
            assert_eq!(next_quarter_delay(dt).as_secs(), 30);

            assert!((monthly_equivalent(600.0, "semiannual") - 100.0).abs() < 1e-6);
            assert!((monthly_equivalent(2400.0, "biennial") - 100.0).abs() < 1e-6);
            assert!((monthly_equivalent(3600.0, "triennial") - 100.0).abs() < 1e-6);
            assert!((monthly_equivalent(6000.0, "60m") - 100.0).abs() < 1e-6);
            assert!((monthly_equivalent(600.0, "semi-annual") - 100.0).abs() < 1e-6);
        }

        compression_cookie_and_exposure_guards {
            let mut resp = Response::new(Body::from("a".repeat(1024)));
            resp.headers_mut().insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
            assert!(compressible().should_compress(&resp));
            resp.headers_mut().insert(header::CACHE_CONTROL, "no-store, no-transform".parse().unwrap());
            assert!(!compressible().should_compress(&resp));

            assert!(!is_plain_http_exposed("http://127.0.0.1:28080"));
            assert!(is_plain_http_exposed("http://127.0.0.1.nip.io"));
            assert!(is_plain_http_exposed("http://127.0.0.1:28080@hub.example.com"));
            assert!(!is_plain_http_exposed("https://hub.example.com"));

            let app = mk_app("");
            let initialize = || init_first_run_password(&app, "http://127.0.0.1:28080").unwrap();
            let stored = || app.db.get("admin_password_hash").expect("initialized password");
            initialize();
            let original = stored();
            assert!(original.starts_with("$argon2"));
            initialize();
            assert_eq!(stored(), original);
            rotate_emergency_password(&app.db).unwrap();
            assert_ne!(stored(), original);
        }
    }
}

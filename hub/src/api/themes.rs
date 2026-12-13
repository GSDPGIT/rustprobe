//! Theme package management, GitHub release updater, theme config store, and version check.

use std::time::Duration;

use anyhow::Context;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use super::guard::{answer, bad, fail, with_public_cors, Admin, ViewerUser};
use super::uploads::{
    accept_chunk, ChunkOutcome, ChunkRequest, UploadTarget, MAX_THEME, THEME_APPLY, THEME_UPLOAD,
};
use crate::auth::random_token;
use crate::{App, Shared};

const THEME_ARCHIVE: &str = "theme.tar.gz";
const RELEASE_CACHE_SECS: i64 = 6 * 3_600;
const RELEASE_RETRY_SECS: i64 = 600;

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
}

#[derive(Deserialize)]
pub struct Repository {
    url: String,
}

pub(crate) fn is_release_fresh(cached: &crate::Releases, now_ts: i64) -> bool {
    let ttl = if cached.hub.is_empty() || cached.agent.is_empty() {
        RELEASE_RETRY_SECS
    } else {
        RELEASE_CACHE_SECS
    };
    cached.read_at != 0 && (0..ttl).contains(&(now_ts - cached.read_at))
}

async fn query_latest_release(app: &App, slug: &str) -> reqwest::Result<GhRelease> {
    app.http
        .get(format!("https://api.github.com/repos/{slug}/releases/latest"))
        .header(header::USER_AGENT, "monitor-hub")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
}

async fn fetch_latest_version(app: &App, slug: &str) -> Option<String> {
    let tag = query_latest_release(app, slug).await.ok()?.tag_name;
    Some(tag.strip_prefix('v').unwrap_or(&tag).to_owned())
}

pub async fn versions(Admin(app): Admin) -> Json<Value> {
    let cached = app.releases.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let now_ts = Utc::now().timestamp();
    let current = if is_release_fresh(&cached, now_ts) {
        cached
    } else {
        let (hub_repo, agent_repo) = (crate::hub_repo(), crate::agent_repo());
        let (hub_ver, agent_ver) = tokio::join!(
            fetch_latest_version(&app, &hub_repo),
            fetch_latest_version(&app, &agent_repo),
        );
        let refreshed = crate::Releases {
            read_at: Utc::now().timestamp(),
            hub: hub_ver.unwrap_or_default(),
            agent: agent_ver.unwrap_or_default(),
        };
        *app.releases.lock().unwrap_or_else(|e| e.into_inner()) = refreshed.clone();
        refreshed
    };

    Json(json!({
        "hub": env!("CARGO_PKG_VERSION"),
        "hub_latest": current.hub,
        "agent_latest": current.agent,
        "notice": app.db.get("update_notice").as_deref() != Some("off"),
    }))
}

pub(crate) fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn parse_github_repo(url: &str) -> Option<(&str, &str)> {
    let (owner, tail) = url.strip_prefix("https://github.com/")?.split_once('/')?;
    let raw_repo = tail.split(['/', '?', '#']).next()?;
    let repo = raw_repo.strip_suffix(".git").unwrap_or(raw_repo);
    if is_safe_segment(owner) && is_safe_segment(repo) {
        Some((owner, repo))
    } else {
        None
    }
}

async fn resolve_theme_release(app: &App, owner: &str, repo: &str) -> anyhow::Result<GhRelease> {
    query_latest_release(app, &format!("{owner}/{repo}")).await.or_else(|err| {
        let reason = match err.status().map(|s| s.as_u16()) {
            None if err.is_decode() => "GitHub 的回复无法识别，稍后再试",
            Some(404) => "仓库不存在，或者还没有正式 release",
            Some(403 | 429) => "GitHub 限制了这台机器的请求次数，过一小时再试",
            Some(_) => "GitHub 接口出错，稍后再试",
            None => "hub 连不上 api.github.com，检查它的网络",
        };
        Err(err).context(crate::Shown(format!("读不到 {owner}/{repo} 的最新 release：{reason}")))
    })
}

async fn download_and_install_theme(
    app: &App,
    owner: &str,
    repo: &str,
    release: &GhRelease,
    expected_short: Option<&str>,
) -> anyhow::Result<crate::frontend::Theme> {
    let tag = &release.tag_name;
    if !is_safe_segment(tag) {
        refuse!("release 的 tag {tag:?} 不能出现在下载地址里");
    }
    if !release.assets.iter().any(|a| a.name == THEME_ARCHIVE) {
        refuse!("release {tag} 里没有 {THEME_ARCHIVE}");
    }
    let direct_url = format!("https://github.com/{owner}/{repo}/releases/download/{tag}/{THEME_ARCHIVE}");
    let fetch_url = crate::proxied(app, direct_url.clone());
    let via_proxy = fetch_url != direct_url;
    let net_err = || {
        crate::Shown(if via_proxy {
            format!("经 GitHub 代理下载 {THEME_ARCHIVE} 失败，换一个代理，或清空代理让 hub 直连")
        } else {
            format!("下载 {THEME_ARCHIVE} 失败：hub 连不上 github.com 时，在设置里填 GitHub 代理")
        })
    };

    let resp = app
        .http
        .get(fetch_url)
        .timeout(Duration::from_secs(75))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .with_context(net_err)?;

    match resp.content_length() {
        Some(len) if len <= MAX_THEME => {}
        Some(len) => {
            refuse!(
                "主题包 {} MiB，超过 {} MiB 的上限",
                len / 1024 / 1024,
                MAX_THEME / 1024 / 1024
            )
        }
        None => refuse!("下载没有给出大小，无法确认它在 {} MiB 以内", MAX_THEME / 1024 / 1024),
    }

    let archive = resp.bytes().await.with_context(net_err)?;
    if !archive.starts_with(&crate::frontend::GZIP_MAGIC) {
        if via_proxy {
            refuse!("GitHub 代理返回的不是主题包，换一个代理，或清空代理让 hub 直连");
        }
        refuse!("release {tag} 里的 {THEME_ARCHIVE} 不是 gzip 格式，包本身有问题，请联系主题作者");
    }

    let Ok(permit) = THEME_APPLY.try_acquire() else {
        refuse!("另一项主题安装正在应用");
    };
    let themes_dir = app.themes.clone();
    let expected = expected_short.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let _hold = permit;
        crate::frontend::install(&themes_dir, std::io::Cursor::new(archive), expected.as_deref())
    })
    .await?
}

pub async fn upload_theme(
    Admin(app): Admin,
    Query(query): Query<ChunkRequest>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(permit) = THEME_APPLY.try_acquire() else {
        return answer(StatusCode::CONFLICT, "另一项主题安装正在应用");
    };
    let target = UploadTarget {
        slot: &THEME_UPLOAD,
        limit: MAX_THEME,
        incoming: app.themes.join(".upload.tar.gz").to_string_lossy().into_owned(),
        staged: app
            .themes
            .join(format!(".installing-{}.tar.gz", &random_token()[..16]))
            .to_string_lossy()
            .into_owned(),
    };
    let staged = match accept_chunk(&app, &headers, query, body, target).await {
        Ok(ChunkOutcome::Complete(path)) => path,
        Ok(ChunkOutcome::Pending(received)) => return Json(json!({ "received": received })).into_response(),
        Err(resp) => return resp,
    };

    let installed = tokio::task::spawn_blocking(move || {
        let _hold = permit;
        let res = std::fs::File::open(&staged)
            .map_err(anyhow::Error::from)
            .and_then(|file| crate::frontend::install(&app.themes, file, None));
        let _ = std::fs::remove_file(&staged);
        res
    })
    .await;

    match installed.map_err(|e| anyhow::anyhow!(e)).and_then(|r| r) {
        Ok(theme) => Json(json!({ "theme": theme })).into_response(),
        Err(err) => fail(err),
    }
}

async fn run_theme_update(app: &App, short: &str) -> anyhow::Result<(bool, String)> {
    let Some(installed) = crate::frontend::themes(app)?.into_iter().find(|t| t.short == short) else {
        refuse!("没有这个主题");
    };
    let Some((owner, repo)) = parse_github_repo(&installed.url) else {
        refuse!("这个主题的 url 不是 https://github.com/<owner>/<repo>，只能手动上传新包");
    };
    let release = resolve_theme_release(app, owner, repo).await?;
    let latest_ver = release.tag_name.strip_prefix('v').unwrap_or(&release.tag_name);
    if latest_ver == installed.version {
        return Ok((false, installed.version));
    }
    let updated = download_and_install_theme(app, owner, repo, &release, Some(short)).await?;
    Ok((true, updated.version))
}

pub async fn update_theme(Admin(app): Admin, Path(short): Path<String>) -> Response {
    match run_theme_update(&app, &short).await {
        Ok((updated, version)) => Json(json!({ "updated": updated, "version": version })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn install_theme(Admin(app): Admin, Json(body): Json<Repository>) -> Response {
    let raw = body.url.trim();
    let full_url = if raw.starts_with("github.com/") {
        format!("https://{raw}")
    } else {
        raw.to_owned()
    };
    let Some((owner, repo)) = parse_github_repo(&full_url) else {
        return bad("填主题的 GitHub 仓库地址，形如 https://github.com/作者/仓库");
    };
    let release = match resolve_theme_release(&app, owner, repo).await {
        Ok(rel) => rel,
        Err(err) => return fail(err),
    };
    match download_and_install_theme(&app, owner, repo, &release, None).await {
        Ok(theme) => Json(json!({ "theme": theme })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn theme_preview(Admin(app): Admin, Path(short): Path<String>) -> Response {
    match crate::frontend::preview(&app.themes, &short) {
        Some(png) => (
            [(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "no-cache")],
            png,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn delete_theme(Admin(app): Admin, Path(short): Path<String>) -> Response {
    let Ok(_permit) = THEME_APPLY.try_acquire() else {
        return answer(StatusCode::CONFLICT, "另一项主题安装正在应用");
    };
    match crate::frontend::remove(&app.themes, &short) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => fail(err),
    }
}

fn config_storage_key(short: &str) -> String {
    format!("theme_config:{short}")
}

pub async fn theme_config(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(short): Path<String>,
) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    if viewer.is_none() && !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    if !crate::frontend::valid_short(&short) {
        return with_public_cors(StatusCode::NOT_FOUND);
    }
    let resp = match app.db.lookup(&config_storage_key(&short)) {
        Ok(saved) => {
            let body = saved.unwrap_or_else(|| "{}".to_owned());
            ([(header::CONTENT_TYPE, "application/json")], body).into_response()
        }
        Err(err) => fail(err),
    };
    with_public_cors(resp)
}

pub async fn save_theme_config(
    Admin(app): Admin,
    Path(short): Path<String>,
    Json(values): Json<serde_json::Map<String, Value>>,
) -> Response {
    if !crate::frontend::valid_short(&short) || !crate::frontend::selectable(&app, &short) {
        return bad("主题没有安装");
    }
    match app.db.set(&config_storage_key(&short), &Value::Object(values).to_string()) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => fail(err),
    }
}

pub async fn themes(Admin(app): Admin) -> Response {
    match crate::frontend::themes(&app) {
        Ok(mut list) => {
            for item in &mut list {
                item.preview = crate::frontend::preview(&app.themes, &item.short).is_some();
            }
            Json(json!({ "themes": list })).into_response()
        }
        Err(err) => fail(err),
    }
}

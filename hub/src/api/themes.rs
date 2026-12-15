//! Theme package management, GitHub release updater, theme config store, and version check.

use crate::api::endpoint::*;
use std::time::Duration;

use anyhow::Context;
use axum::body::Body;

use super::reply;
use super::guard::{answer, bad, fail, with_public_cors, Admin, ViewerUser};
use super::uploads::{
    accept_chunk, ChunkRequest, UploadTarget, MAX_THEME, THEME_APPLY, THEME_UPLOAD,
};
use crate::{auth::random_token, frontend};
use tokio::sync::SemaphorePermit;

const INSTALL_BUSY: &str = "另一项主题安装正在应用";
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

async fn checked(request: reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
    request.send().await?.error_for_status()
}

async fn query_latest_release(app: &App, slug: &str) -> reqwest::Result<GhRelease> {
    let url = format!("https://api.github.com/repos/{slug}/releases/latest");
    let request = app.http.get(url).header(header::USER_AGENT, "rustprobe-hub");
    checked(request).await?.json().await
}

impl GhRelease {
    fn version(&self) -> &str {
        self.tag_name.strip_prefix('v').unwrap_or(&self.tag_name)
    }
}

async fn fetch_versions(app: &App) -> crate::Releases {
    let fetch = async |slug: &str| {
        query_latest_release(app, slug).await.ok().map(|release| release.version().to_owned()).unwrap_or_default()
    };
    let (hub, agent) = (crate::hub_repo(), crate::agent_repo());
    let (hub, agent) = match hub == agent {
        true => {
            let common = fetch(&hub).await;
            (common.clone(), common)
        }
        false => tokio::join!(fetch(&hub), fetch(&agent)),
    };
    crate::Releases { read_at: Utc::now().timestamp(), hub, agent }
}

pub async fn versions(Admin(app): Admin) -> Json<Value> {
    let current = app.cache.versions.current(is_release_fresh, fetch_versions(&app)).await;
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
    (is_safe_segment(owner) && is_safe_segment(repo)).then_some((owner, repo))
}

async fn sync_theme(
    app: &App,
    url: &str,
    prior: Option<(&str, frontend::Theme)>,
) -> anyhow::Result<(bool, frontend::Theme)> {
    let Some((owner, repo)) = parse_github_repo(url) else {
        let message = match prior {
            Some(_) => "这个主题的 url 不是 https://github.com/<owner>/<repo>，只能手动上传新包",
            None => "填主题的 GitHub 仓库地址，形如 https://github.com/作者/仓库",
        };
        refuse!("{message}");
    };
    let slug = format!("{owner}/{repo}");
    let release = query_latest_release(app, &slug).await.or_else(|err| {
        let reason = match err.status().map(|s| s.as_u16()) {
            None if err.is_decode() => "GitHub 的回复无法识别，稍后再试",
            Some(404) => "仓库不存在，或者还没有正式 release",
            Some(403 | 429) => "GitHub 限制了这台机器的请求次数，过一小时再试",
            Some(_) => "GitHub 接口出错，稍后再试",
            None => "hub 连不上 api.github.com，检查它的网络",
        };
        Err(err).context(crate::Shown(format!("读不到 {slug} 的最新 release：{reason}")))
    })?;
    let expected = match prior {
        Some((_, theme)) if theme.version == release.version() => return Ok((false, theme)),
        Some((short, _)) => Some(short.to_owned()),
        None => None,
    };
    let tag = release.tag_name.as_str();
    if !is_safe_segment(tag) {
        refuse!("release 的 tag {tag:?} 不能出现在下载地址里");
    }
    if !release.assets.iter().any(|a| a.name == THEME_ARCHIVE) {
        refuse!("release {tag} 里没有 {THEME_ARCHIVE}");
    }
    let direct_url = format!("https://github.com/{slug}/releases/download/{tag}/{THEME_ARCHIVE}");
    let fetch_url = crate::proxied(app, direct_url.clone());
    let via_proxy = fetch_url != direct_url;
    let net_err = || {
        crate::Shown(if via_proxy {
            format!("经 GitHub 代理下载 {THEME_ARCHIVE} 失败，换一个代理，或清空代理让 hub 直连")
        } else {
            format!("下载 {THEME_ARCHIVE} 失败：hub 连不上 github.com 时，在设置里填 GitHub 代理")
        })
    };

    let download = app.http.get(fetch_url).timeout(Duration::from_secs(75));
    let resp = checked(download).await.with_context(net_err)?;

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
    if !archive.starts_with(&frontend::GZIP_MAGIC) {
        match via_proxy {
            true => refuse!("GitHub 代理返回的不是主题包，换一个代理，或清空代理让 hub 直连"),
            false => refuse!("release {tag} 里的 {THEME_ARCHIVE} 不是 gzip 格式，包本身有问题，请联系主题作者"),
        }
    }
    let permit = THEME_APPLY.try_acquire().map_err(|_| anyhow::Error::msg(crate::Shown(INSTALL_BUSY.into())))?;
    let theme = apply_package(app, permit, move |root| {
        frontend::install(root, std::io::Cursor::new(archive), expected.as_deref())
    }).await?;
    Ok((true, theme))
}

// The blocking task must own the permit even if the HTTP request is cancelled.
async fn apply_package(
    app: &App,
    permit: SemaphorePermit<'static>,
    install: impl FnOnce(&std::path::Path) -> anyhow::Result<frontend::Theme> + Send + 'static,
) -> anyhow::Result<frontend::Theme> {
    let root = app.web.themes.clone();
    tokio::task::spawn_blocking(move || {
        let _hold = permit;
        install(&root)
    }).await?
}

pub async fn upload_theme(
    Admin(app): Admin,
    Query(query): Query<ChunkRequest>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(permit) = THEME_APPLY.try_acquire() else {
        return answer(StatusCode::CONFLICT, INSTALL_BUSY);
    };
    let local_path = |name: &str| app.web.themes.join(name).to_string_lossy().into_owned();
    let target = UploadTarget {
        slot: &THEME_UPLOAD,
        limit: MAX_THEME,
        incoming: local_path(".upload.tar.gz"),
        staged: local_path(&format!(".installing-{}.tar.gz", &random_token()[..16])),
    };
    let staged = match accept_chunk(&app, &headers, query, body, target).await {
        Ok(path) => path,
        Err(resp) => return resp,
    };

    let installed = apply_package(&app, permit, move |root| {
        let result = std::fs::File::open(&staged).map_err(anyhow::Error::from)
            .and_then(|package| frontend::install(root, package, None));
        let _ = std::fs::remove_file(staged);
        result
    }).await;
    reply::field("theme", installed)
}

pub async fn update_theme(Admin(app): Admin, Path(short): Path<String>) -> Response {
    let installed = match frontend::installed_theme(&app, &short) {
        Ok(Some(theme)) => theme,
        Ok(None) => return bad("没有这个主题"),
        Err(err) => return fail(err),
    };
    let url = installed.url.clone();
    match sync_theme(&app, &url, Some((&short, installed))).await {
        Ok((updated, theme)) => Json(json!({ "updated": updated, "version": theme.version })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn install_theme(Admin(app): Admin, Json(body): Json<Repository>) -> Response {
    let raw = body.url.trim();
    let full_url = raw.starts_with("github.com/").then(|| format!("https://{raw}"));
    let result = sync_theme(&app, full_url.as_deref().unwrap_or(raw), None).await;
    reply::field("theme", result.map(|(_, theme)| theme))
}

pub async fn theme_preview(Admin(app): Admin, Path(short): Path<String>) -> Response {
    match frontend::preview(&app.web.themes, &short) {
        Some(png) => {
            let headers = [(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "no-cache")];
            (headers, png).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn delete_theme(Admin(app): Admin, Path(short): Path<String>) -> Response {
    let Ok(_permit) = THEME_APPLY.try_acquire() else {
        return answer(StatusCode::CONFLICT, INSTALL_BUSY);
    };
    reply::empty(frontend::remove(&app.web.themes, &short))
}

fn config_storage_key(short: &str) -> Option<String> {
    frontend::valid_short(short).then(|| format!("theme_config:{short}"))
}

pub async fn theme_config(
    (State(app), headers): SiteRequest,
    Path(short): Path<String>,
) -> Response {
    let viewer = ViewerUser::from_headers(&app, &headers);
    if viewer.is_none() && !app.public_page() {
        return with_public_cors(answer(StatusCode::UNAUTHORIZED, "需要登录后查看"));
    }
    let Some(key) = config_storage_key(&short) else {
        return with_public_cors(StatusCode::NOT_FOUND);
    };
    let body = app.db.get(&key).unwrap_or_else(|| "{}".to_owned());
    with_public_cors(([(header::CONTENT_TYPE, "application/json")], body).into_response())
}

pub async fn save_theme_config(
    Admin(app): Admin,
    Path(short): Path<String>,
    Json(values): Json<serde_json::Map<String, Value>>,
) -> Response {
    match config_storage_key(&short) {
        Some(key) if frontend::selectable(&app, &short) => reply::empty(app.db.set(&key, &Value::Object(values).to_string())),
        _ => bad("主题没有安装"),
    }
}

pub async fn themes(Admin(app): Admin) -> Response {
    reply::field("themes", frontend::themes(&app))
}

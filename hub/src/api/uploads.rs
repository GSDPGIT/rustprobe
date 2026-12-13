//! Chunked upload transport and database maintenance endpoints (stats, backup, restore, vacuum).

use std::io::Write;
use std::pin::Pin;
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::body::Body;
use axum::extract::Query;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use tracing::info;

use super::guard::{answer, bad, fail, Admin};
use super::views::invalidate_snapshot;
use crate::auth::{current_session, random_token};
use crate::{App, Shared};

pub const MAX_CHUNK: usize = 8 * 1024 * 1024;
pub const MAX_RESTORE: u64 = 1024 * 1024 * 1024;
pub const MAX_THEME: u64 = 32 * 1024 * 1024;

#[derive(Deserialize)]
pub struct Chunk {
    pub(crate) offset: u64,
    pub(crate) total: u64,
}

#[derive(Deserialize)]
pub struct ChunkRequest {
    pub(crate) upload_id: String,
    #[serde(flatten)]
    pub(crate) chunk: Chunk,
}

pub(crate) struct UploadSlot {
    id: String,
    session: String,
    total: u64,
    touched: Instant,
}

static RESTORE_UPLOAD: tokio::sync::Mutex<Option<UploadSlot>> = tokio::sync::Mutex::const_new(None);
static RESTORE_APPLY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
pub(crate) static THEME_UPLOAD: tokio::sync::Mutex<Option<UploadSlot>> =
    tokio::sync::Mutex::const_new(None);
pub(crate) static THEME_APPLY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub(crate) struct UploadTarget {
    pub(crate) slot: &'static tokio::sync::Mutex<Option<UploadSlot>>,
    pub(crate) limit: u64,
    pub(crate) incoming: String,
    pub(crate) staged: String,
}

pub(crate) enum ChunkOutcome {
    Pending(u64),
    Complete(String),
}

async fn write_stream_chunk(file: &mut std::fs::File, chunk: &Chunk, body: Body) -> anyhow::Result<u64> {
    let mut stream = body.into_data_stream();
    let mut written = 0_u64;
    while let Some(part) =
        std::future::poll_fn(|cx| futures_core::Stream::poll_next(Pin::new(&mut stream), cx)).await
    {
        let bytes = part.context(crate::Shown("上传中断了，请重新上传".to_owned()))?;
        written += bytes.len() as u64;
        if chunk.offset + written > chunk.total {
            refuse!("这一片超出了声明的文件大小");
        }
        file.write_all(&bytes)?;
    }
    Ok(written)
}

pub(crate) async fn receive_chunk(path: &str, chunk: &Chunk, limit: u64, body: Body) -> anyhow::Result<u64> {
    if chunk.total == 0 || chunk.total > limit {
        refuse!("文件必须在 1 字节到 {} MiB 之间", limit / 1024 / 1024);
    }
    if chunk.offset > chunk.total {
        refuse!("分片位置越过了文件末尾");
    }
    let mut opts = std::fs::OpenOptions::new();
    if chunk.offset == 0 {
        opts.write(true).create(true).truncate(true);
    } else {
        opts.append(true);
    }
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);

    let mut file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            refuse!("这次上传已经不在了，请从头开始")
        }
        Err(e) => return Err(e.into()),
    };
    let current_len = file.metadata()?.len();
    if current_len != chunk.offset {
        refuse!("分片接不上：已经收到 {current_len} 字节，这一片却从 {} 开始", chunk.offset);
    }
    match write_stream_chunk(&mut file, chunk, body).await {
        Ok(added) => Ok(chunk.offset + added),
        Err(err) => {
            let _ = file.set_len(chunk.offset);
            Err(err)
        }
    }
}

pub(crate) async fn accept_chunk(
    app: &App,
    headers: &HeaderMap,
    query: ChunkRequest,
    body: Body,
    target: UploadTarget,
) -> Result<ChunkOutcome, Response> {
    let Some(session) = current_session(headers) else {
        return Err(answer(StatusCode::UNAUTHORIZED, "请重新登录"));
    };
    let chunk = &query.chunk;
    if chunk.total == 0 || chunk.total > target.limit || chunk.offset >= chunk.total {
        return Err(bad("分片位置或文件大小无效"));
    }
    let uid = &query.upload_id;
    if uid.len() != 32 || !uid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("无效的上传标识"));
    }

    let mut guard = target.slot.lock().await;
    if guard.as_ref().is_some_and(|slot| slot.touched.elapsed() > Duration::from_secs(300)) {
        let _ = std::fs::remove_file(&target.incoming);
        *guard = None;
    }
    if chunk.offset == 0 && guard.as_ref().is_none_or(|slot| slot.session == session) {
        *guard = Some(UploadSlot {
            id: uid.clone(),
            session: session.clone(),
            total: chunk.total,
            touched: Instant::now(),
        });
    }
    let Some(active) = guard
        .as_mut()
        .filter(|slot| slot.id == *uid && slot.session == session && slot.total == chunk.total)
    else {
        return Err(answer(StatusCode::CONFLICT, "分片不属于当前上传会话，请重新开始"));
    };
    active.touched = Instant::now();

    let received = match tokio::time::timeout(
        Duration::from_secs(60),
        receive_chunk(&target.incoming, chunk, target.limit, body),
    )
    .await
    {
        Ok(Ok(len)) => len,
        Ok(Err(err)) => return Err(fail(err)),
        Err(_) => {
            let _ = std::fs::remove_file(&target.incoming);
            *guard = None;
            return Err(answer(StatusCode::REQUEST_TIMEOUT, "分片上传超时，请重新开始"));
        }
    };
    if received < chunk.total {
        return Ok(ChunkOutcome::Pending(received));
    }

    if !app.db.session_meta(&session).is_some_and(|m| m.role == "admin") {
        let _ = std::fs::remove_file(&target.incoming);
        *guard = None;
        return Err(answer(StatusCode::UNAUTHORIZED, "应用前会话已失效"));
    }
    *guard = None;
    if let Err(err) = std::fs::rename(&target.incoming, &target.staged) {
        let _ = std::fs::remove_file(&target.incoming);
        return Err(fail(err));
    }
    Ok(ChunkOutcome::Complete(target.staged))
}

fn temp_beside_db(app: &App, tag: &str) -> String {
    format!("{}.{tag}-{}.tmp", app.db.file(), &random_token()[..16])
}

pub async fn db_stats(Admin(app): Admin) -> Response {
    match tokio::task::spawn_blocking(move || app.db.stats()).await {
        Ok(Ok(stats)) => Json(stats).into_response(),
        Ok(Err(err)) => fail(err),
        Err(err) => fail(anyhow::anyhow!(err)),
    }
}

pub async fn db_backup(Admin(app): Admin) -> Response {
    let tmp = temp_beside_db(&app, "backup");
    let stamp = app.db.hub_zone().local(Utc::now()).format("%Y%m%d-%H%M%S");
    let job = tokio::task::spawn_blocking(move || {
        let opened = app.db.backup_into(&tmp).and_then(|()| Ok(std::fs::File::open(&tmp)?));
        let _ = std::fs::remove_file(&tmp);
        let file = opened?;
        let len = file.metadata()?.len();
        Ok::<_, anyhow::Error>((file, len))
    })
    .await;

    match job.map_err(anyhow::Error::from).and_then(|r| r) {
        Ok((file, len)) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::CONTENT_LENGTH, len.to_string()),
                (header::CACHE_CONTROL, "no-store".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"monitor-{stamp}.db\""),
                ),
            ],
            Body::from_stream(tokio_util::io::ReaderStream::new(tokio::fs::File::from_std(file))),
        )
            .into_response(),
        Err(err) => fail(err),
    }
}

async fn apply_staged_restore(
    app: &Shared,
    source: &str,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> anyhow::Result<()> {
    let hub = app.clone();
    let src = source.to_owned();
    tokio::task::spawn_blocking(move || {
        let _hold = permit;
        let outcome = (|| -> anyhow::Result<()> {
            hub.db.check_backup(&src)?;
            let conn = rusqlite::Connection::open(&src)?;
            conn.execute_batch(
                "BEGIN; DELETE FROM session; DELETE FROM webpush_subscription WHERE scope = 'admin'; COMMIT; PRAGMA wal_checkpoint(TRUNCATE);",
            )?;
            drop(conn);
            hub.db.restore_from(&src)
        })();
        for path in [src.clone(), format!("{src}-wal"), format!("{src}-shm")] {
            let _ = std::fs::remove_file(path);
        }
        outcome?;
        info!("database restored from an uploaded backup");
        hub.db.set("origin_cdn_only", "off")?;
        hub.agents.write().unwrap_or_else(|e| e.into_inner()).clear();
        hub.readings.lock().unwrap_or_else(|e| e.into_inner()).clear();
        invalidate_snapshot(&hub);
        Ok(())
    })
    .await?
}

pub async fn db_restore(
    Admin(app): Admin,
    Query(query): Query<ChunkRequest>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(permit) = RESTORE_APPLY.try_acquire() else {
        return answer(StatusCode::CONFLICT, "另一项恢复正在应用");
    };
    let target = UploadTarget {
        slot: &RESTORE_UPLOAD,
        limit: MAX_RESTORE,
        incoming: format!("{}.upload", app.db.file()),
        staged: temp_beside_db(&app, "restoring"),
    };
    let staged = match accept_chunk(&app, &headers, query, body, target).await {
        Ok(ChunkOutcome::Complete(path)) => path,
        Ok(ChunkOutcome::Pending(received)) => return Json(json!({ "received": received })).into_response(),
        Err(resp) => return resp,
    };
    match apply_staged_restore(&app, &staged, permit).await {
        Ok(()) => Json(json!({ "ok": true, "sign_in_required": true })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn db_vacuum(Admin(app): Admin) -> Response {
    let keep_days = app.db.retention_days();
    let hub = app.clone();
    let job = tokio::task::spawn_blocking(move || {
        let pruned = hub.db.prune(keep_days)?;
        hub.db.vacuum().map(|freed| json!({ "pruned": pruned, "freed": freed }))
    })
    .await;
    match job.map_err(|e| anyhow::anyhow!(e)).and_then(|r| r) {
        Ok(summary) => Json(summary).into_response(),
        Err(err) => fail(err),
    }
}

//! Chunked upload transport and database maintenance endpoints (stats, backup, restore, vacuum).

use crate::api::endpoint::*;
use std::{pin::Pin, time::Instant};

use anyhow::Context;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, Semaphore, SemaphorePermit};

use super::guard::{answer, bad, fail, Admin};
use super::views::invalidate_snapshot;
use crate::auth::{current_session, random_token};

const MIB: u64 = 1 << 20;
pub const MAX_CHUNK: usize = (8 * MIB) as usize;
pub const MAX_RESTORE: u64 = 1024 * MIB;
pub(super) const MAX_THEME: u64 = 32 * MIB;

input_models! {
    pub(crate) Chunk {
        offset: u64,
        total: u64,
    }
    pub(crate) ChunkRequest {
        upload_id: String,
        chunk: Chunk => (flatten),
    }
}

struct UploadSlot {
    id: String,
    session: String,
    total: u64,
    touched: Instant,
}

pub(super) type Upload = (Admin, Query<ChunkRequest>, HeaderMap);
pub(super) type Permit = SemaphorePermit<'static>;

// A serial lane per destination. Hold the lease through the blocking
// operation, even when the client disconnects after the last chunk.
pub(super) struct Lane {
    slot: Mutex<Option<UploadSlot>>,
    permits: Semaphore,
    limit: u64,
    busy: &'static str,
}

static RESTORE: Lane = Lane::new(MAX_RESTORE, "另一项恢复正在应用");
pub(super) static THEMES: Lane = Lane::new(MAX_THEME, "另一项主题安装正在应用");

impl Lane {
    const fn new(limit: u64, busy: &'static str) -> Self {
        Self { slot: Mutex::const_new(None), permits: Semaphore::const_new(1), limit, busy }
    }

    pub(super) fn acquire(&'static self) -> Result<Permit, &'static str> {
        self.permits.try_acquire().map_err(|_| self.busy)
    }

    // Only a completed upload hands the permit to the installer. Partial
    // chunks reply here, leaving the session bound to the same lane.
    pub(super) async fn stage(
        &'static self, (Admin(app), Query(query), headers): Upload, body: Body,
        paths: impl FnOnce(&App) -> (String, String),
    ) -> ApiResult<(Shared, String, Permit)> {
        let permit = self.acquire().map_err(|msg| answer(StatusCode::CONFLICT, msg))?;
        let (incoming, staged) = paths(&app);
        let session = current_session(&headers)
            .ok_or_else(|| answer(StatusCode::UNAUTHORIZED, "请重新登录"))?;
        let chunk = &query.chunk;
        if chunk.total == 0 || chunk.total > self.limit || chunk.offset >= chunk.total {
            return Err(bad("分片位置或文件大小无效"));
        }
        let uid = &query.upload_id;
        if uid.len() != 32 || !uid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad("无效的上传标识"));
        }

        let discard = |slot: &mut Option<UploadSlot>| {
            let _ = std::fs::remove_file(&incoming);
            *slot = None;
        };
        let mut guard = self.slot.lock().await;
        if guard.as_ref().is_some_and(|slot| slot.touched.elapsed() > Duration::from_secs(300)) {
            discard(&mut guard);
        }
        if chunk.offset == 0 && guard.as_ref().is_none_or(|slot| slot.session == session) {
            *guard = Some(UploadSlot {
                id: uid.clone(),
                session: session.clone(),
                total: chunk.total,
                touched: Instant::now(),
            });
        }
        let active = guard.as_mut()
            .filter(|slot| slot.id == *uid && slot.session == session && slot.total == chunk.total)
            .ok_or_else(|| answer(StatusCode::CONFLICT, "分片不属于当前上传会话，请重新开始"))?;
        active.touched = Instant::now();

        let append = receive_chunk(&incoming, chunk, self.limit, body);
        let size = tokio::time::timeout(Duration::from_secs(60), append).await.map_err(|_| {
            discard(&mut guard);
            answer(StatusCode::REQUEST_TIMEOUT, "分片上传超时，请重新开始")
        })?.map_err(fail)?;
        if size < chunk.total {
            return Err(Json(json!({ "received": size })).into_response());
        }

        if !app.db.session_meta(&session).is_some_and(|m| m.role == "admin") {
            discard(&mut guard);
            return Err(answer(StatusCode::UNAUTHORIZED, "应用前会话已失效"));
        }
        std::fs::rename(&incoming, &staged).map_err(|err| {
            discard(&mut guard);
            fail(err)
        })?;
        *guard = None;
        Ok((app, staged, permit))
    }
}

pub(super) async fn apply<T: Send + 'static>(
    permit: Permit, install: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(move || {
        let _hold = permit;
        install()
    }).await?
}

async fn write_stream_chunk(file: &mut tokio::fs::File, chunk: &Chunk, body: Body) -> anyhow::Result<u64> {
    let mut stream = body.into_data_stream();
    let mut written = 0_u64;
    while let Some(part) =
        std::future::poll_fn(|cx| futures_core::Stream::poll_next(Pin::new(&mut stream), cx)).await
    {
        let bytes = part.context(crate::Shown("上传中断了，请重新上传".to_owned()))?;
        written += bytes.len() as u64;
        require!(written <= chunk.total - chunk.offset, "这一片超出了声明的文件大小");
        file.write_all(&bytes).await?;
    }
    file.flush().await?;
    Ok(written)
}

pub(super) async fn receive_chunk(path: &str, chunk: &Chunk, limit: u64, body: Body) -> anyhow::Result<u64> {
    require!((1..=limit).contains(&chunk.total), "文件必须在 1 字节到 {} MiB 之间", limit / MIB);
    require!(chunk.offset <= chunk.total, "分片位置越过了文件末尾");
    let initial = chunk.offset == 0;
    let std_file = crate::storage_io::private_options()
        .write(initial)
        .truncate(initial)
        .create(initial)
        .append(!initial)
        .open(path)
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => anyhow::Error::msg(crate::Shown("这次上传已经不在了，请从头开始".into())),
            _ => err.into(),
        })?;
    let current_len = std_file.metadata()?.len();
    require!(current_len == chunk.offset, "分片接不上：已经收到 {current_len} 字节，这一片却从 {} 开始", chunk.offset);
    let mut file = tokio::fs::File::from_std(std_file);
    match write_stream_chunk(&mut file, chunk, body).await {
        Ok(added) => Ok(current_len + added),
        Err(err) => {
            let _ = file.set_len(current_len).await;
            Err(err)
        }
    }
}

fn temp_beside_db(app: &App, tag: &str) -> String {
    format!("{}.{tag}-{}.tmp", app.db.file(), &random_token()[..16])
}

pub async fn db_stats(Admin(app): Admin) -> Response {
    super::reply::json(app.db_task(crate::db::Db::stats).await)
}

pub async fn db_backup(Admin(app): Admin) -> Response {
    let tmp = temp_beside_db(&app, "backup");
    let stamp = app.db.hub_zone().local(Utc::now()).format("%Y%m%d-%H%M%S");
    let job = app.db_task(move |db| {
        let opened = db.backup_into(&tmp).and_then(|()| Ok(std::fs::File::open(&tmp)?));
        let _ = std::fs::remove_file(&tmp);
        let file = opened?;
        let len = file.metadata()?.len();
        Ok::<_, anyhow::Error>((file, len))
    })
    .await;

    match job {
        Ok((file, len)) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::CONTENT_LENGTH, len.to_string()),
                (header::CACHE_CONTROL, "no-store".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"rustprobe-{stamp}.db\""),
                ),
            ],
            Body::from_stream(tokio_util::io::ReaderStream::new(tokio::fs::File::from_std(file))),
        )
            .into_response(),
        Err(err) => fail(err),
    }
}

fn restore(hub: Shared, src: String) -> anyhow::Result<()> {
    let mut replaced = false;
    let outcome = (|| -> anyhow::Result<()> {
        hub.db.check_backup(&src)?;
        let conn = rusqlite::Connection::open(&src)?;
        conn.execute_batch(
            "BEGIN; DELETE FROM session; DELETE FROM webpush_subscription WHERE scope = 'admin'; COMMIT; PRAGMA wal_checkpoint(TRUNCATE);",
        )?;
        drop(conn);
        let _serial = crate::agent_ws::lock_traffic_persist();
        let res = hub.db.restore_from_tracked(&src, &mut replaced);
        if replaced {
            // Clear registry and ledger separately (never nest agents -> pending per main.rs:183-184).
            // Bump restore_epoch again after clearing agents so any in-flight ingest or teardown
            // that observed the old session before clear aborts under TRAFFIC_PERSIST_LOCK.
            hub.agents_mut().clear();
            crate::db::lock(&hub.fleet.pending).clear();
            hub.db.bump_restore_epoch();
            invalidate_snapshot(&hub);
        }
        res
    })();
    for path in [src.clone(), format!("{src}-wal"), format!("{src}-shm")] {
        let _ = std::fs::remove_file(path);
    }
    outcome?;
    info!("database restored from an uploaded backup");
    hub.db.set("origin_cdn_only", "off")
}

pub async fn db_restore(request: Upload, body: Body) -> Response {
    let paths = |app: &App| (format!("{}.upload", app.db.file()), temp_beside_db(app, "restoring"));
    match RESTORE.stage(request, body, paths).await {
        Err(response) => response,
        Ok((app, file, permit)) => {
            let result = apply(permit, move || restore(app, file)).await;
            super::reply::json(result.map(|()| json!({ "ok": true, "sign_in_required": true })))
        }
    }
}

pub async fn db_vacuum(Admin(app): Admin) -> Response {
    let keep_days = app.db.retention_days();
    let summary = app.db_task(move |db| {
        let pruned = db.prune(keep_days)?;
        db.vacuum().map(|freed| json!({ "pruned": pruned, "freed": freed }))
    }).await;
    super::reply::json(summary)
}

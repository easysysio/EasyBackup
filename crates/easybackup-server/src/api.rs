//! HTTP surface. See `easybackup_core::protocol` for the route table.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router, middleware};
use easybackup_core::manifest::{PROTOCOL_VERSION, Snapshot, SnapshotSummary};
use easybackup_core::protocol::{
    ErrorBody, GcReport, MissingChunksRequest, MissingChunksResponse, RepoInfo, ServerInfo,
    ServerStats,
};

use crate::auth::Auth;
use crate::store::{Store, StoreError};

/// Manifests of very large trees are big, but not unbounded.
const MAX_MANIFEST_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub auth: Arc<Auth>,
    pub max_chunk_bytes: usize,
}

pub fn router(state: AppState) -> Router {
    // Chunk uploads and manifest uploads have very different size limits, so
    // they are grouped into sub-routers that each carry their own.
    let chunks = Router::new()
        .route("/v1/chunks/{hash}", put(put_chunk).get(get_chunk))
        .layer(DefaultBodyLimit::max(state.max_chunk_bytes));

    let manifests = Router::new()
        .route("/v1/repos/{repo}/snapshots", get(list_snapshots).post(create_snapshot))
        .layer(DefaultBodyLimit::max(MAX_MANIFEST_BYTES));

    let rest = Router::new()
        .route("/v1/repos", get(list_repos))
        .route("/v1/stats", get(stats))
        .route("/v1/snapshots", get(list_all_snapshots))
        .route("/v1/repos/{repo}/chunks/missing", post(missing_chunks))
        .route("/v1/repos/{repo}/snapshots/{id}", get(get_snapshot).delete(delete_snapshot))
        .route("/v1/maintenance/gc", post(collect_garbage));

    let protected = chunks
        .merge(manifests)
        .merge(rest)
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token));

    Router::new()
        .route("/", get(landing))
        // Unauthenticated so that health checks and `easybackup status` can
        // reach it; it exposes nothing but the version and protocol.
        .route("/v1/info", get(info))
        .merge(protected)
        .with_state(state)
}

async fn require_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Result<Response, ApiError> {
    let header = headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok());
    if state.auth.accepts(header) {
        Ok(next.run(request).await)
    } else {
        Err(ApiError(StatusCode::UNAUTHORIZED, "a valid access token is required".into()))
    }
}

async fn landing() -> Html<&'static str> {
    Html(concat!(
        "<!doctype html><meta charset=utf-8><title>EasyBackup</title>",
        "<style>body{font-family:system-ui,sans-serif;margin:4rem auto;max-width:32rem;",
        "line-height:1.5;color:#222}code{background:#f2f2f2;padding:.1rem .3rem;border-radius:3px}",
        "@media(prefers-color-scheme:dark){body{background:#111;color:#eee}code{background:#222}}</style>",
        "<h1>EasyBackup server</h1>",
        "<p>This is an EasyBackup storage server, version ",
        env!("CARGO_PKG_VERSION"),
        ".</p><p>Point a client at this address, or query <code>/v1/info</code>.</p>"
    ))
}

async fn info(State(state): State<AppState>) -> Json<ServerInfo> {
    Json(ServerInfo {
        name: "easybackup-server".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: PROTOCOL_VERSION,
        auth_required: state.auth.is_required(),
        max_chunk_bytes: state.max_chunk_bytes as u64,
    })
}

async fn list_repos(State(state): State<AppState>) -> Result<Json<Vec<RepoInfo>>, ApiError> {
    blocking(state, |store| store.repos()).await.map(Json)
}

async fn stats(State(state): State<AppState>) -> Result<Json<ServerStats>, ApiError> {
    blocking(state, |store| store.stats()).await.map(Json)
}

async fn list_all_snapshots(
    State(state): State<AppState>,
) -> Result<Json<Vec<SnapshotSummary>>, ApiError> {
    blocking(state, |store| store.list_all_snapshots()).await.map(Json)
}

async fn list_snapshots(
    State(state): State<AppState>,
    Path(repo): Path<String>,
) -> Result<Json<Vec<SnapshotSummary>>, ApiError> {
    blocking(state, move |store| store.list_snapshots(&repo)).await.map(Json)
}

async fn missing_chunks(
    State(state): State<AppState>,
    Path(repo): Path<String>,
    Json(request): Json<MissingChunksRequest>,
) -> Result<Json<MissingChunksResponse>, ApiError> {
    if request.hashes.len() > 10_000 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "ask about at most 10000 chunks at a time".into(),
        ));
    }
    let missing = blocking(state, move |store| {
        easybackup_core::manifest::validate_repo_name(&repo)
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        store.missing_chunks(&request.hashes)
    })
    .await?;
    Ok(Json(MissingChunksResponse { missing }))
}

async fn put_chunk(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    if body.len() > state.max_chunk_bytes {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "chunk is too large".into()));
    }
    let created = blocking(state, move |store| store.put_chunk(&hash, &body)).await?;
    Ok(if created { StatusCode::CREATED } else { StatusCode::OK })
}

async fn get_chunk(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Response, ApiError> {
    let data = blocking(state, move |store| store.get_chunk(&hash)).await?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], data).into_response())
}

async fn create_snapshot(
    State(state): State<AppState>,
    Path(repo): Path<String>,
    Json(snapshot): Json<Snapshot>,
) -> Result<(StatusCode, Json<SnapshotSummary>), ApiError> {
    let summary = blocking(state, move |store| store.create_snapshot(&repo, snapshot)).await?;
    Ok((StatusCode::CREATED, Json(summary)))
}

async fn get_snapshot(
    State(state): State<AppState>,
    Path((repo, id)): Path<(String, String)>,
) -> Result<Json<Snapshot>, ApiError> {
    blocking(state, move |store| store.get_snapshot(&repo, &id)).await.map(Json)
}

async fn delete_snapshot(
    State(state): State<AppState>,
    Path((repo, id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    blocking(state, move |store| store.delete_snapshot(&repo, &id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn collect_garbage(State(state): State<AppState>) -> Result<Json<GcReport>, ApiError> {
    let report = blocking(state, |store| store.collect_garbage()).await?;
    tracing::info!(
        removed = report.removed_objects,
        freed_bytes = report.freed_bytes,
        "garbage collection finished"
    );
    Ok(Json(report))
}

/// Runs a storage operation off the async runtime's worker threads.
async fn blocking<T, F>(state: AppState, operation: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> Result<T, StoreError> + Send + 'static,
{
    let store = state.store.clone();
    match tokio::task::spawn_blocking(move || operation(&store)).await {
        Ok(result) => result.map_err(ApiError::from),
        Err(error) => {
            tracing::error!(%error, "storage task panicked");
            Err(ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into()))
        }
    }
}

pub struct ApiError(StatusCode, String);

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound(what) => ApiError(StatusCode::NOT_FOUND, what),
            StoreError::Invalid(message) => ApiError(StatusCode::BAD_REQUEST, message),
            StoreError::HashMismatch => ApiError(
                StatusCode::BAD_REQUEST,
                "chunk contents do not match the address they were uploaded under".into(),
            ),
            // Internal failures are logged in full but reported briefly: the
            // client cannot act on a server path or errno.
            other => {
                tracing::error!(error = %other, "storage error");
                ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal storage error".into())
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(ErrorBody { error: self.1 })).into_response()
    }
}

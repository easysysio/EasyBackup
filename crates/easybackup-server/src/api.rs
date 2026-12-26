//! HTTP surface. See `easybackup_core::protocol` for the route table.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router, middleware};
use easybackup_core::manifest::{EntryKind, PROTOCOL_VERSION, Snapshot, SnapshotSummary};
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
    /// Serve the browser interface at `/`.
    pub serve_web: bool,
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
        .route("/v1/repos/{repo}/snapshots/{id}/file", get(download_file))
        .route("/v1/maintenance/gc", post(collect_garbage));

    let protected = chunks
        .merge(manifests)
        .merge(rest)
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token));

    let mut router = Router::new()
        // Unauthenticated so that health checks and `easybackup status` can
        // reach it; it exposes nothing but the version and protocol.
        .route("/v1/info", get(info))
        .merge(protected);

    if state.serve_web {
        // The page itself is public; everything it displays is fetched from the
        // API with a token the visitor provides.
        router = router
            .route("/", get(web_index))
            .route("/app.js", get(web_script))
            .route("/styles.css", get(web_styles));
    } else {
        router = router.route("/", get(web_disabled));
    }

    router.with_state(state)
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

/// The browser interface, built into the binary so a deployment is still one file.
async fn web_index() -> impl IntoResponse {
    web_asset("text/html; charset=utf-8", include_str!("web/index.html"))
}

async fn web_script() -> impl IntoResponse {
    web_asset("text/javascript; charset=utf-8", include_str!("web/app.js"))
}

async fn web_styles() -> impl IntoResponse {
    web_asset("text/css; charset=utf-8", include_str!("web/styles.css"))
}

fn web_asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    // No caching: an upgraded server must not be driven by a stale page.
    ([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "no-cache")], body)
}

async fn web_disabled() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "The EasyBackup web interface is disabled on this server (--no-web).\n",
    )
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

/// Streams one file out of a snapshot, reassembled from its chunks.
///
/// This is what lets the browser interface restore a file without a client
/// installed. The path names an entry in the manifest — it is matched against
/// the manifest, never turned into a filesystem path.
async fn download_file(
    State(state): State<AppState>,
    Path((repo, id)): Path<(String, String)>,
    Query(query): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let store = state.store.clone();
    let wanted = query.path;
    let (size, chunks, name) = blocking(state, move |store| {
        let snapshot = store.get_snapshot(&repo, &id)?;
        let entry = snapshot
            .entries
            .into_iter()
            .find(|entry| entry.path == wanted)
            .ok_or_else(|| StoreError::NotFound(format!("`{wanted}` in snapshot {id}")))?;
        if entry.kind != EntryKind::File {
            return Err(StoreError::Invalid(format!("`{}` is not a regular file", entry.path)));
        }
        let name = entry.path.rsplit('/').next().unwrap_or("download").to_string();
        Ok((entry.size, entry.chunks, name))
    })
    .await?;

    // Chunks are read on a blocking thread and handed over one at a time, so
    // downloading a 50 GiB file costs a couple of chunks of memory, not 50 GiB.
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(2);
    tokio::task::spawn_blocking(move || {
        for hash in chunks {
            match store.get_chunk(&hash) {
                Ok(data) => {
                    // A closed receiver means the client hung up.
                    if sender.blocking_send(Ok(data)).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    tracing::error!(%error, "could not read a chunk while streaming a file");
                    let _ = sender.blocking_send(Err(std::io::Error::other(error.to_string())));
                    return;
                }
            }
        }
    });

    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receiver));
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, size.to_string()),
            (header::CONTENT_DISPOSITION, content_disposition(&name)),
        ],
        body,
    )
        .into_response())
}

#[derive(serde::Deserialize)]
struct FileQuery {
    /// Path of the entry inside the snapshot.
    path: String,
}

/// Builds a `Content-Disposition` header for a downloaded file.
///
/// The name comes from a manifest, so it is percent-encoded rather than
/// interpolated: nothing in it may end the header or start a new one.
fn content_disposition(name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || " ._-".contains(c) { c } else { '_' })
        .collect();
    // A name that survived sanitising as nothing but separators is no name at all.
    let fallback = if fallback.chars().any(|c| c.is_ascii_alphanumeric()) {
        fallback
    } else {
        "download".to_string()
    };

    let mut encoded = String::new();
    for byte in name.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(byte) {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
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
            error @ StoreError::MissingChunks(_) => {
                ApiError(StatusCode::CONFLICT, error.to_string())
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_names_survive_the_header() {
        let header = content_disposition("report.pdf");
        assert!(header.contains("filename=\"report.pdf\""), "{header}");
        assert!(header.contains("filename*=UTF-8''report.pdf"), "{header}");
    }

    #[test]
    fn download_names_cannot_inject_headers() {
        // A file name is data from a manifest, so a name containing a newline,
        // a quote or a semicolon must not be able to shape the header.
        let hostile = "evil\r\nSet-Cookie: a=b\"; x=\"y";
        let header = content_disposition(hostile);
        assert!(!header.contains('\r') && !header.contains('\n'), "{header}");
        assert_eq!(header.matches('"').count(), 2, "only the fallback is quoted: {header}");
        assert!(header.contains("%0D%0A"), "the encoded form keeps the bytes: {header}");
    }

    #[test]
    fn non_ascii_names_keep_an_ascii_fallback() {
        let header = content_disposition("rapport-année.pdf");
        assert!(header.contains("filename=\"rapport-ann_e.pdf\""), "{header}");
        assert!(header.contains("filename*=UTF-8''rapport-ann%C3%A9e.pdf"), "{header}");
    }

    #[test]
    fn a_name_with_nothing_usable_still_downloads() {
        let header = content_disposition("😀");
        assert!(header.contains("filename=\"download\""), "{header}");
    }
}

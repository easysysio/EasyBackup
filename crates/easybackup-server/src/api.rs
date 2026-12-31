//! HTTP surface. See `easybackup_core::protocol` for the route table.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, Extension, FromRequestParts, Path, Query, State,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router, middleware};
use easybackup_core::manifest::{EntryKind, PROTOCOL_VERSION, Snapshot, SnapshotSummary};
use easybackup_core::protocol::{
    ChangePasswordRequest, ClientInfo, ErrorBody, FailureReport, GcReport, Health, History,
    Identity, MAX_ASKED_CHUNKS, MAX_CHECKED_CHUNKS, MAX_HISTORY_DAYS, MAX_MANIFEST_BYTES, MailInfo,
    MailSettings, MissingChunksRequest, MissingChunksResponse, NewClientRequest, NewClientResponse,
    NewUserRequest, RegisterRequest, RepoInfo, RetentionPreview, RetentionRules, ServerInfo,
    ServerSettings, ServerStats, SetLateAfterRequest, SetOwnerRequest, SetPasswordRequest,
    SignInRequest, UserInfo,
};
use tower_http::timeout::RequestBodyTimeoutLayer;

use crate::auth::{Auth, Principal, Refusal, SESSION_COOKIE, SignInError};
use crate::credentials::{CredentialError, User};
use crate::mail::{MailError, Mailer};
use crate::refusal;
use crate::store::{Store, StoreError};

/// How long to wait for the next part of a request. Whole ones may take longer.
const REQUEST_PATIENCE: Duration = Duration::from_secs(120);
/// Names and passwords are not.
const MAX_CREDENTIAL_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub auth: Arc<Auth>,
    pub mail: Arc<Mailer>,
    pub max_chunk_bytes: usize,
    /// Serve the browser interface at `/`.
    pub serve_web: bool,
    /// Whether this process speaks TLS itself.
    pub secure: bool,
    /// Certificate fingerprint new clients should pin, for a generated one.
    pub fingerprint: Option<String>,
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

    let clients = Router::new()
        .route("/v1/clients", get(list_clients).post(add_client))
        .route("/v1/clients/{name}", axum::routing::delete(remove_client))
        .route("/v1/clients/{name}/late-after", put(set_late_after))
        .layer(DefaultBodyLimit::max(MAX_CREDENTIAL_BYTES));

    let users = Router::new()
        .route("/v1/session/password", post(change_password))
        .route("/v1/users", get(list_users).post(add_user))
        .route("/v1/users/{name}", axum::routing::delete(remove_user))
        .route("/v1/users/{name}/password", put(set_password))
        .route("/v1/repos/{repo}/owner", put(set_owner))
        .layer(DefaultBodyLimit::max(MAX_CREDENTIAL_BYTES));

    let mail = Router::new()
        .route("/v1/mail", get(mail_info).put(set_mail).delete(remove_mail))
        .route("/v1/mail/test", post(test_mail))
        .layer(DefaultBodyLimit::max(MAX_CREDENTIAL_BYTES));

    let rest = Router::new()
        .route("/v1/whoami", get(whoami))
        .route("/v1/repos", get(list_repos))
        .route("/v1/stats", get(stats))
        .route("/v1/history", get(history))
        .route("/v1/health", get(health))
        .route(
            "/v1/repos/{repo}/failures",
            post(report_failure).layer(DefaultBodyLimit::max(MAX_CREDENTIAL_BYTES)),
        )
        .route("/v1/snapshots", get(list_all_snapshots))
        .route("/v1/repos/{repo}/chunks/missing", post(missing_chunks))
        .route("/v1/repos/{repo}/chunks/check", post(check_chunks))
        .route("/v1/repos/{repo}/snapshots/{id}", get(get_snapshot).delete(delete_snapshot))
        .route("/v1/repos/{repo}/snapshots/{id}/file", get(download_file))
        .route("/v1/settings", get(settings).put(set_settings))
        .route("/v1/retention", get(retention).put(set_retention))
        .route("/v1/retention/preview", post(preview_retention))
        .route("/v1/maintenance/gc", post(collect_garbage));

    let protected = chunks
        .merge(manifests)
        .merge(clients)
        .merge(users)
        .merge(mail)
        .merge(rest)
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize));

    let mut router = Router::new()
        // Unauthenticated so that health checks and `easybackup status` can
        // reach it; it exposes nothing but the version and protocol.
        .route("/v1/info", get(info))
        .route(
            "/v1/session",
            post(sign_in).delete(sign_out).layer(DefaultBodyLimit::max(MAX_CREDENTIAL_BYTES)),
        )
        .route("/v1/register", post(register).layer(DefaultBodyLimit::max(MAX_CREDENTIAL_BYTES)))
        .merge(protected);

    if state.serve_web {
        router = router
            .route("/v1/setup", post(set_up).layer(DefaultBodyLimit::max(MAX_CREDENTIAL_BYTES)));
        // The page itself is public; everything it displays is fetched from the
        // API once the visitor has signed in.
        router = router
            .route("/", get(web_index))
            .route("/app.js", get(web_script))
            .route("/charts.js", get(web_charts))
            .route("/styles.css", get(web_styles));
    } else {
        router = router.route("/", get(web_disabled));
    }

    // Outermost, so that it hears of refusals by any of the above.
    let largest = state.max_chunk_bytes.max(MAX_MANIFEST_BYTES);
    let hear_out = middleware::from_fn_with_state(largest, refusal::hear_out);
    router.layer(hear_out).layer(RequestBodyTimeoutLayer::new(REQUEST_PATIENCE)).with_state(state)
}

/// Identifies the caller, and keeps clients and people inside their own
/// repositories.
///
/// The repository check covers every route with a `{repo}` in it, so a new one
/// cannot forget it. Handlers for administrators ask for an [`Admin`].
async fn authorize(
    State(state): State<AppState>,
    Path(params): Path<HashMap<String, String>>,
    mut request: axum::extract::Request,
    next: middleware::Next,
) -> Result<Response, ApiError> {
    let principal =
        state.auth.authenticate(request.method(), request.headers()).map_err(|refusal| {
            match refusal {
                Refusal::Unauthenticated => ApiError(
                    StatusCode::UNAUTHORIZED,
                    "sign in, or present a valid access token".into(),
                ),
                Refusal::Forged => ApiError(
                    StatusCode::FORBIDDEN,
                    "this request did not come from the EasyBackup web interface".into(),
                ),
                Refusal::Unavailable => ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "the server cannot read its list of users and clients".into(),
                ),
            }
        })?;
    if let Some(repo) = params.get("repo")
        && !principal.may_use(repo)
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("{principal} may not use repository `{repo}`"),
        ));
    }
    request.extensions_mut().insert(principal);

    let mut response = next.run(request).await;
    // Backups, listings and new tokens have no business in a browser's cache.
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Extracted by handlers that only administrators may reach.
struct Admin(Principal);

impl<S: Send + Sync> FromRequestParts<S> for Admin {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, ApiError> {
        match parts.extensions.get::<Principal>() {
            Some(principal) if principal.is_admin() => Ok(Admin(principal.clone())),
            Some(principal @ Principal::User { .. }) => Err(ApiError(
                StatusCode::FORBIDDEN,
                format!("only administrators may do this, which {principal} is not"),
            )),
            Some(principal) => Err(ApiError(
                StatusCode::FORBIDDEN,
                format!(
                    "{principal} may back up and restore, but not do this; \
                     an administrator can, on the server's web page"
                ),
            )),
            // The route was added outside the `authorize` layer.
            None => Err(ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())),
        }
    }
}

/// Extracted by handlers for people and scripts, not machines. What they may do
/// it to is up to the handler.
struct Person(Principal);

impl<S: Send + Sync> FromRequestParts<S> for Person {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        match parts.extensions.get::<Principal>() {
            Some(principal @ Principal::User { .. }) => Ok(Self(principal.clone())),
            _ => Admin::from_request_parts(parts, state).await.map(|Admin(who)| Self(who)),
        }
    }
}

/// Extracted by handlers that manage accounts: an administrator who signed in
/// with a password. A full-access token is not enough, because an account made
/// with a stolen one would outlive the token.
struct AccountAdmin(Principal);

impl<S: Send + Sync> FromRequestParts<S> for AccountAdmin {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Admin(principal) = Admin::from_request_parts(parts, state).await?;
        if matches!(principal, Principal::User { .. }) {
            return Ok(Self(principal));
        }
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "accounts are managed by an administrator who has signed in with a password".into(),
        ))
    }
}

/// The browser interface, built into the binary so a deployment is still one file.
async fn web_index() -> impl IntoResponse {
    web_asset("text/html; charset=utf-8", include_str!("web/index.html"))
}

async fn web_script() -> impl IntoResponse {
    web_asset("text/javascript; charset=utf-8", include_str!("web/app.js"))
}

async fn web_charts() -> impl IntoResponse {
    web_asset("text/javascript; charset=utf-8", include_str!("web/charts.js"))
}

async fn web_styles() -> impl IntoResponse {
    web_asset("text/css; charset=utf-8", include_str!("web/styles.css"))
}

fn web_asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            // An upgraded server must not be driven by a stale page.
            (header::CACHE_CONTROL, "no-cache"),
            // Only what this server sends may run, and nobody may frame it.
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'self'; style-src 'self'; img-src data:; \
                 connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        body,
    )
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
        auth_required: !state.auth.is_open(),
        has_users: state.auth.credentials.current().is_ok_and(|c| !c.users.is_empty()),
        needs_setup: state.serve_web && state.auth.needs_setup(),
        max_chunk_bytes: state.max_chunk_bytes as u64,
    })
}

async fn whoami(Extension(principal): Extension<Principal>) -> Json<Identity> {
    Json(principal.identity())
}

async fn sign_in(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<SignInRequest>,
) -> Result<Response, ApiError> {
    let (token, principal) = state
        .auth
        .sign_in(address.ip(), &request.username, request.password)
        .await
        .map_err(|error| sign_in_error(error, address))?;
    tracing::info!(address = %address.ip(), "{principal} signed in");
    Ok(session_response(&state, &headers, &token, &principal))
}

/// Creates the first account of a new server and signs it in.
async fn set_up(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<SignInRequest>,
) -> Result<Response, ApiError> {
    if !state.auth.needs_setup() {
        return Err(CredentialError::AlreadySetUp.into());
    }
    let auth = state.auth.clone();
    let user =
        off_thread(move || auth.credentials.add_first_user(&request.username, &request.password))
            .await??;
    tracing::info!(address = %address.ip(), "created the first account, {}", user.name);
    let (token, principal) =
        state.auth.start_session(user).map_err(|error| sign_in_error(error, address))?;
    Ok(session_response(&state, &headers, &token, &principal))
}

fn session_response(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
    principal: &Principal,
) -> Response {
    let cookie = session_cookie(token, is_https(state, headers));
    ([(header::SET_COOKIE, cookie), no_store()], Json(principal.identity())).into_response()
}

fn sign_in_error(error: SignInError, address: SocketAddr) -> ApiError {
    match error {
        SignInError::WrongPassword => {
            // Not the name: people type passwords into the wrong box.
            tracing::warn!(address = %address.ip(), "wrong name or password");
            ApiError(StatusCode::UNAUTHORIZED, "wrong name or password".into())
        }
        SignInError::TooManyAttempts { retry_after } => {
            tracing::warn!(address = %address.ip(), "blocked after too many wrong passwords");
            let minutes = retry_after.as_secs().div_ceil(60).max(1);
            ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                format!("too many attempts; try again in {minutes} minute(s)"),
            )
        }
        SignInError::Unavailable => {
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
        }
    }
}

/// Changes the caller's own password. That ends all their sessions, so this
/// one is replaced with a new one.
async fn change_password(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(request): Json<ChangePasswordRequest>,
) -> Result<Response, ApiError> {
    let Principal::User { name, .. } = &principal else {
        return Err(ApiError(StatusCode::FORBIDDEN, "only people have passwords".into()));
    };
    state.auth.check_password(address.ip(), name, request.current).await.map_err(|error| {
        match error {
            // Not 401, which would mean that the session has ended.
            SignInError::WrongPassword => {
                tracing::warn!(address = %address.ip(), "wrong current password for {principal}");
                ApiError(StatusCode::FORBIDDEN, "the current password is wrong".into())
            }
            other => sign_in_error(other, address),
        }
    })?;
    let (auth, user) = (state.auth.clone(), name.clone());
    let user = off_thread(move || {
        auth.credentials.set_password(&user, &request.password)?;
        auth.credentials
            .current()?
            .user(&user)
            .cloned()
            .ok_or_else(|| CredentialError::NotFound(format!("user `{user}`")))
    })
    .await??;
    tracing::info!("{principal} changed their password");
    let (token, principal) =
        state.auth.start_session(user).map_err(|error| sign_in_error(error, address))?;
    Ok(session_response(&state, &headers, &token, &principal))
}

fn user_info(user: &User) -> UserInfo {
    UserInfo { name: user.name.clone(), admin: user.admin, created_at: user.created_at.clone() }
}

async fn list_users(
    State(state): State<AppState>,
    _: AccountAdmin,
) -> Result<Json<Vec<UserInfo>>, ApiError> {
    Ok(Json(state.auth.credentials.current()?.users.iter().map(user_info).collect()))
}

async fn add_user(
    State(state): State<AppState>,
    AccountAdmin(admin): AccountAdmin,
    Json(request): Json<NewUserRequest>,
) -> Result<(StatusCode, Json<UserInfo>), ApiError> {
    let auth = state.auth.clone();
    let user = off_thread(move || {
        auth.credentials.add_user(&request.name, &request.password, request.admin)
    })
    .await??;
    tracing::info!(user = %user.name, admin = user.admin, "account added by {admin}");
    Ok((StatusCode::CREATED, Json(user_info(&user))))
}

async fn remove_user(
    State(state): State<AppState>,
    AccountAdmin(admin): AccountAdmin,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    let (auth, removed) = (state.auth.clone(), name.clone());
    off_thread(move || auth.credentials.remove_user(&removed)).await??;
    tracing::info!(user = %name, "account removed by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

async fn set_password(
    State(state): State<AppState>,
    AccountAdmin(admin): AccountAdmin,
    Path(name): Path<String>,
    Json(request): Json<SetPasswordRequest>,
) -> Result<StatusCode, ApiError> {
    // Otherwise a session left open would be enough to take the account over.
    if matches!(&admin, Principal::User { name: own, .. } if own.eq_ignore_ascii_case(&name)) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "changing your own password needs the current one".into(),
        ));
    }
    let (auth, user) = (state.auth.clone(), name.clone());
    off_thread(move || auth.credentials.set_password(&user, &request.password)).await??;
    tracing::info!(user = %name, "password reset by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

async fn sign_out(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    state.auth.sign_out(&headers);
    let expired = session_cookie("", is_https(&state, &headers)) + "; Max-Age=0";
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, expired), no_store()])
}

fn no_store() -> (header::HeaderName, String) {
    (header::CACHE_CONTROL, "no-store".into())
}

/// Whether the browser is using HTTPS, here or at a proxy in front of us.
fn is_https(state: &AppState, headers: &HeaderMap) -> bool {
    state.secure || headers.get("x-forwarded-proto").is_some_and(|proto| proto == "https")
}

/// Out of reach of scripts, and not sent along by links from other sites.
fn session_cookie(value: &str, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("{SESSION_COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict{secure}")
}

async fn list_clients(
    State(state): State<AppState>,
    Person(person): Person,
) -> Result<Json<Vec<ClientInfo>>, ApiError> {
    let mut clients = state.auth.clients()?;
    clients.retain(|client| person.may_use(&client.repo));
    let clients = blocking(state, move |store| {
        note_last_backups(store, &mut clients)?;
        Ok(clients)
    })
    .await?;
    Ok(Json(clients))
}

/// Adds what only the storage knows.
pub(crate) fn note_last_backups(
    store: &Store,
    clients: &mut [ClientInfo],
) -> Result<(), StoreError> {
    let now = jiff::Timestamp::now();
    for client in clients {
        let last = store.last_backup(&client.repo)?;
        client.late = is_late(client, last, now);
        client.last_backup = last.map(|time| time.to_string());
    }
    Ok(())
}

/// Whether a machine has gone without a backup for too long. A new one, or one
/// that was registered again, has as long from then.
fn is_late(client: &ClientInfo, last: Option<jiff::Timestamp>, now: jiff::Timestamp) -> bool {
    let allowed = std::time::Duration::from_secs(u64::from(client.late_after_days) * 24 * 60 * 60);
    let since = client.created_at.parse().ok().max(last);
    !allowed.is_zero()
        && since
            .is_none_or(|since| now.duration_since(since) > allowed.try_into().unwrap_or_default())
}

async fn set_late_after(
    State(state): State<AppState>,
    Admin(admin): Admin,
    Path(name): Path<String>,
    Json(request): Json<SetLateAfterRequest>,
) -> Result<StatusCode, ApiError> {
    let (auth, client, days) = (state.auth.clone(), name.clone(), request.days);
    off_thread(move || auth.credentials.set_late_after(&client, days)).await??;
    tracing::info!(client = %name, days, "days until a client is late set by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

async fn add_client(
    State(state): State<AppState>,
    Person(person): Person,
    Json(request): Json<NewClientRequest>,
) -> Result<Response, ApiError> {
    create_client(&state, &person, request.name, request.repo).await
}

/// Adds the machine somebody is sitting at. Their password is used this once,
/// and what stays on the machine is a token of its own.
async fn register(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Json(request): Json<RegisterRequest>,
) -> Result<Response, ApiError> {
    let user = state
        .auth
        .check_password(address.ip(), &request.username, request.password)
        .await
        .map_err(|error| sign_in_error(error, address))?;
    let person = Principal::user(&user, &*state.auth.credentials.current()?);
    create_client(&state, &person, request.name, request.repo).await
}

async fn create_client(
    state: &AppState,
    person: &Principal,
    name: String,
    repo: Option<String>,
) -> Result<Response, ApiError> {
    let repo = repo.filter(|repo| !repo.is_empty()).unwrap_or(name.clone());
    let (auth, store, by) = (state.auth.clone(), state.store.clone(), person.clone());
    let (client, token) = off_thread(move || match &by {
        Principal::User { name: user, admin: false, .. } => {
            let has_backups = store.has_repo(&repo)?;
            Ok(auth.credentials.add_own_client(&name, &repo, user, has_backups)?)
        }
        Principal::User { name: user, .. } => {
            Ok(auth.credentials.add_client(&name, &repo, Some(user))?)
        }
        _ => Ok::<_, ApiError>(auth.credentials.add_client(&name, &repo, None)?),
    })
    .await??;
    tracing::info!(client = %client.name, repo = %client.repo, "client added by {person}");
    let client = ClientInfo {
        name: client.name,
        owner: state.auth.credentials.current()?.owner(&client.repo).map(str::to_string),
        repo: client.repo,
        created_at: client.created_at,
        last_seen: None,
        last_backup: None,
        late_after_days: client.late_after_days,
        late: false,
    };
    let fingerprint = state.fingerprint.clone();
    let response = NewClientResponse { client, token, fingerprint };
    Ok((StatusCode::CREATED, [no_store()], Json(response)).into_response())
}

async fn remove_client(
    State(state): State<AppState>,
    Person(person): Person,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    let credentials = state.auth.credentials.current()?;
    let known = credentials.clients.iter().find(|client| client.name == name);
    if !known.is_some_and(|client| person.may_use(&client.repo)) {
        // The same answer, whether it is somebody else's or nobody's.
        return Err(CredentialError::NotFound(format!("client `{name}`")).into());
    }
    let auth = state.auth.clone();
    let removed = name.clone();
    off_thread(move || auth.credentials.remove_client(&removed)).await??;
    tracing::info!(client = %name, "client revoked by {person}");
    Ok(StatusCode::NO_CONTENT)
}

/// Decides who sees a repository besides the administrators.
async fn set_owner(
    State(state): State<AppState>,
    AccountAdmin(admin): AccountAdmin,
    Path(repo): Path<String>,
    Json(request): Json<SetOwnerRequest>,
) -> Result<StatusCode, ApiError> {
    let (auth, store, name) = (state.auth.clone(), state.store.clone(), repo.clone());
    let owner = request.owner.clone();
    off_thread(move || {
        let used = auth.credentials.current()?.clients.iter().any(|client| client.repo == name);
        let owned = auth.credentials.current()?.owner(&name).is_some();
        if !used && !owned && !store.has_repo(&name)? {
            return Err(StoreError::NotFound(format!("repository `{name}`")).into());
        }
        Ok::<_, ApiError>(auth.credentials.set_owner(&name, owner.as_deref())?)
    })
    .await??;
    tracing::info!(repo, owner = request.owner.as_deref().unwrap_or("-"), "owner set by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

async fn list_repos(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<RepoInfo>>, ApiError> {
    let credentials = state.auth.credentials.current()?;
    let mut repos = blocking(state, |store| store.repos()).await?;
    repos.retain(|repo| principal.may_use(&repo.name));
    for repo in &mut repos {
        repo.owner = credentials.owner(&repo.name).map(str::to_string);
    }
    Ok(Json(repos))
}

async fn stats(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<ServerStats>, ApiError> {
    // Totals cover every repository.
    if !principal.is_admin() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("{principal} may not see the server's totals"),
        ));
    }
    blocking(state, |store| store.stats()).await.map(Json)
}

#[derive(serde::Deserialize)]
struct HistoryQuery {
    #[serde(default = "a_month")]
    days: u32,
}

fn a_month() -> u32 {
    30
}

/// What happened on each of the latest days, in the repositories that the caller
/// may use.
async fn history(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<History>, ApiError> {
    if !(1..=MAX_HISTORY_DAYS).contains(&query.days) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("ask for 1 to {MAX_HISTORY_DAYS} days"),
        ));
    }
    blocking(state, move |store| {
        Ok(store.history().latest(query.days, principal.is_admin(), |repo| principal.may_use(repo)))
    })
    .await
    .map(Json)
}

/// Whether what is stored can be restored, and whether there is room for more.
async fn health(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Health>, ApiError> {
    blocking(state, move |store| {
        let mut check = store.check().info();
        if !principal.is_admin() {
            // Names files on the server.
            check.problem = None;
        }
        let damaged = store.damaged_snapshots().map(|damaged| {
            damaged.iter().filter(|snapshot| principal.may_use(&snapshot.repo)).cloned().collect()
        });
        let disk = if principal.is_admin() { store.disk_space() } else { None };
        Ok(Health { check, damaged, disk })
    })
    .await
    .map(Json)
}

async fn mail_info(
    State(state): State<AppState>,
    _: AccountAdmin,
) -> Result<Json<Option<MailInfo>>, ApiError> {
    Ok(Json(off_thread(move || state.mail.info()).await??))
}

async fn set_mail(
    State(state): State<AppState>,
    AccountAdmin(admin): AccountAdmin,
    Json(new): Json<MailSettings>,
) -> Result<StatusCode, ApiError> {
    let host = new.host.clone();
    off_thread(move || state.mail.set(new)).await??;
    tracing::info!(host, "how to send alerts was set by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_mail(
    State(state): State<AppState>,
    AccountAdmin(admin): AccountAdmin,
) -> Result<StatusCode, ApiError> {
    off_thread(move || state.mail.remove()).await??;
    tracing::info!("alerts by email were turned off by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

/// Answers once the mail server has taken the email, or did not.
async fn test_mail(
    State(state): State<AppState>,
    AccountAdmin(admin): AccountAdmin,
) -> Result<StatusCode, ApiError> {
    let text = format!(
        "This is a test from the EasyBackup server on {}. It will write to you when a machine \
         stops backing up, a job keeps failing, a stored backup is damaged or its disk is almost \
         full.\n",
        easybackup_core::util::hostname()
    );
    off_thread(move || state.mail.send("EasyBackup: test", text)).await??;
    tracing::info!("a test email was sent by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

/// A machine tells that a job failed, which nobody else would know.
async fn report_failure(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(repo): Path<String>,
    Json(report): Json<FailureReport>,
) -> Result<StatusCode, ApiError> {
    tracing::warn!(repo, job = ?report.job, error = ?report.error, "a job of {principal} failed");
    blocking(state, move |store| {
        easybackup_core::manifest::validate_repo_name(&repo)
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        store.history().note_failure(&repo, &report);
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_all_snapshots(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<SnapshotSummary>>, ApiError> {
    let mut snapshots = blocking(state, |store| store.list_all_snapshots()).await?;
    snapshots.retain(|snapshot| principal.may_use(&snapshot.repo));
    Ok(Json(snapshots))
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
    ask_store(state, repo, request, MAX_ASKED_CHUNKS, Store::missing_chunks).await
}

/// Like [`missing_chunks`], but reads each one: also names those that are damaged.
async fn check_chunks(
    State(state): State<AppState>,
    Path(repo): Path<String>,
    Json(request): Json<MissingChunksRequest>,
) -> Result<Json<MissingChunksResponse>, ApiError> {
    ask_store(state, repo, request, MAX_CHECKED_CHUNKS, Store::bad_chunks).await
}

async fn ask_store(
    state: AppState,
    repo: String,
    request: MissingChunksRequest,
    limit: usize,
    question: fn(&Store, &[String]) -> Result<Vec<String>, StoreError>,
) -> Result<Json<MissingChunksResponse>, ApiError> {
    if request.hashes.len() > limit {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("ask about at most {limit} chunks at a time"),
        ));
    }
    let missing = blocking(state, move |store| {
        easybackup_core::manifest::validate_repo_name(&repo)
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        question(store, &request.hashes)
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
    tokio::spawn(async move {
        for hash in chunks {
            let store = store.clone();
            // Only for the reading: there are not many of these threads, and a
            // client that stops halfway must not keep one.
            let chunk = tokio::task::spawn_blocking(move || store.get_chunk(&hash)).await;
            let chunk = match chunk {
                Ok(chunk) => chunk.map_err(|error| std::io::Error::other(error.to_string())),
                Err(error) => Err(std::io::Error::other(error)),
            };
            let failed = chunk.is_err();
            if let Err(error) = &chunk {
                tracing::error!(%error, "could not read a chunk while streaming a file");
            }
            // An error means the client hung up, or takes nothing any more.
            if sender.send_timeout(chunk, DOWNLOAD_PATIENCE).await.is_err() || failed {
                return;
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

/// How long a download waits for the client to take the next part.
const DOWNLOAD_PATIENCE: Duration = Duration::from_secs(5 * 60);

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
    Admin(admin): Admin,
    Path((repo, id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let (in_repo, deleted) = (repo.clone(), id.clone());
    blocking(state, move |store| store.delete_snapshot(&in_repo, &deleted)).await?;
    tracing::info!(repo, snapshot = id, "snapshot deleted by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

async fn settings(State(state): State<AppState>, _: Admin) -> Json<ServerSettings> {
    Json(state.store.settings())
}

async fn set_settings(
    State(state): State<AppState>,
    Admin(admin): Admin,
    Json(new): Json<ServerSettings>,
) -> Result<StatusCode, ApiError> {
    blocking(state, move |store| store.set_settings(new)).await?;
    tracing::info!(settings = ?new, "the settings were changed by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

async fn retention(
    State(state): State<AppState>,
    _: Admin,
) -> Result<Json<RetentionRules>, ApiError> {
    blocking(state, |store| store.retention()).await.map(Json)
}

/// Deletes nothing itself: the rules apply with the next daily run, which leaves
/// time to correct a mistake.
async fn set_retention(
    State(state): State<AppState>,
    Admin(admin): Admin,
    Json(rules): Json<RetentionRules>,
) -> Result<StatusCode, ApiError> {
    let new = rules.clone();
    blocking(state, move |store| store.set_retention(&new)).await?;
    tracing::info!(?rules, "how many snapshots to keep was set by {admin}");
    Ok(StatusCode::NO_CONTENT)
}

async fn preview_retention(
    State(state): State<AppState>,
    _: Admin,
    Json(rules): Json<RetentionRules>,
) -> Result<Json<RetentionPreview>, ApiError> {
    let (due, snapshots) = blocking(state, move |store| store.due(&rules)).await?;
    Ok(Json(RetentionPreview { due: due.len() as u64, snapshots }))
}

async fn collect_garbage(
    State(state): State<AppState>,
    Admin(admin): Admin,
) -> Result<Json<GcReport>, ApiError> {
    let report = blocking(state, |store| store.collect_garbage()).await?;
    tracing::info!(
        removed = report.removed_objects,
        freed_bytes = report.freed_bytes,
        "garbage collection by {admin} finished"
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
    off_thread(move || operation(&store)).await?.map_err(ApiError::from)
}

async fn off_thread<T: Send + 'static>(
    operation: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(operation).await.map_err(|error| {
        tracing::error!(%error, "background task panicked");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
    })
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
            error @ StoreError::Damaged(_) => ApiError(StatusCode::GONE, error.to_string()),
            StoreError::DamagedList { ref id, ref reason } => {
                tracing::error!(snapshot = id, reason, "a list of files is damaged");
                ApiError(StatusCode::GONE, error.to_string())
            }
            StoreError::Io { ref source, .. }
                if matches!(
                    source.kind(),
                    std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
                ) =>
            {
                tracing::error!(%error, "the disk is full");
                ApiError(StatusCode::INSUFFICIENT_STORAGE, "the server's disk is full".into())
            }
            // Internal failures are logged in full but reported briefly: the
            // client cannot act on a server path or errno.
            other => {
                tracing::error!(error = %other, "storage error");
                ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal storage error".into())
            }
        }
    }
}

impl From<MailError> for ApiError {
    fn from(error: MailError) -> Self {
        let status = match &error {
            MailError::Invalid(_) => StatusCode::BAD_REQUEST,
            MailError::NotSet => StatusCode::NOT_FOUND,
            MailError::NotSent(_) => StatusCode::BAD_GATEWAY,
            MailError::Io { .. } => {
                tracing::error!(%error, "could not use the mail settings");
                let message = "the server cannot use its mail settings".into();
                return ApiError(StatusCode::INTERNAL_SERVER_ERROR, message);
            }
        };
        ApiError(status, error.to_string())
    }
}

impl From<CredentialError> for ApiError {
    fn from(error: CredentialError) -> Self {
        let status = match &error {
            CredentialError::Invalid(_) => StatusCode::BAD_REQUEST,
            CredentialError::Exists(_) | CredentialError::AlreadySetUp => StatusCode::CONFLICT,
            CredentialError::NotFound(_) => StatusCode::NOT_FOUND,
            CredentialError::Io { .. } => {
                tracing::error!(%error, "could not change the credentials");
                return ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into());
            }
        };
        ApiError(status, error.to_string())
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

    #[test]
    fn machines_are_late_after_the_days_that_were_chosen() {
        let time = |text: &str| text.parse::<jiff::Timestamp>().unwrap();
        let client = |late_after_days, created_at: &str| ClientInfo {
            name: "laptop".into(),
            repo: "laptop".into(),
            owner: None,
            created_at: created_at.into(),
            last_seen: None,
            last_backup: None,
            late_after_days,
            late: false,
        };
        let now = time("2026-12-29T12:00:00Z");
        let old = client(2, "2026-01-01T00:00:00Z");
        assert!(!is_late(&old, Some(time("2026-12-27T12:00:00Z")), now));
        assert!(is_late(&old, Some(time("2026-12-27T11:59:59Z")), now));
        assert!(is_late(&old, None, now), "never backed up");
        assert!(!is_late(&old, Some(time("2027-01-01T00:00:00Z")), now), "the clock was set back");

        let weekly = client(8, "2026-01-01T00:00:00Z");
        assert!(!is_late(&weekly, Some(time("2026-12-22T12:00:00Z")), now));
        let by_hand = client(0, "2026-01-01T00:00:00Z");
        assert!(!is_late(&by_hand, None, now));

        // New ones, and those registered again after a long time.
        let new = client(2, "2026-12-28T12:00:00Z");
        assert!(!is_late(&new, None, now));
        assert!(!is_late(&new, Some(time("2026-03-01T00:00:00Z")), now));
        assert!(is_late(&client(2, "not a time"), None, now), "rather once too often");
    }
}

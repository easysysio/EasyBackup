//! Running the router on a socket, with or without TLS.

use std::future::Future;
use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use axum::Router;

use crate::tls::ServerTls;

/// How long uploads in progress get to finish once a shutdown is requested.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(30);

/// How long a new connection may take to say what it wants. Without a limit,
/// anybody could use up all connections by opening them and doing nothing.
const FIRST_REQUEST: Duration = Duration::from_secs(30);

/// How long an open connection may be idle. Clients keep theirs for less.
const IDLE: Duration = Duration::from_secs(120);

/// Serves `app` on `listener` until `shutdown` resolves.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    tls: Option<&ServerTls>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    let handle = axum_server::Handle::new();
    let trigger = handle.clone();
    tokio::spawn(async move {
        shutdown.await;
        trigger.graceful_shutdown(Some(SHUTDOWN_GRACE));
    });

    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    match tls {
        Some(tls) => {
            let config = axum_server::tls_rustls::RustlsConfig::from_config(tls.config.clone());
            let mut server = axum_server::from_tcp_rustls(listener, config)?
                .handle(handle)
                .first_request_timeout(FIRST_REQUEST);
            server.http_builder().http1().header_read_timeout(IDLE);
            server.serve(service).await
        }
        None => {
            let mut server = axum_server::from_tcp(listener)?
                .handle(handle)
                .first_request_timeout(FIRST_REQUEST);
            server.http_builder().http1().header_read_timeout(IDLE);
            server.serve(service).await
        }
    }
}

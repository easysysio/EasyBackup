//! Letting clients that are still sending learn why they were refused.
//!
//! A request can be refused on its headers alone: a revoked token, somebody
//! else's repository. Answering without reading the rest makes the connection
//! close while the client is still sending, and the client then reports a
//! broken connection, and tries again, instead of showing the answer. So what
//! is left of a refused request is read and thrown away first.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::Response;
use http_body::Frame;
use tokio::sync::oneshot;

/// How long a refused client gets to finish sending.
const PATIENCE: Duration = Duration::from_secs(30);

/// Middleware that reads up to `limit` bytes of what a refused request had
/// left. Beyond that, closing the connection is the lesser evil.
pub async fn hear_out(State(limit): State<usize>, request: Request, next: Next) -> Response {
    // A client that asked first whether to send is not sending yet.
    if request.body().is_end_stream() || request.headers().contains_key(header::EXPECT) {
        return next.run(request).await;
    }

    let (give_back, mut unread) = oneshot::channel();
    let request =
        request.map(|body| Body::new(OnLoan { body, give_back: Some(give_back), failed: false }));
    let response = next.run(request).await;

    let status = response.status();
    if (status.is_client_error() || status.is_server_error())
        && let Ok(body) = unread.try_recv()
    {
        let _ = tokio::time::timeout(PATIENCE, discard(body, limit)).await;
    }
    response
}

async fn discard(mut body: Body, limit: usize) {
    let mut read = 0;
    while read <= limit {
        match std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
            Some(Ok(frame)) => read += frame.data_ref().map_or(0, Bytes::len),
            Some(Err(_)) | None => return,
        }
    }
}

/// A request body that comes back, with whatever was not read of it, once the
/// handler is done with it.
struct OnLoan {
    body: Body,
    give_back: Option<oneshot::Sender<Body>>,
    failed: bool,
}

impl HttpBody for OnLoan {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        self.failed |= matches!(frame, Poll::Ready(Some(Err(_))));
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

impl Drop for OnLoan {
    fn drop(&mut self) {
        if self.failed || self.body.is_end_stream() {
            return;
        }
        if let Some(give_back) = self.give_back.take() {
            let _ = give_back.send(std::mem::take(&mut self.body));
        }
    }
}

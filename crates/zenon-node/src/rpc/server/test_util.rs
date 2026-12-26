//! Test helpers adapting closures to [`crate::rpc::transport::conn::Router`] routes and wrapping
//! the transport's HTTP/WebSocket clients.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::rpc::transport::client::{self, ClientResponse};
use crate::rpc::transport::conn::{serve, Handler};
use crate::rpc::transport::http::{BoxFuture, HeaderMap, Request, Response};
use crate::rpc::transport::ws::{self, Message, WebSocket, WebSocketUpgrade, WsError};

/// Route for any method (`axum::routing::any`); the closure receives the whole request.
pub(crate) fn any<F>(f: F) -> F {
    f
}

/// Route ignoring the request (`axum` handlers without extractors).
pub(crate) fn no_args<F, Fut>(f: F) -> impl Fn(Request) -> Fut + Send + Sync + 'static
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    move |_req: Request| f()
}

/// Route receiving only the body bytes (`axum::body::Bytes` extractor).
pub(crate) fn body_handler<F, Fut>(f: F) -> impl Fn(Request) -> Fut + Send + Sync + 'static
where
    F: Fn(Vec<u8>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    move |req: Request| f(req.into_body().into_bytes())
}

/// Route performing a WebSocket handshake check, then calling `f` with the validated upgrade
/// and the request headers (`WebSocketUpgrade` + `HeaderMap` extractors).
pub(crate) fn ws_handler<F, Fut>(
    f: F,
) -> impl Fn(Request) -> BoxFuture<'static, Response> + Send + Sync + 'static
where
    F: Fn(WebSocketUpgrade, HeaderMap) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    let f = Arc::new(f);
    move |req: Request| {
        let f = Arc::clone(&f);
        Box::pin(async move {
            match WebSocketUpgrade::from_request(&req) {
                Ok(upgrade) => f(upgrade, req.headers().clone()).await,
                Err(rejection) => rejection,
            }
        })
    }
}

/// Serves any connection [`Handler`] on an ephemeral localhost port.
pub(crate) async fn spawn_handler<H: Handler>(handler: H) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = serve(listener, handler).await;
    });
    (addr, task)
}

/// Reads one HTTP response from `stream` until `Content-Length` bytes of body arrived (or EOF)
/// and returns `(status, raw head, body)`.
pub(crate) async fn read_raw_response(
    stream: &mut tokio::net::TcpStream,
    timeout: Duration,
) -> (u16, String, Vec<u8>) {
    use tokio::io::AsyncReadExt as _;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4) {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let len = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if buf.len() >= end + len {
                let status = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(0);
                return (status, head, buf[end..end + len].to_vec());
            }
        }
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .expect("read response timeout")
            .expect("read response");
        if n == 0 {
            panic!(
                "connection closed before a full response: {:?}",
                String::from_utf8_lossy(&buf)
            );
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// `POST`s `body` to `url` with `content-type: application/json` plus `headers`.
pub(crate) async fn http_post(
    url: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Option<Duration>,
) -> Result<ClientResponse, client::ClientError> {
    let mut hdrs: Vec<(String, String)> =
        vec![("content-type".to_owned(), "application/json".to_owned())];
    hdrs.extend(
        headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    client::request("POST", url, &hdrs, body, timeout, usize::MAX, usize::MAX).await
}

/// Dials a WebSocket endpoint with extra handshake headers.
pub(crate) async fn ws_connect_with(
    url: &str,
    headers: &[(&str, &str)],
) -> Result<WebSocket, WsError> {
    let hdrs: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    ws::connect(url, &hdrs, 64 * 1024 * 1024).await
}

/// Dials a WebSocket endpoint, panicking on failure.
pub(crate) async fn ws_connect(url: &str) -> WebSocket {
    ws_connect_with(url, &[]).await.expect("websocket dial")
}

/// Reads the next text message (skipping pings/pongs), panicking on anything else.
pub(crate) async fn ws_recv_text(ws: &mut WebSocket) -> String {
    loop {
        match ws.recv().await {
            Some(Ok(Message::Text(t))) => return String::from_utf8(t).unwrap(),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            other => panic!("expected websocket text message, got {other:?}"),
        }
    }
}

/// The only slot of a fresh semaphore, for a call handed to a handler directly.
pub(crate) async fn call_slot() -> tokio::sync::OwnedSemaphorePermit {
    Arc::new(tokio::sync::Semaphore::new(1))
        .acquire_owned()
        .await
        .unwrap()
}

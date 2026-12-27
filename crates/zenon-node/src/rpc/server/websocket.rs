//! JSON-RPC 2.0 over WebSocket: the server's handshake and connection, as go-zenon-v1 has them
//! (`internal/rpc/ws.go`), and the client's.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, Instant, MissedTickBehavior};
use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::base64::encode_base64;
use zenon_common::sync::Mutex as SyncMutex;

use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::http::http_error;
use crate::rpc::server::json::DEFAULT_WRITE_TIMEOUT;
use crate::rpc::server::server::Server;
use crate::rpc::server::types::{CodecOption, CodecReadError, JsonWriter, ServerCodec};
use crate::rpc::server::ws_origin::WsOriginValidator;
use crate::rpc::transport::conn::RequestHead;
use crate::rpc::transport::http::{Method, Response, StatusCode};
use crate::rpc::transport::url::parse_url;
use crate::rpc::transport::ws::{
    connect as ws_connect, CloseFrame, Message, Role, WebSocket, WebSocketUpgrade, WsReader,
    WsWriter, CLOSE_GOING_AWAY, CLOSE_NORMAL,
};
use crate::BoxFuture;

/// Maximum incoming WebSocket message size (15 MiB).
pub const WS_MESSAGE_SIZE_LIMIT: usize = 15 * 1024 * 1024;
/// Interval between WebSocket ping frames.
pub const WS_PING_INTERVAL: Duration = Duration::from_secs(60);
/// How long the end of a connection waits for the client to take the last frames, each.
pub const WS_CLOSE_WRITE_TIMEOUT: Duration = Duration::from_millis(200);

/// Answers a request to a WebSocket listener from its head, in the order of go-zenon-v1
/// `WSServer.handleUpgrade`.
pub fn answer_websocket_request(
    server: &Arc<Server>,
    origins: &WsOriginValidator,
    head: &RequestHead<'_>,
    remote_addr: String,
) -> Response {
    if !matches!(head.uri.path(), "/" | "") {
        return Response::with_status(StatusCode::OK);
    }
    if *head.method != Method::GET {
        return http_error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    if !origins.check_headers(head.headers) {
        return http_error(StatusCode::FORBIDDEN, "origin not allowed");
    }
    let upgrade = match WebSocketUpgrade::from_headers(head.headers) {
        Ok(upgrade) => upgrade.max_message_size(WS_MESSAGE_SIZE_LIMIT),
        Err(reason) => return http_error(StatusCode::BAD_REQUEST, reason),
    };
    let server = Arc::clone(server);
    upgrade.on_upgrade(move |socket| async move {
        let codec = WebsocketCodec::new(socket, remote_addr);
        server
            .serve_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>, CodecOption(0))
            .await;
        codec.ended().await;
    })
}

/// Prepares client WebSocket URL and headers (extracting `Origin` and URL userinfo Basic Auth).
pub fn ws_client_headers(
    endpoint: &str,
    origin: &str,
) -> Result<(String, Vec<(String, String)>), RpcCallError> {
    let parsed = parse_url(endpoint).map_err(|e| RpcCallError::Transport(e.to_string()))?;
    let mut headers = Vec::new();
    if !origin.is_empty() {
        headers.push(("origin".to_owned(), origin.to_owned()));
    }
    if parsed.has_userinfo() {
        let userinfo = match parsed.password {
            Some(ref pass) => format!("{}:{pass}", parsed.username),
            None => parsed.username.clone(),
        };
        let b64 = encode_base64(userinfo.as_bytes());
        headers.push(("authorization".to_owned(), format!("Basic {b64}")));
    }
    Ok((parsed.without_userinfo(), headers))
}

/// `ServerCodec` over an RFC 6455 WebSocket (server- or client-side) that pings its peer.
pub struct WebsocketCodec {
    remote: String,
    rx: AsyncMutex<WsReader>,
    tx: Arc<AsyncMutex<WsWriter>>,
    close_token: CancellationToken,
    conn_closed: AtomicBool,
    fail_err: SyncMutex<Option<RpcCallError>>,
    /// The code that `close` gives the peer; `None` once there is nobody left to tell.
    close_code: SyncMutex<Option<u16>>,
    ping_task: SyncMutex<Option<JoinHandle<()>>>,
    close_task: SyncMutex<Option<JoinHandle<()>>>,
}

impl WebsocketCodec {
    /// Wraps an established WebSocket and starts its ping loop.
    pub fn new(ws: WebSocket, remote: String) -> Arc<Self> {
        let going = match ws.role() {
            Role::Server => CLOSE_GOING_AWAY,
            Role::Client => CLOSE_NORMAL,
        };
        let (sink, stream) = ws.split();
        let codec = Arc::new(Self {
            remote,
            rx: AsyncMutex::new(stream),
            tx: Arc::new(AsyncMutex::new(sink)),
            close_token: CancellationToken::new(),
            conn_closed: AtomicBool::new(false),
            fail_err: SyncMutex::new(None),
            close_code: SyncMutex::new(Some(going)),
            ping_task: SyncMutex::new(None),
            close_task: SyncMutex::new(None),
        });

        let weak = Arc::downgrade(&codec);
        let first = Instant::now() + WS_PING_INTERVAL;
        let ping_task = tokio::spawn(async move {
            // Whether or not anything else is sent.
            let mut ticker = interval_at(first, WS_PING_INTERVAL);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                let Some(codec) = weak.upgrade() else {
                    return;
                };
                if let Err(err) = codec.send(Message::Ping(Vec::new())).await {
                    return codec.abort(err);
                }
            }
        });
        *codec.ping_task.lock() = Some(ping_task);
        codec
    }

    /// Dials `endpoint` (`ws://`), sending `origin` and URL userinfo as Basic auth.
    pub async fn connect(endpoint: &str, origin: &str) -> Result<Arc<Self>, RpcCallError> {
        let (clean_url, extra_headers) = ws_client_headers(endpoint, origin)?;
        let ws = ws_connect(&clean_url, &extra_headers, WS_MESSAGE_SIZE_LIMIT)
            .await
            .map_err(|e| RpcCallError::Transport(e.to_string()))?;
        Ok(Self::new(ws, clean_url))
    }

    /// Resolves once a closed connection has said its last.
    async fn ended(&self) {
        let task = self.close_task.lock().take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    fn failed(&self) -> Option<RpcCallError> {
        self.fail_err.lock().clone()
    }

    /// Writes one frame. The time that the peer has to take it starts when its turn comes.
    async fn send(&self, msg: Message) -> Result<(), RpcCallError> {
        let mut sink = self.tx.lock().await;
        match tokio::time::timeout(DEFAULT_WRITE_TIMEOUT, sink.send(msg)).await {
            Ok(sent) => sent.map_err(|e| RpcCallError::Transport(e.to_string())),
            Err(_) => Err(RpcCallError::Transport("i/o timeout".to_owned())),
        }
    }

    /// Ends the connection, after a close frame if `sink` may write one: that is not the case in
    /// the middle of another frame. Then whoever writes that is waited for, which is not long: they
    /// all give up when the connection ends, but for a last word (see [`Self::finish`]).
    fn close_with(&self, sink: Option<OwnedMutexGuard<WsWriter>>) {
        if self.conn_closed.swap(true, Ordering::AcqRel) {
            return;
        }
        // Before the others hear of it: whoever gives up then takes the code away.
        let code = sink.as_ref().and(*self.close_code.lock());
        self.close_token.cancel();
        if let Some(task) = self.ping_task.lock().take() {
            task.abort();
        }
        let tx = Arc::clone(&self.tx);
        *self.close_task.lock() = Some(tokio::spawn(async move {
            let mut sink = match sink {
                Some(sink) => sink,
                None => tx.lock_owned().await,
            };
            if let Some(code) = code {
                let reason = String::new();
                let bye = sink.send(Message::Close(Some(CloseFrame { code, reason })));
                let _ = tokio::time::timeout(WS_CLOSE_WRITE_TIMEOUT, bye).await;
            }
            sink.shutdown().await;
        }));
    }
}

impl JsonWriter for WebsocketCodec {
    fn write_json(
        &self,
        cancel: CancellationToken,
        timeout: Option<Duration>,
        encoded: Vec<u8>,
    ) -> BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async move {
            if let Some(err) = self.failed() {
                return Err(err);
            }
            let expired = async {
                match timeout {
                    Some(timeout) => tokio::time::sleep(timeout).await,
                    None => std::future::pending().await,
                }
            };
            let failed = |why: &str| Err(RpcCallError::Transport(why.to_owned()));
            let sent = tokio::select! {
                biased;
                () = self.close_token.cancelled() => failed("connection closed"),
                () = cancel.cancelled() => failed("context canceled"),
                sent = self.send(Message::Text(encoded)) => sent,
                () = expired => failed("i/o timeout"),
            };
            if let Err(ref err) = sent {
                self.abort(err.clone());
            }
            sent
        })
    }

    fn closed(&self) -> CancellationToken {
        self.close_token.clone()
    }

    fn remote_addr(&self) -> String {
        self.remote.clone()
    }

    /// Ends the connection without a word, as the peer does not take any.
    fn abort(&self, err: RpcCallError) {
        {
            let mut guard = self.fail_err.lock();
            if guard.is_some() {
                return;
            }
            *guard = Some(err);
        }
        *self.close_code.lock() = None;
        self.close();
    }
}

impl ServerCodec for WebsocketCodec {
    fn read_message(&self) -> BoxFuture<'_, Result<Vec<u8>, CodecReadError>> {
        Box::pin(async move {
            let read = async {
                let mut rx = self.rx.lock().await;
                loop {
                    let (close_code, err) = match rx.recv().await {
                        Some(Ok(Message::Text(data) | Message::Binary(data))) => return Ok(data),
                        Some(Ok(Message::Ping(payload))) => {
                            match self.send(Message::Pong(payload)).await {
                                Ok(()) => continue,
                                Err(err) => (None, CodecReadError::Io(err.to_string())),
                            }
                        }
                        Some(Ok(Message::Pong(_))) => continue,
                        Some(Ok(Message::Close(_))) => (Some(CLOSE_NORMAL), CodecReadError::Eof),
                        Some(Err(err)) => (err.close_code(), CodecReadError::Io(err.to_string())),
                        None => (None, CodecReadError::Eof),
                    };
                    *self.close_code.lock() = close_code;
                    return Err(err);
                }
            };
            tokio::select! {
                biased;
                () = self.close_token.cancelled() => Err(CodecReadError::Eof),
                message = read => message,
            }
        })
    }

    fn close(&self) {
        self.close_with(Arc::clone(&self.tx).try_lock_owned().ok());
    }

    fn finish(&self, last: Option<Vec<u8>>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            *self.close_code.lock() = Some(CLOSE_NORMAL);
            let Some(last) = last else {
                return self.close();
            };
            // The writer before this one may have been cut off in the middle of its frame.
            let mut sink = tokio::select! {
                biased;
                () = self.close_token.cancelled() => return,
                sink = Arc::clone(&self.tx).lock_owned() => sink,
            };
            let last = sink.send(Message::Text(last));
            let _ = tokio::time::timeout(WS_CLOSE_WRITE_TIMEOUT, last).await;
            self.close_with(Some(sink));
        })
    }
}

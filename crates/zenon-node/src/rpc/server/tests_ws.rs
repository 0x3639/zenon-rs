//! When a WebSocket connection is given up, and what the client still hears: the deadlines of
//! go-zenon-v1 (`internal/rpc/ws.go`) on a paused clock.

use std::future::Future;
use std::pin::pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::task::{Context, Wake, Waker};
use std::time::Duration;

use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::server::Server;
use crate::rpc::server::service::{RpcService, ServiceBuilder};
use crate::rpc::server::types::{CodecOption, JsonWriter, ServerCodec};
use crate::rpc::server::websocket::WebsocketCodec;
use crate::rpc::transport::ws::{encode_frame, Role, WebSocket};
use crate::rpc::transport::Upgraded;

const TEXT: u8 = 0x81;
const CLOSE: u8 = 0x88;
const PING: u8 = 0x89;
const PONG: u8 = 0x8a;

struct Texts;

impl RpcService for Texts {
    fn register(&self, builder: &mut ServiceBuilder) {
        builder.method_async("short", |_, _| async { Ok("ok") });
        builder.method_async("long", |_, _| async { Ok("x".repeat(10_000)) });
        // Takes no notice of its end.
        builder.method_async("endless", |_, _| std::future::pending::<Result<(), _>>());
    }
}

/// A connection of which `room` bytes are under way at most: the end of its client, and ours.
fn connection(room: usize) -> (DuplexStream, Arc<WebsocketCodec>) {
    let (io, ours) = duplex(room);
    let upgraded = Upgraded {
        io: Box::new(ours),
        read_buf: Vec::new(),
    };
    let socket = WebSocket::from_upgraded(upgraded, Role::Server, 1 << 20);
    (io, WebsocketCodec::new(socket, "peer".to_owned()))
}

/// A client of a served connection, of which `room` bytes are under way at most.
struct Peer {
    io: DuplexStream,
    server: Arc<Server>,
    serving: JoinHandle<()>,
    start: Instant,
}

impl Peer {
    fn connect(room: usize) -> Self {
        let server = Server::new();
        server.register_name("text", &Texts).unwrap();
        Self::connect_to(server, room)
    }

    fn connect_to(server: Arc<Server>, room: usize) -> Self {
        let (io, codec) = connection(room);
        let served = Arc::clone(&server);
        let serving = tokio::spawn(async move {
            let codec = codec as Arc<dyn ServerCodec>;
            served.serve_codec(codec, CodecOption(0)).await;
        });
        Self {
            io,
            server,
            serving,
            start: Instant::now(),
        }
    }

    async fn send(&mut self, opcode: u8, payload: &[u8]) {
        let frame = encode_frame(opcode & 0x0f, payload, Some([1, 2, 3, 4]));
        self.io.write_all(&frame).await.unwrap();
    }

    async fn call(&mut self, id: u32, method: &str) {
        let call = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"text.{method}"}}"#);
        self.send(TEXT, call.as_bytes()).await;
    }

    /// The next frame of the server and the seconds that have passed. `None` at the end.
    async fn frame(&mut self) -> Option<(u8, Vec<u8>, u64)> {
        let first = self.io.read_u8().await.ok()?;
        let len = match self.io.read_u8().await.unwrap() {
            126 => usize::from(self.io.read_u16().await.unwrap()),
            len => usize::from(len),
        };
        let mut payload = vec![0; len];
        self.io.read_exact(&mut payload).await.unwrap();
        Some((first, payload, self.seconds()))
    }

    fn seconds(&self) -> u64 {
        self.start.elapsed().as_secs()
    }

    async fn at(&self, seconds: u64) {
        tokio::time::sleep_until(self.start + Duration::from_secs(seconds)).await;
    }

    /// Reads up to the end of the connection. No frame may start on the way.
    async fn rest(&mut self) -> Vec<u8> {
        let mut rest = Vec::new();
        self.io.read_to_end(&mut rest).await.unwrap();
        rest
    }
}

fn reply(id: u32, result: &str) -> Vec<u8> {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":"{result}"}}"#).into_bytes()
}

#[tokio::test(start_paused = true)]
async fn a_silent_client_is_pinged_every_minute_and_dropped_after_135_seconds() {
    let mut peer = Peer::connect(1 << 16);
    assert_eq!(peer.frame().await, Some((PING, vec![], 60)));
    assert_eq!(peer.frame().await, Some((PING, vec![], 120)));
    assert_eq!(peer.frame().await, None, "nobody is there to be told");
    assert_eq!(peer.seconds(), 135);
    peer.serving.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn whatever_the_client_sends_keeps_the_connection_and_leaves_the_pings_alone() {
    let mut peer = Peer::connect(1 << 16);
    peer.at(50).await;
    peer.call(1, "short").await;
    assert_eq!(peer.frame().await, Some((TEXT, reply(1, "ok"), 50)));
    for minute in 1..=5 {
        assert_eq!(peer.frame().await, Some((PING, vec![], minute * 60)));
        peer.send(PONG, b"").await;
    }
    // 135 seconds after the last pong.
    assert_eq!(peer.frame().await, Some((PING, vec![], 360)));
    assert_eq!(peer.frame().await, Some((PING, vec![], 420)));
    assert_eq!(peer.frame().await, None);
    assert_eq!(peer.seconds(), 435);
}

#[tokio::test(start_paused = true)]
async fn a_frame_that_does_not_go_on_ends_the_connection_after_30_seconds() {
    // The head of a frame of 15 MiB, without its mask or with it.
    let head = [TEXT, 0xff, 0, 0, 0, 0, 0, 0x0f, 0, 0, 1, 2, 3, 4];
    for sent in [2, 10, 14] {
        let mut peer = Peer::connect(1 << 16);
        peer.at(20).await;
        peer.io.write_all(&head[..sent]).await.unwrap();
        assert_eq!(peer.frame().await, None, "{sent} bytes");
        assert_eq!(peer.seconds(), 50, "{sent} bytes");
        peer.serving.await.unwrap();
    }
    // Drops that keep coming do not stretch it.
    let mut peer = Peer::connect(1 << 16);
    peer.io.write_all(&head).await.unwrap();
    for second in 1..30 {
        peer.at(second).await;
        peer.io.write_all(b"x").await.unwrap();
    }
    assert_eq!(peer.frame().await, None);
    assert_eq!(peer.seconds(), 30);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_takes_nothing_is_given_up_after_10_seconds() {
    let mut peer = Peer::connect(64);
    peer.call(1, "long").await;
    (&mut peer.serving).await.unwrap();
    assert_eq!(peer.seconds(), 10);
    // The connection ends within the reply: a close frame would be read as a part of it.
    assert_eq!(peer.rest().await.len(), 64);

    let mut peer = Peer::connect(1);
    (&mut peer.serving).await.unwrap();
    assert_eq!(peer.seconds(), 70, "the first ping finds no room");
    assert_eq!(peer.rest().await, [PING]);
}

#[tokio::test(start_paused = true)]
async fn a_message_has_10_seconds_from_its_turn() {
    let mut peer = Peer::connect(64);
    peer.call(1, "long").await;
    peer.at(1).await;
    peer.send(PING, b"p").await;
    // The pong waits longer for the reply than it may take itself.
    peer.at(8).await;
    let mut head = vec![0; 4000];
    peer.io.read_exact(&mut head).await.unwrap();
    peer.at(9).await;
    let mut tail = vec![0; 10_000 + reply(1, "").len() + 4 - head.len()];
    peer.io.read_exact(&mut tail).await.unwrap();
    assert!(tail.ends_with(b"x\"}"));
    peer.at(12).await;
    assert_eq!(peer.frame().await, Some((PONG, b"p".to_vec(), 12)));
    peer.call(2, "short").await;
    assert_eq!(peer.frame().await, Some((TEXT, reply(2, "ok"), 12)));
}

#[tokio::test(start_paused = true)]
async fn stopping_does_not_wait_for_a_client_that_takes_nothing() {
    // A close frame does not fit in.
    let mut peer = Peer::connect(1);
    peer.server.stop();
    (&mut peer.serving).await.unwrap();
    tokio::time::sleep(Duration::from_millis(201)).await;
    assert_eq!(peer.rest().await, [CLOSE]);

    // It would land in the middle of a reply.
    let mut peer = Peer::connect(64);
    peer.call(1, "long").await;
    peer.at(1).await;
    peer.server.stop();
    (&mut peer.serving).await.unwrap();
    assert_eq!(peer.seconds(), 1);
    assert_eq!(peer.rest().await.len(), 64);
}

/// A reply that gives up because the connection ends takes nothing away from its last frame.
#[tokio::test]
async fn a_reply_that_a_stop_ends_does_not_keep_back_the_close_frame() {
    /// Gives up as soon as it hears of the end, which is before `close` goes on.
    struct Reply(Arc<WebsocketCodec>);
    impl Wake for Reply {
        fn wake(self: Arc<Self>) {
            self.0
                .abort(RpcCallError::Transport("connection closed".into()));
        }
    }
    let (mut io, codec) = connection(1 << 10);
    let closed = codec.closed();
    let mut closed = pin!(closed.cancelled());
    let waker = Waker::from(Arc::new(Reply(Arc::clone(&codec))));
    let waits = closed.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(waits.is_pending());

    codec.close();
    let mut said = Vec::new();
    io.read_to_end(&mut said).await.unwrap();
    assert_eq!(
        said,
        encode_frame(CLOSE & 0x0f, &1001u16.to_be_bytes(), None)
    );
}

/// go-zenon-v1 `wsConn.closeWithCode` closes the socket whether or not somebody writes. A call that
/// goes on must not keep it open either.
#[tokio::test(start_paused = true)]
async fn a_stop_in_the_middle_of_a_reply_ends_the_connection_although_a_call_goes_on() {
    let mut peer = Peer::connect(64);
    peer.call(1, "endless").await;
    peer.call(2, "long").await;
    peer.at(1).await;
    peer.server.stop();
    // The time that a stop gives the connection is up.
    peer.serving.abort();
    let rest = tokio::time::timeout(Duration::from_secs(1), peer.rest()).await;
    assert_eq!(rest.expect("the end of the connection").len(), 64);

    // Somebody writes the last word to a client that has sent something else than JSON. It has its
    // time for that.
    let mut peer = Peer::connect(1);
    peer.call(1, "endless").await;
    peer.send(TEXT, b"xxx").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    peer.server.stop();
    peer.serving.abort();
    let rest = tokio::time::timeout(Duration::from_secs(1), peer.rest()).await;
    let rest = rest.expect("the end of the connection");
    assert!(rest.starts_with(&[TEXT]) && rest.ends_with(b"looking for beginning of value\"}}"));
}

/// go-zenon-v1 `wsConn.writeErrorAndClose` writes nothing after `closeWithCode`. The last word would
/// stand in the middle of the reply that the stop has cut off.
#[tokio::test(start_paused = true)]
async fn a_stop_in_the_middle_of_a_reply_keeps_back_the_parse_error_behind_it() {
    // Both would be possible at the same time, so that one try says little.
    for _ in 0..20 {
        let mut peer = Peer::connect(64);
        peer.call(1, "long").await;
        peer.at(1).await;
        peer.send(TEXT, b"xxx").await;
        peer.at(2).await;
        peer.server.stop();
        let rest = tokio::time::timeout(Duration::from_secs(1), peer.rest()).await;
        assert_eq!(rest.expect("the end of the connection").len(), 64);
    }
}

#[tokio::test(start_paused = true)]
async fn a_parse_error_behind_a_reply_that_is_not_taken_waits_for_its_turn() {
    let mut peer = Peer::connect(64);
    peer.call(1, "long").await;
    peer.at(1).await;
    peer.send(TEXT, b"xxx").await;
    peer.at(5).await;
    let (first, long, _) = peer.frame().await.unwrap();
    assert_eq!((first, long.len()), (TEXT, reply(1, "").len() + 10_000));
    let (first, error, _) = peer.frame().await.unwrap();
    assert_eq!(first, TEXT);
    assert!(error.starts_with(br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"#));
    let bye = Some((CLOSE, 1000u16.to_be_bytes().to_vec(), 5));
    assert_eq!(peer.frame().await, bye);
    assert_eq!(peer.frame().await, None);
}

#[tokio::test(start_paused = true)]
async fn replies_that_are_not_taken_do_not_keep_others_from_calling() {
    let server = Server::new();
    server.register_name("text", &Texts).unwrap();
    server.set_max_concurrent_ws_requests(1);
    let mut slow = Peer::connect_to(Arc::clone(&server), 1 << 12);
    let mut other = Peer::connect_to(Arc::clone(&server), 1 << 16);
    for id in 0..300 {
        slow.call(id, "long").await;
    }
    slow.at(5).await;
    // Room for 256 replies. The call after those has not been looked at.
    let ran = |server: &Server| server.metrics().requests.load(Ordering::Relaxed);
    assert_eq!((ran(&server), server.ws_requests_in_flight()), (256, 0));
    other.call(1, "short").await;
    assert_eq!(other.frame().await, Some((TEXT, reply(1, "ok"), 5)));

    // All are answered, in their order, as soon as the client reads.
    for id in 0..300 {
        let (_, long, seconds) = slow.frame().await.unwrap();
        assert_eq!((long, seconds), (reply(id, &"x".repeat(10_000)), 5));
    }
    assert_eq!(ran(&server), 301);
}

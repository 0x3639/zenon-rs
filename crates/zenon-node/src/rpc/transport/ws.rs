//! RFC 6455 WebSocket framing, server handshake ([`WebSocketUpgrade`]) and client
//! ([`connect`]).
//!
//! Frames are read and refused as go-zenon-v1 does (`internal/rpc/ws.go`): zero RSV bits, masking
//! by the client only, whole control frames of `<= 125` bytes, the message size limit (`1009`),
//! then continuation sequencing and known data opcodes. Text need not be UTF-8, and what a close
//! frame says does not matter. Writers never fragment; client writers mask every frame.
//! `testdata/vectors/rpc_v1_ws.json` pins what a client sees.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use zenon_common::encoding::base64::encode_base64;
use zenon_common::rand::WyRand;

use super::client::read_response_head;
use super::http::{header, BoxFuture, HeaderMap, Response, StatusCode};
use super::letter_case::equal_fold;
use super::read_ahead::ReadAhead;
use super::sha1::sha1;
use super::url::{parse_url, Scheme};
use super::{BoxedIo, Upgraded};

/// RFC 6455 §1.3 handshake GUID.
pub const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub const CLOSE_NORMAL: u16 = 1000;
pub const CLOSE_GOING_AWAY: u16 = 1001;
pub const CLOSE_PROTOCOL_ERROR: u16 = 1002;
pub const CLOSE_MESSAGE_TOO_BIG: u16 = 1009;

/// How long a server waits for the next frame: two ping intervals and some grace. A client that is
/// still there answers a ping in that time.
pub const IDLE_READ_TIMEOUT: Duration = Duration::from_secs(135);
/// How long a client may take to send the rest of a frame.
pub const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Memory given to a payload before any of it has arrived. It grows with what does arrive.
const INITIAL_PAYLOAD_BYTES: usize = 64 * 1024;

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// `Sec-WebSocket-Accept` for a client `Sec-WebSocket-Key`.
#[must_use]
pub fn accept_key(key: &[u8]) -> String {
    encode_base64(&sha1(&[key, WS_GUID.as_bytes()].concat()))
}

/// Which side of the connection this endpoint is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Server,
    Client,
}

/// Close frame payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseFrame {
    pub code: u16,
    pub reason: String,
}

/// One WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Not necessarily UTF-8.
    Text(Vec<u8>),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<CloseFrame>),
}

/// WebSocket read/handshake error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsError {
    /// Peer violated the protocol; `code` is the close code to answer with.
    Protocol {
        code: u16,
        reason: String,
    },
    Io(String),
    Handshake(String),
    /// The server answered the handshake with a non-`101` HTTP status.
    Status(u16),
    ConnectionClosed,
}

impl WsError {
    fn protocol(code: u16, reason: &str) -> Self {
        Self::Protocol {
            code,
            reason: reason.to_owned(),
        }
    }

    /// Close code to send back for this error, if any.
    #[must_use]
    pub fn close_code(&self) -> Option<u16> {
        match self {
            Self::Protocol { code, .. } => Some(*code),
            _ => None,
        }
    }
}

impl fmt::Display for WsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol { code, reason } => write!(f, "websocket: close {code} {reason}"),
            Self::Io(e) => write!(f, "websocket: {e}"),
            Self::Handshake(e) => write!(f, "websocket: bad handshake: {e}"),
            Self::Status(code) => write!(f, "websocket: bad handshake: HTTP status {code}"),
            Self::ConnectionClosed => f.write_str("websocket: connection closed"),
        }
    }
}

impl std::error::Error for WsError {}

/// Reading half of a WebSocket.
pub struct WsReader {
    io: ReadHalf<BoxedIo>,
    pending: ReadAhead,
    role: Role,
    max_message_size: usize,
    /// Partially assembled fragmented message (kept across interleaved control frames).
    assembling: Option<(u8, Vec<u8>)>,
}

/// Writing half of a WebSocket.
pub struct WsWriter {
    io: WriteHalf<BoxedIo>,
    role: Role,
    rng: WyRand,
}

/// A WebSocket over an upgraded connection.
pub struct WebSocket {
    reader: WsReader,
    writer: WsWriter,
}

impl WebSocket {
    /// Wraps an upgraded connection (`read_buf` bytes are consumed first).
    #[must_use]
    pub fn from_upgraded(up: Upgraded, role: Role, max_message_size: usize) -> Self {
        let (rd, wr) = tokio::io::split(up.io);
        Self {
            reader: WsReader {
                io: rd,
                pending: up.read_buf.into(),
                role,
                max_message_size,
                assembling: None,
            },
            writer: WsWriter {
                io: wr,
                role,
                rng: WyRand::from_entropy(),
            },
        }
    }

    #[must_use]
    pub fn role(&self) -> Role {
        self.writer.role
    }

    /// Splits into independently usable writer and reader halves.
    #[must_use]
    pub fn split(self) -> (WsWriter, WsReader) {
        (self.writer, self.reader)
    }

    pub async fn send(&mut self, msg: Message) -> Result<(), WsError> {
        self.writer.send(msg).await
    }

    pub async fn recv(&mut self) -> Option<Result<Message, WsError>> {
        self.reader.recv().await
    }
}

struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

impl WsReader {
    async fn read_exact(&mut self, out: &mut [u8]) -> Result<(), WsError> {
        let pending = self.pending.unread();
        let from_pending = out.len().min(pending.len());
        out[..from_pending].copy_from_slice(&pending[..from_pending]);
        self.pending.consume(from_pending);
        if from_pending < out.len() {
            self.io
                .read_exact(&mut out[from_pending..])
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::UnexpectedEof {
                        WsError::ConnectionClosed
                    } else {
                        WsError::Io(e.to_string())
                    }
                })?;
        }
        Ok(())
    }

    /// Waits at most `limit` if this is the server.
    async fn within<T>(
        role: Role,
        limit: Duration,
        read: impl Future<Output = Result<T, WsError>>,
    ) -> Result<T, WsError> {
        match role {
            Role::Client => read.await,
            Role::Server => tokio::time::timeout(limit, read)
                .await
                .unwrap_or_else(|_| Err(WsError::Io("i/o timeout".to_owned()))),
        }
    }

    async fn read_frame(&mut self) -> Result<Frame, WsError> {
        let role = self.role;
        let mut head = [0u8; 2];
        Self::within(role, IDLE_READ_TIMEOUT, self.read_exact(&mut head)).await?;
        Self::within(role, FRAME_READ_TIMEOUT, self.read_frame_after(head)).await
    }

    /// Reads the rest of the frame that begins with `head`.
    async fn read_frame_after(&mut self, head: [u8; 2]) -> Result<Frame, WsError> {
        let violation = |reason| Err(WsError::protocol(CLOSE_PROTOCOL_ERROR, reason));
        let fin = head[0] & 0x80 != 0;
        let opcode = head[0] & 0x0f;
        let masked = head[1] & 0x80 != 0;
        if head[0] & 0x70 != 0 {
            return violation("reserved bits set");
        }
        match self.role {
            Role::Server if !masked => return violation("client frame is not masked"),
            Role::Client if masked => return violation("server frame is masked"),
            _ => {}
        }
        let mut len = u64::from(head[1] & 0x7f);
        if len == 126 {
            let mut ext = [0u8; 2];
            self.read_exact(&mut ext).await?;
            len = u64::from(u16::from_be_bytes(ext));
        } else if len == 127 {
            let mut ext = [0u8; 8];
            self.read_exact(&mut ext).await?;
            len = u64::from_be_bytes(ext);
            if len >> 63 != 0 {
                return violation("invalid frame length");
            }
        }
        if opcode >= OP_CLOSE {
            if !fin || len > 125 {
                return violation("invalid control frame");
            }
        } else {
            let assembled = self.assembling.as_ref().map_or(0, |(_, data)| data.len());
            if len > self.max_message_size.saturating_sub(assembled) as u64 {
                return Err(WsError::protocol(CLOSE_MESSAGE_TOO_BIG, "message too big"));
            }
        }
        let mut mask = [0u8; 4];
        if masked {
            self.read_exact(&mut mask).await?;
        }
        let mut payload = self.read_payload(len as usize).await?;
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        Ok(Frame {
            fin,
            opcode,
            payload,
        })
    }

    /// Reads `len` bytes, taking memory for at most as many again as have arrived.
    async fn read_payload(&mut self, len: usize) -> Result<Vec<u8>, WsError> {
        let mut payload = Vec::new();
        while payload.len() < len {
            let read = payload.len();
            let next = len.min((2 * read).max(INITIAL_PAYLOAD_BYTES));
            payload.reserve_exact(next - read);
            payload.resize(next, 0);
            self.read_exact(&mut payload[read..]).await?;
        }
        Ok(payload)
    }

    /// Reads the next message; `None` on a clean end of stream before any frame byte.
    pub async fn recv(&mut self) -> Option<Result<Message, WsError>> {
        let violation = |reason| Some(Err(WsError::protocol(CLOSE_PROTOCOL_ERROR, reason)));
        loop {
            let Frame {
                fin,
                opcode,
                payload,
            } = match self.read_frame().await {
                Ok(frame) => frame,
                Err(WsError::ConnectionClosed) if self.assembling.is_none() => return None,
                Err(e) => return Some(Err(e)),
            };
            let (op, data) = match opcode {
                OP_PING => return Some(Ok(Message::Ping(payload))),
                OP_PONG => return Some(Ok(Message::Pong(payload))),
                OP_CLOSE => return Some(Ok(Message::Close(CloseFrame::parse(&payload)))),
                // Control frames without a meaning.
                0xB..=0xF => continue,
                OP_TEXT | OP_BINARY if self.assembling.is_some() => {
                    return violation("expected continuation frame");
                }
                OP_TEXT | OP_BINARY => (opcode, payload),
                OP_CONTINUATION => {
                    let Some((op, mut data)) = self.assembling.take() else {
                        return violation("unexpected continuation frame");
                    };
                    data.extend_from_slice(&payload);
                    (op, data)
                }
                _ => return violation("unknown opcode"),
            };
            if !fin {
                self.assembling = Some((op, data));
            } else if op == OP_TEXT {
                return Some(Ok(Message::Text(data)));
            } else {
                return Some(Ok(Message::Binary(data)));
            }
        }
    }
}

impl CloseFrame {
    /// `None` if the payload is too short for a code.
    fn parse(payload: &[u8]) -> Option<Self> {
        let (code, reason) = payload.split_first_chunk()?;
        Some(Self {
            code: u16::from_be_bytes(*code),
            reason: String::from_utf8_lossy(reason).into_owned(),
        })
    }
}

/// Encodes one unfragmented frame (masked with `mask` when given).
#[must_use]
pub fn encode_frame(opcode: u8, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    match payload.len() {
        n if n < 126 => out.push(mask_bit | n as u8),
        n if n <= usize::from(u16::MAX) => {
            out.push(mask_bit | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(mask_bit | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    match mask {
        Some(m) => {
            out.extend_from_slice(&m);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ m[i & 3]));
        }
        None => out.extend_from_slice(payload),
    }
    out
}

impl WsWriter {
    /// Writes one message as a single frame (`Close(None)` sends an empty close payload).
    pub async fn send(&mut self, msg: Message) -> Result<(), WsError> {
        let (opcode, payload) = match msg {
            Message::Text(t) => (OP_TEXT, t),
            Message::Binary(b) => (OP_BINARY, b),
            Message::Ping(p) => (OP_PING, p),
            Message::Pong(p) => (OP_PONG, p),
            Message::Close(None) => (OP_CLOSE, Vec::new()),
            Message::Close(Some(cf)) => {
                let mut p = cf.code.to_be_bytes().to_vec();
                p.extend_from_slice(cf.reason.as_bytes());
                p.truncate(125);
                (OP_CLOSE, p)
            }
        };
        let mask = match self.role {
            Role::Client => Some(self.rng.next_u32().to_be_bytes()),
            Role::Server => None,
        };
        let frame = encode_frame(opcode, &payload, mask);
        self.io
            .write_all(&frame)
            .await
            .map_err(|e| WsError::Io(e.to_string()))?;
        self.io
            .flush()
            .await
            .map_err(|e| WsError::Io(e.to_string()))
    }

    /// Writes raw bytes (tests use this to inject malformed frames).
    pub async fn send_raw(&mut self, bytes: &[u8]) -> Result<(), WsError> {
        self.io
            .write_all(bytes)
            .await
            .map_err(|e| WsError::Io(e.to_string()))
    }

    /// Shuts down the write side of the connection.
    pub async fn shutdown(&mut self) {
        let _ = self.io.shutdown().await;
    }
}

/// Validated server-side WebSocket handshake request.
pub struct WebSocketUpgrade {
    key: Vec<u8>,
    max_message_size: usize,
}

impl WebSocketUpgrade {
    /// Checks the headers of a handshake as go-zenon-v1 does, the first of each name. The error is
    /// the reason to give with a `400 Bad Request`.
    pub fn from_headers(headers: &HeaderMap) -> Result<Self, &'static str> {
        let is = |name, want: &dyn Fn(&str) -> bool| {
            let value = headers.get(name);
            value.is_some_and(|value| want(&String::from_utf8_lossy(value.as_bytes())))
        };
        let upgrade = |tokens: &str| tokens.split(',').any(|t| equal_fold(t.trim(), "upgrade"));
        if !is(header::CONNECTION, &upgrade)
            || !is(header::UPGRADE, &|v| equal_fold(v.trim(), "websocket"))
            || !is(header::SEC_WEBSOCKET_VERSION, &|v| v.trim() == "13")
        {
            return Err("invalid websocket upgrade request");
        }
        let key = headers.get(header::SEC_WEBSOCKET_KEY);
        let key = key.map_or(&[][..], |key| key.as_bytes());
        let key = std::str::from_utf8(key).map_or(key.trim_ascii(), |key| key.trim().as_bytes());
        if key.is_empty() {
            return Err("missing Sec-WebSocket-Key");
        }
        Ok(Self {
            key: key.to_vec(),
            max_message_size: usize::MAX,
        })
    }

    /// Caps incoming message size (larger messages close the connection with `1009`).
    #[must_use]
    pub fn max_message_size(mut self, max: usize) -> Self {
        self.max_message_size = max;
        self
    }

    /// Builds the `101` response; `callback` runs with the established socket once it is sent.
    pub fn on_upgrade<F, Fut>(self, callback: F) -> Response
    where
        F: FnOnce(WebSocket) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut resp = Response::with_status(StatusCode::SWITCHING_PROTOCOLS);
        resp.headers_mut().insert(header::UPGRADE, "websocket");
        resp.headers_mut().insert(header::CONNECTION, "Upgrade");
        resp.headers_mut()
            .insert(header::SEC_WEBSOCKET_ACCEPT, accept_key(&self.key));
        let max = self.max_message_size;
        resp.set_on_upgrade(Box::new(move |up: Upgraded| -> BoxFuture<'static, ()> {
            Box::pin(callback(WebSocket::from_upgraded(up, Role::Server, max)))
        }));
        resp
    }
}

/// Dials a `ws://` endpoint and performs the client handshake, sending `extra_headers`
/// (e.g. `Origin`, `Authorization`).
pub async fn connect(
    url: &str,
    extra_headers: &[(String, String)],
    max_message_size: usize,
) -> Result<WebSocket, WsError> {
    let parsed = parse_url(url).map_err(|e| WsError::Handshake(e.to_string()))?;
    if parsed.scheme != Scheme::Ws && parsed.scheme != Scheme::Http {
        return Err(WsError::Handshake(format!(
            "unsupported URL scheme {:?}",
            parsed.scheme
        )));
    }
    let mut stream = tokio::net::TcpStream::connect(parsed.dial_addr())
        .await
        .map_err(|e| WsError::Io(e.to_string()))?;
    let _ = stream.set_nodelay(true);

    let mut key_bytes = [0u8; 16];
    WyRand::from_entropy().fill_bytes(&mut key_bytes);
    let key = encode_base64(&key_bytes);

    let mut req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n",
        parsed.path_and_query,
        parsed.host_header()
    );
    for (k, v) in extra_headers {
        if k.bytes().all(is_header_name_byte) && !v.contains(['\r', '\n']) {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| WsError::Io(e.to_string()))?;

    let (code, headers, rest) = read_response_head(&mut stream, 64 * 1024)
        .await
        .map_err(WsError::Handshake)?;
    if code != 101 {
        return Err(WsError::Status(code));
    }
    if headers.get_str(header::SEC_WEBSOCKET_ACCEPT) != Some(accept_key(key.as_bytes()).as_str()) {
        return Err(WsError::Handshake(
            "mismatched Sec-WebSocket-Accept".to_owned(),
        ));
    }
    Ok(WebSocket::from_upgraded(
        Upgraded {
            io: Box::new(stream),
            read_buf: rest,
        },
        Role::Client,
        max_message_size,
    ))
}

fn is_header_name_byte(b: u8) -> bool {
    super::http::is_token_byte(b)
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::task::{Context, Poll};

    use super::*;
    use tokio::io::{duplex, AsyncRead, AsyncWrite, ReadBuf};

    #[test]
    fn rfc6455_accept_key_example() {
        // RFC 6455 §1.3 worked example.
        assert_eq!(
            accept_key(b"dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    fn pair(max: usize) -> (WebSocket, WebSocket) {
        let (a, b) = duplex(1 << 20);
        let server = WebSocket::from_upgraded(
            Upgraded {
                io: Box::new(a),
                read_buf: Vec::new(),
            },
            Role::Server,
            max,
        );
        let client = WebSocket::from_upgraded(
            Upgraded {
                io: Box::new(b),
                read_buf: Vec::new(),
            },
            Role::Client,
            max,
        );
        (server, client)
    }

    #[tokio::test]
    async fn masked_roundtrip_and_fragmentation() {
        let (mut server, mut client) = pair(1024);
        client.send(Message::Text("hello".into())).await.unwrap();
        assert_eq!(
            server.recv().await.unwrap().unwrap(),
            Message::Text("hello".into())
        );
        server.send(Message::Binary(vec![1, 2, 3])).await.unwrap();
        assert_eq!(
            client.recv().await.unwrap().unwrap(),
            Message::Binary(vec![1, 2, 3])
        );

        // Fragmented text with an interleaved ping.
        let (mut cw, _) = client.split();
        let mut frag1 = encode_frame(OP_TEXT, b"he", Some([1, 2, 3, 4]));
        frag1[0] &= 0x7f; // clear FIN
        cw.send_raw(&frag1).await.unwrap();
        cw.send_raw(&encode_frame(OP_PING, b"p", Some([9, 9, 9, 9])))
            .await
            .unwrap();
        cw.send_raw(&encode_frame(OP_CONTINUATION, b"llo", Some([5, 6, 7, 8])))
            .await
            .unwrap();
        assert_eq!(
            server.recv().await.unwrap().unwrap(),
            Message::Ping(b"p".to_vec())
        );
        assert_eq!(
            server.recv().await.unwrap().unwrap(),
            Message::Text("hello".into())
        );
    }

    #[tokio::test]
    async fn protocol_violations_map_to_close_codes() {
        // Unmasked client frame.
        let (mut server, client) = pair(1024);
        let (mut cw, _) = client.split();
        cw.send_raw(&encode_frame(OP_TEXT, b"x", None))
            .await
            .unwrap();
        assert_eq!(
            server.recv().await.unwrap().unwrap_err().close_code(),
            Some(CLOSE_PROTOCOL_ERROR)
        );

        // Oversized message.
        let (mut server, mut client) = pair(4);
        client.send(Message::Text("12345".into())).await.unwrap();
        assert_eq!(
            server.recv().await.unwrap().unwrap_err().close_code(),
            Some(CLOSE_MESSAGE_TOO_BIG)
        );

        // Oversized control frame.
        let (mut server, client) = pair(1024);
        let (mut cw, _) = client.split();
        cw.send_raw(&encode_frame(OP_PING, &[0u8; 126], Some([0, 0, 0, 0])))
            .await
            .unwrap();
        assert_eq!(
            server.recv().await.unwrap().unwrap_err().close_code(),
            Some(CLOSE_PROTOCOL_ERROR)
        );

        // Text that is not UTF-8 is up to the reader of the message.
        let (mut server, mut client) = pair(1024);
        let text = Message::Text(vec![0xff, 0xfe]);
        client.send(text.clone()).await.unwrap();
        assert_eq!(server.recv().await.unwrap().unwrap(), text);

        // Close frame parsing and clean EOF.
        let (mut server, mut client) = pair(1024);
        client
            .send(Message::Close(Some(CloseFrame {
                code: CLOSE_NORMAL,
                reason: "bye".into(),
            })))
            .await
            .unwrap();
        assert_eq!(
            server.recv().await.unwrap().unwrap(),
            Message::Close(Some(CloseFrame {
                code: CLOSE_NORMAL,
                reason: "bye".into()
            }))
        );
        drop(client);
        assert!(server.recv().await.is_none());
    }

    /// Every reserved bit (RSV1..RSV3), on data and control frames alike, is a `1002`.
    #[tokio::test]
    async fn reserved_bits_are_protocol_errors() {
        for rsv in [0x40u8, 0x20, 0x10] {
            for opcode in [OP_TEXT, OP_PING] {
                let (mut server, client) = pair(1024);
                let (mut cw, _) = client.split();
                let mut frame = encode_frame(opcode, b"x", Some([1, 2, 3, 4]));
                frame[0] |= rsv;
                cw.send_raw(&frame).await.unwrap();
                assert_eq!(
                    server.recv().await.unwrap().unwrap_err().close_code(),
                    Some(CLOSE_PROTOCOL_ERROR),
                    "rsv={rsv:#x} opcode={opcode}"
                );
            }
        }
    }

    /// A new TEXT/BINARY frame while a fragmented message is open is a `1002`.
    #[tokio::test]
    async fn new_data_frame_mid_fragment_is_a_protocol_error() {
        for opcode in [OP_TEXT, OP_BINARY] {
            let (mut server, client) = pair(1024);
            let (mut cw, _) = client.split();
            let mut first = encode_frame(OP_TEXT, b"he", Some([1, 2, 3, 4]));
            first[0] &= 0x7f; // clear FIN
            cw.send_raw(&first).await.unwrap();
            cw.send_raw(&encode_frame(opcode, b"llo", Some([5, 6, 7, 8])))
                .await
                .unwrap();
            assert_eq!(
                server.recv().await.unwrap().unwrap_err().close_code(),
                Some(CLOSE_PROTOCOL_ERROR),
                "opcode={opcode}"
            );
        }
    }

    /// Fragments are charged cumulatively: each fragment is under the limit, their sum is not.
    #[tokio::test]
    async fn fragments_count_cumulatively_against_the_message_limit() {
        let (mut server, client) = pair(10);
        let (mut cw, _) = client.split();
        let mut first = encode_frame(OP_BINARY, &[1u8; 6], Some([1, 2, 3, 4]));
        first[0] &= 0x7f;
        cw.send_raw(&first).await.unwrap();
        cw.send_raw(&encode_frame(
            OP_CONTINUATION,
            &[2u8; 5],
            Some([5, 6, 7, 8]),
        ))
        .await
        .unwrap();
        assert_eq!(
            server.recv().await.unwrap().unwrap_err().close_code(),
            Some(CLOSE_MESSAGE_TOO_BIG)
        );

        // Exactly at the limit is accepted.
        let (mut server, client) = pair(10);
        let (mut cw, _) = client.split();
        let mut first = encode_frame(OP_BINARY, &[1u8; 6], Some([1, 2, 3, 4]));
        first[0] &= 0x7f;
        cw.send_raw(&first).await.unwrap();
        cw.send_raw(&encode_frame(
            OP_CONTINUATION,
            &[2u8; 4],
            Some([5, 6, 7, 8]),
        ))
        .await
        .unwrap();
        assert_eq!(
            server.recv().await.unwrap().unwrap(),
            Message::Binary([[1u8; 6].as_slice(), &[2u8; 4]].concat())
        );
    }

    /// Counts the memory that the reader offers for what the peer sends.
    struct Offered<R> {
        io: R,
        largest: Arc<AtomicUsize>,
    }

    impl<R: AsyncRead + Unpin> AsyncRead for Offered<R> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            self.largest.fetch_max(buf.remaining(), Ordering::Relaxed);
            Pin::new(&mut self.io).poll_read(cx, buf)
        }
    }

    impl<R: AsyncWrite + Unpin> AsyncWrite for Offered<R> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.io).poll_write(cx, buf)
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.io).poll_flush(cx)
        }
        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.io).poll_shutdown(cx)
        }
    }

    /// go-zenon-v1 `TestReadWSMessageIncrementalAllocCap64KiBOn15MiBHeader`: the length in a frame
    /// head is only a claim, so it does not take the memory that the message would.
    #[tokio::test]
    async fn payload_memory_grows_with_what_arrives() {
        const LEN: usize = 15 * 1024 * 1024;
        let (mut peer, io) = duplex(1 << 20);
        let largest = Arc::new(AtomicUsize::new(0));
        let io = Offered {
            io,
            largest: Arc::clone(&largest),
        };
        let upgraded = Upgraded {
            io: Box::new(io),
            read_buf: Vec::new(),
        };
        let mut server = WebSocket::from_upgraded(upgraded, Role::Server, LEN);

        let mut head = vec![0x81, 0xff];
        head.extend((LEN as u64).to_be_bytes());
        head.extend([0; 4]);
        peer.write_all(&head).await.unwrap();
        let read = tokio::spawn(async move { server.recv().await });
        let mut arrived = 0;
        for more in [0, 64 * 1024, 64 * 1024, 128 * 1024] {
            peer.write_all(&vec![b' '; more]).await.unwrap();
            arrived += more;
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            assert_eq!(largest.load(Ordering::Relaxed), arrived.max(64 * 1024));
        }
        peer.write_all(&vec![b' '; LEN - arrived]).await.unwrap();
        let message = read.await.unwrap().unwrap().unwrap();
        assert_eq!(message, Message::Text(vec![b' '; LEN]));
    }
}

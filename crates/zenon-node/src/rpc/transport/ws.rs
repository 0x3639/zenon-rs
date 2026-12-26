//! RFC 6455 WebSocket framing, server handshake ([`WebSocketUpgrade`]) and client
//! ([`connect`]).
//!
//! Enforced on read: zero RSV bits, known opcodes, client->server masking (server role) and
//! unmasked server frames (client role), control frames `FIN` and `<= 125` bytes, continuation
//! sequencing, the message size limit (`1009`), UTF-8 text (`1007`) and well-formed close
//! payloads. Writers never fragment; client writers mask every frame.

use std::fmt;

use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use zenon_common::encoding::base64::encode_base64;
use zenon_common::rand::WyRand;

use super::client::read_response_head;
use super::http::{header, BoxFuture, HeaderMap, Method, Request, Response, StatusCode};
use super::sha1::sha1;
use super::url::{parse_url, Scheme};
use super::{BoxedIo, Upgraded};

/// RFC 6455 §1.3 handshake GUID.
pub const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub const CLOSE_NORMAL: u16 = 1000;
pub const CLOSE_GOING_AWAY: u16 = 1001;
pub const CLOSE_PROTOCOL_ERROR: u16 = 1002;
pub const CLOSE_INVALID_PAYLOAD: u16 = 1007;
pub const CLOSE_MESSAGE_TOO_BIG: u16 = 1009;

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// `Sec-WebSocket-Accept` for a client `Sec-WebSocket-Key`.
#[must_use]
pub fn accept_key(key: &str) -> String {
    let mut input = Vec::with_capacity(key.len() + WS_GUID.len());
    input.extend_from_slice(key.as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    encode_base64(&sha1(&input))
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
    /// Not checked when written: go-zenon-v1 repeats an id even if it is not UTF-8.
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
    pending: Vec<u8>,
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
                pending: up.read_buf,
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
        let from_pending = out.len().min(self.pending.len());
        out[..from_pending].copy_from_slice(&self.pending[..from_pending]);
        self.pending.drain(..from_pending);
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

    async fn read_frame(&mut self, budget: usize) -> Result<Frame, WsError> {
        let mut hdr = [0u8; 2];
        self.read_exact(&mut hdr).await?;
        let fin = hdr[0] & 0x80 != 0;
        if hdr[0] & 0x70 != 0 {
            return Err(WsError::protocol(CLOSE_PROTOCOL_ERROR, "reserved bits set"));
        }
        let opcode = hdr[0] & 0x0f;
        if !matches!(
            opcode,
            OP_CONTINUATION | OP_TEXT | OP_BINARY | OP_CLOSE | OP_PING | OP_PONG
        ) {
            return Err(WsError::protocol(CLOSE_PROTOCOL_ERROR, "unknown opcode"));
        }
        let masked = hdr[1] & 0x80 != 0;
        match self.role {
            Role::Server if !masked => {
                return Err(WsError::protocol(
                    CLOSE_PROTOCOL_ERROR,
                    "client frame is not masked",
                ))
            }
            Role::Client if masked => {
                return Err(WsError::protocol(
                    CLOSE_PROTOCOL_ERROR,
                    "server frame is masked",
                ))
            }
            _ => {}
        }
        let mut len = u64::from(hdr[1] & 0x7f);
        if len == 126 {
            let mut ext = [0u8; 2];
            self.read_exact(&mut ext).await?;
            len = u64::from(u16::from_be_bytes(ext));
        } else if len == 127 {
            let mut ext = [0u8; 8];
            self.read_exact(&mut ext).await?;
            len = u64::from_be_bytes(ext);
            if len >> 63 != 0 {
                return Err(WsError::protocol(
                    CLOSE_PROTOCOL_ERROR,
                    "invalid frame length",
                ));
            }
        }
        let is_control = opcode >= OP_CLOSE;
        if is_control && (!fin || len > 125) {
            return Err(WsError::protocol(
                CLOSE_PROTOCOL_ERROR,
                "invalid control frame",
            ));
        }
        if !is_control && len > budget as u64 {
            return Err(WsError::protocol(CLOSE_MESSAGE_TOO_BIG, "message too big"));
        }
        let mut mask = [0u8; 4];
        if masked {
            self.read_exact(&mut mask).await?;
        }
        let mut payload = vec![0u8; len as usize];
        self.read_exact(&mut payload).await?;
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
        Ok(Frame {
            fin,
            opcode,
            payload,
        })
    }

    /// Reads the next message; `None` on a clean end of stream before any frame byte.
    pub async fn recv(&mut self) -> Option<Result<Message, WsError>> {
        loop {
            let used = self.assembling.as_ref().map_or(0, |(_, d)| d.len());
            let budget = self.max_message_size.saturating_sub(used);
            let frame = match self.read_frame(budget).await {
                Ok(f) => f,
                Err(WsError::ConnectionClosed) if self.assembling.is_none() => return None,
                Err(e) => return Some(Err(e)),
            };
            match frame.opcode {
                OP_PING => return Some(Ok(Message::Ping(frame.payload))),
                OP_PONG => return Some(Ok(Message::Pong(frame.payload))),
                OP_CLOSE => return Some(parse_close(&frame.payload)),
                OP_CONTINUATION => {
                    let Some((op, mut data)) = self.assembling.take() else {
                        return Some(Err(WsError::protocol(
                            CLOSE_PROTOCOL_ERROR,
                            "unexpected continuation frame",
                        )));
                    };
                    data.extend_from_slice(&frame.payload);
                    if frame.fin {
                        return Some(finish_data(op, data));
                    }
                    self.assembling = Some((op, data));
                }
                op => {
                    if self.assembling.is_some() {
                        return Some(Err(WsError::protocol(
                            CLOSE_PROTOCOL_ERROR,
                            "expected continuation frame",
                        )));
                    }
                    if frame.fin {
                        return Some(finish_data(op, frame.payload));
                    }
                    self.assembling = Some((op, frame.payload));
                }
            }
        }
    }
}

fn finish_data(op: u8, data: Vec<u8>) -> Result<Message, WsError> {
    if op != OP_TEXT {
        return Ok(Message::Binary(data));
    }
    if std::str::from_utf8(&data).is_err() {
        return Err(WsError::protocol(
            CLOSE_INVALID_PAYLOAD,
            "invalid UTF-8 in text frame",
        ));
    }
    Ok(Message::Text(data))
}

fn valid_close_code(code: u16) -> bool {
    matches!(code, 1000..=1003 | 1007..=1011 | 3000..=4999)
}

fn parse_close(payload: &[u8]) -> Result<Message, WsError> {
    match payload.len() {
        0 => Ok(Message::Close(None)),
        1 => Err(WsError::protocol(
            CLOSE_PROTOCOL_ERROR,
            "invalid close payload",
        )),
        _ => {
            let code = u16::from_be_bytes([payload[0], payload[1]]);
            if !valid_close_code(code) {
                return Err(WsError::protocol(
                    CLOSE_PROTOCOL_ERROR,
                    "invalid close code",
                ));
            }
            let reason = std::str::from_utf8(&payload[2..]).map_err(|_| {
                WsError::protocol(CLOSE_INVALID_PAYLOAD, "invalid UTF-8 in close reason")
            })?;
            Ok(Message::Close(Some(CloseFrame {
                code,
                reason: reason.to_owned(),
            })))
        }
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
    key: String,
    max_message_size: usize,
}

fn handshake_error(status: StatusCode, msg: &str) -> Response {
    let mut resp = Response::new(format!("{msg}\n"));
    resp.set_status(status);
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, "text/plain; charset=utf-8");
    resp.headers_mut()
        .insert(header::SEC_WEBSOCKET_VERSION, "13");
    resp
}

impl WebSocketUpgrade {
    /// Validates a WebSocket upgrade request (gorilla/websocket `Upgrader.Upgrade` checks and
    /// messages), returning the error response to send on failure.
    pub fn from_request(req: &Request) -> Result<Self, Response> {
        Self::from_parts(req.method(), req.headers())
    }

    /// [`WebSocketUpgrade::from_request`] over a method and headers.
    pub fn from_parts(method: &Method, headers: &HeaderMap) -> Result<Self, Response> {
        if !headers.has_token(header::CONNECTION, "upgrade") {
            return Err(handshake_error(
                StatusCode::BAD_REQUEST,
                "websocket: the client is not using the websocket protocol: 'upgrade' token not found in 'Connection' header",
            ));
        }
        if !headers.has_token(header::UPGRADE, "websocket") {
            return Err(handshake_error(
                StatusCode::BAD_REQUEST,
                "websocket: the client is not using the websocket protocol: 'websocket' token not found in 'Upgrade' header",
            ));
        }
        if *method != Method::GET {
            return Err(handshake_error(
                StatusCode::METHOD_NOT_ALLOWED,
                "websocket: the client is not using the websocket protocol: request method is not GET",
            ));
        }
        if !headers.has_token(header::SEC_WEBSOCKET_VERSION, "13") {
            return Err(handshake_error(
                StatusCode::BAD_REQUEST,
                "websocket: unsupported version: 13 not found in 'Sec-Websocket-Version' header",
            ));
        }
        let key = headers
            .get_str(header::SEC_WEBSOCKET_KEY)
            .unwrap_or("")
            .to_owned();
        if key.is_empty() {
            return Err(handshake_error(
                StatusCode::BAD_REQUEST,
                "websocket: not a websocket handshake: 'Sec-WebSocket-Key' header is missing or blank",
            ));
        }
        Ok(Self {
            key,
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
    if headers.get_str(header::SEC_WEBSOCKET_ACCEPT) != Some(accept_key(&key).as_str()) {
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
    use super::*;
    use tokio::io::duplex;

    #[test]
    fn rfc6455_accept_key_example() {
        // RFC 6455 §1.3 worked example.
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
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

        // Invalid UTF-8 text.
        let (mut server, client) = pair(1024);
        let (mut cw, _) = client.split();
        cw.send_raw(&encode_frame(OP_TEXT, &[0xff, 0xfe], Some([0, 0, 0, 0])))
            .await
            .unwrap();
        assert_eq!(
            server.recv().await.unwrap().unwrap_err().close_code(),
            Some(CLOSE_INVALID_PAYLOAD)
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

    #[test]
    fn handshake_validation_matches_gorilla() {
        let mut h = HeaderMap::new();
        h.insert(header::CONNECTION, "keep-alive, Upgrade");
        h.insert(header::UPGRADE, "websocket");
        h.insert(header::SEC_WEBSOCKET_VERSION, "13");
        h.insert(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==");
        assert!(WebSocketUpgrade::from_parts(&Method::GET, &h).is_ok());
        let err = WebSocketUpgrade::from_parts(&Method::POST, &h)
            .err()
            .unwrap();
        assert_eq!(err.status(), StatusCode::METHOD_NOT_ALLOWED);
        h.remove(header::SEC_WEBSOCKET_KEY);
        let err = WebSocketUpgrade::from_parts(&Method::GET, &h)
            .err()
            .unwrap();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }
}

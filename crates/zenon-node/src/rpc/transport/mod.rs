//! Minimal pure-`tokio` HTTP/1.1 + RFC 6455 WebSocket transport for the JSON-RPC 2.0 stack
//! (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §3.3.7).
//!
//! - [`http`]: buffered request/response types.
//! - [`conn`]: HTTP/1.1 server connection loop (keep-alive, chunked bodies, read/idle/write
//!   timeouts, graceful and forced shutdown, `101` upgrades) and a small path [`conn::Router`].
//! - [`ws`]: RFC 6455 framing (masking, fragmentation, control frames, size limits,
//!   read deadlines), server handshake and client `connect`.
//! - [`client`]: localhost HTTP/1.1 client used by the JSON-RPC client, tests and the fuzzer.
//! - [`gzip`]: RFC 1952 gzip encoder (RFC 1951 fixed-Huffman deflate with LZ77).
//! - `letter_case`: upper and lower case as Go knows it.
//! - `read_ahead`: what a connection has sent and nobody has used yet.
//! - [`sha1`]: FIPS 180-4 SHA-1 for the WebSocket accept key only.
//! - `text`: bytes that need not be UTF-8, read as Go does.
//! - [`url`]: `http://` / `ws://` endpoint parser.

pub mod client;
pub mod conn;
pub mod gzip;
pub mod http;
pub(crate) mod letter_case;
mod read_ahead;
pub mod sha1;
pub(crate) mod text;
pub mod url;
pub mod ws;

use tokio::io::{AsyncRead, AsyncWrite};

/// Bidirectional byte stream (TCP socket or in-memory duplex in tests).
pub trait Io: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// Type-erased [`Io`].
pub type BoxedIo = Box<dyn Io>;

/// A connection handed over after a `101 Switching Protocols` response.
pub struct Upgraded {
    /// The raw connection.
    pub io: BoxedIo,
    /// Bytes already read from `io` past the end of the upgrade request.
    pub read_buf: Vec<u8>,
}

impl std::fmt::Debug for Upgraded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upgraded")
            .field("read_buf", &self.read_buf.len())
            .finish()
    }
}

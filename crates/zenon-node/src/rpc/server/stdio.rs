//! Standard I/O JSON-RPC client transport.
//!
//! 1:1 port of Go `rpc/server/stdio.go`.

use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::rpc::server::client::Client;
use crate::rpc::server::json::StreamCodec;

/// Creates an RPC client over stdin/stdout.
pub fn dial_stdio() -> Arc<Client> {
    dial_io(tokio::io::stdin(), tokio::io::stdout())
}

/// Creates an RPC client over arbitrary async reader/writer streams.
pub fn dial_io<R, W>(input: R, output: W) -> Arc<Client>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let codec = StreamCodec::new(input, output, "/dev/stdin");
    Client::from_codec(codec)
}

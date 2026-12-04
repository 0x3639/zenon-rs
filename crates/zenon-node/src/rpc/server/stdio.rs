//! Standard I/O JSON-RPC client transport.
//!
//! 1:1 port of Go `rpc/server/stdio.go`. The process's stdin/stdout are bridged into an
//! in-memory duplex by two dedicated OS threads (blocking std I/O) and two Tokio pump tasks,
//! so no `io-std` Tokio feature is required.

use std::io::{Read as _, Write as _};
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::mpsc;

use crate::rpc::server::client::Client;
use crate::rpc::server::json::StreamCodec;

const STDIO_BUFFER_SIZE: usize = 64 * 1024;

/// Creates an RPC client over stdin/stdout. Must be called within a Tokio runtime.
pub fn dial_stdio() -> Arc<Client> {
    let (ours, theirs) = tokio::io::duplex(STDIO_BUFFER_SIZE);
    let (mut theirs_rd, mut theirs_wr) = tokio::io::split(theirs);

    // stdin -> duplex
    let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(16);
    let _ = std::thread::Builder::new()
        .name("rpc-stdin".to_owned())
        .spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = vec![0u8; STDIO_BUFFER_SIZE];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        if in_tx.blocking_send(buf[..n].to_vec()).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    tokio::spawn(async move {
        while let Some(chunk) = in_rx.recv().await {
            if theirs_wr.write_all(&chunk).await.is_err() {
                return;
            }
        }
        let _ = theirs_wr.shutdown().await;
    });

    // duplex -> stdout
    let (out_tx, out_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    tokio::spawn(async move {
        let mut buf = vec![0u8; STDIO_BUFFER_SIZE];
        loop {
            match theirs_rd.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if out_tx.send(buf[..n].to_vec()).is_err() {
                        return;
                    }
                }
            }
        }
    });
    let _ = std::thread::Builder::new()
        .name("rpc-stdout".to_owned())
        .spawn(move || {
            let mut stdout = std::io::stdout();
            for chunk in out_rx {
                if stdout
                    .write_all(&chunk)
                    .and_then(|()| stdout.flush())
                    .is_err()
                {
                    return;
                }
            }
        });

    let (rd, wr) = tokio::io::split(ours);
    let codec = StreamCodec::new(rd, wr, "/dev/stdin");
    Client::from_codec(codec)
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

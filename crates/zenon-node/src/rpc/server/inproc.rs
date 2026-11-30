//! In-process JSON-RPC client/server duplex pipe transport.
//!
//! 1:1 port of Go `rpc/server/inproc.go`.

use std::sync::Arc;

use crate::rpc::server::client::{Client, ReconnectFn, ERR_DEAD};
use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::json::StreamCodec;
use crate::rpc::server::server::Server;
use crate::rpc::server::types::{CodecOption, ServerCodec};

const INPROC_BUFFER_SIZE: usize = 64 * 1024;

fn spawn_inproc_pair(server: &Arc<Server>) -> Arc<dyn ServerCodec> {
    let (server_end, client_end) = tokio::io::duplex(INPROC_BUFFER_SIZE);
    let (sr, sw) = tokio::io::split(server_end);
    let (cr, cw) = tokio::io::split(client_end);

    let server_codec = StreamCodec::new(sr, sw, "inproc");
    let client_codec = StreamCodec::new(cr, cw, "inproc");

    let srv = Arc::clone(server);
    tokio::spawn(async move {
        srv.serve_codec(server_codec, CodecOption(0)).await;
    });
    client_codec
}

/// Attaches an in-process connection to the given RPC `Server` (with reconnect while server runs).
pub fn dial_in_proc(server: Arc<Server>) -> Arc<Client> {
    let initial = spawn_inproc_pair(&server);
    let srv_reconnect = Arc::clone(&server);
    let reconnect: ReconnectFn = Arc::new(move || {
        let srv = Arc::clone(&srv_reconnect);
        Box::pin(async move {
            if !srv.is_running() {
                return Err(RpcCallError::Transport(ERR_DEAD.to_owned()));
            }
            Ok(spawn_inproc_pair(&srv))
        })
    });
    Client::from_codec_with_reconnect(initial, reconnect)
}

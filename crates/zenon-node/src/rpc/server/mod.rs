//! JSON-RPC 2.0 server and client framework over HTTP, WebSocket, InProc, and StdIO.
//!
//! 1:1 port of Go `rpc/server/`.

pub mod admission;
pub mod client;
pub(crate) mod decode;
pub mod errors;
pub mod handler;
pub mod http;
pub mod inproc;
pub mod json;
pub mod metrics;
pub mod raw;
#[allow(clippy::module_inception)]
pub mod server;
pub mod service;
pub mod stdio;
pub mod subscription;
pub mod types;
pub mod websocket;

#[cfg(test)]
pub(crate) mod test_util;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_go_parity;
#[cfg(test)]
mod tests_go_parity_2;
#[cfg(test)]
mod tests_parity;
#[cfg(test)]
mod tests_phase6;

pub use admission::{AdmissionLimiter, AdmissionPermit, DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS};
pub use client::{
    BatchElem, Client, ReconnectFn, DEFAULT_DIAL_TIMEOUT, ERR_CLIENT_QUIT, ERR_DEAD, ERR_NO_RESULT,
    ERR_RECONNECTED, SUBSCRIBE_TIMEOUT,
};
pub use errors::{
    DataError, HttpError, JsonError, RpcCallError, BATCH_RESPONSE_TOO_LARGE_CODE,
    DEFAULT_ERROR_CODE, INTERNAL_ERROR_CODE, INVALID_PARAMS_CODE, INVALID_REQUEST_CODE,
    METHOD_NOT_FOUND_CODE, PARSE_ERROR_CODE, SERVER_OVERLOADED_CODE,
};
pub use handler::MAX_CONCURRENT_CALLS_PER_CONN;
pub use http::{
    check_batch_response, overloaded_http_response, serve_admitted_http, serve_http,
    validate_request, HttpAdmittedMarker, HttpTimeouts, RpcHttpHandler, ACCEPTED_CONTENT_TYPES,
    CONTENT_TYPE, DEFAULT_HTTP_TIMEOUTS, ERR_INVALID_BATCH_RESPONSE, ERR_MISSING_BATCH_RESPONSE,
    MAX_HTTP_ERROR_BODY_SIZE, MAX_REQUEST_CONTENT_LENGTH,
};
pub use inproc::dial_in_proc;
pub use json::{
    encode_batch, error_message, is_batch, parse_message, parse_positional_params,
    parse_subscription_name, raw_null, JsonRpcMessage, StreamCodec, SubscriptionResult,
    DEFAULT_WRITE_TIMEOUT, MAX_BATCH_REQUESTS, MAX_BATCH_RESPONSE_BYTES,
    NOTIFICATION_METHOD_SUFFIX, SERVICE_METHOD_SEPARATOR, SUBSCRIBE_METHOD_SUFFIX,
    UNSUBSCRIBE_METHOD_SUFFIX, VSN,
};
pub use metrics::RpcMetrics;
pub(crate) use raw::GoLenCounter;
pub use raw::RawJson;
pub use server::{Server, METADATA_API};
pub use service::{
    check_max_args, decode_arg, decode_arg_with, decode_opt_arg, decode_opt_arg_with, format_name,
    Args, Callback, RpcContext, RpcService, ServiceBuilder, ServiceRegistry,
};
pub use stdio::{dial_io, dial_stdio};
pub use subscription::{
    encode_id, random_id_generator, ClientSubscription, IdGenerator, Notifier, Subscription,
    SubscriptionId, DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN, ERR_DUPLICATE_SUBSCRIPTION_ID,
    ERR_NOTIFICATIONS_UNSUPPORTED, ERR_NOTIFICATION_BUFFER_FULL, ERR_SUBSCRIPTION_NOT_FOUND,
    ERR_SUBSCRIPTION_QUEUE_OVERFLOW, ERR_TOO_MANY_SUBSCRIPTIONS, ERR_UNSUBSCRIBE_NOT_CONFIRMED,
    MAX_CLIENT_SUBSCRIPTION_BUFFER, MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES,
    MAX_PENDING_NOTIFICATIONS,
};
pub use types::{
    Api, BlockNumber, BlockNumberOrHash, CodecOption, CodecReadError, JsonWriter, ServerCodec,
    EARLIEST_BLOCK_NUMBER, LATEST_BLOCK_NUMBER, OPTION_METHOD_INVOCATION, OPTION_SUBSCRIPTIONS,
    PENDING_BLOCK_NUMBER,
};
pub use websocket::{
    handle_websocket_upgrade, is_websocket_request, origin_is_allowed, origin_rule_admits_any_host,
    parse_origin_url, rule_allows_origin, ws_client_headers, WebsocketCodec, WsOriginValidator,
    WS_MESSAGE_SIZE_LIMIT, WS_PING_INTERVAL, WS_PING_WRITE_TIMEOUT,
};

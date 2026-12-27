//! JSON-RPC 2.0 error types and standard error codes.
//!
//! 1:1 port of Go `rpc/server/errors.go`.

use std::fmt;

use serde::{Deserialize, Serialize};
use zenon_abi::definition::DefinitionError;
use zenon_common::errors::{ErrorWithCode, RpcError};

use crate::rpc::server::decode::echo;

/// Default application/server error code when an error does not carry a code.
pub const DEFAULT_ERROR_CODE: i32 = -32000;
/// Error code for batch elements skipped after exceeding `MAX_BATCH_RESPONSE_BYTES`.
pub const BATCH_RESPONSE_TOO_LARGE_CODE: i32 = -32003;
/// EIP-1474 "limit exceeded" code of what is refused because too much is being worked on.
pub const SERVER_OVERLOADED_CODE: i32 = -32005;
/// JSON-RPC parse error code.
pub const PARSE_ERROR_CODE: i32 = -32700;
/// JSON-RPC invalid request error code.
pub const INVALID_REQUEST_CODE: i32 = -32600;
/// JSON-RPC method/subscription not found error code.
pub const METHOD_NOT_FOUND_CODE: i32 = -32601;
/// JSON-RPC invalid params error code.
pub const INVALID_PARAMS_CODE: i32 = -32602;
/// JSON-RPC internal error code.
pub const INTERNAL_ERROR_CODE: i32 = -32603;

/// Returned by client operations when the HTTP status code of the response is not 2xx.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpError {
    pub status_code: u16,
    pub status: String,
    /// Holds at most the first 64 KiB of the response body.
    pub body: Vec<u8>,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.body.is_empty() {
            f.write_str(&self.status)
        } else {
            write!(
                f,
                "{}: {}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        }
    }
}

impl std::error::Error for HttpError {}

/// Optional structured data attached to an RPC error (mirrors Go `server.DataError`).
pub trait DataError: std::error::Error + Send + Sync {
    fn error_data(&self) -> Option<serde_json::Value>;
}

/// Wire JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl JsonError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(
        code: i32,
        message: impl Into<String>,
        data: Option<serde_json::Value>,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            data,
        }
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.message.is_empty() {
            write!(f, "json-rpc error {}", self.code)
        } else {
            f.write_str(&self.message)
        }
    }
}

impl std::error::Error for JsonError {}

impl RpcError for JsonError {
    fn error_code(&self) -> i32 {
        self.code
    }
}

impl DataError for JsonError {
    fn error_data(&self) -> Option<serde_json::Value> {
        self.data.clone()
    }
}

/// Unified error type returned by RPC service callbacks and client calls.
#[derive(Debug, Clone, PartialEq)]
pub enum RpcCallError {
    /// A JSON-RPC error with explicit code, message, and optional data.
    Json(JsonError),
    /// A non-2xx HTTP transport error.
    Http(HttpError),
    /// A client/transport-level error string (maps to `DEFAULT_ERROR_CODE` if serialized).
    Transport(String),
}

impl RpcCallError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self::Json(JsonError::new(code, message))
    }

    pub fn with_data(
        code: i32,
        message: impl Into<String>,
        data: Option<serde_json::Value>,
    ) -> Self {
        Self::Json(JsonError::with_data(code, message, data))
    }

    pub fn default_code(message: impl Into<String>) -> Self {
        Self::Json(JsonError::new(DEFAULT_ERROR_CODE, message))
    }

    pub fn from_rpc_error<E: RpcError + ?Sized>(err: &E) -> Self {
        Self::Json(JsonError::new(err.error_code(), err.to_string()))
    }

    pub fn from_display<E: fmt::Display>(err: E) -> Self {
        Self::Json(JsonError::new(DEFAULT_ERROR_CODE, err.to_string()))
    }

    pub fn to_json_error(&self) -> JsonError {
        match self {
            Self::Json(je) => je.clone(),
            Self::Http(he) => JsonError::new(DEFAULT_ERROR_CODE, he.to_string()),
            Self::Transport(msg) => JsonError::new(DEFAULT_ERROR_CODE, msg.clone()),
        }
    }

    pub fn code(&self) -> i32 {
        match self {
            Self::Json(je) => je.code,
            Self::Http(_) | Self::Transport(_) => DEFAULT_ERROR_CODE,
        }
    }

    pub fn message(&self) -> String {
        self.to_string()
    }

    pub fn batch_response_too_large() -> Self {
        Self::new(BATCH_RESPONSE_TOO_LARGE_CODE, "response too large")
    }

    pub fn server_overloaded() -> Self {
        Self::new(SERVER_OVERLOADED_CODE, "too many concurrent requests")
    }

    /// Refuses a call on a WebSocket (`wsOverloadMsg`).
    pub fn too_many_calls() -> Self {
        Self::new(
            SERVER_OVERLOADED_CODE,
            "too many concurrent websocket calls",
        )
    }

    /// What a call reports that its client or the server has ended (Go `context.Canceled`).
    pub fn context_canceled() -> Self {
        Self::default_code("context canceled")
    }

    /// What a call reports whose time is up (Go `context.DeadlineExceeded`).
    pub fn deadline_exceeded() -> Self {
        Self::default_code("context deadline exceeded")
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            METHOD_NOT_FOUND_CODE,
            format!(
                "the method {} does not exist/is not available",
                echo(method)
            ),
        )
    }

    pub fn subscription_not_found(subscription: &str) -> Self {
        Self::new(
            METHOD_NOT_FOUND_CODE,
            format!(
                "the subscription {} does not exist/is not available",
                echo(subscription)
            ),
        )
    }

    pub fn parse_error(message: impl Into<String>) -> Self {
        Self::new(PARSE_ERROR_CODE, message)
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(INVALID_REQUEST_CODE, message)
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS_CODE, message)
    }
}

impl fmt::Display for RpcCallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(je) => fmt::Display::fmt(je, f),
            Self::Http(he) => fmt::Display::fmt(he, f),
            Self::Transport(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for RpcCallError {}

impl RpcError for RpcCallError {
    fn error_code(&self) -> i32 {
        self.code()
    }
}

impl From<JsonError> for RpcCallError {
    fn from(value: JsonError) -> Self {
        Self::Json(value)
    }
}

impl From<HttpError> for RpcCallError {
    fn from(value: HttpError) -> Self {
        Self::Http(value)
    }
}

impl From<DefinitionError> for RpcCallError {
    fn from(value: DefinitionError) -> Self {
        Self::from_display(value)
    }
}

impl From<ErrorWithCode> for RpcCallError {
    fn from(value: ErrorWithCode) -> Self {
        Self::new(value.error_code(), value.message().to_owned())
    }
}

impl From<&ErrorWithCode> for RpcCallError {
    fn from(value: &ErrorWithCode) -> Self {
        Self::new(value.error_code(), value.message().to_owned())
    }
}

impl From<String> for RpcCallError {
    fn from(value: String) -> Self {
        Self::default_code(value)
    }
}

impl From<&str> for RpcCallError {
    fn from(value: &str) -> Self {
        Self::default_code(value)
    }
}

impl From<serde_json::Error> for RpcCallError {
    fn from(value: serde_json::Error) -> Self {
        Self::default_code(value.to_string())
    }
}

impl From<std::io::Error> for RpcCallError {
    fn from(value: std::io::Error) -> Self {
        Self::Transport(value.to_string())
    }
}

//! Core RPC server types: `Api`, `ServerCodec`, `JsonWriter`, `BlockNumber`, `BlockNumberOrHash`.
//!
//! 1:1 port of Go `rpc/server/types.go`.

use std::sync::Arc;
use std::time::Duration;

use crate::BoxFuture;
use serde::{Deserialize, Deserializer, Serialize};
use zenon_common::cancel::CancellationToken;
use zenon_common::types::Hash;

use crate::rpc::server::errors::RpcCallError;
use crate::rpc::server::service::RpcService;

/// Describes the set of methods offered over the RPC interface.
#[derive(Clone)]
pub struct Api {
    /// Namespace under which the RPC methods of `service` are exposed.
    pub namespace: String,
    /// API version string (e.g. `"1.0"`).
    pub version: String,
    /// Service implementation registering callable methods and subscriptions.
    pub service: Arc<dyn RpcService>,
    /// Whether the methods are safe for public exposure.
    pub public: bool,
}

/// Deprecated codec option bitmask (preserved for Go API parity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CodecOption(pub u32);

pub const OPTION_METHOD_INVOCATION: CodecOption = CodecOption(1 << 0);
pub const OPTION_SUBSCRIPTIONS: CodecOption = CodecOption(1 << 1);

/// Error returned by `ServerCodec::read_message` and `parse_message`.
#[derive(Debug, Clone, PartialEq)]
pub enum CodecReadError {
    /// Clean end-of-stream (`io.EOF`).
    Eof,
    /// Batch exceeded `MAX_BATCH_REQUESTS` (`errBatchTooLarge`).
    BatchTooLarge,
    /// JSON syntax error; server sends `-32700` parse error before closing connection.
    Syntax(String),
    /// Any other I/O or transport error.
    Io(String),
}

impl std::fmt::Display for CodecReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eof => f.write_str("EOF"),
            Self::BatchTooLarge => f.write_str("batch too large"),
            Self::Syntax(s) => f.write_str(s),
            Self::Io(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for CodecReadError {}

/// Write-side interface for a JSON-RPC connection. Implementations MUST be thread-safe.
pub trait JsonWriter: Send + Sync + 'static {
    /// Writes one pre-encoded JSON document (a message or a batch array) verbatim, with an
    /// optional timeout/cancellation. Strings in it need not be valid UTF-8.
    fn write_json(
        &self,
        cancel: CancellationToken,
        timeout: Option<Duration>,
        encoded: Vec<u8>,
    ) -> BoxFuture<'_, Result<(), RpcCallError>>;

    /// Returns a cancellation token that is cancelled when the connection closes.
    fn closed(&self) -> CancellationToken;

    /// Returns the peer remote address description, if available.
    fn remote_addr(&self) -> String;

    /// Aborts the connection on a terminal error (e.g. notification buffer overflow).
    fn abort(&self, _err: RpcCallError) {}
}

/// Bidirectional JSON-RPC transport codec used by `Server` and `Client`.
pub trait ServerCodec: JsonWriter {
    /// Reads the next payload from the underlying transport, as it was sent.
    fn read_message(&self) -> BoxFuture<'_, Result<Vec<u8>, CodecReadError>>;

    /// Closes the codec and underlying transport. Idempotent.
    fn close(&self);

    /// Closes the codec because of what the peer sent, after a `last` message if there is one.
    fn finish(&self, last: Option<Vec<u8>>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Some(last) = last {
                let _ = self.write_json(CancellationToken::new(), None, last).await;
            }
            self.close();
        })
    }

    /// Unique pointer-identity key for tracking codecs in `Server`.
    fn codec_id(&self) -> usize {
        self as *const Self as *const () as usize
    }
}

/// Height argument accepted by RPC methods (`earliest`, `latest`, `pending`, or hex height).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct BlockNumber(pub i64);

pub const PENDING_BLOCK_NUMBER: BlockNumber = BlockNumber(-2);
pub const LATEST_BLOCK_NUMBER: BlockNumber = BlockNumber(-1);
pub const EARLIEST_BLOCK_NUMBER: BlockNumber = BlockNumber(0);

impl BlockNumber {
    pub fn as_i64(self) -> i64 {
        self.0
    }
}

fn decode_hex_u64(input: &str) -> Result<u64, String> {
    let hex_str = input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
        .ok_or_else(|| "hex string without 0x prefix".to_owned())?;
    if hex_str.is_empty() {
        return Err("empty hex string".to_owned());
    }
    if hex_str.len() > 1 && hex_str.starts_with('0') {
        return Err("hex number with leading zero digits".to_owned());
    }
    u64::from_str_radix(hex_str, 16).map_err(|e| format!("invalid hex number: {e}"))
}

impl<'de> Deserialize<'de> for BlockNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let input = match raw {
            serde_json::Value::String(s) => s,
            other => {
                let s = other.to_string();
                s.trim().to_owned()
            }
        };
        let trimmed = input.trim();
        let unquoted = trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(trimmed);

        match unquoted {
            "earliest" => return Ok(EARLIEST_BLOCK_NUMBER),
            "latest" => return Ok(LATEST_BLOCK_NUMBER),
            "pending" => return Ok(PENDING_BLOCK_NUMBER),
            _ => {}
        }

        let num = decode_hex_u64(unquoted).map_err(serde::de::Error::custom)?;
        if num > i64::MAX as u64 {
            return Err(serde::de::Error::custom("block number larger than int64"));
        }
        Ok(BlockNumber(num as i64))
    }
}

/// Identifies a block by height or by 32-byte hash (mirroring Go `BlockNumberOrHash`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct BlockNumberOrHash {
    #[serde(rename = "blockNumber", skip_serializing_if = "Option::is_none")]
    pub block_number: Option<BlockNumber>,
    #[serde(rename = "blockHash", skip_serializing_if = "Option::is_none")]
    pub block_hash: Option<Hash>,
    #[serde(rename = "requireCanonical", skip_serializing_if = "is_false")]
    pub require_canonical: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl BlockNumberOrHash {
    pub fn number(&self) -> Option<BlockNumber> {
        self.block_number
    }

    pub fn hash(&self) -> Option<Hash> {
        self.block_hash
    }

    pub fn with_number(block_nr: BlockNumber) -> Self {
        Self {
            block_number: Some(block_nr),
            block_hash: None,
            require_canonical: false,
        }
    }

    pub fn with_hash(hash: Hash, canonical: bool) -> Self {
        Self {
            block_number: None,
            block_hash: Some(hash),
            require_canonical: canonical,
        }
    }
}

#[derive(Deserialize)]
struct BlockNumberOrHashObj {
    #[serde(rename = "blockNumber", default)]
    block_number: Option<BlockNumber>,
    #[serde(rename = "blockHash", default)]
    block_hash: Option<String>,
    #[serde(rename = "requireCanonical", default)]
    require_canonical: bool,
}

fn parse_0x_hash(s: &str) -> Result<Hash, String> {
    let stripped = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    Hash::from_hex(stripped).map_err(|e| e.to_string())
}

impl<'de> Deserialize<'de> for BlockNumberOrHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let val = serde_json::Value::deserialize(deserializer)?;
        if val.is_object() {
            let obj: BlockNumberOrHashObj =
                serde_json::from_value(val).map_err(serde::de::Error::custom)?;
            let parsed_hash = match obj.block_hash {
                Some(h) => Some(parse_0x_hash(&h).map_err(serde::de::Error::custom)?),
                None => None,
            };
            if obj.block_number.is_some() && parsed_hash.is_some() {
                return Err(serde::de::Error::custom(
                    "cannot specify both BlockHash and BlockNumber, choose one or the other",
                ));
            }
            return Ok(Self {
                block_number: obj.block_number,
                block_hash: parsed_hash,
                require_canonical: obj.require_canonical,
            });
        }
        let input: String = serde_json::from_value(val).map_err(serde::de::Error::custom)?;
        match input.as_str() {
            "earliest" => Ok(Self::with_number(EARLIEST_BLOCK_NUMBER)),
            "latest" => Ok(Self::with_number(LATEST_BLOCK_NUMBER)),
            "pending" => Ok(Self::with_number(PENDING_BLOCK_NUMBER)),
            _ => {
                if input.len() == 66 {
                    let hash = parse_0x_hash(&input).map_err(serde::de::Error::custom)?;
                    Ok(Self::with_hash(hash, false))
                } else {
                    let num = decode_hex_u64(&input).map_err(serde::de::Error::custom)?;
                    if num > i64::MAX as u64 {
                        return Err(serde::de::Error::custom("blocknumber too high"));
                    }
                    Ok(Self::with_number(BlockNumber(num as i64)))
                }
            }
        }
    }
}

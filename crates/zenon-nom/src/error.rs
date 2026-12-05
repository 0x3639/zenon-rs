//! Error types for Network of Momentum (`zenon-nom`) codecs and validation.

use std::fmt;

use zenon_common::types::TypeError;

const ELIDED_PATH_SHOWN: usize = 8;

/// Formats a descendant index path with middle elision when `path.len() > 8` so error messages
/// stay compact and O(1) stack regardless of nesting depth.
fn fmt_elided_path(
    f: &mut fmt::Formatter<'_>,
    label: &str,
    path: &[usize],
    leaf: &dyn fmt::Display,
) -> fmt::Result {
    let tail: &[usize] = if path.len() > ELIDED_PATH_SHOWN {
        for &index in &path[..ELIDED_PATH_SHOWN / 2] {
            write!(f, "{label} at index {index}: ")?;
        }
        write!(
            f,
            "{} more levels: ",
            path.len() - ELIDED_PATH_SHOWN / 2 - 1
        )?;
        &path[path.len() - 1..]
    } else {
        path
    };
    for &index in tail {
        write!(f, "{label} at index {index}: ")?;
    }
    write!(f, "{leaf}")
}

/// Check failure in a descendant block, located once by `path` (list indices from the root's
/// `descendant_blocks` down to the offending block).
///
/// Mirrors Go's `nom.DescendantError`: names every level of a short path (`<= 8` levels)
/// and elides the middle of a long path so error messages remain compact regardless of depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescendantError {
    pub path: Vec<usize>,
    pub err: Box<NomError>,
}

impl DescendantError {
    /// Creates a new `DescendantError`.
    pub fn new(path: Vec<usize>, err: NomError) -> Self {
        Self {
            path,
            err: Box::new(err),
        }
    }

    /// Returns the underlying check failure at the located descendant block.
    pub fn unwrap_inner(&self) -> &NomError {
        &self.err
    }
}

impl fmt::Display for DescendantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_elided_path(f, "descendant block", &self.path, self.err.as_ref())
    }
}

impl std::error::Error for DescendantError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.err.as_ref())
    }
}

/// Errors returned by `zenon-nom` Protobuf, JSON, RLP, nonce, and signature operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NomError {
    NonceHexDecode(String),
    InvalidNonceTextLength,
    InvalidNonceBytesLength {
        got: usize,
    },
    DeProtoNil(&'static str),
    DeProtoField {
        field: &'static str,
        source: Box<TypeError>,
    },
    DeProtoNonce(Box<NomError>),
    DeProtoContent(Box<NomError>),
    InvalidMomentumContentAt {
        index: usize,
        source: Box<TypeError>,
    },
    InvalidDescendantPath {
        path: Vec<usize>,
        source: Box<NomError>,
    },
    AmountTooLong {
        len: usize,
        max: usize,
    },
    DescendantDepthExceeded {
        max: usize,
    },
    NullDescendant {
        index: usize,
    },
    Descendant(DescendantError),
    ProtobufDecode(String),
    ProtobufRecursionDepth(String),
    Json(String),
    RlpNegativeAmount,
    RlpDecode(String),
    BadPublicKeyLength(usize),
}

impl NomError {
    /// Returns a reference to the inner [`DescendantError`] if this error is one.
    pub fn as_descendant_error(&self) -> Option<&DescendantError> {
        match self {
            Self::Descendant(de) => Some(de),
            _ => None,
        }
    }
}

impl From<DescendantError> for NomError {
    #[inline]
    fn from(err: DescendantError) -> Self {
        Self::Descendant(err)
    }
}

impl fmt::Display for NomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonceHexDecode(msg) => write!(f, "failed to decode nonce:{msg}"),
            Self::InvalidNonceTextLength => f.write_str("invalid nonce length"),
            Self::InvalidNonceBytesLength { got } => {
                write!(f, "invalid nonce length {got} (expect 8)")
            }
            Self::DeProtoNil(kind) => write!(f, "invalid DeProto - nil {kind} proto"),
            Self::DeProtoField { field, source } => write!(f, "invalid {field}: {source}"),
            Self::DeProtoNonce(err) => write!(f, "invalid nonce: {err}"),
            Self::DeProtoContent(err) => write!(f, "invalid content: {err}"),
            Self::InvalidMomentumContentAt { index, source } => {
                write!(f, "invalid momentum content at index {index}: {source}")
            }
            Self::InvalidDescendantPath { path, source } => {
                fmt_elided_path(f, "invalid descendant block", path, source.as_ref())
            }
            Self::AmountTooLong { len, max } => write!(
                f,
                "amount string has {len} characters, more than the {max} of the largest valid amount"
            ),
            Self::DescendantDepthExceeded { max } => {
                write!(f, "descendant blocks nested deeper than {max} levels")
            }
            Self::NullDescendant { index } => {
                write!(f, "descendant block at index {index} is null")
            }
            Self::Descendant(err) => write!(f, "{err}"),
            Self::ProtobufDecode(msg) => write!(f, "protobuf decode error: {msg}"),
            Self::ProtobufRecursionDepth(msg) => {
                write!(f, "protobuf recursion depth exceeded: {msg}")
            }
            Self::Json(msg) => write!(f, "json error: {msg}"),
            Self::RlpNegativeAmount => f.write_str("rlp: cannot encode negative big.Int"),
            Self::RlpDecode(msg) => write!(f, "rlp decode error: {msg}"),
            Self::BadPublicKeyLength(len) => {
                write!(f, "ed25519: bad public key length; length={len}")
            }
        }
    }
}

impl std::error::Error for NomError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::DeProtoField { source, .. } | Self::InvalidMomentumContentAt { source, .. } => {
                Some(source.as_ref())
            }
            Self::InvalidDescendantPath { source, .. } => Some(source.as_ref()),
            Self::Descendant(err) => Some(err),
            _ => None,
        }
    }
}

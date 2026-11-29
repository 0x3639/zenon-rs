//! Error types for Network of Momentum (`zenon-nom`) codecs and validation.

use std::fmt;

use zenon_common::types::TypeError;

/// Check failure in a descendant block, located by `path` (list indices from the root's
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
        const SHOWN: usize = 8;
        let tail: &[usize] = if self.path.len() > SHOWN {
            for &index in &self.path[..SHOWN / 2] {
                write!(f, "descendant block at index {index}: ")?;
            }
            write!(f, "{} more levels: ", self.path.len() - SHOWN / 2 - 1)?;
            &self.path[self.path.len() - 1..]
        } else {
            &self.path
        };
        for &index in tail {
            write!(f, "descendant block at index {index}: ")?;
        }
        write!(f, "{}", self.err)
    }
}

impl std::error::Error for DescendantError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.err.as_ref())
    }
}

/// Iterative, allocation-free `Display` formatter for [`NomError::InvalidDescendantPath`].
///
/// Prints every level verbatim (`"invalid descendant block at index {i}: ..."`) for short
/// paths (`<= 8` levels), matching Go's `DeProtoAccountBlock` error text, and elides the
/// middle on deep paths so formatting remains compact and O(1) stack.
struct InvalidDescendantPathDisplay<'a> {
    path: &'a [usize],
    source: &'a NomError,
}

impl fmt::Display for InvalidDescendantPathDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const SHOWN: usize = 8;
        let tail: &[usize] = if self.path.len() > SHOWN {
            for &index in &self.path[..SHOWN / 2] {
                write!(f, "invalid descendant block at index {index}: ")?;
            }
            write!(f, "{} more levels: ", self.path.len() - SHOWN / 2 - 1)?;
            &self.path[self.path.len() - 1..]
        } else {
            self.path
        };
        for &index in tail {
            write!(f, "invalid descendant block at index {index}: ")?;
        }
        write!(f, "{}", self.source)
    }
}

/// Errors returned by `zenon-nom` Protobuf, JSON, RLP, nonce, and signature operations.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NomError {
    #[error("failed to decode nonce:{0}")]
    NonceHexDecode(String),

    #[error("invalid nonce length")]
    InvalidNonceTextLength,

    #[error("invalid nonce length {got} (expect 8)")]
    InvalidNonceBytesLength { got: usize },

    #[error("invalid DeProto - nil {0} proto")]
    DeProtoNil(&'static str),

    #[error("invalid {field}: {source}")]
    DeProtoField {
        field: &'static str,
        #[source]
        source: Box<TypeError>,
    },

    #[error("invalid nonce: {0}")]
    DeProtoNonce(Box<NomError>),

    #[error("invalid content: {0}")]
    DeProtoContent(Box<NomError>),

    #[error("invalid momentum content at index {index}: {source}")]
    InvalidMomentumContentAt {
        index: usize,
        #[source]
        source: Box<TypeError>,
    },

    #[error("{}", InvalidDescendantPathDisplay { path: path.as_slice(), source: source.as_ref() })]
    InvalidDescendantPath {
        path: Vec<usize>,
        #[source]
        source: Box<NomError>,
    },

    #[error("amount string has {len} characters, more than the {max} of the largest valid amount")]
    AmountTooLong { len: usize, max: usize },

    #[error("descendant blocks nested deeper than {max} levels")]
    DescendantDepthExceeded { max: usize },

    #[error("descendant block at index {index} is null")]
    NullDescendant { index: usize },

    #[error("{0}")]
    Descendant(#[from] DescendantError),

    #[error("protobuf decode error: {0}")]
    ProtobufDecode(String),

    #[error("protobuf recursion depth exceeded: {0}")]
    ProtobufRecursionDepth(String),

    #[error("json error: {0}")]
    Json(String),

    #[error("rlp: cannot encode negative big.Int")]
    RlpNegativeAmount,

    #[error("rlp decode error: {0}")]
    RlpDecode(String),

    #[error("ed25519: bad public key length; length={0}")]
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

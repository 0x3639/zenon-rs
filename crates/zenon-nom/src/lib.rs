//! Network of Momentum core ledger data structures (`AccountBlock`, `Momentum`,
//! `MomentumContent`, `DetailedMomentum`, `Nonce`) with iterative Protobuf, JSON, and RLP codecs.
//!
//! 1:1 port of Go `chain/nom/`.

#![forbid(unsafe_code)]

pub mod account_block;
pub mod content;
pub mod error;
pub(crate) mod json;
pub mod momentum;
pub mod proto;
pub mod rlp;

pub use account_block::{
    de_proto_account_block, de_serialize_nonce, deserialize_account_block, is_receive_block,
    is_send_block, AccountBlock, AccountBlockMarshal, AccountBlockTransaction,
    DescendantBlockMarshals, DescendantBlocks, Nonce, NullDataAccountBlock,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_GENESIS_RECEIVE,
    BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND, MAX_AMOUNT_DIGITS, MAX_DESCENDANT_DEPTH,
    MAX_SERDE_RECURSION_DEPTH, NONCE_SIZE,
};
pub use content::{
    account_block_header_comparer, de_proto_momentum_content, new_momentum_content,
    new_momentum_content_from_refs, MomentumContent, ACCOUNT_BLOCK_HEADER_RAW_LEN,
};
pub use error::{DescendantError, NomError};
pub use momentum::{
    de_proto_momentum, deserialize_momentum, deserialize_momentum_header, DetailedMomentum,
    Momentum, MomentumHeader, MomentumTransaction, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
pub use proto::{AccountBlockProto, MomentumProto};
pub use rlp::{
    account_block_rlp_length, decode_account_block, decode_account_block_with_max_depth,
    decode_account_blocks, decode_detailed_momentum, decode_detailed_momentums, decode_momentum,
    encode_account_block, encode_account_block_into, encode_account_blocks,
    encode_detailed_momentum, encode_detailed_momentums, encode_momentum,
    validate_account_block_rlp,
};

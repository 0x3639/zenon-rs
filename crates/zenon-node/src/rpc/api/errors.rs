//! Shared JSON-RPC parameter validation errors (`rpc/api/errors.go`).
//!
//! All carry JSON-RPC error code `-32000`.

use zenon_common::errors::{new_error_with_code, ErrorWithCode};

pub fn err_page_size_param_too_big() -> ErrorWithCode {
    new_error_with_code(-32000, "page-size parameter is too big")
}

pub fn err_page_index_param_too_big() -> ErrorWithCode {
    new_error_with_code(-32000, "page-index parameter is too big")
}

pub fn err_count_param_too_big() -> ErrorWithCode {
    new_error_with_code(-32000, "count parameter is too big")
}

pub fn err_height_param_is_zero() -> ErrorWithCode {
    new_error_with_code(
        -32000,
        "height parameter must be strictly greater than zero",
    )
}

pub fn err_detailed_momentum_too_large() -> ErrorWithCode {
    new_error_with_code(-32000, "detailed momentum exceeds the response size limit")
}

/// `ledger.publishRawTransaction` was called without a block.
pub fn err_param_is_null() -> ErrorWithCode {
    new_error_with_code(-32000, "account block must not be null")
}

pub fn err_embedded_address_not_allowed() -> ErrorWithCode {
    new_error_with_code(
        -32000,
        "cannot publish a block for an embedded contract address",
    )
}

pub fn err_name_param_too_long() -> ErrorWithCode {
    new_error_with_code(-32000, "name parameter is too long")
}

pub fn err_list_param_too_big() -> ErrorWithCode {
    new_error_with_code(-32000, "list parameter is too big")
}

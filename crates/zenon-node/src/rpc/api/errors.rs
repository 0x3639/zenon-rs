//! Shared JSON-RPC parameter validation errors (`rpc/api/errors.go`).
//!
//! All carry JSON-RPC error code `-32000`.

use zenon_common::errors::{new_error_with_code, ErrorWithCode};

/// Refuses a page larger than `max`.
pub fn check_page_size(page_size: u32, max: u32) -> Result<(), ErrorWithCode> {
    if page_size > max {
        return Err(new_error_with_code(
            -32000,
            format!("pageSize {page_size} exceeds max {max}"),
        ));
    }
    Ok(())
}

/// Refuses height 0, then a `count` above `max`.
pub fn check_height_and_count(height: u64, count: u64, max: u64) -> Result<(), ErrorWithCode> {
    if height == 0 {
        return Err(new_error_with_code(-32000, "height must be >= 1"));
    }
    if count > max {
        return Err(new_error_with_code(
            -32000,
            format!("count {count} exceeds max {max}"),
        ));
    }
    Ok(())
}

pub fn err_unreceived_offset_too_big() -> ErrorWithCode {
    new_error_with_code(-32000, "pageIndex * pageSize must be < 10000")
}

pub fn err_detailed_momentum_too_large() -> ErrorWithCode {
    new_error_with_code(-32000, "detailed momentum exceeds the response size limit")
}

pub fn err_embedded_address_not_allowed() -> ErrorWithCode {
    new_error_with_code(
        -32000,
        "cannot publish a block for an embedded contract address",
    )
}

pub fn err_name_param_too_long() -> ErrorWithCode {
    new_error_with_code(-32000, "pillar name exceeds 40 bytes")
}

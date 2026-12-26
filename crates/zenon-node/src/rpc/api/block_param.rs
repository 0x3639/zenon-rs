//! The account block parameter of `ledger.publishRawTransaction`
//! (`parseIncomingAccountBlockJSON` of go-zenon-v1's `internal/rpc/json_format.go`).
//!
//! One pass over the text finds where every `descendantBlocks` list ends, so that each block can
//! then be read without looking at the blocks below it. The work grows with the length of the
//! text, however deep or wide the tree is. Members that are not part of a published block, such
//! as `pairedAccountBlock`, are skipped unread.

use zenon_common::encoding::base64::decode_base64;
use zenon_common::math::WireInt;
use zenon_common::types::HashHeight;
use zenon_nom::{AccountBlock, Nonce};

use crate::rpc::server::decode::{
    address, byte_array, hash, string, token_standard, unsigned, value_end, DecodeError,
    FirstTypeError, Members,
};
use crate::rpc::server::raw::{match_field, scan_string, scan_value, skip_ws, unquote};
use crate::rpc::server::RpcCallError;

/// Blocks accepted in one parameter, the root included (`maxIncomingAccountBlocks`).
const MAX_BLOCKS: usize = 10_000;
/// Digits accepted in an amount (`jsonx.MaxAmountDigits`).
const MAX_AMOUNT_DIGITS: usize = 77;

const DESCENDANT_BLOCKS: &str = "descendantBlocks";

/// The members of a block that are read; any other is ignored.
const FIELDS: [&str; 23] = [
    "version",
    "chainIdentifier",
    "blockType",
    "hash",
    "previousHash",
    "height",
    "momentumAcknowledged",
    "address",
    "toAddress",
    "amount",
    "tokenStandard",
    "fromBlockHash",
    DESCENDANT_BLOCKS,
    "data",
    "fusedPlasma",
    "difficulty",
    "nonce",
    "basePlasma",
    "usedPlasma",
    "totalPlasma",
    "changesHash",
    "publicKey",
    "signature",
];

fn refused(message: &str) -> RpcCallError {
    RpcCallError::invalid_params(format!("invalid argument 0: {message}"))
}

/// Reads the block with its descendants. The root keeps a negative amount, which the verifier
/// refuses in its turn; in a descendant it counts as zero.
pub(crate) fn parse_block_param(raw: &[u8]) -> Result<AccountBlock, RpcCallError> {
    let start = skip_ws(raw, 0);
    let invalid = |reason: &str| {
        refused(&format!(
            "account block JSON invalid or exceeds max depth: jsonx: {reason}"
        ))
    };
    if start == raw.len() {
        return Err(null_block());
    }
    let end = scan_value(raw, start).map_err(|err| {
        invalid(if err == "exceeded max depth" {
            "maximum JSON nesting depth exceeded"
        } else {
            "invalid JSON syntax"
        })
    })?;
    if skip_ws(raw, end) != raw.len() {
        return Err(invalid("trailing tokens after top-level JSON value"));
    }
    if raw[start] == b'n' {
        return Err(null_block());
    }
    BlockTree::new(&raw[..end]).read(start)
}

fn null_block() -> RpcCallError {
    RpcCallError::default_code("account block must not be null")
}

/// A position in the text and the number of the first list at or after it.
#[derive(Clone, Copy)]
struct Pos {
    offset: usize,
    list: usize,
}

/// A `descendantBlocks` list.
struct List {
    /// Offset just past its opening bracket.
    start: usize,
    end: Pos,
    /// Number of elements.
    len: usize,
}

struct BlockTree<'a> {
    raw: &'a [u8],
    /// Every `descendantBlocks` list of the block and of its descendants, by offset.
    lists: Vec<List>,
    /// Bytes walked over to find the end of a value.
    #[cfg(test)]
    skipped: std::cell::Cell<usize>,
}

/// A container the first pass is in.
enum Open {
    Block,
    /// A list of blocks, by number.
    Blocks(usize),
    Other,
}

impl<'a> BlockTree<'a> {
    fn new(raw: &'a [u8]) -> Self {
        Self {
            raw,
            lists: find_lists(raw),
            #[cfg(test)]
            skipped: std::cell::Cell::default(),
        }
    }

    fn skip(&self, from: usize) -> usize {
        let end = value_end(self.raw, from);
        #[cfg(test)]
        self.skipped.set(self.skipped.get() + end - from);
        end
    }

    /// Reads the block at `start`, then its descendants: every list from left to right, and of
    /// the lists still to be read always the one found last. Which of several errors a client
    /// sees depends on this order.
    fn read(&self, start: usize) -> Result<AccountBlock, RpcCallError> {
        let mut blocks = Vec::new();
        let mut children = Vec::new();
        let mut pending = Vec::new();
        let add = |pos: Pos, blocks: &mut Vec<AccountBlock>, pending: &mut Vec<_>| {
            let (block, list, end) = self.block(pos).map_err(|err| err.into_argument_error(0))?;
            if let Some(list) = list.filter(|list| self.lists[*list].len > 0) {
                pending.push((blocks.len(), list));
            }
            blocks.push(block);
            Ok::<Pos, RpcCallError>(end)
        };
        let root = Pos {
            offset: start,
            list: 0,
        };
        add(root, &mut blocks, &mut pending)?;
        while let Some((parent, number)) = pending.pop() {
            let list = &self.lists[number];
            // Counted before any element is read or stored.
            if list.len > MAX_BLOCKS - blocks.len() {
                return Err(refused(&format!(
                    "descendantBlocks exceeds max total blocks {MAX_BLOCKS}"
                )));
            }
            let first = blocks.len();
            let mut pos = Pos {
                offset: list.start,
                list: number + 1,
            };
            for _ in 0..list.len {
                // Past the bracket or the comma.
                pos.offset = skip_ws(self.raw, pos.offset);
                if self.raw[pos.offset] == b'n' {
                    return Err(refused("descendant block must not be null"));
                }
                pos = add(pos, &mut blocks, &mut pending)?;
                let child = &mut blocks[first..].last_mut().expect("just added");
                if child.address.is_zero()
                    && child.hash.is_zero()
                    && child.block_type == 0
                    && child.height == 0
                    && child.version == 0
                {
                    return Err(refused("descendant block must not be empty"));
                }
                if child.amount.is_negative() {
                    child.amount = WireInt::ZERO;
                }
                pos.offset = skip_ws(self.raw, pos.offset) + 1;
            }
            children.push((parent, first));
        }
        // Children come after their parent, so taking lists from the end finds every child
        // complete with its own descendants.
        while let Some((parent, first)) = children.pop() {
            let list = blocks.split_off(first);
            blocks[parent].descendant_blocks.extend(list);
        }
        Ok(blocks.swap_remove(0))
    }

    /// Reads the block at `pos` alone: the block, the number of its list of descendants, and the
    /// position after it.
    fn block(&self, pos: Pos) -> Result<(AccountBlock, Option<usize>, Pos), DecodeError> {
        let raw = self.raw;
        if raw[pos.offset] != b'{' {
            return Err(DecodeError::kind(&raw[pos.offset..]));
        }
        let mut block = AccountBlock::default();
        let mut descendants = None;
        let mut total_plasma = 0;
        let mut nonce = String::new();
        let mut errors = FirstTypeError::default();
        let mut next_list = pos.list;
        let mut members = Members::new(raw, pos.offset);
        while let Some(name) = members.next_name() {
            let start = members.pos;
            let field = match_field(&name, &FIELDS).unwrap_or_default();
            if field == DESCENDANT_BLOCKS {
                match raw[start] {
                    b'[' => {
                        descendants = Some(next_list);
                        let end = self.lists[next_list].end;
                        (members.pos, next_list) = (end.offset, end.list);
                        continue;
                    }
                    b'n' => descendants = None,
                    _ => errors.keep(field, DecodeError::kind(&raw[start..])),
                }
            }
            members.pos = self.skip(start);
            let value = &raw[start..members.pos];
            let integer = || unsigned(value, u64::MAX);
            match field {
                "version" => errors.set(field, &mut block.version, integer()),
                "chainIdentifier" => errors.set(field, &mut block.chain_identifier, integer()),
                "blockType" => errors.set(field, &mut block.block_type, integer()),
                "height" => errors.set(field, &mut block.height, integer()),
                "fusedPlasma" => errors.set(field, &mut block.fused_plasma, integer()),
                "difficulty" => errors.set(field, &mut block.difficulty, integer()),
                "basePlasma" => errors.set(field, &mut block.base_plasma, integer()),
                "usedPlasma" => errors.set(field, &mut block.total_plasma, integer()),
                "totalPlasma" => errors.set(field, &mut total_plasma, integer()),
                "nonce" => errors.set(field, &mut nonce, string(value)),
                "momentumAcknowledged" => {
                    acknowledgement(value, &mut block.momentum_acknowledged, &mut errors)?;
                }
                // Types with a decoder of their own: their errors stop Go's decoder.
                "hash" => set(field, &mut block.hash, hash(value))?,
                "previousHash" => set(field, &mut block.previous_hash, hash(value))?,
                "fromBlockHash" => set(field, &mut block.from_block_hash, hash(value))?,
                "changesHash" => set(field, &mut block.changes_hash, hash(value))?,
                "address" => set(field, &mut block.address, address(value))?,
                "toAddress" => set(field, &mut block.to_address, address(value))?,
                "tokenStandard" => set(field, &mut block.token_standard, token_standard(value))?,
                "amount" => block.amount = amount(value)?,
                "data" => block.data = bytes(value)?,
                "publicKey" => block.public_key = bytes(value)?,
                "signature" => block.signature = bytes(value)?,
                _ => {}
            }
        }
        errors.into_result()?;
        if block.total_plasma == 0 {
            block.total_plasma = total_plasma;
        }
        // A nonce that is not 8 bytes of hex counts as zero.
        block.nonce = Nonce::from_hex(&nonce).unwrap_or_default();
        let end = Pos {
            offset: members.pos,
            list: next_list,
        };
        Ok((block, descendants, end))
    }
}

/// Finds every list of descendants. `raw` is valid JSON.
fn find_lists(raw: &[u8]) -> Vec<List> {
    let mut lists: Vec<List> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let mut pos = skip_ws(raw, 0);
    // Whether the value at `pos` belongs to a member named `descendantBlocks` of a block.
    let mut of_descendants = false;
    while let Some(&byte) = raw.get(pos) {
        if !matches!(
            byte,
            b' ' | b'\t' | b'\n' | b'\r' | b',' | b':' | b']' | b'}'
        ) {
            if let Some(Open::Blocks(number)) = open.last() {
                lists[*number].len += 1;
            }
        }
        match byte {
            b'"' => {
                let end = scan_string(raw, pos).unwrap_or(raw.len());
                let is_name = raw.get(skip_ws(raw, end)) == Some(&b':');
                of_descendants = is_name
                    && matches!(open.last(), Some(Open::Block))
                    && match_field(&unquote(&raw[pos..end]), &[DESCENDANT_BLOCKS]).is_some();
                pos = end;
                continue;
            }
            b'{' => {
                let is_block = matches!(open.last(), None | Some(Open::Blocks(_)));
                open.push(if is_block { Open::Block } else { Open::Other });
                of_descendants = false;
            }
            b'[' if of_descendants => {
                open.push(Open::Blocks(lists.len()));
                let start = pos + 1;
                let end = Pos { offset: 0, list: 0 };
                lists.push(List { start, end, len: 0 });
                of_descendants = false;
            }
            b'[' => open.push(Open::Other),
            b'}' | b']' => {
                if let Some(Open::Blocks(number)) = open.pop() {
                    lists[number].end = Pos {
                        offset: pos + 1,
                        list: lists.len(),
                    };
                }
            }
            b' ' | b'\t' | b'\n' | b'\r' | b',' | b':' => {}
            _ => {
                pos = value_end(raw, pos);
                continue;
            }
        }
        pos += 1;
    }
    lists
}

fn set<T>(
    field: &str,
    target: &mut T,
    value: Result<Option<T>, DecodeError>,
) -> Result<(), DecodeError> {
    if let Some(value) = value.map_err(|err| err.in_field(field))? {
        *target = value;
    }
    Ok(())
}

fn acknowledgement(
    raw: &[u8],
    target: &mut HashHeight,
    errors: &mut FirstTypeError,
) -> Result<(), DecodeError> {
    const FIELD: &str = "momentumAcknowledged";
    match raw[0] {
        b'n' => *target = HashHeight::default(),
        b'{' => {
            let mut members = Members::new(raw, 0);
            let mut inner = FirstTypeError::default();
            while let Some(name) = members.next_name() {
                let start = members.pos;
                members.pos = value_end(raw, start);
                let value = &raw[start..members.pos];
                match match_field(&name, &["hash", "height"]) {
                    Some(name @ "hash") => set(name, &mut target.hash, hash(value))
                        .map_err(|err| err.in_field(FIELD))?,
                    Some(name) => {
                        inner.set(name, &mut target.height, unsigned(value, u64::MAX));
                    }
                    None => {}
                }
            }
            if let Err(err) = inner.into_result() {
                errors.keep(FIELD, err);
            }
        }
        _ => errors.keep(FIELD, DecodeError::kind(raw)),
    }
    Ok(())
}

/// Reads an amount (`incomingAmount`): a string, taken for zero unless it is a decimal number.
fn amount(raw: &[u8]) -> Result<WireInt, DecodeError> {
    let invalid = |reason: &str| DecodeError::Rpc(refused(&format!("invalid amount: {reason}")));
    let text = match string(raw) {
        Ok(None) => return Ok(WireInt::ZERO),
        Ok(Some(text)) => text,
        Err(_) => return Err(invalid("amount must be a base-10 string")),
    };
    // A leading plus sign counts as a digit, a minus sign does not.
    if text.strip_prefix('-').unwrap_or(&text).len() > MAX_AMOUNT_DIGITS {
        return Err(invalid("jsonx: amount exceeds maximum digits"));
    }
    Ok(WireInt::from_go_string(&text))
}

/// Reads bytes given in base64 or as an array of numbers (`B64Bytes`).
fn bytes(raw: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let decoded = if raw[0] == b'[' {
        byte_array(raw)
    } else {
        match string(raw) {
            Ok(None) => return Ok(Vec::new()),
            Ok(Some(text)) => return decode_base64(&text).map_err(DecodeError::text),
            Err(err) => Err(err),
        }
    };
    decoded.map_err(|err| DecodeError::Text(format!("invalid base64 value: {}", err.message())))
}

#[cfg(test)]
#[path = "block_param_tests.rs"]
mod tests;

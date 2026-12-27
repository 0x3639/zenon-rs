//! Bridge embedded contract (`vm/embedded/implementation/bridge.go` & `bridge_test.go`).
//!
//! 1:1 port of Go `bridge.go` (all 20 embedded methods, ECDSA secp256k1 recovery/decompression,
//! EVM/NoM ABI message builders, PR #347 pre/post-`DynamicPlasmaSpork` coordinate padding,
//! `DynamicPlasmaSpork` send-rule overrides for `UpdateWrapRequest`, `UnwrapToken`,
//! `NominateGuardians`, and `ChangeTssECDSAPubKey`, time challenges, and guardian majority
//! governance).

use zenon_abi::abi::{go_strings_to_lower, AbiValue, Argument, Arguments};
use zenon_abi::constants::{
    PlasmaTable, VmError, COMPRESSED_ECDSA_PUB_KEY_LENGTH, DECOMPRESSED_ECDSA_PUB_KEY_LENGTH,
    ECDSA_SIGNATURE_LENGTH, ECDSA_SIGNATURE_STRING_MAX_LENGTH, MAXIMUM_FEE,
};
use zenon_abi::definition::{
    self, BridgeInfoVariable, ChangeEcdsaPubKeyParam, DefinitionError, NetworkInfoParam,
    NetworkInfoVariable, OrchestratorInfo, OrchestratorInfoParam, RedeemParam, RevokeUnwrapParam,
    SetNetworkMetadataParam, TokenPair, TokenPairParam, UnwrapTokenParam, UnwrapTokenRequest,
    UpdateWrapRequestParam, WrapTokenParam, WrapTokenRequest, ABI_BRIDGE, ABI_TOKEN, ADDRESS_TY,
    BURN_METHOD_NAME, CHANGE_ADMINISTRATOR_METHOD_NAME, CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
    EVM_CLASS, MINT_METHOD_NAME, NOM_CLASS, STRING_TY, UINT256_TY,
};
use zenon_abi::GoString;
use zenon_common::crypto::{
    self, decode_base64_go_std, encode_base64_std, secp256k1_decompress_pubkey,
    secp256k1_decompress_pubkey_minimal_coords, secp256k1_recover_pubkey,
};
use zenon_common::encoding::decode_hex;
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, I512, U256, U512};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    Address, ZenonTokenStandard, BRIDGE_CONTRACT, QSR_TOKEN_STANDARD, TOKEN_CONTRACT,
    ZNN_TOKEN_STANDARD,
};
use zenon_common::zdebug;
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::implementation::common::{
    check_nominated_guardians, check_security_initialized, time_challenge,
};
use crate::embedded::implementation::group_a::liquidity::tally_guardian_majority;
use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::EmbeddedVmCtx;

/// Converts a big-endian byte slice into the `I512` value that Go's
/// `abi.Pack([uint256], [new(big.Int).SetBytes(bytes)])` encodes (low 32 bytes, unsigned).
#[inline]
fn be_bytes_to_uint256_i512(bytes: &[u8]) -> I512 {
    let tail = &bytes[bytes.len().saturating_sub(32)..];
    let val = U256::from_be_slice(tail).unwrap_or(U256::ZERO);
    I512::from_uint(val.widen::<8>())
}

/// Checks whether `s` is a valid 20-byte Ethereum hex address (40 hex chars with optional `0x`/`0X`
/// prefix), matching `go-ethereum/common.IsHexAddress`.
pub fn is_evm_hex_address(s: &[u8]) -> bool {
    let body = strip_0x_prefix(s);
    body.len() == 40 && body.iter().all(u8::is_ascii_hexdigit)
}

/// Decodes an Ethereum hex address string into 20 raw bytes, matching
/// `go-ethereum/common.HexToAddress` (`FromHex` + `BytesToAddress`).
pub fn evm_hex_to_address(s: &[u8]) -> [u8; 20] {
    let body = strip_0x_prefix(s);
    let mut padded = Vec::with_capacity(body.len() + 1);
    if body.len() % 2 == 1 {
        padded.push(b'0');
    }
    padded.extend_from_slice(body);
    let raw = std::str::from_utf8(&padded)
        .ok()
        .and_then(|hex_str| decode_hex(hex_str).ok())
        .unwrap_or_default();
    let mut out = [0u8; 20];
    if raw.len() >= 20 {
        out.copy_from_slice(&raw[raw.len() - 20..]);
    } else {
        out[20 - raw.len()..].copy_from_slice(&raw);
    }
    out
}

#[inline]
fn strip_0x_prefix(s: &[u8]) -> &[u8] {
    if s.len() >= 2 && s[0] == b'0' && (s[1] == b'x' || s[1] == b'X') {
        &s[2..]
    } else {
        s
    }
}

const JSON_MAX_NESTING_DEPTH: usize = 10_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonParseState {
    ObjectKey,
    ObjectValue,
    ArrayValue,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonScanStep {
    BeginValue,
    BeginValueOrEmpty,
    BeginStringOrEmpty,
    BeginString,
    EndValue,
    EndTop,
    InString,
    InStringEsc,
    InStringEscU,
    InStringEscU1,
    InStringEscU12,
    InStringEscU123,
    Neg,
    Zero,
    One,
    Dot,
    DotZero,
    Exp,
    ExpSign,
    ExpZero,
    LitT,
    LitTr,
    LitTru,
    LitF,
    LitFa,
    LitFal,
    LitFals,
    LitN,
    LitNu,
    LitNul,
}

#[inline]
const fn is_json_space(c: u8) -> bool {
    c <= b' ' && (c == b' ' || c == b'\t' || c == b'\r' || c == b'\n')
}

#[inline]
fn is_valid_go_json_f64(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|num| num.parse::<f64>().ok())
        .is_some_and(f64::is_finite)
}

struct GoJsonScanner {
    step: JsonScanStep,
    end_top: bool,
    parse_state: Vec<JsonParseState>,
    num_start: Option<usize>,
}

impl GoJsonScanner {
    fn new() -> Self {
        Self {
            step: JsonScanStep::BeginValue,
            end_top: false,
            parse_state: Vec::new(),
            num_start: None,
        }
    }

    fn push_parse_state(&mut self, state: JsonParseState) -> bool {
        self.parse_state.push(state);
        self.parse_state.len() <= JSON_MAX_NESTING_DEPTH
    }

    fn pop_parse_state(&mut self) {
        self.parse_state.pop();
        if self.parse_state.is_empty() {
            self.step = JsonScanStep::EndTop;
            self.end_top = true;
        } else {
            self.step = JsonScanStep::EndValue;
        }
    }

    fn finish_number(&mut self, input: &[u8], end: usize) -> bool {
        if let Some(start) = self.num_start.take() {
            is_valid_go_json_f64(&input[start..end])
        } else {
            true
        }
    }

    fn step_begin_value(&mut self, c: u8, idx: usize) -> bool {
        if is_json_space(c) {
            return true;
        }
        match c {
            b'{' => {
                self.step = JsonScanStep::BeginStringOrEmpty;
                self.push_parse_state(JsonParseState::ObjectKey)
            }
            b'[' => {
                self.step = JsonScanStep::BeginValueOrEmpty;
                self.push_parse_state(JsonParseState::ArrayValue)
            }
            b'"' => {
                self.step = JsonScanStep::InString;
                true
            }
            b'-' => {
                self.num_start = Some(idx);
                self.step = JsonScanStep::Neg;
                true
            }
            b'0' => {
                self.num_start = Some(idx);
                self.step = JsonScanStep::Zero;
                true
            }
            b'1'..=b'9' => {
                self.num_start = Some(idx);
                self.step = JsonScanStep::One;
                true
            }
            b't' => {
                self.step = JsonScanStep::LitT;
                true
            }
            b'f' => {
                self.step = JsonScanStep::LitF;
                true
            }
            b'n' => {
                self.step = JsonScanStep::LitN;
                true
            }
            _ => false,
        }
    }

    fn step_begin_string(&mut self, c: u8) -> bool {
        if is_json_space(c) {
            return true;
        }
        if c == b'"' {
            self.step = JsonScanStep::InString;
            return true;
        }
        false
    }

    fn step_end_value(&mut self, c: u8) -> bool {
        let Some(&ps) = self.parse_state.last() else {
            self.step = JsonScanStep::EndTop;
            self.end_top = true;
            return is_json_space(c);
        };
        if is_json_space(c) {
            self.step = JsonScanStep::EndValue;
            return true;
        }
        match ps {
            JsonParseState::ObjectKey => {
                if c == b':' {
                    if let Some(top) = self.parse_state.last_mut() {
                        *top = JsonParseState::ObjectValue;
                    }
                    self.step = JsonScanStep::BeginValue;
                    true
                } else {
                    false
                }
            }
            JsonParseState::ObjectValue => match c {
                b',' => {
                    if let Some(top) = self.parse_state.last_mut() {
                        *top = JsonParseState::ObjectKey;
                    }
                    self.step = JsonScanStep::BeginString;
                    true
                }
                b'}' => {
                    self.pop_parse_state();
                    true
                }
                _ => false,
            },
            JsonParseState::ArrayValue => match c {
                b',' => {
                    self.step = JsonScanStep::BeginValue;
                    true
                }
                b']' => {
                    self.pop_parse_state();
                    true
                }
                _ => false,
            },
        }
    }

    fn step_zero(&mut self, input: &[u8], idx: usize, c: u8) -> bool {
        match c {
            b'.' => {
                self.step = JsonScanStep::Dot;
                true
            }
            b'e' | b'E' => {
                self.step = JsonScanStep::Exp;
                true
            }
            _ => self.finish_number(input, idx) && self.step_end_value(c),
        }
    }

    fn step_exp_sign(&mut self, c: u8) -> bool {
        if c.is_ascii_digit() {
            self.step = JsonScanStep::ExpZero;
            true
        } else {
            false
        }
    }

    fn step_byte(&mut self, input: &[u8], idx: usize, c: u8) -> bool {
        match self.step {
            JsonScanStep::BeginValue => self.step_begin_value(c, idx),
            JsonScanStep::BeginValueOrEmpty => {
                if is_json_space(c) {
                    true
                } else if c == b']' {
                    self.step_end_value(c)
                } else {
                    self.step_begin_value(c, idx)
                }
            }
            JsonScanStep::BeginStringOrEmpty => {
                if is_json_space(c) {
                    true
                } else if c == b'}' {
                    if let Some(top) = self.parse_state.last_mut() {
                        *top = JsonParseState::ObjectValue;
                    }
                    self.step_end_value(c)
                } else {
                    self.step_begin_string(c)
                }
            }
            JsonScanStep::BeginString => self.step_begin_string(c),
            JsonScanStep::EndValue => self.step_end_value(c),
            JsonScanStep::EndTop => is_json_space(c),
            JsonScanStep::InString => match c {
                b'"' => {
                    self.step = JsonScanStep::EndValue;
                    true
                }
                b'\\' => {
                    self.step = JsonScanStep::InStringEsc;
                    true
                }
                0x00..=0x1f => false,
                _ => true,
            },
            JsonScanStep::InStringEsc => match c {
                b'b' | b'f' | b'n' | b'r' | b't' | b'\\' | b'/' | b'"' => {
                    self.step = JsonScanStep::InString;
                    true
                }
                b'u' => {
                    self.step = JsonScanStep::InStringEscU;
                    true
                }
                _ => false,
            },
            JsonScanStep::InStringEscU => {
                if c.is_ascii_hexdigit() {
                    self.step = JsonScanStep::InStringEscU1;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::InStringEscU1 => {
                if c.is_ascii_hexdigit() {
                    self.step = JsonScanStep::InStringEscU12;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::InStringEscU12 => {
                if c.is_ascii_hexdigit() {
                    self.step = JsonScanStep::InStringEscU123;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::InStringEscU123 => {
                if c.is_ascii_hexdigit() {
                    self.step = JsonScanStep::InString;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::Neg => match c {
                b'0' => {
                    self.step = JsonScanStep::Zero;
                    true
                }
                b'1'..=b'9' => {
                    self.step = JsonScanStep::One;
                    true
                }
                _ => false,
            },
            JsonScanStep::One => {
                if c.is_ascii_digit() {
                    true
                } else {
                    self.step_zero(input, idx, c)
                }
            }
            JsonScanStep::Zero => self.step_zero(input, idx, c),
            JsonScanStep::Dot => {
                if c.is_ascii_digit() {
                    self.step = JsonScanStep::DotZero;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::DotZero => {
                if c.is_ascii_digit() {
                    true
                } else if c == b'e' || c == b'E' {
                    self.step = JsonScanStep::Exp;
                    true
                } else {
                    self.finish_number(input, idx) && self.step_end_value(c)
                }
            }
            JsonScanStep::Exp => {
                if c == b'+' || c == b'-' {
                    self.step = JsonScanStep::ExpSign;
                    true
                } else {
                    self.step_exp_sign(c)
                }
            }
            JsonScanStep::ExpSign => self.step_exp_sign(c),
            JsonScanStep::ExpZero => {
                if c.is_ascii_digit() {
                    true
                } else {
                    self.finish_number(input, idx) && self.step_end_value(c)
                }
            }
            JsonScanStep::LitT => {
                if c == b'r' {
                    self.step = JsonScanStep::LitTr;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::LitTr => {
                if c == b'u' {
                    self.step = JsonScanStep::LitTru;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::LitTru => {
                if c == b'e' {
                    self.step = JsonScanStep::EndValue;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::LitF => {
                if c == b'a' {
                    self.step = JsonScanStep::LitFa;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::LitFa => {
                if c == b'l' {
                    self.step = JsonScanStep::LitFal;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::LitFal => {
                if c == b's' {
                    self.step = JsonScanStep::LitFals;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::LitFals => {
                if c == b'e' {
                    self.step = JsonScanStep::EndValue;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::LitN => {
                if c == b'u' {
                    self.step = JsonScanStep::LitNu;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::LitNu => {
                if c == b'l' {
                    self.step = JsonScanStep::LitNul;
                    true
                } else {
                    false
                }
            }
            JsonScanStep::LitNul => {
                if c == b'l' {
                    self.step = JsonScanStep::EndValue;
                    true
                } else {
                    false
                }
            }
        }
    }

    fn finish(&mut self, input: &[u8]) -> bool {
        if self.end_top {
            return true;
        }
        self.step_byte(input, input.len(), b' ') && self.end_top
    }
}

/// Reports whether `s` parses as a single JSON value (`implementation.IsJSON`).
///
/// Zero-DOM iterative port of Go's `encoding/json.Unmarshal(s, &js)` (`scanner.go` state machine +
/// `decode.go` `float64` range check): enforces Go's 10,000 nesting depth limit, accepts lone
/// UTF-16 `\uD800`..`\uDFFF` escapes and raw non-UTF-8 bytes (`>= 0x20`) inside strings, and
/// rejects control bytes (`< 0x20`), invalid escapes, trailing data, and `f64`-overflowing numbers.
pub fn is_json(s: &[u8]) -> bool {
    let mut scanner = GoJsonScanner::new();
    for (idx, &c) in s.iter().enumerate() {
        if !scanner.step_byte(s, idx, c) {
            return false;
        }
    }
    scanner.finish(s)
}

/// Verifies a recoverable secp256k1 ECDSA signature over a 32-byte `message` digest
/// (`implementation.CheckECDSASignature`).
pub fn check_ecdsa_signature(
    message: &[u8],
    pub_key_str: &str,
    signature_str: &str,
) -> ExecResult<bool> {
    let pub_key = decode_base64_go_std(pub_key_str).map_err(|_| VmError::InvalidB64Decode)?;
    if pub_key.len() != DECOMPRESSED_ECDSA_PUB_KEY_LENGTH {
        return Err(VmError::InvalidDecompressedEcdsaPubKeyLength.into());
    }

    let signature = decode_base64_go_std(signature_str).map_err(|_| VmError::InvalidB64Decode)?;
    if signature.len() != ECDSA_SIGNATURE_LENGTH {
        return Err(VmError::InvalidEcdsaSignature.into());
    }

    let rec_pub_key = secp256k1_recover_pubkey(message, &signature)
        .map_err(|_| VmError::InvalidEcdsaSignature)?;
    if pub_key.as_slice() != rec_pub_key.as_slice() {
        return Err(VmError::InvalidEcdsaSignature.into());
    }

    Ok(true)
}

/// Dynamic-Plasma-spork rule for `UpdateWrapRequest` and `UnwrapToken`, on send and on receive:
/// rejects signature strings longer than [`ECDSA_SIGNATURE_STRING_MAX_LENGTH`] (`88` bytes)
/// (`implementation.CheckSignatureStringLength`, go-zenon-v1 #156).
pub fn check_signature_string_length(signature: &[u8]) -> ExecResult<()> {
    if signature.len() > ECDSA_SIGNATURE_STRING_MAX_LENGTH {
        return Err(VmError::InvalidEcdsaSignature.into());
    }
    Ok(())
}

/// Dynamic-Plasma-spork send rule for `ChangeTssECDSAPubKey` (PR #347): rejects base64 payloads
/// that fail to decode to 33 bytes or do not decompress to a point on secp256k1
/// (`implementation.CheckCompressedECDSAPubKey`).
pub fn check_compressed_ecdsa_pub_key(pub_key_b64: &str) -> ExecResult<()> {
    let pub_key = decode_base64_go_std(pub_key_b64).map_err(|_| VmError::InvalidB64Decode)?;
    if pub_key.len() != COMPRESSED_ECDSA_PUB_KEY_LENGTH {
        return Err(VmError::InvalidCompressedEcdsaPubKeyLength.into());
    }
    secp256k1_decompress_pubkey(&pub_key).map_err(|_| VmError::InvalidCompressedEcdsaPubKey)?;
    Ok(())
}

/// Combined readiness gate in front of every token-moving bridge call (`WrapToken`,
/// `UpdateWrapRequest`, `UnwrapToken`, `Redeem`) (`implementation.CanPerformAction`).
pub fn can_perform_action(
    context: &EmbeddedVmCtx<'_>,
) -> ExecResult<(BridgeInfoVariable, OrchestratorInfo)> {
    let bridge_info = check_bridge_initialized(context)?;
    check_security_initialized(context)?;
    check_bridge_halted(&bridge_info, context)?;
    let orchestrator_info = check_orchestrator_info_initialized(context)?;
    Ok((bridge_info, orchestrator_info))
}

/// Returns the bridge state, failing with [`VmError::BridgeNotInitialized`] while no TSS public
/// key is installed or the administrator is zero (`implementation.CheckBridgeInitialized`).
pub fn check_bridge_initialized(context: &EmbeddedVmCtx<'_>) -> ExecResult<BridgeInfoVariable> {
    let bridge_info =
        definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
            .map_err(ExecError::from_revert_def)?;
    if bridge_info.compressed_tss_ecdsa_pub_key.is_empty() || bridge_info.administrator.is_zero() {
        return Err(VmError::BridgeNotInitialized.into());
    }
    Ok(bridge_info)
}

/// Returns the orchestrator configuration, failing with [`VmError::OrchestratorNotInitialized`]
/// while any of the four required parameters is zero
/// (`implementation.CheckOrchestratorInfoInitialized`).
pub fn check_orchestrator_info_initialized(
    context: &EmbeddedVmCtx<'_>,
) -> ExecResult<OrchestratorInfo> {
    let info = definition::get_orchestrator_info_variable(&context.storage())
        .map_err(ExecError::from_revert_def)?;
    if info.window_size == 0
        || info.key_gen_threshold == 0
        || info.confirmations_to_finality == 0
        || info.estimated_momentum_time == 0
    {
        return Err(VmError::OrchestratorNotInitialized.into());
    }
    Ok(info)
}

/// Fails with [`VmError::BridgeHalted`] while the bridge is halted or still inside its post-unhalt
/// cooldown window (`implementation.CheckBridgeHalted`).
pub fn check_bridge_halted(
    bridge_info: &BridgeInfoVariable,
    context: &EmbeddedVmCtx<'_>,
) -> ExecResult<()> {
    let momentum = context
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
    if bridge_info.halted {
        return Err(VmError::BridgeHalted.into());
    }
    if bridge_info
        .unhalted_at
        .saturating_add(bridge_info.unhalt_duration_in_momentums)
        >= momentum.height
    {
        return Err(VmError::BridgeHalted.into());
    }
    Ok(())
}

/// Looks up a token pair on `(network_class, chain_id)` matching either a ZTS string or an EVM
/// token address (`implementation.CheckNetworkAndPairExist`).
pub fn check_network_and_pair_exist(
    context: &EmbeddedVmCtx<'_>,
    network_class: u32,
    chain_id: u32,
    zts_or_token: &str,
) -> ExecResult<TokenPair> {
    let network =
        definition::get_network_info_variable(&context.storage(), network_class, chain_id)
            .map_err(ExecError::from_revert_def)?;
    if network.name.is_empty() {
        return Err(VmError::UnknownNetwork.into());
    }
    for pair in network.token_pairs_slice() {
        let zts = pair.token_standard.to_string();
        if zts_or_token == zts || pair.token_address == zts_or_token {
            return Ok(pair.clone());
        }
    }
    Err(VmError::TokenNotFound.into())
}

/// Wraps a 32-byte digest in the Ethereum personal-sign envelope and hashes it with legacy
/// Keccak-256 (`implementation.GetMessageToSignEvm`).
pub fn get_message_to_sign_evm(data: &[u8]) -> ExecResult<[u8; 32]> {
    if data.len() != 32 {
        return Err(ExecError::revert_msg("data len is not 32"));
    }
    Ok(crypto::keccak256(&[
        b"\x19Ethereum Signed Message:\n32",
        data,
    ]))
}

/// Produces the final digest signed by the TSS key according to `network_class`
/// (`implementation.HashByNetworkClass`):
/// - `NOM_CLASS (1)`: FIPS-202 SHA3-256
/// - `EVM_CLASS (2)`: `GetMessageToSignEvm(Keccak256(data))`
pub fn hash_by_network_class(data: &[u8], network_class: u32) -> ExecResult<[u8; 32]> {
    match network_class {
        NOM_CLASS => Ok(crypto::hash_bytes(data)),
        EVM_CLASS => get_message_to_sign_evm(&crypto::keccak256_bytes(data)),
        _ => Err(ExecError::revert_msg("network type not supported")),
    }
}

/// Builds the TSS signing digest for a wrap request (`implementation.GetWrapTokenRequestMessage`).
pub fn get_wrap_token_request_message(
    request: &WrapTokenRequest,
    contract_address: &[u8; 20],
) -> ExecResult<[u8; 32]> {
    let args = Arguments::new(vec![
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", ADDRESS_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", ADDRESS_TY.clone()),
        Argument::new("", ADDRESS_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
    ]);
    let net_amount = request
        .amount
        .checked_sub(request.fee)
        .ok_or_else(|| ExecError::vm_panic("wrap net_amount overflow"))?;
    let message_bytes = args
        .pack(&[
            AbiValue::from(I512::from_u64(u64::from(request.network_class))),
            AbiValue::from(I512::from_u64(u64::from(request.chain_id))),
            AbiValue::Address(Address(*contract_address)),
            AbiValue::from(be_bytes_to_uint256_i512(request.id.bytes())),
            AbiValue::Address(Address(evm_hex_to_address(request.to_address.as_bytes()))),
            AbiValue::Address(Address(evm_hex_to_address(
                request.token_address.as_bytes(),
            ))),
            AbiValue::from(net_amount),
        ])
        .map_err(ExecError::from_dwe_abi)?;
    hash_by_network_class(&message_bytes, request.network_class)
}

/// Builds the TSS signing digest for an unwrap request
/// (`implementation.GetUnwrapTokenRequestMessage`).
pub fn get_unwrap_token_request_message(param: &UnwrapTokenParam) -> ExecResult<[u8; 32]> {
    let args = Arguments::new(vec![
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", ADDRESS_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
    ]);
    let message_bytes = args
        .pack(&[
            AbiValue::from(I512::from_u64(u64::from(param.network_class))),
            AbiValue::from(I512::from_u64(u64::from(param.chain_id))),
            AbiValue::from(be_bytes_to_uint256_i512(param.transaction_hash.bytes())),
            AbiValue::from(I512::from_u64(u64::from(param.log_index))),
            AbiValue::from(be_bytes_to_uint256_i512(param.to_address.bytes())),
            AbiValue::Address(Address(evm_hex_to_address(param.token_address.as_bytes()))),
            AbiValue::from(param.amount),
        ])
        .map_err(ExecError::from_dwe_abi)?;
    hash_by_network_class(&message_bytes, param.network_class)
}

/// Builds the TSS signing digest for basic administrative actions (`Halt`)
/// (`implementation.GetBasicMethodMessage`).
pub fn get_basic_method_message(
    method_name: &str,
    tss_nonce: u64,
    network_class: u32,
    chain_id: u64,
) -> ExecResult<[u8; 32]> {
    let args = Arguments::new(vec![
        Argument::new("", STRING_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
    ]);
    let message_bytes = args
        .pack(&[
            AbiValue::String(method_name.to_owned()),
            AbiValue::from(I512::from_u64(u64::from(network_class))),
            AbiValue::from(I512::from_u64(chain_id)),
            AbiValue::from(I512::from_u64(tss_nonce)),
        ])
        .map_err(ExecError::from_dwe_abi)?;
    hash_by_network_class(&message_bytes, network_class)
}

/// Builds the SHA3-256 signing digest for non-administrator TSS key rotation
/// (`implementation.GetChangePubKeyMessage`).
pub fn get_change_pub_key_message(
    method_name: &str,
    network_class: u32,
    chain_id: u64,
    tss_nonce: u64,
    pub_key: &str,
) -> ExecResult<[u8; 32]> {
    let args = Arguments::new(vec![
        Argument::new("", STRING_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
        Argument::new("", UINT256_TY.clone()),
    ]);
    let pub_key_bytes =
        decode_base64_go_std(pub_key).map_err(|e| ExecError::revert_msg(e.to_string()))?;

    let mut values = vec![
        AbiValue::String(method_name.to_owned()),
        AbiValue::from(I512::from_u64(u64::from(network_class))),
        AbiValue::from(I512::from_u64(chain_id)),
        AbiValue::from(I512::from_u64(tss_nonce)),
    ];
    if method_name == CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME {
        if pub_key_bytes.is_empty() {
            return Err(VmError::InvalidCompressedEcdsaPubKeyLength.into());
        }
        values.push(AbiValue::from(be_bytes_to_uint256_i512(
            &pub_key_bytes[1..],
        )));
    } else if method_name == CHANGE_ADMINISTRATOR_METHOD_NAME {
        values.push(AbiValue::from(be_bytes_to_uint256_i512(&pub_key_bytes)));
    }

    let message_bytes = args.pack(&values).map_err(ExecError::from_dwe_abi)?;
    Ok(crypto::hash_bytes(&message_bytes))
}

// =========================================================================
// 1. WrapTokenMethod
// =========================================================================

/// `WrapToken` embedded method (`implementation.WrapTokenMethod`).
#[derive(Debug, Clone, Copy)]
pub struct WrapTokenMethod {
    pub method_name: &'static str,
}

impl WrapTokenMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<WrapTokenParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(WrapTokenParam {
            network_class: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            chain_id: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            to_address: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for WrapTokenMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if !is_evm_hex_address(param.to_address.as_bytes()) {
            return Err(VmError::ForbiddenParam.into());
        }
        if !block.amount.is_positive() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[
                    param.network_class.into(),
                    param.chain_id.into(),
                    AbiValue::from(&param.to_address),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        can_perform_action(context)?;

        let token_pair = check_network_and_pair_exist(
            context,
            param.network_class,
            param.chain_id,
            &send_block.token_standard.to_string(),
        )?;
        if !token_pair.bridgeable {
            return Err(VmError::TokenNotBridgeable.into());
        }
        let sent_u256 = send_block
            .amount
            .as_u256()
            .ok_or_else(|| ExecError::vm_panic("wrap amount exceeds U256"))?;
        let sent_i512 = I512::from_uint(sent_u256.widen::<8>());
        if sent_i512 < token_pair.min_amount {
            return Err(VmError::InvalidMinAmount.into());
        }

        let frontier_momentum = context
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;

        let fee_u512 = sent_u256
            .widen::<8>()
            .checked_mul(U512::from_u64(u64::from(token_pair.fee_percentage)))
            .ok_or_else(|| ExecError::vm_panic("wrap fee overflow"))?
            .div_rem_u64(u64::from(MAXIMUM_FEE))
            .0;
        let fee_u256 = fee_u512
            .try_narrow::<4>()
            .ok_or_else(|| ExecError::vm_panic("wrap fee exceeds U256"))?;
        let fee_i512 = I512::from_uint(fee_u256.widen::<8>());
        let request = WrapTokenRequest {
            network_class: param.network_class,
            chain_id: param.chain_id,
            id: send_block.hash,
            to_address: GoString::from(go_strings_to_lower(&param.to_address.to_string_lossy())),
            token_standard: send_block.token_standard,
            token_address: token_pair.token_address,
            amount: sent_i512,
            fee: fee_i512,
            signature: GoString::new(),
            creation_momentum_height: frontier_momentum.height,
        };

        let mut zts_fees_info =
            definition::get_zts_fees_info_variable(&context.storage(), send_block.token_standard)
                .map_err(ExecError::from_revert_def)?;
        zts_fees_info.accumulated_fee = zts_fees_info
            .accumulated_fee
            .checked_add(request.fee)
            .ok_or_else(|| ExecError::vm_panic("accumulated_fee overflow"))?;
        zts_fees_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        request
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        if token_pair.owned {
            let burn_u256 = sent_u256
                .checked_sub(fee_u256)
                .ok_or_else(|| ExecError::vm_panic("wrap burn underflow"))?;
            return Ok(vec![AccountBlock {
                address: BRIDGE_CONTRACT,
                to_address: TOKEN_CONTRACT,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: WireInt::from_u256(burn_u256),
                token_standard: request.token_standard,
                data: ABI_TOKEN
                    .pack_method(BURN_METHOD_NAME, &[])
                    .map_err(ExecError::from_dwe_abi)?,
                ..Default::default()
            }]);
        }
        Ok(Vec::new())
    }
}

// =========================================================================
// 2. UpdateWrapRequestMethod
// =========================================================================

/// `UpdateWrapRequest` embedded method (`implementation.UpdateWrapRequestMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UpdateWrapRequestMethod {
    pub method_name: &'static str,
}

impl UpdateWrapRequestMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<UpdateWrapRequestParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(UpdateWrapRequestParam {
            id: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_hash()
                .map_err(|_| VmError::UnpackError)?,
            signature: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for UpdateWrapRequestMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        // Exact Go parity (`bridge.go:413`): ErrTokenInvalidAmount, not ErrInvalidTokenOrAmount.
        if !block.amount.is_zero() {
            return Err(VmError::TokenInvalidAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[param.id.into(), AbiValue::from(&param.signature)],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<()> {
        let param = self.unpack(&block.data)?;
        check_signature_string_length(param.signature.as_bytes())
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;
        // A send that acknowledged a pre-spork momentum skipped the send rule.
        if context.is_dynamic_plasma_spork_enforced()? {
            check_signature_string_length(param.signature.as_bytes())?;
        }

        let (bridge_info, _) = can_perform_action(context)?;

        let mut request = definition::get_wrap_token_request_by_id(&context.storage(), param.id)
            .map_err(ExecError::from_revert_def)?;
        let network_info = definition::get_network_info_variable(
            &context.storage(),
            request.network_class,
            request.chain_id,
        )
        .map_err(ExecError::from_revert_def)?;
        if network_info.name.is_empty() {
            return Err(VmError::UnknownNetwork.into());
        }

        let found = network_info.token_pairs_slice().iter().any(|pair| {
            pair.token_standard == request.token_standard
                && pair.token_address == request.token_address
        });
        if !found {
            return Err(VmError::InvalidToken.into());
        }

        let contract_address = evm_hex_to_address(network_info.contract_address.as_bytes());
        let message = get_wrap_token_request_message(&request, &contract_address)?;

        let sig_ok = match (
            bridge_info.decompressed_tss_ecdsa_pub_key.as_str(),
            param.signature.as_str(),
        ) {
            (Ok(pk), Ok(sig)) => check_ecdsa_signature(&message, pk, sig).unwrap_or(false),
            _ => false,
        };
        if !sig_ok {
            return Err(VmError::InvalidEcdsaSignature.into());
        }

        request.signature = param.signature;
        request
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 3. UnwrapTokenMethod
// =========================================================================

fn check_unwrap_metadata_static(param: &UnwrapTokenParam) -> ExecResult<()> {
    if !is_evm_hex_address(param.token_address.as_bytes()) {
        return Err(VmError::InvalidToAddress.into());
    }
    if !param.amount.is_positive() {
        return Err(VmError::InvalidTokenOrAmount.into());
    }
    Ok(())
}

/// `UnwrapToken` embedded method (`implementation.UnwrapTokenMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UnwrapTokenMethod {
    pub method_name: &'static str,
}

impl UnwrapTokenMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<UnwrapTokenParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(UnwrapTokenParam {
            network_class: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            chain_id: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            transaction_hash: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_hash()
                .map_err(|_| VmError::UnpackError)?,
            log_index: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            to_address: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_address()
                .map_err(|_| VmError::UnpackError)?,
            token_address: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            amount: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            signature: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for UnwrapTokenMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        check_unwrap_metadata_static(&param)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[
                    param.network_class.into(),
                    param.chain_id.into(),
                    param.transaction_hash.into(),
                    param.log_index.into(),
                    param.to_address.into(),
                    AbiValue::from(&param.token_address),
                    AbiValue::from(param.amount),
                    AbiValue::from(&param.signature),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<()> {
        let param = self.unpack(&block.data)?;
        check_signature_string_length(param.signature.as_bytes())
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;
        // A send that acknowledged a pre-spork momentum skipped the send rule.
        if context.is_dynamic_plasma_spork_enforced()? {
            check_signature_string_length(param.signature.as_bytes())?;
        }
        let (bridge_info, _) = can_perform_action(context)?;

        match definition::get_unwrap_token_request_by_tx_hash_and_log(
            &context.storage(),
            param.transaction_hash,
            param.log_index,
        ) {
            Ok(_) => return Err(VmError::InvalidTransactionHash.into()),
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {}
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        }

        let network_info = definition::get_network_info_variable(
            &context.storage(),
            param.network_class,
            param.chain_id,
        )
        .map_err(ExecError::from_revert_def)?;
        if network_info.name.is_empty() {
            return Err(VmError::UnknownNetwork.into());
        }

        let lower_token_addr = go_strings_to_lower(&param.token_address.to_string_lossy());
        let token_pair = check_network_and_pair_exist(
            context,
            param.network_class,
            param.chain_id,
            &lower_token_addr,
        )?;
        if !token_pair.redeemable {
            return Err(VmError::TokenNotRedeemable.into());
        }

        let message = get_unwrap_token_request_message(&param)?;
        let sig_ok = match (
            bridge_info.decompressed_tss_ecdsa_pub_key.as_str(),
            param.signature.as_str(),
        ) {
            (Ok(pk), Ok(sig)) => check_ecdsa_signature(&message, pk, sig).unwrap_or(false),
            _ => false,
        };
        if !sig_ok {
            zdebug!(
                target: targets::EMBEDDED,
                contract = "bridge",
                signature = %param.signature,
                "Unwrap-ErrInvalidSignature"
            );
            return Err(VmError::InvalidEcdsaSignature.into());
        }

        let momentum = context
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;

        let request = UnwrapTokenRequest {
            registration_momentum_height: momentum.height,
            network_class: param.network_class,
            chain_id: param.chain_id,
            transaction_hash: param.transaction_hash,
            log_index: param.log_index,
            to_address: param.to_address,
            token_address: GoString::from(lower_token_addr),
            token_standard: token_pair.token_standard,
            amount: param.amount,
            signature: param.signature,
            redeemed: 0,
            revoked: 0,
        };
        request
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 4. SetNetworkMethod
// =========================================================================

/// `SetNetwork` embedded method (`implementation.SetNetworkMethod`).
#[derive(Debug, Clone, Copy)]
pub struct SetNetworkMethod {
    pub method_name: &'static str,
}

impl SetNetworkMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<NetworkInfoParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(NetworkInfoParam {
            network_class: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            chain_id: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            name: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            contract_address: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            metadata: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for SetNetworkMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if param.name.len() < 3 || param.name.len() > 32 {
            return Err(VmError::InvalidNetworkName.into());
        }
        if param.network_class < 1 || param.chain_id < 1 {
            return Err(VmError::ForbiddenParam.into());
        }
        if !is_evm_hex_address(param.contract_address.as_bytes()) {
            return Err(VmError::InvalidContractAddress.into());
        }
        if !is_json(param.metadata.as_bytes()) {
            return Err(VmError::InvalidJsonContent.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[
                    param.network_class.into(),
                    param.chain_id.into(),
                    AbiValue::from(&param.name),
                    AbiValue::from(&param.contract_address),
                    AbiValue::from(&param.metadata),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        let bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        // Whatever is there is replaced, along with its token pairs.
        let network_info = NetworkInfoVariable {
            network_class: param.network_class,
            id: param.chain_id,
            name: param.name,
            contract_address: param.contract_address,
            metadata: param.metadata,
            token_pairs: Vec::new(),
        };
        network_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 5. RemoveNetworkMethod
// =========================================================================

/// `RemoveNetwork` embedded method (`implementation.RemoveNetworkMethod`).
#[derive(Debug, Clone, Copy)]
pub struct RemoveNetworkMethod {
    pub method_name: &'static str,
}

impl RemoveNetworkMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<(u32, u32)> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let network_class = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u32()
            .map_err(|_| VmError::UnpackError)?;
        let chain_id = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u32()
            .map_err(|_| VmError::UnpackError)?;
        Ok((network_class, chain_id))
    }
}

impl EmbeddedMethod for RemoveNetworkMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let (network_class, chain_id) = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(self.method_name, &[network_class.into(), chain_id.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let (network_class, chain_id) = self.unpack(&send_block.data)?;

        let bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let network_info =
            definition::get_network_info_variable(&context.storage(), network_class, chain_id)
                .map_err(ExecError::from_revert_def)?;
        if network_info.name.is_empty() {
            return Err(VmError::UnknownNetwork.into());
        }

        let network_info_variable =
            definition::encode_network_info(&network_info).map_err(ExecError::from_revert_def)?;
        network_info_variable
            .delete(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 6. SetNetworkMetadataMethod
// =========================================================================

/// `SetNetworkMetadata` embedded method (`implementation.SetNetworkMetadataMethod`).
#[derive(Debug, Clone, Copy)]
pub struct SetNetworkMetadataMethod {
    pub method_name: &'static str,
}

impl SetNetworkMetadataMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<SetNetworkMetadataParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(SetNetworkMetadataParam {
            network_class: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            chain_id: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            metadata: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for SetNetworkMetadataMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if !is_json(param.metadata.as_bytes()) {
            return Err(VmError::InvalidJsonContent.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[
                    param.network_class.into(),
                    param.chain_id.into(),
                    AbiValue::from(&param.metadata),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        let bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let mut network_info = definition::get_network_info_variable(
            &context.storage(),
            param.network_class,
            param.chain_id,
        )
        .map_err(ExecError::from_revert_def)?;
        if network_info.name.is_empty() {
            return Err(VmError::UnknownNetwork.into());
        }

        network_info.metadata = param.metadata;
        let network_info_variable =
            definition::encode_network_info(&network_info).map_err(ExecError::from_revert_def)?;
        network_info_variable
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 7. SetTokenPairMethod
// =========================================================================

/// `SetTokenPair` embedded method (`implementation.SetTokenPairMethod`).
#[derive(Debug, Clone, Copy)]
pub struct SetTokenPairMethod {
    pub method_name: &'static str,
}

impl SetTokenPairMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<TokenPairParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(TokenPairParam {
            network_class: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            chain_id: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            token_standard: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_token_standard()
                .map_err(|_| VmError::UnpackError)?,
            token_address: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            bridgeable: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_bool()
                .map_err(|_| VmError::UnpackError)?,
            redeemable: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_bool()
                .map_err(|_| VmError::UnpackError)?,
            owned: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_bool()
                .map_err(|_| VmError::UnpackError)?,
            min_amount: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            fee_percentage: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            redeem_delay: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            metadata: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for SetTokenPairMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if (param.token_standard == ZNN_TOKEN_STANDARD
            || param.token_standard == QSR_TOKEN_STANDARD)
            && param.owned
        {
            return Err(VmError::ForbiddenParam.into());
        }
        if !is_evm_hex_address(param.token_address.as_bytes()) {
            return Err(VmError::ForbiddenParam.into());
        }
        if param.token_standard == ZenonTokenStandard::ZERO {
            return Err(VmError::ForbiddenParam.into());
        }
        if param.fee_percentage > MAXIMUM_FEE {
            return Err(VmError::ForbiddenParam.into());
        }
        if param.redeem_delay == 0 {
            return Err(VmError::ForbiddenParam.into());
        }
        if !is_json(param.metadata.as_bytes()) {
            return Err(VmError::InvalidJsonContent.into());
        }

        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[
                    param.network_class.into(),
                    param.chain_id.into(),
                    param.token_standard.into(),
                    AbiValue::from(&param.token_address),
                    param.bridgeable.into(),
                    param.redeemable.into(),
                    param.owned.into(),
                    AbiValue::from(param.min_amount),
                    param.fee_percentage.into(),
                    param.redeem_delay.into(),
                    AbiValue::from(&param.metadata),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        let bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let mut network_info = definition::get_network_info_variable(
            &context.storage(),
            param.network_class,
            param.chain_id,
        )
        .map_err(ExecError::from_revert_def)?;
        if network_info.name.is_empty() {
            return Err(VmError::UnknownNetwork.into());
        }

        let security_info = definition::get_security_info_variable_with_params(
            &context.storage(),
            context.params(),
        )
        .map_err(ExecError::from_revert_def)?;
        let params_hash = param.hash();
        let tc = time_challenge(
            context,
            self.method_name,
            &params_hash,
            security_info.soft_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        let token_pair = TokenPair {
            token_standard: param.token_standard,
            token_address: GoString::from(go_strings_to_lower(
                &param.token_address.to_string_lossy(),
            )),
            bridgeable: param.bridgeable,
            redeemable: param.redeemable,
            owned: param.owned,
            min_amount: param.min_amount,
            fee_percentage: param.fee_percentage,
            redeem_delay: param.redeem_delay,
            metadata: param.metadata,
        };

        let pairs = network_info.token_pairs.get_or_insert_with(Vec::new);
        let mut found = false;
        for existing in pairs.iter_mut() {
            if existing.token_standard == token_pair.token_standard
                || existing.token_address == token_pair.token_address
            {
                if found {
                    return Err(VmError::ForbiddenParam.into());
                }
                *existing = token_pair.clone();
                found = true;
            }
        }
        if !found {
            pairs.push(token_pair);
        }

        let network_info_variable =
            definition::encode_network_info(&network_info).map_err(ExecError::from_revert_def)?;
        network_info_variable
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 8. RemoveTokenPairMethod
// =========================================================================

/// Dynamic-Plasma-spork rule for `RemoveTokenPair`, on send and on receive: rejects the zero token
/// standard, which no pair can hold (go-zenon-v1 #151).
fn check_removed_token_standard(token_standard: ZenonTokenStandard) -> ExecResult<()> {
    if token_standard == ZenonTokenStandard::ZERO {
        return Err(VmError::ForbiddenParam.into());
    }
    Ok(())
}

/// `RemoveTokenPair` embedded method (`implementation.RemoveTokenPairMethod`).
#[derive(Debug, Clone, Copy)]
pub struct RemoveTokenPairMethod {
    pub method_name: &'static str,
}

impl RemoveTokenPairMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<(u32, u32, ZenonTokenStandard, GoString)> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let network_class = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u32()
            .map_err(|_| VmError::UnpackError)?;
        let chain_id = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u32()
            .map_err(|_| VmError::UnpackError)?;
        let token_standard = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_token_standard()
            .map_err(|_| VmError::UnpackError)?;
        let token_address = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_go_string()
            .map_err(|_| VmError::UnpackError)?;
        Ok((network_class, chain_id, token_standard, token_address))
    }
}

impl EmbeddedMethod for RemoveTokenPairMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let (network_class, chain_id, token_standard, token_address) = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if !is_evm_hex_address(token_address.as_bytes()) {
            return Err(VmError::ForbiddenParam.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[
                    network_class.into(),
                    chain_id.into(),
                    token_standard.into(),
                    AbiValue::from(&token_address),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<()> {
        let (_, _, token_standard, _) = self.unpack(&block.data)?;
        check_removed_token_standard(token_standard)
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let (network_class, chain_id, token_standard, token_address) =
            self.unpack(&send_block.data)?;
        if context.is_dynamic_plasma_spork_enforced()? {
            check_removed_token_standard(token_standard)?;
        }

        let bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let mut network_info =
            definition::get_network_info_variable(&context.storage(), network_class, chain_id)
                .map_err(ExecError::from_revert_def)?;
        if network_info.name.is_empty() {
            return Err(VmError::UnknownNetwork.into());
        }

        let pairs = network_info.token_pairs.get_or_insert_with(Vec::new);
        let Some(pos) = pairs
            .iter()
            .position(|p| p.token_standard == token_standard && p.token_address == token_address)
        else {
            return Err(VmError::TokenNotFound.into());
        };
        pairs.remove(pos);

        let network_info_variable =
            definition::encode_network_info(&network_info).map_err(ExecError::from_revert_def)?;
        network_info_variable
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 9. HaltMethod
// =========================================================================

/// `Halt` embedded method (`implementation.HaltMethod`).
#[derive(Debug, Clone, Copy)]
pub struct HaltMethod {
    pub method_name: &'static str,
}

impl HaltMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<GoString> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let sig = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_go_string()
            .map_err(|_| VmError::UnpackError)?;
        Ok(sig)
    }
}

impl EmbeddedMethod for HaltMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let signature = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(self.method_name, &[AbiValue::from(&signature)])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let signature = self.unpack(&send_block.data)?;

        let mut bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if bridge_info.halted {
            return Err(VmError::BridgeHalted.into());
        }

        if send_block.address != bridge_info.administrator {
            let momentum = context
                .get_frontier_momentum()?
                .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
            let message = get_basic_method_message(
                self.method_name,
                bridge_info.tss_nonce,
                NOM_CLASS,
                momentum.chain_identifier,
            )?;
            let sig_ok = match (
                bridge_info.decompressed_tss_ecdsa_pub_key.as_str(),
                signature.as_str(),
            ) {
                (Ok(pk), Ok(sig)) => check_ecdsa_signature(&message, pk, sig).unwrap_or(false),
                _ => false,
            };
            if !sig_ok {
                zdebug!(
                    target: targets::EMBEDDED,
                    contract = "bridge",
                    "Halt-ErrInvalidSignature"
                );
                return Err(VmError::InvalidEcdsaSignature.into());
            }
            bridge_info.tss_nonce = bridge_info.tss_nonce.wrapping_add(1);
        }

        bridge_info.halted = true;
        bridge_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 10. UnhaltMethod
// =========================================================================

/// `Unhalt` embedded method (`implementation.UnhaltMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UnhaltMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UnhaltMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_BRIDGE
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        ABI_BRIDGE
            .unpack_empty_method(self.method_name, &send_block.data)
            .map_err(|_| VmError::UnpackError)?;

        let mut bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if !bridge_info.halted {
            return Err(VmError::BridgeNotHalted.into());
        }
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let momentum = context
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        bridge_info.unhalted_at = momentum.height;
        bridge_info.halted = false;
        bridge_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 11. EmergencyMethod
// =========================================================================

/// `Emergency` embedded method for Bridge (`implementation.EmergencyMethod`).
#[derive(Debug, Clone, Copy)]
pub struct EmergencyMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for EmergencyMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_BRIDGE
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        ABI_BRIDGE
            .unpack_empty_method(self.method_name, &send_block.data)
            .map_err(|_| VmError::UnpackError)?;

        let mut bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        check_security_initialized(context)?;

        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        bridge_info.administrator = Address::ZERO;
        bridge_info.compressed_tss_ecdsa_pub_key = GoString::new();
        bridge_info.decompressed_tss_ecdsa_pub_key = GoString::new();
        bridge_info.halted = true;
        bridge_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 12. ChangeTssECDSAPubKeyMethod (PR #347)
// =========================================================================

/// `ChangeTssECDSAPubKey` embedded method (`implementation.ChangeTssECDSAPubKeyMethod`).
#[derive(Debug, Clone, Copy)]
pub struct ChangeTssECDSAPubKeyMethod {
    pub method_name: &'static str,
}

impl ChangeTssECDSAPubKeyMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<ChangeEcdsaPubKeyParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(ChangeEcdsaPubKeyParam {
            pub_key: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            old_pub_key_signature: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            new_pub_key_signature: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for ChangeTssECDSAPubKeyMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        let pk_str = param
            .pub_key
            .as_str()
            .map_err(|_| VmError::InvalidB64Decode)?;
        let pub_key = decode_base64_go_std(pk_str).map_err(|_| VmError::InvalidB64Decode)?;
        if pub_key.len() != COMPRESSED_ECDSA_PUB_KEY_LENGTH {
            return Err(VmError::InvalidCompressedEcdsaPubKeyLength.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[
                    AbiValue::from(&param.pub_key),
                    AbiValue::from(&param.old_pub_key_signature),
                    AbiValue::from(&param.new_pub_key_signature),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<()> {
        let param = self.unpack(&block.data)?;
        let pk_str = param
            .pub_key
            .as_str()
            .map_err(|_| VmError::InvalidB64Decode)?;
        check_compressed_ecdsa_pub_key(pk_str)
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        // PR #347: Decompress unconditionally BEFORE any storage/security/orchestrator access
        // so off-curve keys are rejected cleanly even for sends admitted before DynamicPlasmaSpork.
        let pk_str = param
            .pub_key
            .as_str()
            .map_err(|_| VmError::InvalidB64Decode)?;
        let pub_key = decode_base64_go_std(pk_str).map_err(|_| VmError::InvalidB64Decode)?;
        let full_uncompressed = secp256k1_decompress_pubkey(&pub_key)
            .map_err(|_| VmError::InvalidCompressedEcdsaPubKey)?;

        check_security_initialized(context)?;
        check_orchestrator_info_initialized(context)?;

        let mut bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;

        // PR #347: Post-DynamicPlasmaSpork always emits 65-byte padded [0x04 || X(32) || Y(32)];
        // pre-DynamicPlasmaSpork preserves minimal-width X.Bytes() || Y.Bytes() for historical
        // TimeChallenge hash and stored base64 parity.
        let d_pub_key_bytes: Vec<u8> = if context.is_dynamic_plasma_spork_enforced()? {
            full_uncompressed.to_vec()
        } else {
            secp256k1_decompress_pubkey_minimal_coords(&pub_key)
                .map_err(|_| VmError::InvalidCompressedEcdsaPubKey)?
        };
        let new_decompressed_pub_key = encode_base64_std(&d_pub_key_bytes);

        if send_block.address != bridge_info.administrator {
            if !bridge_info.allow_key_gen {
                return Err(VmError::NotAllowedToChangeTss.into());
            }
            let momentum = context
                .get_frontier_momentum()?
                .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
            let message = get_change_pub_key_message(
                self.method_name,
                NOM_CLASS,
                momentum.chain_identifier,
                bridge_info.tss_nonce,
                pk_str,
            )?;

            let old_ok = match (
                bridge_info.decompressed_tss_ecdsa_pub_key.as_str(),
                param.old_pub_key_signature.as_str(),
            ) {
                (Ok(old_pk), Ok(sig)) => {
                    check_ecdsa_signature(&message, old_pk, sig).unwrap_or(false)
                }
                _ => false,
            };
            if !old_ok {
                zdebug!(
                    target: targets::EMBEDDED,
                    contract = "bridge",
                    "ChangeTssECDSAPubKey-ErrInvalidOldKeySignature"
                );
                return Err(VmError::InvalidEcdsaSignature.into());
            }

            let new_ok = match param.new_pub_key_signature.as_str() {
                Ok(sig) => {
                    check_ecdsa_signature(&message, &new_decompressed_pub_key, sig).unwrap_or(false)
                }
                Err(_) => false,
            };
            if !new_ok {
                zdebug!(
                    target: targets::EMBEDDED,
                    contract = "bridge",
                    "ChangeTssECDSAPubKey-ErrInvalidNewKeySignature"
                );
                return Err(VmError::InvalidEcdsaSignature.into());
            }

            bridge_info.tss_nonce = bridge_info.tss_nonce.wrapping_add(1);
        } else {
            let security_info = definition::get_security_info_variable_with_params(
                &context.storage(),
                context.params(),
            )
            .map_err(ExecError::from_revert_def)?;
            let params_hash = crypto::hash_bytes(&d_pub_key_bytes);
            let tc = time_challenge(
                context,
                self.method_name,
                &params_hash,
                security_info.soft_delay,
            )?;
            if !tc.params_hash.is_zero() {
                return Ok(Vec::new());
            }
        }

        bridge_info.compressed_tss_ecdsa_pub_key = param.pub_key;
        bridge_info.decompressed_tss_ecdsa_pub_key = GoString::from(new_decompressed_pub_key);
        bridge_info.allow_key_gen = false;
        bridge_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 13. ChangeAdministratorMethod
// =========================================================================

/// `ChangeAdministrator` embedded method for Bridge (`implementation.ChangeAdministratorMethod`).
#[derive(Debug, Clone, Copy)]
pub struct ChangeAdministratorMethod {
    pub method_name: &'static str,
}

impl ChangeAdministratorMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<Address> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let addr = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_address()
            .map_err(|_| VmError::UnpackError)?;
        Ok(addr)
    }
}

impl EmbeddedMethod for ChangeAdministratorMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let address = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let parsed =
            Address::parse(&address.to_string()).map_err(|e| ExecError::vm_panic(e.to_string()))?;
        if parsed.is_zero() {
            return Err(VmError::ForbiddenParam.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(self.method_name, &[address.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let address = self.unpack(&send_block.data)?;

        let mut bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let security_info = check_security_initialized(context)?;
        let params_hash = crypto::hash_bytes(address.bytes());
        let tc = time_challenge(
            context,
            self.method_name,
            &params_hash,
            security_info.administrator_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        bridge_info.administrator = address;
        bridge_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 14. SetAllowKeygenMethod
// =========================================================================

/// `SetAllowKeyGen` embedded method (`implementation.SetAllowKeygenMethod`).
#[derive(Debug, Clone, Copy)]
pub struct SetAllowKeygenMethod {
    pub method_name: &'static str,
}

impl SetAllowKeygenMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<bool> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let allow = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_bool()
            .map_err(|_| VmError::UnpackError)?;
        Ok(allow)
    }
}

impl EmbeddedMethod for SetAllowKeygenMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let allow = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(self.method_name, &[allow.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let allow = self.unpack(&send_block.data)?;

        let mut bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        check_security_initialized(context)?;
        check_bridge_halted(&bridge_info, context)?;
        let mut orchestrator_info = check_orchestrator_info_initialized(context)?;

        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        bridge_info.allow_key_gen = allow;
        bridge_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        if allow {
            let momentum = context
                .get_frontier_momentum()?
                .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
            orchestrator_info.allow_key_gen_height = momentum.height;
            orchestrator_info
                .save(&mut context.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        }

        Ok(Vec::new())
    }
}

// =========================================================================
// 15. SetOrchestratorInfoMethod
// =========================================================================

/// `SetOrchestratorInfo` embedded method (`implementation.SetOrchestratorInfoMethod`).
#[derive(Debug, Clone, Copy)]
pub struct SetOrchestratorInfoMethod {
    pub method_name: &'static str,
}

impl SetOrchestratorInfoMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<OrchestratorInfoParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(OrchestratorInfoParam {
            window_size: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u64()
                .map_err(|_| VmError::UnpackError)?,
            key_gen_threshold: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            confirmations_to_finality: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
            estimated_momentum_time: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for SetOrchestratorInfoMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if param.key_gen_threshold == 0
            || param.confirmations_to_finality == 0
            || param.window_size == 0
            || param.estimated_momentum_time == 0
        {
            return Err(VmError::ForbiddenParam.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[
                    param.window_size.into(),
                    param.key_gen_threshold.into(),
                    param.confirmations_to_finality.into(),
                    param.estimated_momentum_time.into(),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        let bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let mut orchestrator_info = definition::get_orchestrator_info_variable(&context.storage())
            .map_err(ExecError::from_revert_def)?;
        orchestrator_info.window_size = param.window_size;
        orchestrator_info.key_gen_threshold = param.key_gen_threshold;
        orchestrator_info.confirmations_to_finality = param.confirmations_to_finality;
        orchestrator_info.estimated_momentum_time = param.estimated_momentum_time;
        orchestrator_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 16. SetBridgeMetadataMethod
// =========================================================================

/// `SetBridgeMetadata` embedded method (`implementation.SetBridgeMetadataMethod`).
#[derive(Debug, Clone, Copy)]
pub struct SetBridgeMetadataMethod {
    pub method_name: &'static str,
}

impl SetBridgeMetadataMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<GoString> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let metadata = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_go_string()
            .map_err(|_| VmError::UnpackError)?;
        Ok(metadata)
    }
}

impl EmbeddedMethod for SetBridgeMetadataMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let metadata = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if !is_json(metadata.as_bytes()) {
            return Err(VmError::InvalidJsonContent.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(self.method_name, &[AbiValue::from(&metadata)])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let metadata = self.unpack(&send_block.data)?;

        let mut bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        bridge_info.metadata = metadata;
        bridge_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 17. RevokeUnwrapRequestMethod
// =========================================================================

/// `RevokeUnwrapRequest` embedded method (`implementation.RevokeUnwrapRequestMethod`).
#[derive(Debug, Clone, Copy)]
pub struct RevokeUnwrapRequestMethod {
    pub method_name: &'static str,
}

impl RevokeUnwrapRequestMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<RevokeUnwrapParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(RevokeUnwrapParam {
            transaction_hash: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_hash()
                .map_err(|_| VmError::UnpackError)?,
            log_index: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for RevokeUnwrapRequestMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[param.transaction_hash.into(), param.log_index.into()],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        let bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        let mut request = definition::get_unwrap_token_request_by_tx_hash_and_log(
            &context.storage(),
            param.transaction_hash,
            param.log_index,
        )
        .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        request.revoked = 1;
        request
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 18. RedeemMethod
// =========================================================================

/// `Redeem` embedded method (`implementation.RedeemMethod`).
#[derive(Debug, Clone, Copy)]
pub struct RedeemMethod {
    pub method_name: &'static str,
}

impl RedeemMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<RedeemParam> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(RedeemParam {
            transaction_hash: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_hash()
                .map_err(|_| VmError::UnpackError)?,
            log_index: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u32()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for RedeemMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(
                self.method_name,
                &[param.transaction_hash.into(), param.log_index.into()],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        can_perform_action(context)?;

        let mut request = definition::get_unwrap_token_request_by_tx_hash_and_log(
            &context.storage(),
            param.transaction_hash,
            param.log_index,
        )
        .map_err(ExecError::from_revert_def)?;
        if request.redeemed > 0 || request.revoked > 0 {
            return Err(VmError::InvalidRedeemRequest.into());
        }

        let network = definition::get_network_info_variable(
            &context.storage(),
            request.network_class,
            request.chain_id,
        )
        .map_err(ExecError::from_revert_def)?;
        if network.name.is_empty() {
            return Err(VmError::UnknownNetwork.into());
        }

        // Before the spork either field selects a pair, so a request can settle against another
        // token's pair. Afterwards both must match and the payout uses the request's token.
        let hardened = context.is_dynamic_plasma_spork_enforced()?;
        let Some(pair) = network.token_pairs_slice().iter().find(|p| {
            let same_standard = p.token_standard == request.token_standard;
            let same_address = p.token_address == request.token_address;
            if hardened {
                same_standard && same_address
            } else {
                same_standard || same_address
            }
        }) else {
            return Err(VmError::TokenNotFound.into());
        };
        if hardened && !pair.redeemable {
            return Err(VmError::TokenNotRedeemable.into());
        }

        let momentum = context
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        // Without this the legacy subtraction below wraps and passes the delay check.
        if hardened && momentum.height < request.registration_momentum_height {
            return Err(VmError::InvalidRedeemPeriod.into());
        }
        if momentum
            .height
            .wrapping_sub(request.registration_momentum_height)
            < u64::from(pair.redeem_delay)
        {
            return Err(VmError::InvalidRedeemPeriod.into());
        }
        let payout_zts = if hardened {
            request.token_standard
        } else {
            pair.token_standard
        };

        request.redeemed = 1;
        request
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        let block = if pair.owned {
            AccountBlock {
                address: BRIDGE_CONTRACT,
                to_address: TOKEN_CONTRACT,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: WireInt::ZERO,
                token_standard: payout_zts,
                data: ABI_TOKEN
                    .pack_method(
                        MINT_METHOD_NAME,
                        &[
                            payout_zts.into(),
                            AbiValue::from(request.amount),
                            request.to_address.into(),
                        ],
                    )
                    .map_err(ExecError::from_dwe_abi)?,
                ..Default::default()
            }
        } else {
            let balance = I512::from_uint(context.get_balance(payout_zts)?.widen::<8>());
            if balance < request.amount {
                return Err(VmError::InsufficientBalance.into());
            }
            let payout_u256 = if request.amount.is_negative() {
                None
            } else {
                request.amount.mag.try_narrow::<4>()
            }
            .ok_or_else(|| ExecError::vm_panic("redeem amount out of U256 range"))?;
            AccountBlock {
                address: BRIDGE_CONTRACT,
                to_address: request.to_address,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: WireInt::from_u256(payout_u256),
                token_standard: payout_zts,
                data: Vec::new(),
                ..Default::default()
            }
        };

        Ok(vec![block])
    }
}

// =========================================================================
// 19. NominateGuardiansMethod
// =========================================================================

/// `NominateGuardians` embedded method for Bridge (`implementation.NominateGuardiansMethod`).
#[derive(Debug, Clone, Copy)]
pub struct NominateGuardiansMethod {
    pub method_name: &'static str,
}

impl NominateGuardiansMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<Vec<Address>> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let guardians = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_vec_address()
            .map_err(|_| VmError::UnpackError)?;
        Ok(guardians)
    }
}

impl EmbeddedMethod for NominateGuardiansMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let guardians = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if guardians.len() < params.min_guardians {
            return Err(VmError::InvalidGuardians.into());
        }
        for &address in &guardians {
            let parsed = Address::parse(&address.to_string())
                .map_err(|e| ExecError::vm_panic(e.to_string()))?;
            if parsed.is_zero() {
                return Err(VmError::ForbiddenParam.into());
            }
        }
        let packed = ABI_BRIDGE
            .pack_method(self.method_name, &[guardians.as_slice().into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<()> {
        let guardians = self.unpack(&block.data)?;
        check_nominated_guardians(&guardians, params)
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let mut guardians = self.unpack(&send_block.data)?;

        if context.is_dynamic_plasma_spork_enforced()? {
            check_nominated_guardians(&guardians, context.params())?;
        }

        let bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != bridge_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let mut security_info = definition::get_security_info_variable_with_params(
            &context.storage(),
            context.params(),
        )
        .map_err(ExecError::from_revert_def)?;

        guardians.sort_by_key(ToString::to_string);

        let mut guardians_bytes = Vec::with_capacity(guardians.len() * 20);
        for g in &guardians {
            guardians_bytes.extend_from_slice(g.bytes());
        }
        let params_hash = crypto::hash_bytes(&guardians_bytes);
        let tc = time_challenge(
            context,
            self.method_name,
            &params_hash,
            security_info.administrator_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        security_info.guardians_votes = vec![Address::ZERO; guardians.len()];
        security_info.guardians = guardians;
        security_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

// =========================================================================
// 20. ProposeAdministratorMethod
// =========================================================================

/// `ProposeAdministrator` embedded method for Bridge
/// (`implementation.ProposeAdministratorMethod`).
#[derive(Debug, Clone, Copy)]
pub struct ProposeAdministratorMethod {
    pub method_name: &'static str,
}

impl ProposeAdministratorMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<Address> {
        let mut vals = ABI_BRIDGE
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let addr = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_address()
            .map_err(|_| VmError::UnpackError)?;
        Ok(addr)
    }
}

impl EmbeddedMethod for ProposeAdministratorMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let address = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let parsed =
            Address::parse(&address.to_string()).map_err(|e| ExecError::vm_panic(e.to_string()))?;
        if parsed.is_zero() {
            return Err(VmError::ForbiddenParam.into());
        }
        let packed = ABI_BRIDGE
            .pack_method(self.method_name, &[address.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        context: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let proposed_address = self.unpack(&send_block.data)?;

        let mut bridge_info =
            definition::get_bridge_info_variable_with_params(&context.storage(), context.params())
                .map_err(ExecError::from_revert_def)?;
        if !bridge_info.administrator.is_zero() {
            return Err(VmError::NotEmergency.into());
        }

        let mut security_info = definition::get_security_info_variable_with_params(
            &context.storage(),
            context.params(),
        )
        .map_err(ExecError::from_revert_def)?;

        let mut found = false;
        for (idx, guardian) in security_info.guardians.iter().enumerate() {
            if *guardian == send_block.address {
                found = true;
                if let Some(slot) = security_info.guardians_votes.get_mut(idx) {
                    *slot = proposed_address;
                }
                break;
            }
        }
        if !found {
            return Err(VmError::NotGuardian.into());
        }

        let elected = tally_guardian_majority(
            &security_info.guardians_votes,
            security_info.guardians.len(),
            context.is_dynamic_plasma_spork_enforced()?,
        )?;

        if let Some(voted_address) = elected {
            bridge_info.administrator = voted_address;
            bridge_info
                .save(&mut context.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
            security_info.guardians_votes.fill(Address::ZERO);
        }

        security_info
            .save(&mut context.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zenon_abi::definition::{
        SecurityInfoVariable, HALT_METHOD_NAME, REDEEM_UNWRAP_METHOD_NAME, SET_NETWORK_METHOD_NAME,
        SET_TOKEN_PAIR_METHOD, UNHALT_METHOD_NAME, UNWRAP_TOKEN_METHOD_NAME,
        UPDATE_WRAP_REQUEST_METHOD_NAME, WRAP_TOKEN_METHOD_NAME,
    };
    use zenon_common::crypto::{
        secp256k1_pubkey_compressed, secp256k1_pubkey_uncompressed,
        secp256k1_sign_prehash_recoverable,
    };
    use zenon_common::encoding::encode_hex;
    use zenon_common::logs::SaveLogs;
    use zenon_common::storage::KvWrite;
    use zenon_common::types::{Hash, PILLAR_CONTRACT};

    use super::*;
    use crate::embedded::implementation::group_a::test_support::make_test_env;

    /// Fixture from Go `bridge_test.go`.
    const VALID_COMPRESSED_PUB_KEY: &str = "AhOiqdjx002Cj8o1jxTM5LqywbgNFZwUPJuR9ffdQwFP";

    fn change_tss_pub_key_block(pub_key: &str) -> AccountBlock {
        AccountBlock {
            address: PILLAR_CONTRACT,
            to_address: BRIDGE_CONTRACT,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::ZERO,
            data: ABI_BRIDGE.pack_method_panic(
                CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                &[
                    AbiValue::from(pub_key),
                    AbiValue::from(""),
                    AbiValue::from(""),
                ],
            ),
            ..Default::default()
        }
    }

    /// 1:1 port of Go `bridge_test.go::TestChangeTssECDSAPubKey_ValidateSendBlock`.
    #[test]
    fn test_change_tss_ecdsa_pub_key_validate_send_block() {
        let method = ChangeTssECDSAPubKeyMethod {
            method_name: CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
        };
        let params = ProtocolParams::alphanet();

        let off_curve_zeroes = encode_base64_std(&[0u8; COMPRESSED_ECDSA_PUB_KEY_LENGTH]);
        let mut off_curve_max_bytes = [0xffu8; COMPRESSED_ECDSA_PUB_KEY_LENGTH];
        off_curve_max_bytes[0] = 0x02;
        let off_curve_max = encode_base64_std(&off_curve_max_bytes);
        let too_short = encode_base64_std(&[0u8; 32]);
        let too_long = encode_base64_std(&[0u8; 34]);

        let cases: [(&str, &str, Option<VmError>); 6] = [
            ("valid point", VALID_COMPRESSED_PUB_KEY, None),
            ("off-curve zeroes", &off_curve_zeroes, None),
            ("off-curve max x", &off_curve_max, None),
            (
                "not base64",
                "!!!not-base64!!!",
                Some(VmError::InvalidB64Decode),
            ),
            (
                "too short",
                &too_short,
                Some(VmError::InvalidCompressedEcdsaPubKeyLength),
            ),
            (
                "too long",
                &too_long,
                Some(VmError::InvalidCompressedEcdsaPubKeyLength),
            ),
        ];

        for (name, pk, expected) in cases {
            let block = change_tss_pub_key_block(pk);
            let res = method.validate_send_block(&block, &params);
            match expected {
                None => assert!(res.is_ok(), "{name}: expected Ok, got {res:?}"),
                Some(err) => assert!(
                    res.unwrap_err().is_vm_error(err),
                    "{name}: expected {err:?}"
                ),
            }
        }
    }

    /// 1:1 port of Go `bridge_test.go::TestCheckCompressedECDSAPubKey`.
    #[test]
    fn test_check_compressed_ecdsa_pub_key() {
        let off_curve_zeroes = encode_base64_std(&[0u8; COMPRESSED_ECDSA_PUB_KEY_LENGTH]);
        let mut off_curve_max_bytes = [0xffu8; COMPRESSED_ECDSA_PUB_KEY_LENGTH];
        off_curve_max_bytes[0] = 0x02;
        let off_curve_max = encode_base64_std(&off_curve_max_bytes);
        let too_short = encode_base64_std(&[0u8; 32]);
        let too_long = encode_base64_std(&[0u8; 34]);

        let cases: [(&str, &str, Option<VmError>); 6] = [
            ("valid point", VALID_COMPRESSED_PUB_KEY, None),
            (
                "off-curve zeroes",
                &off_curve_zeroes,
                Some(VmError::InvalidCompressedEcdsaPubKey),
            ),
            (
                "off-curve max x",
                &off_curve_max,
                Some(VmError::InvalidCompressedEcdsaPubKey),
            ),
            (
                "not base64",
                "!!!not-base64!!!",
                Some(VmError::InvalidB64Decode),
            ),
            (
                "too short",
                &too_short,
                Some(VmError::InvalidCompressedEcdsaPubKeyLength),
            ),
            (
                "too long",
                &too_long,
                Some(VmError::InvalidCompressedEcdsaPubKeyLength),
            ),
        ];

        let method = ChangeTssECDSAPubKeyMethod {
            method_name: CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
        };
        let params = ProtocolParams::alphanet();
        for (name, pk, expected) in cases {
            let res = check_compressed_ecdsa_pub_key(pk);
            let dp_res =
                method.validate_send_block_dynamic_plasma(&change_tss_pub_key_block(pk), &params);
            match expected {
                None => {
                    assert!(res.is_ok(), "{name}: expected Ok, got {res:?}");
                    assert!(dp_res.is_ok(), "{name}: expected DP Ok, got {dp_res:?}");
                }
                Some(err) => {
                    assert!(
                        res.unwrap_err().is_vm_error(err),
                        "{name}: expected {err:?}"
                    );
                    assert!(
                        dp_res.unwrap_err().is_vm_error(err),
                        "{name}: expected DP {err:?}"
                    );
                }
            }
        }
    }

    /// 1:1 port of Go `bridge_test.go::TestChangeTssECDSAPubKey_OffCurveKeyDoesNotPanic`.
    #[test]
    fn test_change_tss_ecdsa_pub_key_off_curve_key_does_not_panic() {
        let params = Arc::new(ProtocolParams::alphanet());
        let (mut ctx, _, _) = make_test_env(BRIDGE_CONTRACT, 10, 1000, 0, false, params);
        let method = ChangeTssECDSAPubKeyMethod {
            method_name: CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
        };
        let off_curve = encode_base64_std(&[0u8; COMPRESSED_ECDSA_PUB_KEY_LENGTH]);
        let block = change_tss_pub_key_block(&off_curve);
        let err = method.receive_block(&mut ctx, &block).unwrap_err();
        assert!(err.is_vm_error(VmError::InvalidCompressedEcdsaPubKey));
    }

    #[test]
    fn get_change_pub_key_message_invalid_base64_returns_revert_msg() {
        let err = get_change_pub_key_message(
            CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
            NOM_CLASS,
            100,
            0,
            "!!!not-base64!!!",
        )
        .unwrap_err();
        assert!(
            matches!(err, ExecError::RevertMsg(_)),
            "expected RevertMsg, got {err:?}"
        );
        assert!(err.is_revert());
        assert!(!err.is_vm_run_panic());
    }

    fn sign_ecdsa_b64(prv: &[u8; 32], msg: &[u8; 32]) -> String {
        let raw = secp256k1_sign_prehash_recoverable(prv, msg).unwrap();
        encode_base64_std(&raw)
    }

    /// go-zenon-v1 `SetNetworkMethod.ReceiveBlock` never looks at what it replaces, so it also
    /// replaces a record that does not decode. No contract writes one.
    #[test]
    fn set_network_does_not_read_the_network_it_replaces() {
        let admin = Address::parse_panic("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt");
        let params = Arc::new(ProtocolParams::alphanet().with_initial_bridge_administrator(admin));
        let (mut ctx, _, _) =
            make_test_env(BRIDGE_CONTRACT, 100, 10_000, 0, true, Arc::clone(&params));
        let address = "0x1111111111111111111111111111111111111111";
        let set_network = |ctx: &mut EmbeddedVmCtx<'_>, name: &str| {
            let block = AccountBlock {
                address: admin,
                to_address: BRIDGE_CONTRACT,
                data: ABI_BRIDGE.pack_method_panic(
                    SET_NETWORK_METHOD_NAME,
                    &[
                        EVM_CLASS.into(),
                        1u32.into(),
                        AbiValue::from(name),
                        AbiValue::from(address),
                        AbiValue::from("{}"),
                    ],
                ),
                ..Default::default()
            };
            let method = SetNetworkMethod {
                method_name: SET_NETWORK_METHOD_NAME,
            };
            method.receive_block(ctx, &block).unwrap();
        };
        let network = |ctx: &EmbeddedVmCtx<'_>| {
            definition::get_network_info_variable(&ctx.storage(), EVM_CLASS, 1)
        };

        set_network(&mut ctx, "Before");
        let mut stored = network(&ctx).unwrap();
        let key = definition::encode_network_info(&stored).unwrap().key();
        ctx.storage_mut().put(&key, b"not a network").unwrap();
        assert!(network(&ctx).is_err());

        set_network(&mut ctx, "Ethereum");
        stored.name = GoString::from("Ethereum");
        assert_eq!(network(&ctx).unwrap(), stored);
        assert_eq!(stored.token_pairs, Some(Vec::new()));
    }

    #[test]
    fn bridge_wrap_update_unwrap_redeem_and_dp_sig_length_rules() {
        let mut prv = [0u8; 32];
        prv[31] = 9;
        let compressed_b64 = encode_base64_std(&secp256k1_pubkey_compressed(&prv).unwrap());
        let decompressed_b64 = encode_base64_std(&secp256k1_pubkey_uncompressed(&prv).unwrap());

        let admin = Address::parse_panic("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt");
        let user = Address::parse_panic("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv");
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_initial_bridge_administrator(admin)
                .with_bridge_delays(10, 10, 5),
        );
        let (mut ctx, m_store, _) =
            make_test_env(BRIDGE_CONTRACT, 100, 10_000, 0, true, Arc::clone(&params));

        // Seed initialized Bridge, Security (5 guardians), Orchestrator, Network, and TokenPair.
        BridgeInfoVariable {
            administrator: admin,
            compressed_tss_ecdsa_pub_key: GoString::from(compressed_b64),
            decompressed_tss_ecdsa_pub_key: GoString::from(decompressed_b64),
            allow_key_gen: false,
            halted: false,
            unhalted_at: 0,
            unhalt_duration_in_momentums: 5,
            tss_nonce: 0,
            metadata: GoString::from("{}"),
        }
        .save(&mut ctx.storage_mut())
        .unwrap();

        let guardians: Vec<Address> = (1u8..=5)
            .map(|i| {
                let mut b = [0u8; 20];
                b[19] = i;
                Address(b)
            })
            .collect();
        SecurityInfoVariable {
            guardians,
            guardians_votes: vec![Address::ZERO; 5],
            administrator_delay: 10,
            soft_delay: 10,
        }
        .save(&mut ctx.storage_mut())
        .unwrap();

        OrchestratorInfo {
            window_size: 10,
            key_gen_threshold: 5,
            confirmations_to_finality: 2,
            estimated_momentum_time: 10,
            allow_key_gen_height: 0,
        }
        .save(&mut ctx.storage_mut())
        .unwrap();

        let contract_hex = "0x1111111111111111111111111111111111111111";
        let token_hex = "0x2222222222222222222222222222222222222222";
        let dest_hex = "0xAbCdEf0123456789012345678901234567890123";

        let set_net = SetNetworkMethod {
            method_name: SET_NETWORK_METHOD_NAME,
        };
        let net_blk = AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                SET_NETWORK_METHOD_NAME,
                &[
                    EVM_CLASS.into(),
                    1u32.into(),
                    AbiValue::from("Ethereum"),
                    AbiValue::from(contract_hex),
                    AbiValue::from("{}"),
                ],
            ),
            ..Default::default()
        };
        set_net.receive_block(&mut ctx, &net_blk).unwrap();

        let set_pair = SetTokenPairMethod {
            method_name: SET_TOKEN_PAIR_METHOD,
        };
        let pair_blk = AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                SET_TOKEN_PAIR_METHOD,
                &[
                    EVM_CLASS.into(),
                    1u32.into(),
                    ZNN_TOKEN_STANDARD.into(),
                    AbiValue::from(token_hex),
                    true.into(),
                    true.into(),
                    false.into(),
                    AbiValue::from(I512::from_u64(100)),
                    100u32.into(), // 1% fee
                    5u32.into(),   // 5 momentums redeem delay
                    AbiValue::from("{}"),
                ],
            ),
            ..Default::default()
        };
        // First call starts soft-delay time challenge.
        set_pair.receive_block(&mut ctx, &pair_blk).unwrap();
        // Calling before delay elapses fails with TimeChallengeNotDue.
        m_store.set_height(110);
        assert!(set_pair
            .receive_block(&mut ctx, &pair_blk)
            .unwrap_err()
            .is_vm_error(VmError::TimeChallengeNotDue));
        // After height > 100 + 10, challenge succeeds.
        m_store.set_height(111);
        set_pair.receive_block(&mut ctx, &pair_blk).unwrap();

        // WrapToken stores request with lowercased to_address and 1% fee.
        let wrap = WrapTokenMethod {
            method_name: WRAP_TOKEN_METHOD_NAME,
        };
        let wrap_id = Hash::new(b"wrap-1");
        let wrap_blk = AccountBlock {
            address: user,
            to_address: BRIDGE_CONTRACT,
            hash: wrap_id,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u64(10_000),
            data: ABI_BRIDGE.pack_method_panic(
                WRAP_TOKEN_METHOD_NAME,
                &[EVM_CLASS.into(), 1u32.into(), AbiValue::from(dest_hex)],
            ),
            ..Default::default()
        };
        assert!(wrap.receive_block(&mut ctx, &wrap_blk).unwrap().is_empty());

        let stored_req = definition::get_wrap_token_request_by_id(&ctx.storage(), wrap_id).unwrap();
        assert_eq!(stored_req.to_address, dest_hex.to_ascii_lowercase());
        assert_eq!(stored_req.fee, I512::from_u64(100));

        // Sign wrap request & verify UpdateWrapRequest + DP signature length cap.
        let contract_20 = evm_hex_to_address(contract_hex.as_bytes());
        let wrap_msg = get_wrap_token_request_message(&stored_req, &contract_20).unwrap();
        let wrap_sig = sign_ecdsa_b64(&prv, &wrap_msg);
        assert_eq!(wrap_sig.len(), ECDSA_SIGNATURE_STRING_MAX_LENGTH);

        let upd_wrap = UpdateWrapRequestMethod {
            method_name: UPDATE_WRAP_REQUEST_METHOD_NAME,
        };
        // Padded with newline -> > 88 bytes -> rejected by DP rule!
        let padded_sig = format!("{wrap_sig}\n");
        let padded_blk = AccountBlock {
            address: user,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                UPDATE_WRAP_REQUEST_METHOD_NAME,
                &[wrap_id.into(), AbiValue::from(padded_sig.as_str())],
            ),
            ..Default::default()
        };
        assert!(upd_wrap
            .validate_send_block_dynamic_plasma(&padded_blk, &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidEcdsaSignature));

        let upd_blk = AccountBlock {
            address: user,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                UPDATE_WRAP_REQUEST_METHOD_NAME,
                &[wrap_id.into(), AbiValue::from(wrap_sig.as_str())],
            ),
            ..Default::default()
        };
        assert!(upd_wrap
            .validate_send_block_dynamic_plasma(&upd_blk, &params)
            .is_ok());
        upd_wrap.receive_block(&mut ctx, &upd_blk).unwrap();
        assert_eq!(
            definition::get_wrap_token_request_by_id(&ctx.storage(), wrap_id)
                .unwrap()
                .signature,
            wrap_sig
        );

        // UnwrapToken + Redeem flow.
        let tx_hash = Hash::new(b"evm-tx-1");
        let unwrap_param = UnwrapTokenParam {
            network_class: EVM_CLASS,
            chain_id: 1,
            transaction_hash: tx_hash,
            log_index: 3,
            to_address: user,
            token_address: GoString::from(token_hex),
            amount: I512::from_u64(500),
            signature: GoString::new(),
        };
        let unwrap_msg = get_unwrap_token_request_message(&unwrap_param).unwrap();
        let unwrap_sig = sign_ecdsa_b64(&prv, &unwrap_msg);

        let unwrap = UnwrapTokenMethod {
            method_name: UNWRAP_TOKEN_METHOD_NAME,
        };
        let unwrap_blk = AccountBlock {
            address: user,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                UNWRAP_TOKEN_METHOD_NAME,
                &[
                    EVM_CLASS.into(),
                    1u32.into(),
                    tx_hash.into(),
                    3u32.into(),
                    user.into(),
                    AbiValue::from(token_hex),
                    AbiValue::from(I512::from_u64(500)),
                    AbiValue::from(unwrap_sig.as_str()),
                ],
            ),
            ..Default::default()
        };
        unwrap.receive_block(&mut ctx, &unwrap_blk).unwrap();

        // Redeem fails before delay, succeeds after delay with bridge balance.
        ctx.set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(1000))
            .unwrap();
        let redeem = RedeemMethod {
            method_name: REDEEM_UNWRAP_METHOD_NAME,
        };
        let redeem_blk = AccountBlock {
            address: user,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE
                .pack_method_panic(REDEEM_UNWRAP_METHOD_NAME, &[tx_hash.into(), 3u32.into()]),
            ..Default::default()
        };
        assert!(redeem
            .receive_block(&mut ctx, &redeem_blk)
            .unwrap_err()
            .is_vm_error(VmError::InvalidRedeemPeriod));

        m_store.set_height(116); // 116 - 111 == 5 == redeem_delay
        let payout = redeem.receive_block(&mut ctx, &redeem_blk).unwrap();
        assert_eq!(payout.len(), 1);
        assert_eq!(payout[0].to_address, user);
        assert_eq!(payout[0].amount, WireInt::from_u64(500));
        assert_eq!(payout[0].token_standard, ZNN_TOKEN_STANDARD);

        // Non-admin TSS-signed Halt increments tss_nonce, and admin Unhalt restores.
        let halt = HaltMethod {
            method_name: HALT_METHOD_NAME,
        };
        let halt_msg = get_basic_method_message(HALT_METHOD_NAME, 0, NOM_CLASS, 100).unwrap();
        let halt_sig = sign_ecdsa_b64(&prv, &halt_msg);
        let halt_blk = |signature: &str| AccountBlock {
            address: user,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(HALT_METHOD_NAME, &[AbiValue::from(signature)]),
            ..Default::default()
        };
        // Anybody can send a wrong signature. That is no error of this node.
        let (refused, logs) = SaveLogs::of(|| halt.receive_block(&mut ctx, &halt_blk(&unwrap_sig)));
        let refused = refused.unwrap_err();
        assert!(refused.is_vm_error(VmError::InvalidEcdsaSignature));
        assert!(
            logs.contains(" level=debug msg=Halt-ErrInvalidSignature "),
            "{logs}"
        );
        halt.receive_block(&mut ctx, &halt_blk(&halt_sig)).unwrap();
        let info =
            definition::get_bridge_info_variable_with_params(&ctx.storage(), &params).unwrap();
        assert!(info.halted);
        assert_eq!(info.tss_nonce, 1);

        let unhalt = UnhaltMethod {
            method_name: UNHALT_METHOD_NAME,
        };
        let unhalt_blk = AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(UNHALT_METHOD_NAME, &[]),
            ..Default::default()
        };
        unhalt.receive_block(&mut ctx, &unhalt_blk).unwrap();
        let info2 =
            definition::get_bridge_info_variable_with_params(&ctx.storage(), &params).unwrap();
        assert!(!info2.halted);
        assert_eq!(info2.unhalted_at, 116);
    }

    #[test]
    fn pr347_change_tss_pub_key_pre_vs_post_dp_leading_zero_coordinate_padding() {
        // Find a valid compressed secp256k1 pubkey whose X or Y has a leading zero byte so pre-DP
        // produces < 65 bytes while post-DP produces exact 65 bytes.
        let mut found = None;
        for seed in 1u64..10000 {
            let mut prv = [0u8; 32];
            prv[24..32].copy_from_slice(&seed.to_be_bytes());
            let uncompressed = secp256k1_pubkey_uncompressed(&prv).unwrap();
            if uncompressed[1] == 0 || uncompressed[33] == 0 {
                let compressed = secp256k1_pubkey_compressed(&prv).unwrap();
                found = Some((
                    encode_base64_std(&compressed),
                    uncompressed.to_vec(),
                    secp256k1_decompress_pubkey_minimal_coords(&compressed).unwrap(),
                ));
                break;
            }
        }
        let (compressed_b64, full_65, minimal_lt_65) =
            found.expect("should find secp256k1 key with leading zero coordinate");
        assert_eq!(full_65.len(), 65);
        assert!(minimal_lt_65.len() < 65);

        let admin = Address::parse_panic("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt");
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_initial_bridge_administrator(admin)
                .with_bridge_delays(5, 5, 5),
        );

        let setup = |dp: bool| {
            let (mut ctx, m_store, _) =
                make_test_env(BRIDGE_CONTRACT, 10, 1000, 0, dp, Arc::clone(&params));
            let guardians: Vec<Address> = (1u8..=5)
                .map(|i| {
                    let mut b = [0u8; 20];
                    b[19] = i;
                    Address(b)
                })
                .collect();
            SecurityInfoVariable {
                guardians,
                guardians_votes: vec![Address::ZERO; 5],
                administrator_delay: 5,
                soft_delay: 5,
            }
            .save(&mut ctx.storage_mut())
            .unwrap();
            OrchestratorInfo {
                window_size: 10,
                key_gen_threshold: 5,
                confirmations_to_finality: 2,
                estimated_momentum_time: 10,
                allow_key_gen_height: 0,
            }
            .save(&mut ctx.storage_mut())
            .unwrap();
            (ctx, m_store)
        };

        let method = ChangeTssECDSAPubKeyMethod {
            method_name: CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
        };
        let make_blk = || AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                &[
                    AbiValue::from(compressed_b64.as_str()),
                    AbiValue::from(""),
                    AbiValue::from(""),
                ],
            ),
            ..Default::default()
        };

        // Pre-DP stores minimal-width (<65B) decompressed pubkey.
        {
            let (mut ctx, m_store) = setup(false);
            let blk = make_blk();
            method.receive_block(&mut ctx, &blk).unwrap();
            m_store.set_height(16);
            method.receive_block(&mut ctx, &blk).unwrap();
            let info =
                definition::get_bridge_info_variable_with_params(&ctx.storage(), &params).unwrap();
            assert_eq!(
                info.decompressed_tss_ecdsa_pub_key,
                encode_base64_std(&minimal_lt_65)
            );
        }

        // Post-DP stores exact 65-byte padded decompressed pubkey.
        {
            let (mut ctx, m_store) = setup(true);
            let blk = make_blk();
            method.receive_block(&mut ctx, &blk).unwrap();
            m_store.set_height(16);
            method.receive_block(&mut ctx, &blk).unwrap();
            let info =
                definition::get_bridge_info_variable_with_params(&ctx.storage(), &params).unwrap();
            assert_eq!(
                info.decompressed_tss_ecdsa_pub_key,
                encode_base64_std(&full_65)
            );
        }
    }

    /// Differential golden-vector verification against Go `testdata/vectors/vm_scenarios.json`
    /// (`bridge_change_tss_key_pre_spork_pr347` & `bridge_change_tss_key_post_spork_pr347`).
    #[test]
    fn pr347_matches_go_oracle_golden_vectors() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/vectors/vm_scenarios.json");
        let raw = std::fs::read_to_string(&path).expect("read vm_scenarios.json");
        let root: serde_json::Value = serde_json::from_str(&raw).expect("parse vm_scenarios.json");
        let scenarios = root["scenarios"].as_array().unwrap();

        let pre = scenarios
            .iter()
            .find(|s| s["name"] == "bridge_change_tss_key_pre_spork_pr347")
            .expect("pre-spork pr347 scenario");
        let post = scenarios
            .iter()
            .find(|s| s["name"] == "bridge_change_tss_key_post_spork_pr347")
            .expect("post-spork pr347 scenario");

        let pre_init = &pre["steps"][1]["details"];
        let pre_done = &pre["steps"][2]["details"];
        let post_init = &post["steps"][1]["details"];
        let post_done = &post["steps"][2]["details"];
        let post_rot = &post["steps"][3]["details"];

        let short_x_b64 = pre_init["compressed_b64"].as_str().unwrap();
        let expected_unpadded_hash =
            Hash::from_hex(pre_init["challenge_params_hash"].as_str().unwrap()).unwrap();
        let expected_padded_hash =
            Hash::from_hex(post_init["challenge_params_hash"].as_str().unwrap()).unwrap();
        let expected_pre_decomp = pre_done["decompressed_tss_b64"].as_str().unwrap();
        let expected_post_decomp = post_done["decompressed_tss_b64"].as_str().unwrap();

        let admin = Address::parse_panic("z1qqaswvt0e3cc5sm7lygkyza9ra63cr8e6zre09");
        let non_admin = Address::parse_panic("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt");
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_initial_bridge_administrator(admin)
                .with_guardian_bounds(4, 30)
                .with_bridge_delays(5, 5, 5),
        );

        let init_ctx = |dp: bool| {
            let (mut ctx, m_store, _) = make_test_env(
                BRIDGE_CONTRACT,
                20,
                1_000_000_000,
                0,
                dp,
                Arc::clone(&params),
            );
            let guardians: Vec<Address> = (1u8..=4)
                .map(|i| {
                    let mut b = [0u8; 20];
                    b[19] = i;
                    Address(b)
                })
                .collect();
            SecurityInfoVariable {
                guardians,
                guardians_votes: vec![Address::ZERO; 4],
                administrator_delay: 5,
                soft_delay: 5,
            }
            .save(&mut ctx.storage_mut())
            .unwrap();
            OrchestratorInfo {
                window_size: 10,
                key_gen_threshold: 5,
                confirmations_to_finality: 2,
                estimated_momentum_time: 10,
                allow_key_gen_height: 0,
            }
            .save(&mut ctx.storage_mut())
            .unwrap();
            (ctx, m_store)
        };

        let change_tss = ChangeTssECDSAPubKeyMethod {
            method_name: CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
        };
        let make_admin_blk = |pk: &str| AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                &[AbiValue::from(pk), AbiValue::from(""), AbiValue::from("")],
            ),
            ..Default::default()
        };

        // 1. Pre-DP scenario matches Go oracle byte-for-byte.
        {
            let (mut ctx, m_store) = init_ctx(false);
            let blk = make_admin_blk(short_x_b64);
            change_tss.receive_block(&mut ctx, &blk).unwrap();
            let tc = definition::get_time_challenge_info_variable(
                &ctx.storage(),
                CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
            )
            .unwrap()
            .unwrap();
            assert_eq!(tc.params_hash, expected_unpadded_hash);

            m_store.set_height(26);
            change_tss.receive_block(&mut ctx, &blk).unwrap();
            let info =
                definition::get_bridge_info_variable_with_params(&ctx.storage(), &params).unwrap();
            assert_eq!(info.compressed_tss_ecdsa_pub_key, short_x_b64);
            assert_eq!(info.decompressed_tss_ecdsa_pub_key, expected_pre_decomp);
        }

        // 2. Post-DP scenario + non-admin AllowKeyGen rotation matches Go oracle byte-for-byte.
        {
            let (mut ctx, m_store) = init_ctx(true);
            let blk = make_admin_blk(short_x_b64);
            change_tss.receive_block(&mut ctx, &blk).unwrap();
            let tc = definition::get_time_challenge_info_variable(
                &ctx.storage(),
                CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
            )
            .unwrap()
            .unwrap();
            assert_eq!(tc.params_hash, expected_padded_hash);

            m_store.set_height(26);
            change_tss.receive_block(&mut ctx, &blk).unwrap();
            let info =
                definition::get_bridge_info_variable_with_params(&ctx.storage(), &params).unwrap();
            assert_eq!(info.decompressed_tss_ecdsa_pub_key, expected_post_decomp);

            // AllowKeyGen + non-admin rotation to short-Y key using Go's exact signatures!
            let allow_kg = SetAllowKeygenMethod {
                method_name: definition::SET_ALLOW_KEYGEN_METHOD_NAME,
            };
            let allow_blk = AccountBlock {
                address: admin,
                to_address: BRIDGE_CONTRACT,
                data: ABI_BRIDGE
                    .pack_method_panic(definition::SET_ALLOW_KEYGEN_METHOD_NAME, &[true.into()]),
                ..Default::default()
            };
            allow_kg.receive_block(&mut ctx, &allow_blk).unwrap();

            let new_compressed = post_rot["new_compressed_b64"].as_str().unwrap();
            let new_decompressed = post_rot["new_decompressed_b64"].as_str().unwrap();
            let old_sig = post_rot["old_sig_b64"].as_str().unwrap();
            let new_sig = post_rot["new_sig_b64"].as_str().unwrap();
            let expected_rot_msg = post_rot["rotation_message_hex"].as_str().unwrap();

            let computed_msg = get_change_pub_key_message(
                CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                NOM_CLASS,
                100,
                0,
                new_compressed,
            )
            .unwrap();
            assert_eq!(encode_hex(&computed_msg), expected_rot_msg);

            let rot_blk = AccountBlock {
                address: non_admin,
                to_address: BRIDGE_CONTRACT,
                data: ABI_BRIDGE.pack_method_panic(
                    CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                    &[
                        AbiValue::from(new_compressed),
                        AbiValue::from(old_sig),
                        AbiValue::from(new_sig),
                    ],
                ),
                ..Default::default()
            };
            change_tss.receive_block(&mut ctx, &rot_blk).unwrap();

            let after =
                definition::get_bridge_info_variable_with_params(&ctx.storage(), &params).unwrap();
            assert_eq!(after.compressed_tss_ecdsa_pub_key, new_compressed);
            assert_eq!(after.decompressed_tss_ecdsa_pub_key, new_decompressed);
            assert_eq!(after.tss_nonce, 1);
            assert!(!after.allow_key_gen);
        }
    }

    #[test]
    fn is_json_matches_go_encoding_json_edge_cases() {
        // Basic valid JSON values (composites, scalars, whitespace, escapes).
        for valid in [
            b"{}".as_slice(),
            b"[]",
            b"null",
            b"true",
            b"false",
            b"\"\"",
            b"0",
            b"-0",
            b"42",
            b"-3.14e+10",
            b"1E-5",
            b"1e-500",
            b"0e999999999999999999999",
            b"1.7976931348623157e308",
            b" \t\r\n{\"a\":[true,false,null,0,\"x\\b\\f\\n\\r\\t\\\\\\/\\\"\"]}\r\n ",
            // Duplicate object keys are valid in Go encoding/json.
            b"{\"a\":1,\"a\":2}",
            // Lone UTF-16 surrogates and surrogate pairs match Go json.Unmarshal(&js).
            br#""\uD800""#,
            br#""\uDFFF""#,
            br#"{"k":"\uD800","pair":"\uD83D\uDE00"}"#,
            // Raw non-UTF-8 bytes >= 0x20 inside strings (and 0x7f) match Go json.Unmarshal(&js).
            b"\"\xff\xfe\x80\"",
            b"\"\x7f\"",
        ] {
            assert!(
                is_json(valid),
                "expected is_json({:?}) == true",
                String::from_utf8_lossy(valid)
            );
        }

        // Invalid JSON inputs: empty, trailing garbage, bad escapes, raw control bytes,
        // non-UTF-8 outside strings, trailing commas, malformed/overflowing numbers.
        for invalid in [
            b"".as_slice(),
            b"   \t\r\n",
            b"{}x",
            b"{} {}",
            b"true false",
            b"123 456",
            b"\"a\"\"b\"",
            b"true\x00",
            b"\"a\"\xff",
            b"\xff{}",
            b"\xef\xbb\xbf{}",
            b"\"\x00\"",
            b"\"\n\"",
            b"\"\x1f\"",
            br#""\x41""#,
            br#""\'""#,
            br#""\u123""#,
            br#""\u123G""#,
            b"-",
            b"+1",
            b"01",
            b"-01",
            b"1.",
            b".5",
            b"1e",
            b"1e+",
            b"1e-",
            b"1.2.3",
            b"NaN",
            b"Infinity",
            b"-Infinity",
            // f64 overflow is rejected by Go json.Unmarshal(data, &js) via strconv.ParseFloat.
            b"1e309",
            b"-1e309",
            b"1.7976931348623159e308",
            b"[1e309]",
            b"{\"a\":1e309}",
            b"[1,]",
            b"{\"a\":1,}",
            b"[}",
            b"{]",
            b"{",
            b"[",
            b"\"unterminated",
            b"tru",
            b"fals",
            b"nul",
            b"'single'",
            b"{1:2}",
        ] {
            assert!(
                !is_json(invalid),
                "expected is_json({:?}) == false",
                String::from_utf8_lossy(invalid)
            );
        }

        // Exact Go encoding/json maxNestingDepth == 10_000 boundary (arrays and objects).
        let mut arr_10000 = Vec::with_capacity(20_001);
        arr_10000.resize(10_000, b'[');
        arr_10000.push(b'0');
        arr_10000.resize(20_001, b']');
        assert!(is_json(&arr_10000));

        let mut arr_10001 = Vec::with_capacity(20_002);
        arr_10001.resize(10_001, b'[');
        arr_10001.resize(20_002, b']');
        assert!(!is_json(&arr_10001));

        let mut obj_10000 = Vec::with_capacity(10_000 * 6);
        for _ in 0..9_999 {
            obj_10000.extend_from_slice(br#"{"a":"#);
        }
        obj_10000.extend_from_slice(b"{}");
        obj_10000.resize(obj_10000.len() + 9_999, b'}');
        assert!(is_json(&obj_10000));

        let mut obj_10001 = Vec::with_capacity(10_001 * 6);
        for _ in 0..10_000 {
            obj_10001.extend_from_slice(br#"{"a":"#);
        }
        obj_10001.extend_from_slice(b"{}");
        obj_10001.resize(obj_10001.len() + 10_000, b'}');
        assert!(!is_json(&obj_10001));
    }
}

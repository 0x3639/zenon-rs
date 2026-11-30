//! Swap embedded contract & legacy secp256k1 signature helpers
//! (`vm/embedded/implementation/swap.go`, `vm/embedded/implementation/swap_utils.go`).
//!
//! 1:1 port of Go `ApplyDecay`, `SwapRetrieveAssetsMethod`, `PubKeyToKeyId`,
//! `PubKeyToKeyIdHash`, `GetSwapMessage`, `CheckSwapSignature`, `SignRetrieveAssetsMessage`, and
//! `SignLegacyPillarMessage`.

use k256::ecdsa::SigningKey as SecpSigningKey;
use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_traits::Zero;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    PlasmaTable, VmError, SWAP_ASSET_DECAY_EPOCHS_OFFSET, SWAP_ASSET_DECAY_TICK_EPOCHS,
    SWAP_ASSET_DECAY_TICK_VALUE_PERCENTAGE,
};
use zenon_abi::definition::{
    self, DefinitionError, ParamRetrieveAssets, SwapAssets, ABI_SWAP, ABI_TOKEN, MINT_METHOD_NAME,
};
use zenon_common::crypto::{
    decode_base64_go_std, encode_base64_std, hash160, hash_sha256_bytes, secp256k1_recover_pubkey,
};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    Address, Hash, QSR_TOKEN_STANDARD, SWAP_CONTRACT, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

const HASH_HEADER: &str = "Zenon secp256k1 signature:";
const ASSETS_MESSAGE: &str = "ZNN swap retrieve assets";
const LEGACY_PILLAR_MESSAGE: &str = "ZNN swap retrieve legacy pillar";

/// Selects `"ZNN swap retrieve assets"` for [`check_swap_signature`] (`SwapRetrieveAssets`).
pub const SWAP_RETRIEVE_ASSETS: i32 = 1;

/// Selects `"ZNN swap retrieve legacy pillar"` for [`check_swap_signature`]
/// (`SwapRetrieveLegacyPillar`).
pub const SWAP_RETRIEVE_LEGACY_PILLAR: i32 = 2;

fn to_old_signature(signature: &[u8; 65]) -> String {
    let header = signature[64].wrapping_add(31);
    let mut old = [0u8; 65];
    old[0] = header;
    old[1..65].copy_from_slice(&signature[..64]);
    encode_base64_std(&old)
}

/// Derives the 20-byte legacy key id from a 65-byte uncompressed secp256k1 public key:
/// `RIPEMD160(SHA256(compressed_pubkey))` (`implementation.PubKeyToKeyId`).
pub fn pub_key_to_key_id(pub_key: &[u8]) -> [u8; 20] {
    assert!(
        pub_key.len() >= 34,
        "uncompressed secp256k1 pubkey must be at least 34 bytes"
    );
    let y_odd = pub_key[33..].last().copied().unwrap_or(0) & 1;
    let mut compressed = [0u8; 33];
    compressed[0] = if y_odd == 0 { 0x02 } else { 0x03 };
    compressed[1..33].copy_from_slice(&pub_key[1..33]);
    hash160(&compressed)
}

/// Returns `SHA256(PubKeyToKeyId(pub_key))` as a 32-byte [`Hash`]
/// (`implementation.PubKeyToKeyIdHash`).
pub fn pub_key_to_key_id_hash(pub_key: &[u8]) -> Hash {
    let key_id = pub_key_to_key_id(pub_key);
    Hash::from_bytes_panic(&hash_sha256_bytes(&key_id))
}

fn serialize_string(txt: &str) -> Vec<u8> {
    let bytes = txt.as_bytes();
    let mut out = Vec::with_capacity(1 + bytes.len());
    out.push(bytes.len() as u8);
    out.extend_from_slice(bytes);
    out
}

/// Builds the 32-byte double-SHA-256 digest signed by a legacy secp256k1 key
/// (`implementation.GetSwapMessage`).
pub fn get_swap_message(operation_message: &str, pub_key: &str, addr: Address) -> [u8; 32] {
    let mut data = serialize_string(HASH_HEADER);
    let body = format!("{operation_message} {pub_key} {addr}");
    data.extend_from_slice(&serialize_string(&body));
    let a = hash_sha256_bytes(&data);
    hash_sha256_bytes(&a)
}

/// Signs the retrieve-assets swap message with a 32-byte secp256k1 private key (used in tests;
/// `implementation.SignRetrieveAssetsMessage`).
pub fn sign_retrieve_assets_message(
    address: Address,
    prv: &[u8],
    pub_key_b64: &str,
) -> VmResult<String> {
    let message = get_swap_message(ASSETS_MESSAGE, pub_key_b64, address);
    let signing_key =
        SecpSigningKey::from_slice(prv).map_err(|e| VmExecError::Other(e.to_string()))?;
    let (sig, recid) = signing_key
        .sign_prehash_recoverable(&message)
        .map_err(|e| VmExecError::Other(e.to_string()))?;
    let mut raw = [0u8; 65];
    raw[..64].copy_from_slice(&sig.to_bytes());
    raw[64] = recid.to_byte();
    Ok(to_old_signature(&raw))
}

/// Signs the legacy-pillar swap message with a 32-byte secp256k1 private key (used in tests;
/// `implementation.SignLegacyPillarMessage`).
pub fn sign_legacy_pillar_message(
    address: Address,
    prv: &[u8],
    pub_key_b64: &str,
) -> VmResult<String> {
    let message = get_swap_message(LEGACY_PILLAR_MESSAGE, pub_key_b64, address);
    let signing_key =
        SecpSigningKey::from_slice(prv).map_err(|e| VmExecError::Other(e.to_string()))?;
    let (sig, recid) = signing_key
        .sign_prehash_recoverable(&message)
        .map_err(|e| VmExecError::Other(e.to_string()))?;
    let mut raw = [0u8; 65];
    raw[..64].copy_from_slice(&sig.to_bytes());
    raw[64] = recid.to_byte();
    Ok(to_old_signature(&raw))
}

/// Verifies a legacy swap secp256k1 signature (`implementation.CheckSwapSignature`).
///
/// Preserves Go's exact base64 decoding (newline-ignoring, trailing pad bits allowed), error
/// precedence (`ErrInvalidB64Decode` -> `ErrInvalidSignature` -> `ErrInvalidSwapCode`), wrapping
/// `header.wrapping_sub(31)` recovery byte transformation, and high-S acceptance.
pub fn check_swap_signature(
    message_type: i32,
    addr: Address,
    pub_key_str: &str,
    signature_str: &str,
) -> VmResult<bool> {
    let Ok(pub_key) = decode_base64_go_std(pub_key_str) else {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "swap-utils-log",
            reason = "malformed-pubKey",
            "swap-utils-error"
        );
        return Err(VmError::InvalidB64Decode.into());
    };
    if pub_key.len() != 65 {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "swap-utils-log",
            reason = "invalid-pubKey-length",
            "swap-utils-error"
        );
        return Err(VmError::InvalidB64Decode.into());
    }

    let Ok(sig) = decode_base64_go_std(signature_str) else {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "swap-utils-log",
            reason = "malformed-signature",
            "swap-utils-error"
        );
        return Err(VmError::InvalidB64Decode.into());
    };
    if sig.len() != 65 {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "swap-utils-log",
            reason = "invalid-signature-length",
            "swap-utils-error"
        );
        return Err(VmError::InvalidSignature.into());
    }

    let operation_message = match message_type {
        SWAP_RETRIEVE_ASSETS => ASSETS_MESSAGE,
        SWAP_RETRIEVE_LEGACY_PILLAR => LEGACY_PILLAR_MESSAGE,
        _ => {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "swap-utils-log",
                reason = "invalid-operation",
                "swap-utils-error"
            );
            return Err(VmError::InvalidSwapCode.into());
        }
    };

    let message = get_swap_message(operation_message, pub_key_str, addr);
    tracing::debug!(
        target: targets::EMBEDDED,
        contract = "swap-utils-log",
        expected_message = %format!("0x{}", hex::encode(message)),
        "swap-utils-log"
    );

    // Transform signature from Old Znn-style [header(1) || R(32) || S(32)] to [R(32) || S(32) || V(1)].
    let header = sig[0].wrapping_sub(31);
    let mut secp_sig = [0u8; 65];
    secp_sig[..64].copy_from_slice(&sig[1..65]);
    secp_sig[64] = header;

    let Ok(recovered_pub_key) = secp256k1_recover_pubkey(&message, &secp_sig) else {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "swap-utils-log",
            reason = "recover-failed",
            "swap-utils-error"
        );
        return Err(VmError::InvalidSignature.into());
    };
    if pub_key.as_slice() != recovered_pub_key.as_slice() {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "swap-utils-log",
            reason = "invalid-signature",
            "swap-utils-error"
        );
        return Err(VmError::InvalidSignature.into());
    }

    Ok(true)
}

/// Discounts `deposit`'s ZNN and QSR amounts in place according to the swap decay schedule at
/// `current_epoch` (`implementation.ApplyDecay`).
pub fn apply_decay(deposit: &mut SwapAssets, current_epoch: i64) {
    let offset = SWAP_ASSET_DECAY_EPOCHS_OFFSET as i64;
    let tick_epochs = SWAP_ASSET_DECAY_TICK_EPOCHS as i64;
    let tick_pct = SWAP_ASSET_DECAY_TICK_VALUE_PERCENTAGE as i64;

    let percentage_to_give: i64 = if current_epoch < offset {
        100
    } else {
        let num_ticks = (current_epoch - offset + 1) / tick_epochs;
        let decay_factor = tick_pct.saturating_mul(num_ticks);
        if decay_factor > 100 {
            0
        } else {
            100 - decay_factor
        }
    };

    let pct = BigInt::from(percentage_to_give);
    let hundred = BigInt::from(100);
    deposit.znn = (&deposit.znn * &pct).div_floor(&hundred);
    deposit.qsr = (&deposit.qsr * &pct).div_floor(&hundred);
}

/// `RetrieveAssets` embedded method (`implementation.SwapRetrieveAssetsMethod`).
#[derive(Debug, Clone, Copy)]
pub struct SwapRetrieveAssetsMethod {
    pub method_name: &'static str,
}

impl SwapRetrieveAssetsMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<ParamRetrieveAssets> {
        let mut vals = ABI_SWAP
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let public_key = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_go_string()
            .map_err(|_| VmError::UnpackError)?;
        let signature = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_go_string()
            .map_err(|_| VmError::UnpackError)?;
        Ok(ParamRetrieveAssets {
            public_key,
            signature,
        })
    }
}

impl EmbeddedMethod for SwapRetrieveAssetsMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_double_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        let pub_key_str = param
            .public_key
            .as_str()
            .map_err(|_| VmError::InvalidB64Decode)?;
        let sig_str = param
            .signature
            .as_str()
            .map_err(|_| VmError::InvalidB64Decode)?;

        check_swap_signature(SWAP_RETRIEVE_ASSETS, block.address, pub_key_str, sig_str)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_SWAP.pack_method(
            self.method_name,
            &[
                AbiValue::from(&param.public_key),
                AbiValue::from(&param.signature),
            ],
        )?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let param = deal_with_err(self.unpack(&send_block.data));
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "swap",
            address = %send_block.address,
            public_key = %param.public_key,
            signature = %param.signature,
            "swap-assets-log"
        );

        let pub_key_str = param
            .public_key
            .as_str()
            .map_err(|_| VmError::ForbiddenParam)?;
        let public_key = decode_base64_go_std(pub_key_str).map_err(|_| VmError::ForbiddenParam)?;

        let storage = context.storage();
        let mut deposit = match definition::get_swap_assets_by_key_id_hash(
            &*storage,
            pub_key_to_key_id_hash(&public_key),
        ) {
            Ok(d) => d,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err::<SwapAssets, _>(err)),
        };

        if deposit.qsr.is_zero() && deposit.znn.is_zero() {
            return Err(VmError::DataNonExistent.into());
        }

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "swap",
            znn = %deposit.znn,
            qsr = %deposit.qsr,
            "deposit to withdraw"
        );

        let current_m = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let current_epoch = context.epoch_ticker().to_tick(current_m.timestamp_time()) as i64;
        apply_decay(&mut deposit, current_epoch);

        let mut result = Vec::with_capacity(2);
        if deposit.znn.sign() == Sign::Plus {
            result.push(AccountBlock {
                address: SWAP_CONTRACT,
                to_address: TOKEN_CONTRACT,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: BigInt::ZERO,
                token_standard: ZNN_TOKEN_STANDARD,
                data: ABI_TOKEN.pack_method_panic(
                    MINT_METHOD_NAME,
                    &[
                        ZNN_TOKEN_STANDARD.into(),
                        AbiValue::from(&deposit.znn),
                        send_block.address.into(),
                    ],
                ),
                ..Default::default()
            });
        }
        if deposit.qsr.sign() == Sign::Plus {
            // Exact Go parity (`swap.go:147`): TokenStandard is ZnnTokenStandard on QSR mint.
            result.push(AccountBlock {
                address: SWAP_CONTRACT,
                to_address: TOKEN_CONTRACT,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: BigInt::ZERO,
                token_standard: ZNN_TOKEN_STANDARD,
                data: ABI_TOKEN.pack_method_panic(
                    MINT_METHOD_NAME,
                    &[
                        QSR_TOKEN_STANDARD.into(),
                        AbiValue::from(&deposit.qsr),
                        send_block.address.into(),
                    ],
                ),
                ..Default::default()
            });
        }

        deposit.znn = BigInt::ZERO;
        deposit.qsr = BigInt::ZERO;
        deal_with_err(deposit.save(&*storage));

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zenon_abi::constants::ALPHANET_PLASMA_TABLE;
    use zenon_abi::definition::{MintParam, RETRIEVE_ASSETS_METHOD_NAME};
    use zenon_abi::GoString;
    use zenon_chain::store::Account;

    use super::*;
    use crate::embedded::implementation::group_a::test_support::make_test_context;

    fn test_secp_keypair() -> ([u8; 32], [u8; 65], String) {
        let mut prv = [0u8; 32];
        prv[31] = 42;
        let sk = SecpSigningKey::from_slice(&prv).unwrap();
        let uncompressed = sk.verifying_key().to_encoded_point(false);
        let mut pub_bytes = [0u8; 65];
        pub_bytes.copy_from_slice(uncompressed.as_bytes());
        let pub_b64 = encode_base64_std(&pub_bytes);
        (prv, pub_bytes, pub_b64)
    }

    #[test]
    fn swap_signature_sign_verify_and_errors() {
        let (prv, pub_bytes, pub_b64) = test_secp_keypair();
        let addr = Address::parse_panic("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt");
        let other = Address::parse_panic("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv");

        let sig = sign_retrieve_assets_message(addr, &prv, &pub_b64).unwrap();
        assert!(check_swap_signature(SWAP_RETRIEVE_ASSETS, addr, &pub_b64, &sig).unwrap());

        // Wrong address fails.
        assert!(
            check_swap_signature(SWAP_RETRIEVE_ASSETS, other, &pub_b64, &sig)
                .unwrap_err()
                .is_vm_error(VmError::InvalidSignature)
        );

        // Wrong message type fails.
        assert!(
            check_swap_signature(SWAP_RETRIEVE_LEGACY_PILLAR, addr, &pub_b64, &sig)
                .unwrap_err()
                .is_vm_error(VmError::InvalidSignature)
        );
        assert!(check_swap_signature(99, addr, &pub_b64, &sig)
            .unwrap_err()
            .is_vm_error(VmError::InvalidSwapCode));

        // Legacy pillar signature verifies under SWAP_RETRIEVE_LEGACY_PILLAR.
        let pillar_sig = sign_legacy_pillar_message(addr, &prv, &pub_b64).unwrap();
        assert!(
            check_swap_signature(SWAP_RETRIEVE_LEGACY_PILLAR, addr, &pub_b64, &pillar_sig).unwrap()
        );

        // Bad base64 / lengths.
        assert!(
            check_swap_signature(SWAP_RETRIEVE_ASSETS, addr, "!!!", &sig)
                .unwrap_err()
                .is_vm_error(VmError::InvalidB64Decode)
        );
        assert!(check_swap_signature(
            SWAP_RETRIEVE_ASSETS,
            addr,
            &encode_base64_std(&pub_bytes[..33]),
            &sig
        )
        .unwrap_err()
        .is_vm_error(VmError::InvalidB64Decode));
        assert!(
            check_swap_signature(SWAP_RETRIEVE_ASSETS, addr, &pub_b64, "!!!")
                .unwrap_err()
                .is_vm_error(VmError::InvalidB64Decode)
        );
        assert!(check_swap_signature(
            SWAP_RETRIEVE_ASSETS,
            addr,
            &pub_b64,
            &encode_base64_std(&[0u8; 64])
        )
        .unwrap_err()
        .is_vm_error(VmError::InvalidSignature));

        // Header < 31 wraps cleanly (no panic) and fails signature recovery.
        let mut wrap_sig = decode_base64_go_std(&sig).unwrap();
        wrap_sig[0] = 5; // 5u8.wrapping_sub(31) = 230 > 3 -> InvalidSignature
        assert!(check_swap_signature(
            SWAP_RETRIEVE_ASSETS,
            addr,
            &pub_b64,
            &encode_base64_std(&wrap_sig)
        )
        .unwrap_err()
        .is_vm_error(VmError::InvalidSignature));
    }

    #[test]
    fn apply_decay_schedule_matches_go() {
        let cases = [
            (0i64, 1000i64),
            (89, 1000),
            (90, 1000),  // (90 - 90 + 1) / 30 = 0 ticks -> 100%
            (118, 1000), // (118 - 90 + 1) / 30 = 29 / 30 = 0 ticks -> 100%
            (119, 900),  // (119 - 90 + 1) / 30 = 30 / 30 = 1 tick -> 90%
            (149, 800),  // 2 ticks -> 80%
            (389, 0),    // 10 ticks -> 0%
            (500, 0),    // >100% decay -> clamped to 0%
        ];
        for (epoch, expected) in cases {
            let mut dep = SwapAssets {
                key_id_hash: Hash::ZERO,
                znn: BigInt::from(1000),
                qsr: BigInt::from(2000),
            };
            apply_decay(&mut dep, epoch);
            assert_eq!(dep.znn, BigInt::from(expected), "epoch={epoch}");
            assert_eq!(dep.qsr, BigInt::from(expected * 2), "epoch={epoch}");
        }
    }

    #[test]
    fn retrieve_assets_mints_decayed_balances_and_zeroes_entry() {
        let (prv, pub_bytes, pub_b64) = test_secp_keypair();
        let claimant = Address::parse_panic("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt");
        let params = Arc::new(ProtocolParams::alphanet());
        // Epoch 119 -> 90% payout (epoch_duration = 86400s).
        let epoch_119_ts = 119 * 86_400 + 100;
        let mut ctx = make_test_context(SWAP_CONTRACT, 10, epoch_119_ts, Arc::clone(&params));

        let key_id_hash = pub_key_to_key_id_hash(&pub_bytes);
        SwapAssets {
            key_id_hash,
            znn: BigInt::from(1000),
            qsr: BigInt::from(500),
        }
        .save(&*ctx.storage())
        .unwrap();

        let method = SwapRetrieveAssetsMethod {
            method_name: RETRIEVE_ASSETS_METHOD_NAME,
        };
        assert_eq!(
            method.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_w_double_withdraw
        );

        let sig = sign_retrieve_assets_message(claimant, &prv, &pub_b64).unwrap();
        let data = ParamRetrieveAssets {
            public_key: GoString::from(pub_b64.as_str()),
            signature: GoString::from(sig.as_str()),
        }
        .pack()
        .unwrap();

        let mut send = AccountBlock {
            address: claimant,
            to_address: SWAP_CONTRACT,
            data,
            ..Default::default()
        };
        let descendants = method.receive_block(&mut ctx, &mut send).unwrap();
        assert_eq!(descendants.len(), 2);

        let mint_znn = MintParam::unpack(&descendants[0].data).unwrap();
        assert_eq!(mint_znn.token_standard, ZNN_TOKEN_STANDARD);
        assert_eq!(mint_znn.amount, BigInt::from(900));
        assert_eq!(mint_znn.receive_address, claimant);
        assert_eq!(descendants[0].token_standard, ZNN_TOKEN_STANDARD);

        let mint_qsr = MintParam::unpack(&descendants[1].data).unwrap();
        assert_eq!(mint_qsr.token_standard, QSR_TOKEN_STANDARD);
        assert_eq!(mint_qsr.amount, BigInt::from(450));
        assert_eq!(mint_qsr.receive_address, claimant);
        assert_eq!(descendants[1].token_standard, ZNN_TOKEN_STANDARD);

        // Entry is zeroed and re-claim fails with DataNonExistent.
        let after =
            definition::get_swap_assets_by_key_id_hash(&*ctx.storage(), key_id_hash).unwrap();
        assert!(after.znn.is_zero());
        assert!(after.qsr.is_zero());

        assert!(method
            .receive_block(&mut ctx, &mut send)
            .unwrap_err()
            .is_vm_error(VmError::DataNonExistent));
    }
}

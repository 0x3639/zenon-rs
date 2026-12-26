//! Token embedded contract (`vm/embedded/implementation/token.go` & `token_test.go`).
//!
//! 1:1 port of Go `IssueMethod`, `MintMethod`, `BurnMethod`, and `UpdateTokenMethod`.

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    PlasmaTable, VmError, TOKEN_DOMAIN_LENGTH_MAX, TOKEN_ISSUE_AMOUNT, TOKEN_MAX_DECIMALS,
    TOKEN_MAX_SUPPLY_BIG, TOKEN_NAME_LENGTH_MAX, TOKEN_SYMBOL_LENGTH_MAX,
};
use zenon_abi::definition::{
    self, DefinitionError, IssueParam, MintParam, TokenInfo, UpdateTokenParam, ABI_COMMON,
    ABI_TOKEN, DONATE_METHOD_NAME,
};
use zenon_common::ascii::{
    is_reserved_token_symbol, is_valid_token_domain, is_valid_token_name, is_valid_token_symbol,
};
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    is_embedded_address, Hash, ZenonTokenStandard, QSR_TOKEN_STANDARD, TOKEN_CONTRACT,
    ZNN_TOKEN_STANDARD,
};
use zenon_common::zdebug;
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::implementation::common::check_u256_after_spork;
use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::EmbeddedVmCtx;

/// Credits newly created tokens to the token contract.
///
/// A balance past 2^256 is an ordinary method error in Go (`chain.ErrBalanceOverflow`), so the call
/// is reverted, whereas the VM's own credits through [`EmbeddedVmCtx::add_balance`] abort.
fn credit_created_tokens(
    ctx: &mut EmbeddedVmCtx<'_>,
    zts: ZenonTokenStandard,
    amount: U256,
) -> ExecResult<()> {
    if ctx.get_balance(zts)?.checked_add(amount).is_none() {
        return Err(ExecError::revert_msg(
            "chain: token balance uint256 overflow",
        ));
    }
    ctx.add_balance(&zts, amount)
}

#[inline]
fn i512_to_u256(val: I512, label: &str) -> ExecResult<U256> {
    if val.is_negative() {
        return Err(ExecError::vm_panic(format!("{label}: negative value")));
    }
    val.abs()
        .try_narrow::<4>()
        .ok_or_else(|| ExecError::vm_panic(format!("{label}: exceeds U256")))
}

/// Static validation of token issuance parameters (`implementation.checkToken`).
pub(crate) fn check_token(param: &IssueParam) -> ExecResult<()> {
    if param.token_name.is_empty() || param.token_name.len() > TOKEN_NAME_LENGTH_MAX {
        return Err(VmError::TokenInvalidText.into());
    }
    if param.token_symbol.is_empty() || param.token_symbol.len() > TOKEN_SYMBOL_LENGTH_MAX {
        return Err(VmError::TokenInvalidText.into());
    }
    if param.token_domain.len() > TOKEN_DOMAIN_LENGTH_MAX {
        return Err(VmError::TokenInvalidText.into());
    }

    let name_str = param
        .token_name
        .as_str()
        .map_err(|_| VmError::TokenInvalidText)?;
    if !is_valid_token_name(name_str) {
        return Err(VmError::TokenInvalidText.into());
    }

    let symbol_str = param
        .token_symbol
        .as_str()
        .map_err(|_| VmError::TokenInvalidText)?;
    if !is_valid_token_symbol(symbol_str) {
        return Err(VmError::TokenInvalidText.into());
    }

    if !param.token_domain.is_empty() {
        let domain_str = param
            .token_domain
            .as_str()
            .map_err(|_| VmError::TokenInvalidText)?;
        if !is_valid_token_domain(domain_str) {
            return Err(VmError::TokenInvalidText.into());
        }
    }

    if is_reserved_token_symbol(symbol_str) {
        return Err(VmError::TokenInvalidText.into());
    }

    if param.decimals > TOKEN_MAX_DECIMALS {
        return Err(VmError::TokenInvalidText.into());
    }

    // 0 or too big
    let max_supply_cap = I512::from_uint(TOKEN_MAX_SUPPLY_BIG.widen::<8>());
    if param.max_supply > max_supply_cap {
        return Err(VmError::TokenInvalidAmount.into());
    }
    if param.max_supply.is_zero() || param.max_supply.is_negative() {
        return Err(VmError::TokenInvalidAmount.into());
    }

    // total supply must be <= max supply, and equal for non-mintable tokens
    if param.total_supply.is_negative() || param.max_supply < param.total_supply {
        return Err(VmError::TokenInvalidAmount.into());
    }
    if !param.is_mintable && param.max_supply != param.total_supply {
        return Err(VmError::TokenInvalidAmount.into());
    }

    Ok(())
}

#[inline]
fn new_token_id(send_block_hash: Hash) -> ZenonTokenStandard {
    ZenonTokenStandard::new(&[send_block_hash.bytes()])
}

/// `IssueToken` embedded method (`implementation.IssueMethod`).
#[derive(Debug, Clone, Copy)]
pub struct IssueMethod {
    pub method_name: &'static str,
}

impl IssueMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<IssueParam> {
        let mut vals = ABI_TOKEN
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(IssueParam {
            token_name: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            token_symbol: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            token_domain: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            total_supply: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            max_supply: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            decimals: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_u8()
                .map_err(|_| VmError::UnpackError)?,
            is_mintable: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_bool()
                .map_err(|_| VmError::UnpackError)?,
            is_burnable: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_bool()
                .map_err(|_| VmError::UnpackError)?,
            is_utility: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_bool()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for IssueMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        check_token(&param)?;

        if block.token_standard != ZNN_TOKEN_STANDARD {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if block.amount != WireInt::from_u256(TOKEN_ISSUE_AMOUNT) {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_TOKEN
            .pack_method(
                self.method_name,
                &[
                    AbiValue::from(&param.token_name),
                    AbiValue::from(&param.token_symbol),
                    AbiValue::from(&param.token_domain),
                    AbiValue::from(param.total_supply),
                    AbiValue::from(param.max_supply),
                    param.decimals.into(),
                    param.is_mintable.into(),
                    param.is_burnable.into(),
                    param.is_utility.into(),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let param = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;
        let token_standard = new_token_id(send_block.hash);

        match definition::get_token_info(&ctx.storage(), token_standard) {
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {}
            Ok(_) => return Err(VmError::IdNotUnique.into()),
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        }

        let total_supply_u256 = i512_to_u256(param.total_supply, "token issue total_supply")?;
        let token_info = TokenInfo {
            owner: send_block.address,
            token_name: param.token_name,
            token_symbol: param.token_symbol,
            token_domain: param.token_domain,
            total_supply: param.total_supply,
            max_supply: param.max_supply,
            decimals: param.decimals,
            is_mintable: param.is_mintable,
            is_burnable: param.is_burnable,
            is_utility: param.is_utility,
            token_standard,
        };

        token_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        // Add minted token to TokenContract.
        credit_created_tokens(ctx, token_standard, total_supply_u256)?;
        zdebug!(target: targets::EMBEDDED, &format!("issued ZTS: contract=token token={:?}", token_info));

        Ok(vec![AccountBlock {
            address: TOKEN_CONTRACT,
            to_address: send_block.address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_u256(total_supply_u256),
            token_standard,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

/// `Mint` embedded method (`implementation.MintMethod`).
#[derive(Debug, Clone, Copy)]
pub struct MintMethod {
    pub method_name: &'static str,
}

impl MintMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<MintParam> {
        let mut vals = ABI_TOKEN
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(MintParam {
            token_standard: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_token_standard()
                .map_err(|_| VmError::UnpackError)?,
            amount: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            receive_address: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_address()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for MintMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if !param.amount.is_positive() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_TOKEN
            .pack_method(
                self.method_name,
                &[
                    param.token_standard.into(),
                    AbiValue::from(param.amount),
                    param.receive_address.into(),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let param = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;
        let mut token_info = definition::get_token_info(&ctx.storage(), param.token_standard)
            .map_err(ExecError::from_revert_def)?;

        if !token_info.is_mintable {
            return Err(VmError::PermissionDenied.into());
        }
        let remaining = token_info
            .max_supply
            .checked_sub(token_info.total_supply)
            .ok_or_else(|| ExecError::vm_panic("token remaining supply underflow"))?;
        if remaining < param.amount {
            return Err(VmError::TokenInvalidAmount.into());
        }

        // Check owner; any embedded contract may mint ZNN and QSR.
        if param.token_standard == ZNN_TOKEN_STANDARD || param.token_standard == QSR_TOKEN_STANDARD
        {
            if !is_embedded_address(send_block.address) {
                return Err(VmError::PermissionDenied.into());
            }
        } else if token_info.owner != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        let mint_u256 = i512_to_u256(param.amount, "token mint amount")?;
        token_info.total_supply = token_info
            .total_supply
            .checked_add(param.amount)
            .ok_or_else(|| ExecError::vm_panic("token total_supply overflow"))?;
        token_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        // Add minted token to TokenContract.
        credit_created_tokens(ctx, param.token_standard, mint_u256)?;
        zdebug!(target: targets::EMBEDDED, &format!("minted ZTS: contract=token token={:?} minted_amount={} to_address={}", token_info, param.amount, param.receive_address));

        let data = if is_embedded_address(param.receive_address) {
            ABI_COMMON
                .pack_method(DONATE_METHOD_NAME, &[])
                .map_err(ExecError::from_dwe_abi)?
        } else {
            Vec::new()
        };

        Ok(vec![AccountBlock {
            address: TOKEN_CONTRACT,
            to_address: param.receive_address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_u256(mint_u256),
            token_standard: param.token_standard,
            data,
            ..Default::default()
        }])
    }
}

/// `Burn` embedded method (`implementation.BurnMethod`).
#[derive(Debug, Clone, Copy)]
pub struct BurnMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for BurnMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_TOKEN
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_positive() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_TOKEN
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let mut token_info = definition::get_token_info(&ctx.storage(), send_block.token_standard)
            .map_err(ExecError::from_revert_def)?;

        if !token_info.is_burnable && token_info.owner != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        let burn_u256 = send_block
            .amount
            .as_u256()
            .ok_or_else(|| ExecError::vm_panic("burn amount exceeds U256"))?;
        let burn_i512 = I512::from_uint(burn_u256.widen::<8>());

        // For non-mintable coins, drop MaxSupply as well.
        if !token_info.is_mintable {
            token_info.max_supply = token_info
                .max_supply
                .checked_sub(burn_i512)
                .ok_or_else(|| ExecError::vm_panic("token max_supply underflow on burn"))?;
            check_u256_after_spork(ctx, &token_info.max_supply, VmError::TokenInvalidAmount)?;
        }
        token_info.total_supply = token_info
            .total_supply
            .checked_sub(burn_i512)
            .ok_or_else(|| ExecError::vm_panic("token total_supply underflow on burn"))?;
        check_u256_after_spork(ctx, &token_info.total_supply, VmError::TokenInvalidAmount)?;
        token_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        // Remove received token from TokenContract. A shortfall is a method error in Go, while
        // `sub_balance` would abort the block.
        if ctx.get_balance(send_block.token_standard)? < burn_u256 {
            return Err(VmError::InsufficientBalance.into());
        }
        ctx.sub_balance(&send_block.token_standard, burn_u256)?;
        zdebug!(target: targets::EMBEDDED, &format!("burned ZTS: contract=token token={:?} burned_amount={}", token_info, send_block.amount));
        Ok(Vec::new())
    }
}

/// `UpdateToken` embedded method (`implementation.UpdateTokenMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UpdateTokenMethod {
    pub method_name: &'static str,
}

impl UpdateTokenMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<UpdateTokenParam> {
        let mut vals = ABI_TOKEN
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(UpdateTokenParam {
            token_standard: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_token_standard()
                .map_err(|_| VmError::UnpackError)?,
            owner: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_address()
                .map_err(|_| VmError::UnpackError)?,
            is_mintable: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_bool()
                .map_err(|_| VmError::UnpackError)?,
            is_burnable: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_bool()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for UpdateTokenMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if block.amount.is_positive() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_TOKEN
            .pack_method(
                self.method_name,
                &[
                    param.token_standard.into(),
                    param.owner.into(),
                    param.is_mintable.into(),
                    param.is_burnable.into(),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let param = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;
        let mut token_info = definition::get_token_info(&ctx.storage(), param.token_standard)
            .map_err(ExecError::from_revert_def)?;

        if token_info.owner != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        if token_info.is_mintable != param.is_mintable {
            if !token_info.is_mintable {
                return Err(VmError::ForbiddenParam.into());
            }
            zdebug!(target: targets::EMBEDDED, &format!("updating token IsMintable: contract=token old={} new={}", token_info.is_mintable, param.is_mintable));
            token_info.is_mintable = param.is_mintable;
            token_info.max_supply = token_info.total_supply;
        }

        if token_info.owner != param.owner {
            zdebug!(target: targets::EMBEDDED, &format!("updating token owner: contract=token old={} new={}", token_info.owner, param.owner));
            token_info.owner = param.owner;
        }

        if token_info.is_burnable != param.is_burnable {
            zdebug!(target: targets::EMBEDDED, &format!("updating token IsBurnable: contract=token old={} new={}", token_info.is_burnable, param.is_burnable));
            token_info.is_burnable = param.is_burnable;
        }

        zdebug!(target: targets::EMBEDDED, &format!("updated ZTS: contract=token token={:?}", token_info));
        token_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zenon_abi::definition::{
        BURN_METHOD_NAME, ISSUE_METHOD_NAME, MINT_METHOD_NAME, UPDATE_TOKEN_METHOD_NAME,
    };
    use zenon_abi::GoString;
    use zenon_common::types::{Address, LIQUIDITY_CONTRACT};

    use super::*;
    use crate::embedded::implementation::group_a::test_support::make_test_context;

    fn default_token() -> IssueParam {
        IssueParam {
            token_name: GoString::from("token-Nam3"),
            token_symbol: GoString::from("SYMBL"),
            token_domain: GoString::from(""),
            total_supply: I512::ZERO,
            max_supply: I512::from_u64(100),
            decimals: 0,
            is_mintable: true,
            is_burnable: true,
            is_utility: false,
        }
    }

    /// 1:1 port of Go `token_test.go::TestToken_Amounts`.
    #[test]
    fn test_token_amounts() {
        let mut token = default_token();

        // too much total supply
        token.total_supply = I512::from_u64(101);
        assert!(check_token(&token)
            .unwrap_err()
            .is_vm_error(VmError::TokenInvalidAmount));

        // 0 max supply
        token.total_supply = I512::ZERO;
        token.max_supply = I512::ZERO;
        assert!(check_token(&token)
            .unwrap_err()
            .is_vm_error(VmError::TokenInvalidAmount));

        // mintable false
        token.is_mintable = false;
        token.total_supply = I512::from_u64(9);
        token.max_supply = I512::from_u64(10);
        assert!(check_token(&token)
            .unwrap_err()
            .is_vm_error(VmError::TokenInvalidAmount));

        // allow inputs bigger than JS's Number.MAX_SAFE_INTEGER
        token.is_mintable = true;
        token.total_supply = I512::ZERO;
        token.max_supply = I512::from_i64(9_007_199_254_740_991);
        assert!(check_token(&token).is_ok());

        token.max_supply = I512::from_i64(9_007_199_254_740_992);
        assert!(check_token(&token).is_ok());
    }

    /// 1:1 port of Go `token_test.go::TestToken_URL`.
    #[test]
    fn test_token_url() {
        let valid_urls = [
            "zenon.network",
            "bitcoin.org",
            "www.bitcoin.org",
            "bitcoin.co.uk",
            "",
            "vereqwy.londsacxzg.domasdadain.namooooeooeoeo",
            "bi.co",
            "b-----n.co",
        ];

        let mut token = default_token();
        for url in valid_urls {
            token.token_domain = GoString::from(url);
            assert!(check_token(&token).is_ok(), "expected valid domain: {url}");
        }

        let invalid_urls = [
            "https://bitcoin.org",
            "bitcoin.org/",
            "bitcoin.o",
            ".com",
            "b.com",
            "-bitcoin.com",
            "bitcoin-.com",
        ];
        for url in invalid_urls {
            token.token_domain = GoString::from(url);
            assert!(
                check_token(&token)
                    .unwrap_err()
                    .is_vm_error(VmError::TokenInvalidText),
                "expected invalid domain: {url}"
            );
        }
    }

    #[test]
    fn issue_mint_burn_and_update_token_lifecycle() {
        let owner = Address::parse_panic("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt");
        let other = Address::parse_panic("z1qzuej4d8292sstg38qpnca9tfpfmglqjryffpv");
        let params = Arc::new(ProtocolParams::alphanet());
        let mut ctx = make_test_context(TOKEN_CONTRACT, 10, 1000, Arc::clone(&params));

        let issue = IssueMethod {
            method_name: ISSUE_METHOD_NAME,
        };
        let mint = MintMethod {
            method_name: MINT_METHOD_NAME,
        };
        let burn = BurnMethod {
            method_name: BURN_METHOD_NAME,
        };
        let update = UpdateTokenMethod {
            method_name: UPDATE_TOKEN_METHOD_NAME,
        };

        let mut param = default_token();
        param.total_supply = I512::from_u64(50);
        param.max_supply = I512::from_u64(100);
        let issue_hash = Hash::new(b"issue-tx");
        let issue_blk = AccountBlock {
            address: owner,
            to_address: TOKEN_CONTRACT,
            hash: issue_hash,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u256(TOKEN_ISSUE_AMOUNT),
            data: param.pack().unwrap(),
            ..Default::default()
        };
        let out = issue.receive_block(&mut ctx, &issue_blk).unwrap();
        assert_eq!(out.len(), 1);
        let zts = new_token_id(issue_hash);
        assert_eq!(out[0].token_standard, zts);
        assert_eq!(out[0].amount, WireInt::from_u64(50));

        // Mint to embedded contract packs Donate call data.
        let mint_blk = AccountBlock {
            address: owner,
            to_address: TOKEN_CONTRACT,
            data: MintParam {
                token_standard: zts,
                amount: I512::from_u64(20),
                receive_address: LIQUIDITY_CONTRACT,
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        let minted = mint.receive_block(&mut ctx, &mint_blk).unwrap();
        assert_eq!(minted.len(), 1);
        assert_eq!(
            minted[0].data,
            ABI_COMMON.pack_method(DONATE_METHOD_NAME, &[]).unwrap()
        );

        // UpdateToken: disable mintable pins max_supply = total_supply (70); re-enabling fails.
        let upd_blk = AccountBlock {
            address: owner,
            to_address: TOKEN_CONTRACT,
            data: UpdateTokenParam {
                token_standard: zts,
                owner: other,
                is_mintable: false,
                is_burnable: false,
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        update.receive_block(&mut ctx, &upd_blk).unwrap();
        let info = definition::get_token_info(&ctx.storage(), zts).unwrap();
        assert_eq!(info.owner, other);
        assert!(!info.is_mintable);
        assert!(!info.is_burnable);
        assert_eq!(info.max_supply, I512::from_u64(70));

        // Burn by non-owner fails when !is_burnable, succeeds by owner and reduces both total & max.
        let burn_data = ABI_TOKEN.pack_method(BURN_METHOD_NAME, &[]).unwrap();
        let bad_burn = AccountBlock {
            address: owner,
            to_address: TOKEN_CONTRACT,
            token_standard: zts,
            amount: WireInt::from_u64(10),
            data: burn_data.clone(),
            ..Default::default()
        };
        assert!(burn
            .receive_block(&mut ctx, &bad_burn)
            .unwrap_err()
            .is_vm_error(VmError::PermissionDenied));

        let ok_burn = AccountBlock {
            address: other,
            to_address: TOKEN_CONTRACT,
            token_standard: zts,
            amount: WireInt::from_u64(10),
            data: burn_data,
            ..Default::default()
        };
        burn.receive_block(&mut ctx, &ok_burn).unwrap();
        let after = definition::get_token_info(&ctx.storage(), zts).unwrap();
        assert_eq!(after.total_supply, I512::from_u64(60));
        assert_eq!(after.max_supply, I512::from_u64(60));
    }
}

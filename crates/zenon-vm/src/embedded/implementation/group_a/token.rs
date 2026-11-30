//! Token embedded contract (`vm/embedded/implementation/token.go` & `token_test.go`).
//!
//! 1:1 port of Go `IssueMethod`, `MintMethod`, `BurnMethod`, and `UpdateTokenMethod`.

use std::sync::LazyLock;

use num_bigint::Sign;
use regex::Regex;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    PlasmaTable, VmError, TOKEN_DOMAIN_LENGTH_MAX, TOKEN_ISSUE_AMOUNT, TOKEN_MAX_DECIMALS,
    TOKEN_MAX_SUPPLY_BIG, TOKEN_NAME_LENGTH_MAX, TOKEN_SYMBOL_LENGTH_MAX,
};
use zenon_abi::definition::{
    self, DefinitionError, IssueParam, MintParam, TokenInfo, UpdateTokenParam, ABI_COMMON,
    ABI_TOKEN, DONATE_METHOD_NAME,
};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    is_embedded_address, Hash, ZenonTokenStandard, QSR_TOKEN_STANDARD, TOKEN_CONTRACT,
    ZNN_TOKEN_STANDARD,
};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::EmbeddedMethod;
use crate::error::VmResult;
use crate::vm_context::AccountVmContext;

static RE_TOKEN_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([a-zA-Z0-9]+[-._]?)*[a-zA-Z0-9]$").expect("valid regex"));
static RE_TOKEN_SYMBOL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z0-9]+$").expect("valid regex"));
static RE_TOKEN_DOMAIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Za-z0-9][A-Za-z0-9-]{0,61}[A-Za-z0-9]\.)+[A-Za-z]{2,}$").expect("valid regex")
});

/// Static validation of token issuance parameters (`implementation.checkToken`).
pub(crate) fn check_token(param: &IssueParam) -> VmResult<()> {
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
    if !RE_TOKEN_NAME.is_match(name_str) {
        return Err(VmError::TokenInvalidText.into());
    }

    let symbol_str = param
        .token_symbol
        .as_str()
        .map_err(|_| VmError::TokenInvalidText)?;
    if !RE_TOKEN_SYMBOL.is_match(symbol_str) {
        return Err(VmError::TokenInvalidText.into());
    }

    if !param.token_domain.is_empty() {
        let domain_str = param
            .token_domain
            .as_str()
            .map_err(|_| VmError::TokenInvalidText)?;
        if !RE_TOKEN_DOMAIN.is_match(domain_str) {
            return Err(VmError::TokenInvalidText.into());
        }
    }

    if param.token_symbol == "ZNN" || param.token_symbol == "QSR" {
        return Err(VmError::TokenInvalidText.into());
    }

    if param.decimals > TOKEN_MAX_DECIMALS {
        return Err(VmError::TokenInvalidText.into());
    }

    // 0 or too big
    if param.max_supply > *TOKEN_MAX_SUPPLY_BIG {
        return Err(VmError::TokenInvalidAmount.into());
    }
    if param.max_supply.sign() == Sign::NoSign {
        return Err(VmError::TokenInvalidAmount.into());
    }

    // total supply must be <= max supply, and equal for non-mintable tokens
    if param.max_supply < param.total_supply {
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
    fn unpack(&self, data: &[u8]) -> VmResult<IssueParam> {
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
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
            max_supply: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        check_token(&param)?;

        if block.token_standard != ZNN_TOKEN_STANDARD {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if block.amount != *TOKEN_ISSUE_AMOUNT {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_TOKEN.pack_method(
            self.method_name,
            &[
                AbiValue::from(&param.token_name),
                AbiValue::from(&param.token_symbol),
                AbiValue::from(&param.token_domain),
                AbiValue::from(&param.total_supply),
                AbiValue::from(&param.max_supply),
                param.decimals.into(),
                param.is_mintable.into(),
                param.is_burnable.into(),
                param.is_utility.into(),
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
        let token_standard = new_token_id(send_block.hash);

        let storage = context.storage();
        match definition::get_token_info(&*storage, token_standard) {
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {}
            Ok(_) => return Err(VmError::IdNotUnique.into()),
            Err(err) => deal_with_err(Err::<(), _>(err)),
        }

        let token_info = TokenInfo {
            owner: send_block.address,
            token_name: param.token_name,
            token_symbol: param.token_symbol,
            token_domain: param.token_domain,
            total_supply: param.total_supply.clone(),
            max_supply: param.max_supply,
            decimals: param.decimals,
            is_mintable: param.is_mintable,
            is_burnable: param.is_burnable,
            is_utility: param.is_utility,
            token_standard,
        };

        deal_with_err(token_info.save(&*storage));

        // Add minted token to TokenContract.
        context.add_balance(&token_standard, &param.total_supply);
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "token",
            token = ?token_info,
            "issued ZTS"
        );

        Ok(vec![AccountBlock {
            address: TOKEN_CONTRACT,
            to_address: send_block.address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: param.total_supply,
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
    fn unpack(&self, data: &[u8]) -> VmResult<MintParam> {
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
                .into_big_int()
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        if param.amount.sign() != Sign::Plus {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_TOKEN.pack_method(
            self.method_name,
            &[
                param.token_standard.into(),
                AbiValue::from(&param.amount),
                param.receive_address.into(),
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
        let storage = context.storage();
        let mut token_info = match definition::get_token_info(&*storage, param.token_standard) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err::<TokenInfo, _>(err)),
        };

        if !token_info.is_mintable {
            return Err(VmError::PermissionDenied.into());
        }
        if (&token_info.max_supply - &token_info.total_supply) < param.amount {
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

        token_info.total_supply += &param.amount;
        deal_with_err(token_info.save(&*storage));

        // Add minted token to TokenContract.
        context.add_balance(&param.token_standard, &param.amount);
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "token",
            token = ?token_info,
            minted_amount = %param.amount,
            to_address = %param.receive_address,
            "minted ZTS"
        );

        let data = if is_embedded_address(param.receive_address) {
            ABI_COMMON.pack_method(DONATE_METHOD_NAME, &[])?
        } else {
            Vec::new()
        };

        Ok(vec![AccountBlock {
            address: TOKEN_CONTRACT,
            to_address: param.receive_address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: param.amount,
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_TOKEN
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.amount.sign() != Sign::Plus {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_TOKEN.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let storage = context.storage();
        let mut token_info = match definition::get_token_info(&*storage, send_block.token_standard)
        {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err::<TokenInfo, _>(err)),
        };

        if !token_info.is_burnable && token_info.owner != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        // For non-mintable coins, drop MaxSupply as well.
        if !token_info.is_mintable {
            token_info.max_supply -= &send_block.amount;
        }
        token_info.total_supply -= &send_block.amount;
        deal_with_err(token_info.save(&*storage));

        // Remove received token from TokenContract.
        context.sub_balance(&send_block.token_standard, &send_block.amount);
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "token",
            token = ?token_info,
            burned_amount = %send_block.amount,
            "burned ZTS"
        );
        Ok(Vec::new())
    }
}

/// `UpdateToken` embedded method (`implementation.UpdateTokenMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UpdateTokenMethod {
    pub method_name: &'static str,
}

impl UpdateTokenMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<UpdateTokenParam> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        if block.amount.sign() == Sign::Plus {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_TOKEN.pack_method(
            self.method_name,
            &[
                param.token_standard.into(),
                param.owner.into(),
                param.is_mintable.into(),
                param.is_burnable.into(),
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
        let storage = context.storage();
        let mut token_info = match definition::get_token_info(&*storage, param.token_standard) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err::<TokenInfo, _>(err)),
        };

        if token_info.owner != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        if token_info.is_mintable != param.is_mintable {
            if !token_info.is_mintable {
                return Err(VmError::ForbiddenParam.into());
            }
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "token",
                old = token_info.is_mintable,
                new = param.is_mintable,
                "updating token IsMintable"
            );
            token_info.is_mintable = param.is_mintable;
            token_info.max_supply = token_info.total_supply.clone();
        }

        if token_info.owner != param.owner {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "token",
                old = %token_info.owner,
                new = %param.owner,
                "updating token owner"
            );
            token_info.owner = param.owner;
        }

        if token_info.is_burnable != param.is_burnable {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "token",
                old = token_info.is_burnable,
                new = param.is_burnable,
                "updating token IsBurnable"
            );
            token_info.is_burnable = param.is_burnable;
        }

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "token",
            token = ?token_info,
            "updated ZTS"
        );
        deal_with_err(token_info.save(&*storage));
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use num_bigint::BigInt;
    use zenon_abi::definition::{
        BURN_METHOD_NAME, ISSUE_METHOD_NAME, MINT_METHOD_NAME, UPDATE_TOKEN_METHOD_NAME,
    };
    use zenon_abi::GoString;
    use zenon_chain::store::Account;
    use zenon_common::types::{Address, LIQUIDITY_CONTRACT};

    use super::*;
    use crate::embedded::implementation::group_a::test_support::make_test_context;

    fn default_token() -> IssueParam {
        IssueParam {
            token_name: GoString::from("token-Nam3"),
            token_symbol: GoString::from("SYMBL"),
            token_domain: GoString::from(""),
            total_supply: BigInt::ZERO,
            max_supply: BigInt::from(100),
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
        token.total_supply = BigInt::from(101);
        assert!(check_token(&token)
            .unwrap_err()
            .is_vm_error(VmError::TokenInvalidAmount));

        // 0 max supply
        token.total_supply = BigInt::ZERO;
        token.max_supply = BigInt::ZERO;
        assert!(check_token(&token)
            .unwrap_err()
            .is_vm_error(VmError::TokenInvalidAmount));

        // mintable false
        token.is_mintable = false;
        token.total_supply = BigInt::from(9);
        token.max_supply = BigInt::from(10);
        assert!(check_token(&token)
            .unwrap_err()
            .is_vm_error(VmError::TokenInvalidAmount));

        // allow inputs bigger than JS's Number.MAX_SAFE_INTEGER
        token.is_mintable = true;
        token.total_supply = BigInt::ZERO;
        token.max_supply = BigInt::from(9_007_199_254_740_991i64);
        assert!(check_token(&token).is_ok());

        token.max_supply = BigInt::from(9_007_199_254_740_992i64);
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
        param.total_supply = BigInt::from(50);
        param.max_supply = BigInt::from(100);
        let issue_hash = Hash::new(b"issue-tx");
        let mut issue_blk = AccountBlock {
            address: owner,
            to_address: TOKEN_CONTRACT,
            hash: issue_hash,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: TOKEN_ISSUE_AMOUNT.clone(),
            data: param.pack().unwrap(),
            ..Default::default()
        };
        let out = issue.receive_block(&mut ctx, &mut issue_blk).unwrap();
        assert_eq!(out.len(), 1);
        let zts = new_token_id(issue_hash);
        assert_eq!(out[0].token_standard, zts);
        assert_eq!(out[0].amount, BigInt::from(50));

        // Mint to embedded contract packs Donate call data.
        let mut mint_blk = AccountBlock {
            address: owner,
            to_address: TOKEN_CONTRACT,
            data: MintParam {
                token_standard: zts,
                amount: BigInt::from(20),
                receive_address: LIQUIDITY_CONTRACT,
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        let minted = mint.receive_block(&mut ctx, &mut mint_blk).unwrap();
        assert_eq!(minted.len(), 1);
        assert_eq!(
            minted[0].data,
            ABI_COMMON.pack_method(DONATE_METHOD_NAME, &[]).unwrap()
        );

        // UpdateToken: disable mintable pins max_supply = total_supply (70); re-enabling fails.
        let mut upd_blk = AccountBlock {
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
        update.receive_block(&mut ctx, &mut upd_blk).unwrap();
        let info = definition::get_token_info(&*ctx.storage(), zts).unwrap();
        assert_eq!(info.owner, other);
        assert!(!info.is_mintable);
        assert!(!info.is_burnable);
        assert_eq!(info.max_supply, BigInt::from(70));

        // Burn by non-owner fails when !is_burnable, succeeds by owner and reduces both total & max.
        let burn_data = ABI_TOKEN.pack_method(BURN_METHOD_NAME, &[]).unwrap();
        let mut bad_burn = AccountBlock {
            address: owner,
            to_address: TOKEN_CONTRACT,
            token_standard: zts,
            amount: BigInt::from(10),
            data: burn_data.clone(),
            ..Default::default()
        };
        assert!(burn
            .receive_block(&mut ctx, &mut bad_burn)
            .unwrap_err()
            .is_vm_error(VmError::PermissionDenied));

        let mut ok_burn = AccountBlock {
            address: other,
            to_address: TOKEN_CONTRACT,
            token_standard: zts,
            amount: BigInt::from(10),
            data: burn_data,
            ..Default::default()
        };
        burn.receive_block(&mut ctx, &mut ok_burn).unwrap();
        let info_after = definition::get_token_info(&*ctx.storage(), zts).unwrap();
        assert_eq!(info_after.total_supply, BigInt::from(60));
        assert_eq!(info_after.max_supply, BigInt::from(60));
    }
}

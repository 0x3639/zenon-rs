//! Recovery height calculation for stalled embedded-contract Burn sends under
//! `EmbeddedRefundSpork` (issue #271; `verifier/embedded_refund.go`).
//!
//! 1:1 port of Go `verifier/embedded_refund.go` and `verifier/embedded_refund_test.go`.

use std::sync::{Arc, LazyLock};

use zenon_abi::definition::{ABI_TOKEN, BURN_METHOD_NAME};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::store::{CacheReader, CacheStoreAt};
use zenon_chain::{Chain, ChainError};
use zenon_common::storage::KvRead;
use zenon_common::types::{
    is_embedded_address, ImplementedSpork, EMBEDDED_REFUND_SPORK, TOKEN_CONTRACT,
};
use zenon_nom::AccountBlock;

static BURN_SELECTOR: LazyLock<[u8; 4]> = LazyLock::new(|| {
    *ABI_TOKEN
        .method(BURN_METHOD_NAME)
        .expect("token ABI has no Burn method")
        .id()
});

/// Returns a lookup closure resolving momentum heights against `frontier` and opening the chain
/// cache store at each height through `c` (`verifier.CanonicalCacheStores`).
pub fn canonical_cache_stores<S: KvRead>(
    c: Arc<Chain>,
    frontier: MomentumStore<S>,
) -> impl FnMut(u64) -> Result<Arc<dyn CacheReader>, ChainError> {
    let lookup: CacheStoreAt = Arc::new(move |id| c.get_cache_store(id));
    canonical_cache_stores_with(frontier, lookup)
}

/// Variant of [`canonical_cache_stores`] accepting an explicit [`CacheStoreAt`] resolver.
pub(crate) fn canonical_cache_stores_with<S: KvRead>(
    frontier: MomentumStore<S>,
    cache_at: CacheStoreAt,
) -> impl FnMut(u64) -> Result<Arc<dyn CacheReader>, ChainError> {
    move |height: u64| {
        let momentum = frontier.get_momentum_by_height(height)?;
        let Some(momentum) = momentum else {
            return Err(ChainError::Other(format!("no momentum at height {height}")));
        };
        let Some(cache_store) = cache_at(momentum.identifier()) else {
            return Err(ChainError::Other(format!(
                "no cache store for momentum {:?}",
                momentum.identifier()
            )));
        };
        Ok(cache_store)
    }
}

/// Reports whether the contract receive of `send`, confirmed at `confirmation_height`,
/// acknowledges a later momentum than the one that confirmed it (returning `Ok(Some(height))`)
/// using the default Alphanet `EMBEDDED_REFUND_SPORK` (`verifier.EmbeddedRefundRecoveryHeight`).
pub fn embedded_refund_recovery_height<F>(
    frontier_height: u64,
    cache_at: F,
    send: &AccountBlock,
    confirmation_height: u64,
) -> Result<Option<u64>, ChainError>
where
    F: FnMut(u64) -> Result<Arc<dyn CacheReader>, ChainError>,
{
    embedded_refund_recovery_height_with_spork(
        frontier_height,
        cache_at,
        send,
        confirmation_height,
        &EMBEDDED_REFUND_SPORK,
    )
}

/// Parameterized variant of [`embedded_refund_recovery_height`] using a per-instance
/// `embedded_refund_spork` from [`zenon_common::params::ProtocolParams`].
pub fn embedded_refund_recovery_height_with_spork<F>(
    frontier_height: u64,
    mut cache_at: F,
    send: &AccountBlock,
    confirmation_height: u64,
    embedded_refund_spork: &ImplementedSpork,
) -> Result<Option<u64>, ChainError>
where
    F: FnMut(u64) -> Result<Arc<dyn CacheReader>, ChainError>,
{
    if !is_embedded_burn(send) {
        return Ok(None);
    }
    if confirmation_height == 0 || confirmation_height >= frontier_height {
        return Ok(None);
    }

    let mut in_force = |height: u64| -> Result<bool, ChainError> {
        let cache_store = cache_at(height)?;
        cache_store.is_spork_active(embedded_refund_spork)
    };

    if !in_force(frontier_height)? {
        return Ok(None);
    }
    if in_force(confirmation_height)? {
        return Ok(None);
    }

    // The spork is not in force at confirmation_height and is at frontier_height:
    // binary search for the first height in between where it is active.
    let mut low = confirmation_height + 1;
    let mut high = frontier_height;
    while low < high {
        let middle = low + (high - low) / 2;
        if in_force(middle)? {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    Ok(Some(low))
}

/// Reports whether `send` is a positive-amount `Burn` from an embedded contract to
/// `TOKEN_CONTRACT` (`verifier.isEmbeddedBurn`).
fn is_embedded_burn(send: &AccountBlock) -> bool {
    is_embedded_address(send.address)
        && send.to_address == TOKEN_CONTRACT
        && send.amount.is_positive()
        && send.data.as_slice() == *BURN_SELECTOR
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zenon_abi::definition::{ABI_COMMON, ABI_TOKEN, BURN_METHOD_NAME, DONATE_METHOD_NAME};
    use zenon_chain::store::CacheReader;
    use zenon_chain::ChainError;
    use zenon_common::math::{WireInt, U256};
    use zenon_common::types::{
        Address, HashHeight, ImplementedSpork, ACCELERATOR_CONTRACT, BRIDGE_CONTRACT,
        LIQUIDITY_CONTRACT, PTLC_CONTRACT, TOKEN_CONTRACT,
    };
    use zenon_nom::AccountBlock;

    use super::*;

    struct SporkCache {
        in_force: bool,
    }

    impl CacheReader for SporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            unreachable!()
        }
        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            unreachable!()
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(self.in_force)
        }
    }

    fn refund_history<'a>(
        in_force_at: u64,
        lookups: &'a mut usize,
    ) -> impl FnMut(u64) -> Result<Arc<dyn CacheReader>, ChainError> + 'a {
        move |height: u64| {
            *lookups += 1;
            Ok(Arc::new(SporkCache {
                in_force: in_force_at != 0 && height >= in_force_at,
            }))
        }
    }

    /// 1:1 port of Go `verifier/embedded_refund_test.go::TestEmbeddedRefundRecoveryHeight`.
    #[test]
    fn embedded_refund_recovery_height_table() {
        let burn_data = ABI_TOKEN.pack_method_panic(BURN_METHOD_NAME, &[]);
        let donate_data = ABI_COMMON.pack_method_panic(DONATE_METHOD_NAME, &[]);
        let user_address = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();

        let burn = AccountBlock {
            address: BRIDGE_CONTRACT,
            to_address: TOKEN_CONTRACT,
            amount: WireInt::from_u64(1),
            data: burn_data.clone(),
            ..Default::default()
        };
        let user = AccountBlock {
            address: user_address,
            to_address: PTLC_CONTRACT,
            amount: WireInt::from_u64(1),
            ..Default::default()
        };
        let user_burn = AccountBlock {
            address: user_address,
            to_address: TOKEN_CONTRACT,
            amount: WireInt::from_u64(1),
            data: burn_data.clone(),
            ..Default::default()
        };
        let zero = AccountBlock {
            address: BRIDGE_CONTRACT,
            to_address: TOKEN_CONTRACT,
            amount: WireInt::zero(),
            data: burn_data,
            ..Default::default()
        };
        let mint_donation = AccountBlock {
            address: TOKEN_CONTRACT,
            to_address: LIQUIDITY_CONTRACT,
            amount: WireInt::from_u64(1),
            data: donate_data.clone(),
            ..Default::default()
        };
        let fund_donation = AccountBlock {
            address: LIQUIDITY_CONTRACT,
            to_address: ACCELERATOR_CONTRACT,
            amount: WireInt::from_u64(1),
            data: donate_data.clone(),
            ..Default::default()
        };
        let refund = AccountBlock {
            address: TOKEN_CONTRACT,
            to_address: BRIDGE_CONTRACT,
            amount: WireInt::from_u64(1),
            ..Default::default()
        };
        let not_burn = AccountBlock {
            address: BRIDGE_CONTRACT,
            to_address: TOKEN_CONTRACT,
            amount: WireInt::from_u64(1),
            data: donate_data,
            ..Default::default()
        };

        struct RecoveryCase<'a> {
            name: &'a str,
            frontier: u64,
            in_force_at: u64,
            send: &'a AccountBlock,
            confirmation: u64,
            want: Option<u64>,
            max_lookups: usize,
        }

        let cases = [
            RecoveryCase {
                name: "not in force",
                frontier: 20,
                in_force_at: 0,
                send: &burn,
                confirmation: 5,
                want: None,
                max_lookups: 1,
            },
            RecoveryCase {
                name: "not yet in force at the frontier",
                frontier: 20,
                in_force_at: 25,
                send: &burn,
                confirmation: 5,
                want: None,
                max_lookups: 1,
            },
            RecoveryCase {
                name: "stalled before it is in force",
                frontier: 20,
                in_force_at: 12,
                send: &burn,
                confirmation: 5,
                want: Some(12),
                max_lookups: 2 + 4,
            },
            RecoveryCase {
                name: "in force only from the frontier",
                frontier: 20,
                in_force_at: 20,
                send: &burn,
                confirmation: 5,
                want: Some(20),
                max_lookups: 2 + 4,
            },
            RecoveryCase {
                name: "activation receive confirmed late",
                frontier: 20,
                in_force_at: 15,
                send: &burn,
                confirmation: 13,
                want: Some(15),
                max_lookups: 2 + 3,
            },
            RecoveryCase {
                name: "confirmed once in force",
                frontier: 20,
                in_force_at: 12,
                send: &burn,
                confirmation: 12,
                want: None,
                max_lookups: 2,
            },
            RecoveryCase {
                name: "confirmed long after",
                frontier: 1_000_000,
                in_force_at: 12,
                send: &burn,
                confirmation: 999_999,
                want: None,
                max_lookups: 2,
            },
            RecoveryCase {
                name: "confirmed at the frontier",
                frontier: 20,
                in_force_at: 12,
                send: &burn,
                confirmation: 20,
                want: None,
                max_lookups: 0,
            },
            RecoveryCase {
                name: "user send keeps its momentum",
                frontier: 20,
                in_force_at: 12,
                send: &user,
                confirmation: 5,
                want: None,
                max_lookups: 0,
            },
            RecoveryCase {
                name: "zero amount keeps its momentum",
                frontier: 20,
                in_force_at: 12,
                send: &zero,
                confirmation: 5,
                want: None,
                max_lookups: 0,
            },
            RecoveryCase {
                name: "user burn keeps its momentum",
                frontier: 20,
                in_force_at: 12,
                send: &user_burn,
                confirmation: 5,
                want: None,
                max_lookups: 0,
            },
            RecoveryCase {
                name: "mint donation keeps its momentum",
                frontier: 20,
                in_force_at: 12,
                send: &mint_donation,
                confirmation: 5,
                want: None,
                max_lookups: 0,
            },
            RecoveryCase {
                name: "fund donation keeps its momentum",
                frontier: 20,
                in_force_at: 12,
                send: &fund_donation,
                confirmation: 5,
                want: None,
                max_lookups: 0,
            },
            RecoveryCase {
                name: "data-less refund keeps its momentum",
                frontier: 20,
                in_force_at: 12,
                send: &refund,
                confirmation: 5,
                want: None,
                max_lookups: 0,
            },
            RecoveryCase {
                name: "other token method keeps its momentum",
                frontier: 20,
                in_force_at: 12,
                send: &not_burn,
                confirmation: 5,
                want: None,
                max_lookups: 0,
            },
        ];

        for c in &cases {
            let mut lookups = 0usize;
            let got = embedded_refund_recovery_height(
                c.frontier,
                refund_history(c.in_force_at, &mut lookups),
                c.send,
                c.confirmation,
            )
            .unwrap();
            assert_eq!(got, c.want, "{}", c.name);
            assert!(
                lookups <= c.max_lookups,
                "{}: {lookups} lookups, want <= {}",
                c.name,
                c.max_lookups
            );
        }
    }

    /// 1:1 port of Go `TestEmbeddedRefundRecoveryHeight_LongStallIsLogarithmic`.
    #[test]
    fn embedded_refund_recovery_height_long_stall_is_logarithmic() {
        let burn = AccountBlock {
            address: BRIDGE_CONTRACT,
            to_address: TOKEN_CONTRACT,
            amount: WireInt::from_u64(1),
            data: ABI_TOKEN.pack_method_panic(BURN_METHOD_NAME, &[]),
            ..Default::default()
        };
        const FRONTIER: u64 = 10_000_000;
        const CONFIRMATION: u64 = 100;
        const IN_FORCE_AT: u64 = 9_000_000;

        let mut lookups = 0usize;
        let got = embedded_refund_recovery_height(
            FRONTIER,
            refund_history(IN_FORCE_AT, &mut lookups),
            &burn,
            CONFIRMATION,
        )
        .unwrap();
        assert_eq!(got, Some(IN_FORCE_AT));
        let bit_len = (64 - (FRONTIER - CONFIRMATION).leading_zeros()) as usize;
        let limit = 2 + bit_len;
        assert!(
            lookups <= limit,
            "{lookups} cache-store lookups, want <= {limit}"
        );
    }
}

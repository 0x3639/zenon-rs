//! Shared RPC pagination and frontier VM context helpers (`rpc/api/utils.go`).

use std::ops::RangeInclusive;
use std::sync::Arc;

use zenon_abi::constants::ERR_DATA_NON_EXISTENT;
use zenon_abi::definition::get_token_info;
use zenon_chain::account::{AccountStore, STORAGE_KEY_PREFIX};
use zenon_chain::cache::CacheStore;
use zenon_chain::momentum::{get_account_store_prefix, MomentumStore};
use zenon_chain::{CacheReader, Chain};
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvRead, PrefixedKv};
use zenon_common::types::{Address, ZenonTokenStandard, TOKEN_CONTRACT};
use zenon_nom::Momentum;
use zenon_store::PinnedStagedView;
use zenon_vm::PlasmaVmCtx;

use crate::rpc::server::RpcCallError;

/// Converts consensus integer types into the wire-exact RPC amount type.
pub trait ToWire {
    fn to_wire(&self) -> WireInt;
}

impl ToWire for U256 {
    fn to_wire(&self) -> WireInt {
        WireInt::from_u256(*self)
    }
}

impl ToWire for I512 {
    fn to_wire(&self) -> WireInt {
        WireInt::from_i512(*self)
    }
}

impl ToWire for WireInt {
    fn to_wire(&self) -> WireInt {
        self.clone()
    }
}

impl ToWire for u64 {
    fn to_wire(&self) -> WireInt {
        WireInt::from_u64(*self)
    }
}

impl ToWire for i64 {
    fn to_wire(&self) -> WireInt {
        WireInt::from_i64(*self)
    }
}

/// Lossy Go `common.StringToBigInt` into an [`I512`]: `0` when empty, invalid or out of range.
#[must_use]
pub fn string_to_i512(s: &str) -> I512 {
    I512::from_dec_str(s).unwrap_or(I512::ZERO)
}

/// Lock-free momentum store pinned at the chain's staged frontier.
pub type FrontierStore = MomentumStore<Arc<PinnedStagedView>>;

/// Maximum `pageSize` accepted by paginated RPC endpoints.
pub const RPC_MAX_PAGE_SIZE: u32 = 1024;
/// Maximum `count` accepted by height-ranged RPC endpoints.
pub const RPC_MAX_COUNT_SIZE: u64 = 1024;

/// Converts 0-based pagination parameters into a clamped `[start, end)` range over `list_len`
/// without `u32` multiplication overflow (matching Go `api.GetRange`).
pub fn get_range(index: u32, count: u32, list_len: u32) -> (usize, usize) {
    if count != 0 && index > list_len / count {
        return (list_len as usize, list_len as usize);
    }
    let start = index.saturating_mul(count);
    if start >= list_len {
        return (list_len as usize, list_len as usize);
    }
    let end = start.saturating_add(count);
    if end >= list_len {
        return (start as usize, list_len as usize);
    }
    (start as usize, end as usize)
}

/// The heights on page `index` of `1..=total`, counted from the top; empty past the last page.
pub(crate) fn newest_page(total: u64, index: u32, size: u32) -> RangeInclusive<u64> {
    let size = u64::from(size);
    let top = match size {
        0 => 0,
        _ => total.saturating_sub(u64::from(index) * size),
    };
    // An empty page is 1..=0.
    top.saturating_sub(size) + 1..=top
}

/// Shared, type-erased key-value view.
pub type DynKv = Arc<dyn KvRead + Send + Sync>;

/// One frontier of the chain. All that an answer says is read from the same one, whatever is
/// inserted meanwhile (the `MomentumStore` that a method of go-zenon-v1 holds).
pub trait PinnedFrontier: Send + Sync {
    /// `address` with the pending blocks that follow what is confirmed.
    fn account(&self, address: Address) -> Result<AccountStore<DynKv>, RpcCallError>;

    /// `address` without its pending blocks.
    fn confirmed_account(&self, address: Address) -> AccountStore<DynKv>;

    /// `address` as it is by now. This alone can be from after the frontier.
    fn latest_account(&self, address: Address) -> AccountStore<DynKv>;

    /// Fused QSR, used plasma and sporks, if there is a cache of them.
    fn cache_store(&self) -> Result<Option<Arc<dyn CacheReader>>, RpcCallError>;
}

/// Read-only view of one account at the chain frontier, used by the embedded-contract RPCs
/// (the read side of Go's frontier `AccountVmContext`).
pub struct FrontierContext {
    momentum: Momentum,
    account: AccountStore<DynKv>,
    frontier: Arc<dyn PinnedFrontier>,
    params: Arc<ProtocolParams>,
}

impl FrontierContext {
    /// Builds a context from its parts.
    #[must_use]
    pub fn new(
        momentum: Momentum,
        account: AccountStore<DynKv>,
        frontier: Arc<dyn PinnedFrontier>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self {
            momentum,
            account,
            frontier,
            params,
        }
    }

    /// The same frontier for `address`.
    pub fn of(&self, address: Address) -> Result<Self, RpcCallError> {
        Ok(Self {
            momentum: self.momentum.clone(),
            account: self.frontier.account(address)?,
            frontier: Arc::clone(&self.frontier),
            params: Arc::clone(&self.params),
        })
    }

    /// The account's contract storage (`ctx.Storage()`), as an owned view over the same
    /// frontier snapshot.
    #[must_use]
    pub fn storage(&self) -> Box<dyn KvRead + Send + Sync> {
        Box::new(PrefixedKv::new(
            Arc::clone(self.account.kv()),
            STORAGE_KEY_PREFIX.to_vec(),
        ))
    }

    /// The frontier momentum the context was captured at.
    pub fn get_frontier_momentum(&self) -> Result<Option<Momentum>, RpcCallError> {
        Ok(Some(self.momentum.clone()))
    }

    /// What else there is at this frontier.
    #[must_use]
    pub fn frontier(&self) -> &dyn PinnedFrontier {
        &*self.frontier
    }

    /// Fused QSR, used plasma and sporks at this frontier.
    pub fn cache_store(&self) -> Result<Arc<dyn CacheReader>, RpcCallError> {
        self.frontier.cache_store()?.ok_or_else(|| {
            let frontier = self.momentum.identifier();
            RpcCallError::default_code(format!("can't find cache store for frontier {frontier:?}"))
        })
    }

    /// Whether the dynamic-plasma spork is active at the frontier
    /// (`ctx.IsDynamicPlasmaSporkEnforced()`).
    pub fn is_dynamic_plasma_spork_enforced(&self) -> Result<bool, RpcCallError> {
        PlasmaVmCtx::new(self.cache_store()?, Arc::clone(&self.params))
            .is_dynamic_plasma_spork_enforced()
            .map_err(RpcCallError::from_display)
    }
}

/// Frontier reads used by the embedded-contract RPCs. [`ChainFrontier`] serves them from the
/// node's chain; unit tests substitute storage, frontier momentum and cache stores. Each call
/// takes a frontier of its own, so an answer is made from one of them.
pub trait FrontierSource: Send + Sync {
    /// The frontier momentum and a read context for `address`.
    fn frontier_context(
        &self,
        address: Address,
    ) -> Result<(Momentum, FrontierContext), RpcCallError>;

    /// The same as [`Self::frontier_context`] when nothing but the frontier decides what is read:
    /// `None` if the pool has blocks of `address`.
    fn committed_context(
        &self,
        address: Address,
    ) -> Result<Option<(Momentum, FrontierContext)>, RpcCallError>;
}

/// [`FrontierSource`] over the node's [`Chain`].
pub struct ChainFrontier {
    chain: Arc<Chain>,
    params: Arc<ProtocolParams>,
}

impl ChainFrontier {
    #[must_use]
    pub fn new(chain: Arc<Chain>, params: Arc<ProtocolParams>) -> Arc<Self> {
        Arc::new(Self { chain, params })
    }
}

impl FrontierSource for ChainFrontier {
    fn frontier_context(
        &self,
        address: Address,
    ) -> Result<(Momentum, FrontierContext), RpcCallError> {
        get_frontier_context(&self.chain, &self.params, address)
    }

    fn committed_context(
        &self,
        address: Address,
    ) -> Result<Option<(Momentum, FrontierContext)>, RpcCallError> {
        let at = ChainAt::frontier(&self.chain)?;
        if self.chain.account_pool().has_uncommitted_blocks(address) {
            return Ok(None);
        }
        let account = at.confirmed_account(address);
        Ok(Some(at.context(account, &self.params)))
    }
}

/// The chain at the momentum that was its frontier.
struct ChainAt {
    chain: Arc<Chain>,
    store: FrontierStore,
    momentum: Momentum,
}

impl ChainAt {
    fn frontier(chain: &Arc<Chain>) -> Result<Self, RpcCallError> {
        let store = chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("momentum pool closed"))?;
        let momentum = store
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;
        Ok(Self {
            chain: Arc::clone(chain),
            store,
            momentum,
        })
    }

    fn context(
        self,
        account: AccountStore<DynKv>,
        params: &Arc<ProtocolParams>,
    ) -> (Momentum, FrontierContext) {
        let momentum = self.momentum.clone();
        let params = Arc::clone(params);
        let ctx = FrontierContext::new(momentum.clone(), account, Arc::new(self), params);
        (momentum, ctx)
    }
}

impl PinnedFrontier for ChainAt {
    fn account(&self, address: Address) -> Result<AccountStore<DynKv>, RpcCallError> {
        let account = self
            .chain
            .get_account_store_over(&self.store, address)
            .map_err(RpcCallError::from_display)?;
        Ok(AccountStore::new(address, Arc::new(account.into_inner())))
    }

    fn confirmed_account(&self, address: Address) -> AccountStore<DynKv> {
        let view = Arc::clone(self.store.kv());
        let account = PrefixedKv::new(view, get_account_store_prefix(address));
        AccountStore::new(address, Arc::new(account))
    }

    fn latest_account(&self, address: Address) -> AccountStore<DynKv> {
        let account = self.chain.get_account_store_for_readers(address);
        AccountStore::new(address, Arc::new(account.into_inner()))
    }

    fn cache_store(&self) -> Result<Option<Arc<dyn CacheReader>>, RpcCallError> {
        let view = Arc::clone(self.store.kv());
        let cache = CacheStore::try_open_pinned(self.momentum.identifier(), view)
            .map_err(RpcCallError::from_display)?;
        Ok(cache.map(|cache| Arc::new(cache) as _))
    }
}

/// Returns the chain's current frontier momentum together with a read-only context for `addr` at
/// this frontier.
pub fn get_frontier_context(
    chain: &Arc<Chain>,
    params: &Arc<ProtocolParams>,
    addr: Address,
) -> Result<(Momentum, FrontierContext), RpcCallError> {
    let at = ChainAt::frontier(chain)?;
    let account = at.account(addr)?;
    Ok(at.context(account, params))
}

/// Checks that a non-zero `ZenonTokenStandard` exists in the token registry of `store`, in which
/// the blocks of the token contract that wait in the pool count as well.
pub fn check_token_id_valid(
    chain: &Chain,
    store: &FrontierStore,
    ts: Option<ZenonTokenStandard>,
) -> Result<(), RpcCallError> {
    let Some(ts) = ts else {
        return Ok(());
    };
    if ts == ZenonTokenStandard::ZERO {
        return Ok(());
    }
    let exists = chain
        .get_account_store_over(store, TOKEN_CONTRACT)
        .is_ok_and(|contract| get_token_info(&contract.storage(), ts).is_ok());
    if exists {
        return Ok(());
    }
    // go-zenon-v1 does not tell a failed read from a token that does not exist.
    Err(RpcCallError::from_display(ERR_DATA_NON_EXISTENT))
}

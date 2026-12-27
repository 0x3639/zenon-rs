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
use zenon_common::types::{Address, HashHeight, ZenonTokenStandard, TOKEN_CONTRACT};
use zenon_consensus::chain_ticker::{ConsensusMomentumStore, IndexedFrontierMomentumStore};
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

    /// The momentums and delegations, for the consensus to read from.
    fn consensus_store(&self) -> Arc<dyn ConsensusMomentumStore>;
}

/// A [`PinnedFrontier`] with its momentum and the parameters of the network.
#[derive(Clone)]
pub struct Frontier {
    momentum: Momentum,
    pinned: Arc<dyn PinnedFrontier>,
    params: Arc<ProtocolParams>,
}

impl Frontier {
    #[must_use]
    pub fn new(
        momentum: Momentum,
        pinned: Arc<dyn PinnedFrontier>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self {
            momentum,
            pinned,
            params,
        }
    }

    #[must_use]
    pub fn momentum(&self) -> &Momentum {
        &self.momentum
    }

    /// See [`PinnedFrontier::latest_account`].
    #[must_use]
    pub fn latest_account(&self, address: Address) -> AccountStore<DynKv> {
        self.pinned.latest_account(address)
    }

    /// Fused QSR, used plasma and sporks at this frontier.
    pub fn cache_store(&self) -> Result<Arc<dyn CacheReader>, RpcCallError> {
        self.pinned.cache_store()?.ok_or_else(|| {
            let frontier = self.momentum.identifier();
            RpcCallError::default_code(format!("can't find cache store for frontier {frontier:?}"))
        })
    }

    /// The plasma rules at this frontier, of which `cache` is.
    #[must_use]
    pub fn plasma_ctx(&self, cache: &Arc<dyn CacheReader>) -> PlasmaVmCtx<'_> {
        PlasmaVmCtx::new(Arc::clone(cache), Arc::clone(&self.params))
    }

    /// `address` at this frontier, with the pending blocks that follow.
    pub fn context(self, address: Address) -> Result<FrontierContext, RpcCallError> {
        let account = self.pinned.account(address)?;
        Ok(FrontierContext { at: self, account })
    }
}

/// Read-only view of one account at the chain frontier, used by the embedded-contract RPCs
/// (the read side of Go's frontier `AccountVmContext`).
pub struct FrontierContext {
    at: Frontier,
    account: AccountStore<DynKv>,
}

impl FrontierContext {
    /// The same frontier for `address`.
    pub fn of(&self, address: Address) -> Result<Self, RpcCallError> {
        self.at.clone().context(address)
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
        Ok(Some(self.at.momentum.clone()))
    }

    /// See [`PinnedFrontier::consensus_store`].
    #[must_use]
    pub fn consensus_store(&self) -> Arc<dyn ConsensusMomentumStore> {
        self.at.pinned.consensus_store()
    }

    /// See [`PinnedFrontier::confirmed_account`].
    #[must_use]
    pub fn confirmed_account(&self, address: Address) -> AccountStore<DynKv> {
        self.at.pinned.confirmed_account(address)
    }
}

/// Frontier reads used by the embedded-contract RPCs. [`ChainFrontier`] serves them from the
/// node's chain; unit tests substitute storage, frontier momentum and cache stores. Each call
/// takes a frontier of its own, so an answer is made from one of them.
pub trait FrontierSource: Send + Sync {
    /// The frontier, for what needs no contract.
    fn frontier(&self) -> Result<Frontier, RpcCallError>;

    /// The frontier momentum and a read context for `address`.
    fn frontier_context(
        &self,
        address: Address,
    ) -> Result<(Momentum, FrontierContext), RpcCallError> {
        let at = self.frontier()?;
        Ok((at.momentum.clone(), at.context(address)?))
    }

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
    fn frontier(&self) -> Result<Frontier, RpcCallError> {
        ChainAt::frontier(&self.chain, &self.params)
    }

    fn committed_context(
        &self,
        address: Address,
    ) -> Result<Option<(Momentum, FrontierContext)>, RpcCallError> {
        let at = self.frontier()?;
        if self.chain.account_pool().has_uncommitted_blocks(address) {
            return Ok(None);
        }
        let account = at.pinned.confirmed_account(address);
        Ok(Some((at.momentum.clone(), FrontierContext { at, account })))
    }
}

/// The chain at the momentum that was its frontier.
struct ChainAt {
    chain: Arc<Chain>,
    store: FrontierStore,
    identifier: HashHeight,
}

impl ChainAt {
    fn frontier(
        chain: &Arc<Chain>,
        params: &Arc<ProtocolParams>,
    ) -> Result<Frontier, RpcCallError> {
        let store = chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("momentum pool closed"))?;
        let momentum = store
            .get_frontier_momentum()
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;
        let pinned = Self {
            chain: Arc::clone(chain),
            store,
            identifier: momentum.identifier(),
        };
        Ok(Frontier::new(
            momentum,
            Arc::new(pinned),
            Arc::clone(params),
        ))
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
        let cache = CacheStore::try_open_pinned(self.identifier, view)
            .map_err(RpcCallError::from_display)?;
        Ok(cache.map(|cache| Arc::new(cache) as _))
    }

    fn consensus_store(&self) -> Arc<dyn ConsensusMomentumStore> {
        let view = Arc::clone(self.store.kv());
        Arc::new(IndexedFrontierMomentumStore::new(
            &self.chain.momentum_pool(),
            view,
        ))
    }
}

/// Returns the chain's current frontier momentum together with a read-only context for `addr` at
/// this frontier.
pub fn get_frontier_context(
    chain: &Arc<Chain>,
    params: &Arc<ProtocolParams>,
    addr: Address,
) -> Result<(Momentum, FrontierContext), RpcCallError> {
    let at = ChainAt::frontier(chain, params)?;
    Ok((at.momentum.clone(), at.context(addr)?))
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

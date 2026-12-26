//! Genesis height-1 account block synthesis for embedded contracts and funded addresses.
//!
//! 1:1 port of Go `chain/genesis/account_block.go` onto `GenesisVmCtx` / `FlatOverlay` /
//! `stream_patch_hash` (zero `BigInt`, zero `deal_with_err`, zero `MemDbManager`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use zenon_abi::definition::{FusedAmount, ProducingPillar};
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    Address, HashHeight, PILLAR_CONTRACT, PLASMA_CONTRACT, SPORK_CONTRACT, SWAP_CONTRACT,
    TOKEN_CONTRACT,
};
use zenon_nom::{AccountBlock, AccountBlockTransaction, BLOCK_TYPE_GENESIS_RECEIVE};
use zenon_store::{stream_patch_hash, Patch};
use zenon_vm::vm_context::{new_genesis_account_context_with_params, GenesisVmCtx};

use crate::check::check_plasma_variables;
use crate::config::GenesisConfig;

/// In-memory pool of synthesized height-1 genesis account-block transactions and their
/// frontier-finalized patches (with `[0x00..0x02]` `set_frontier` bookkeeping appended).
///
/// Mirrors Go's `newGenesisAccountBlocks` `chain.AccountPool` result.
pub(crate) struct GenesisAccountPool {
    entries: HashMap<Address, (AccountBlockTransaction, Patch)>,
    ordered: Vec<AccountBlockTransaction>,
}

impl GenesisAccountPool {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            ordered: Vec::new(),
        }
    }

    fn add_entry(&mut self, tx: AccountBlockTransaction, full_patch: Patch) {
        let address = tx.block.address;
        let identifier = tx.block.identifier();
        if let Some((existing, _)) = self.entries.get(&address) {
            if existing.block.identifier() == identifier {
                return;
            }
        }
        self.ordered.push(tx.clone());
        self.entries.insert(address, (tx, full_patch));
    }

    pub(crate) fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        self.entries
            .values()
            .map(|(tx, _)| tx.block.copy())
            .collect()
    }

    pub(crate) fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        self.entries.get(&address).and_then(|(tx, patch)| {
            if tx.block.identifier() == identifier {
                Some(patch.clone())
            } else {
                None
            }
        })
    }

    pub(crate) fn into_transactions(self) -> Vec<AccountBlockTransaction> {
        self.ordered
    }
}

/// Pre-indexes `cfg.genesis_blocks.blocks` by address while preserving exact original slice order
/// so repeated/split address entries apply in the exact same order as Go's linear scan in `wrap`.
fn index_genesis_blocks(cfg: &GenesisConfig) -> HashMap<Address, Vec<usize>> {
    let blocks = &cfg
        .genesis_blocks
        .as_ref()
        .expect("GenesisBlocks must not be nil")
        .blocks;
    let mut index: HashMap<Address, Vec<usize>> = HashMap::with_capacity(blocks.len());
    for (i, block_opt) in blocks.iter().enumerate() {
        let block = block_opt
            .as_ref()
            .expect("GenesisBlocks entry must not be nil");
        index.entry(block.address).or_default().push(i);
    }
    index
}

pub(crate) fn new_genesis_account_blocks(
    cfg: &GenesisConfig,
    params: &Arc<ProtocolParams>,
) -> GenesisAccountPool {
    let block_index = index_genesis_blocks(cfg);
    let mut pool = GenesisAccountPool::new();

    let (tx, patch) = genesis_pillar_contract_config(cfg, &block_index, params);
    pool.add_entry(tx, patch);
    let (tx, patch) = genesis_token_contract_config(cfg, &block_index, params);
    pool.add_entry(tx, patch);
    let (tx, patch) = genesis_plasma_contract_config(cfg, &block_index, params);
    pool.add_entry(tx, patch);
    let (tx, patch) = genesis_swap_contract_config(cfg, &block_index, params);
    pool.add_entry(tx, patch);

    let mut already_set: HashSet<Address> = HashSet::from([
        PILLAR_CONTRACT,
        TOKEN_CONTRACT,
        PLASMA_CONTRACT,
        SWAP_CONTRACT,
    ]);

    if cfg.spork_config.is_some() {
        let (tx, patch) = genesis_spork_contract_config(cfg, &block_index, params);
        pool.add_entry(tx, patch);
        already_set.insert(SPORK_CONTRACT);
    }

    let list = genesis_balance_blocks_config(cfg, &block_index, &mut already_set, params);
    for (tx, patch) in list {
        pool.add_entry(tx, patch);
    }

    pool
}

fn wire_balance_to_u256(balance: &WireInt) -> U256 {
    assert!(
        !balance.is_negative(),
        "genesis balance must not be negative: {balance}"
    );
    balance
        .as_u256()
        .unwrap_or_else(|| panic!("genesis balance does not fit in uint256: {balance}"))
}

fn wrap(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    context: &mut GenesisVmCtx<'static>,
) -> (AccountBlockTransaction, Patch) {
    let address = context.address();
    let mut block = AccountBlock {
        version: 1,
        chain_identifier: cfg.chain_identifier,
        block_type: BLOCK_TYPE_GENESIS_RECEIVE,
        height: 1,
        address,
        ..Default::default()
    };

    if let Some(indices) = block_index.get(&address) {
        let blocks = &cfg
            .genesis_blocks
            .as_ref()
            .expect("GenesisBlocks must not be nil")
            .blocks;
        for &idx in indices {
            let gb = blocks[idx]
                .as_ref()
                .expect("GenesisBlocks entry must not be nil");
            for (&zts, balance_opt) in &gb.balance_list {
                let balance = balance_opt
                    .as_ref()
                    .expect("GenesisBlocks balance must not be nil");
                context
                    .account_store_mut()
                    .set_balance(zts, wire_balance_to_u256(balance))
                    .expect("in-memory genesis set_balance must succeed");
            }
        }
    }

    // AccountBlock.ChangesHash covers ONLY pre-frontier mutations (`[0x03..]`).
    let changes = context.overlay_mut().into_sorted_patch();
    block.changes_hash = stream_patch_hash(&changes);
    block.hash = block.compute_hash();

    // Momentum.ChangesHash folds the full per-account patch INCLUDING `[0x00..0x02]` frontier
    // bookkeeping keys (`AccountStore::set_frontier`).
    let block_bytes = block
        .serialize()
        .expect("genesis account block serialization must succeed");
    context
        .account_store_mut()
        .set_frontier(block.identifier(), &block_bytes)
        .expect("in-memory genesis set_frontier must succeed");
    let full_patch = context.overlay_mut().into_sorted_patch();

    (AccountBlockTransaction::new(block, changes), full_patch)
}

fn genesis_pillar_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> (AccountBlockTransaction, Patch) {
    let config = cfg
        .pillar_config
        .as_ref()
        .expect("PillarConfig must not be nil");
    let mut context = new_genesis_account_context_with_params(PILLAR_CONTRACT, Arc::clone(params));

    {
        let mut storage = context.storage_mut();
        for pillar_opt in &config.pillars {
            let pillar = pillar_opt.as_ref().expect("Pillar entry must not be nil");
            let def = pillar.to_definition();
            def.save(&mut storage)
                .expect("in-memory genesis pillar save must succeed");
            ProducingPillar {
                name: def.name,
                producing: def.block_producing_address,
            }
            .save(&mut storage)
            .expect("in-memory genesis producing pillar save must succeed");
        }
        for delegation_opt in &config.delegations {
            let delegation = delegation_opt
                .as_ref()
                .expect("Delegation entry must not be nil");
            delegation
                .save(&mut storage)
                .expect("in-memory genesis delegation save must succeed");
        }
        for legacy_opt in &config.legacy_entries {
            let legacy = legacy_opt
                .as_ref()
                .expect("LegacyPillarEntry must not be nil");
            legacy
                .save(&mut storage)
                .expect("in-memory genesis legacy pillar save must succeed");
        }
    }

    wrap(cfg, block_index, &mut context)
}

fn genesis_token_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> (AccountBlockTransaction, Patch) {
    let config = cfg
        .token_config
        .as_ref()
        .expect("TokenConfig must not be nil");
    let mut context = new_genesis_account_context_with_params(TOKEN_CONTRACT, Arc::clone(params));

    {
        let mut storage = context.storage_mut();
        for token_opt in &config.tokens {
            let token = token_opt.as_ref().expect("Token entry must not be nil");
            token
                .to_definition()
                .save(&mut storage)
                .expect("in-memory genesis token save must succeed");
        }
    }

    wrap(cfg, block_index, &mut context)
}

fn genesis_plasma_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> (AccountBlockTransaction, Patch) {
    let config = cfg
        .plasma_config
        .as_ref()
        .expect("PlasmaConfig must not be nil");
    let mut context = new_genesis_account_context_with_params(PLASMA_CONTRACT, Arc::clone(params));

    {
        let mut storage = context.storage_mut();
        let mut fused_amount: BTreeMap<Address, I512> = BTreeMap::new();
        for entry_opt in &config.fusions {
            let entry = entry_opt.as_ref().expect("Fusion entry must not be nil");
            let def = entry.to_definition();
            def.save(&mut storage)
                .expect("in-memory genesis fusion save must succeed");

            fused_amount
                .entry(def.beneficiary)
                .and_modify(|amt| {
                    *amt = amt
                        .checked_add(def.amount)
                        .expect("genesis fused amount sum overflow");
                })
                .or_insert(def.amount);
        }
        for (beneficiary, amount) in fused_amount {
            FusedAmount {
                beneficiary,
                amount,
            }
            .save(&mut storage)
            .expect("in-memory genesis fused amount save must succeed");
        }
        if let Some(variables) = &config.variables {
            // A caller that skipped `check_genesis` must not get an Alphanet genesis with this key.
            check_plasma_variables(cfg).expect("genesis plasma variables must be valid");
            variables
                .save(&mut storage)
                .expect("in-memory genesis plasma variables save must succeed");
        }
    }

    wrap(cfg, block_index, &mut context)
}

fn genesis_swap_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> (AccountBlockTransaction, Patch) {
    let config = cfg
        .swap_config
        .as_ref()
        .expect("SwapConfig must not be nil");
    let mut context = new_genesis_account_context_with_params(SWAP_CONTRACT, Arc::clone(params));

    {
        let mut storage = context.storage_mut();
        for entry_opt in &config.entries {
            let entry = entry_opt.as_ref().expect("Swap entry must not be nil");
            entry
                .to_definition()
                .save(&mut storage)
                .expect("in-memory genesis swap save must succeed");
        }
    }

    wrap(cfg, block_index, &mut context)
}

fn genesis_spork_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> (AccountBlockTransaction, Patch) {
    let config = cfg
        .spork_config
        .as_ref()
        .expect("SporkConfig must not be nil");
    let mut context = new_genesis_account_context_with_params(SPORK_CONTRACT, Arc::clone(params));

    {
        let mut storage = context.storage_mut();
        for entry_opt in &config.sporks {
            let entry = entry_opt.as_ref().expect("Spork entry must not be nil");
            entry
                .save(&mut storage)
                .expect("in-memory genesis spork save must succeed");
        }
    }

    wrap(cfg, block_index, &mut context)
}

fn genesis_balance_blocks_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    already_set: &mut HashSet<Address>,
    params: &Arc<ProtocolParams>,
) -> Vec<(AccountBlockTransaction, Patch)> {
    let blocks = &cfg
        .genesis_blocks
        .as_ref()
        .expect("GenesisBlocks must not be nil")
        .blocks;
    let mut list = Vec::with_capacity(blocks.len());
    for block_opt in blocks {
        let genesis_block = block_opt
            .as_ref()
            .expect("GenesisBlocks entry must not be nil");
        if !already_set.insert(genesis_block.address) {
            continue;
        }
        let mut context =
            new_genesis_account_context_with_params(genesis_block.address, Arc::clone(params));
        list.push(wrap(cfg, block_index, &mut context));
    }
    list
}

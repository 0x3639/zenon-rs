//! Genesis height-1 account block synthesis for embedded contracts and funded addresses.
//!
//! 1:1 port of Go `chain/genesis/account_block.go`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use num_bigint::BigInt;
use zenon_abi::definition::{FusedAmount, ProducingPillar};
use zenon_chain::store::Account as _;
use zenon_common::db::{new_mem_db, patch_hash, Db, Manager, MemDbManager, Patch};
use zenon_common::errors::deal_with_err;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    Address, HashHeight, PILLAR_CONTRACT, PLASMA_CONTRACT, SPORK_CONTRACT, SWAP_CONTRACT,
    TOKEN_CONTRACT,
};
use zenon_nom::{AccountBlock, AccountBlockTransaction, BLOCK_TYPE_GENESIS_RECEIVE};
use zenon_vm::vm_context::{new_genesis_account_context_with_params, AccountVmContextImpl};

use crate::config::GenesisConfig;

/// In-memory pool of synthesized height-1 genesis account-block transactions and their
/// [`MemDbManager`]-finalized patches (with `set_frontier` bookkeeping appended).
///
/// Mirrors Go's `newGenesisAccountBlocks` `chain.AccountPool` result.
pub(crate) struct GenesisAccountPool {
    managers: HashMap<Address, (Arc<MemDbManager>, AccountBlock)>,
}

impl GenesisAccountPool {
    fn new() -> Self {
        Self {
            managers: HashMap::new(),
        }
    }

    fn add_transaction(&mut self, mut tx: AccountBlockTransaction) {
        let address = tx.block.address;
        let identifier = tx.block.identifier();
        if let Some((_, existing)) = self.managers.get(&address) {
            if existing.identifier() == identifier {
                return;
            }
        }
        let mgr = MemDbManager::new(new_mem_db());
        deal_with_err(mgr.add(&mut tx));
        self.managers.insert(address, (mgr, tx.block));
    }

    pub(crate) fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        self.managers.values().map(|(_, b)| b.copy()).collect()
    }

    pub(crate) fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        self.managers
            .get(&address)
            .and_then(|(mgr, _)| mgr.get_patch(identifier))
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

    pool.add_transaction(genesis_pillar_contract_config(cfg, &block_index, params));
    pool.add_transaction(genesis_token_contract_config(cfg, &block_index, params));
    pool.add_transaction(genesis_plasma_contract_config(cfg, &block_index, params));
    pool.add_transaction(genesis_swap_contract_config(cfg, &block_index, params));

    let mut already_set: HashSet<Address> = HashSet::from([
        PILLAR_CONTRACT,
        TOKEN_CONTRACT,
        PLASMA_CONTRACT,
        SWAP_CONTRACT,
    ]);

    if cfg.spork_config.is_some() {
        pool.add_transaction(genesis_spork_contract_config(cfg, &block_index, params));
        already_set.insert(SPORK_CONTRACT);
    }

    let list = genesis_balance_blocks_config(cfg, &block_index, &mut already_set, params);
    for tx in list {
        pool.add_transaction(tx);
    }

    pool
}

fn new_context(
    address: Address,
    params: &Arc<ProtocolParams>,
) -> (AccountVmContextImpl, Arc<dyn Db>) {
    let context = new_genesis_account_context_with_params(address, Arc::clone(params));
    let context_storage = context.storage();
    (context, context_storage)
}

fn wrap(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    context: &AccountVmContextImpl,
) -> AccountBlockTransaction {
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
                deal_with_err(context.set_balance(zts, balance));
            }
        }
    }

    let changes = deal_with_err(context.changes());
    block.changes_hash = patch_hash(&changes);
    block.hash = block.compute_hash();

    AccountBlockTransaction::new(block, changes)
}

fn genesis_pillar_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> AccountBlockTransaction {
    let config = cfg
        .pillar_config
        .as_ref()
        .expect("PillarConfig must not be nil");
    let (context, storage) = new_context(PILLAR_CONTRACT, params);

    for pillar_opt in &config.pillars {
        let pillar = pillar_opt.as_ref().expect("Pillar entry must not be nil");
        let def = pillar.to_definition();
        deal_with_err(def.save(&*storage));
        deal_with_err(
            ProducingPillar {
                name: def.name,
                producing: def.block_producing_address,
            }
            .save(&*storage),
        );
    }
    for delegation_opt in &config.delegations {
        let delegation = delegation_opt
            .as_ref()
            .expect("Delegation entry must not be nil");
        deal_with_err(delegation.save(&*storage));
    }
    for legacy_opt in &config.legacy_entries {
        let legacy = legacy_opt
            .as_ref()
            .expect("LegacyPillarEntry must not be nil");
        deal_with_err(legacy.save(&*storage));
    }

    wrap(cfg, block_index, &context)
}

fn genesis_token_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> AccountBlockTransaction {
    let config = cfg
        .token_config
        .as_ref()
        .expect("TokenConfig must not be nil");
    let (context, storage) = new_context(TOKEN_CONTRACT, params);

    for token_opt in &config.tokens {
        let token = token_opt.as_ref().expect("Token entry must not be nil");
        deal_with_err(token.to_definition().save(&*storage));
    }

    wrap(cfg, block_index, &context)
}

fn genesis_plasma_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> AccountBlockTransaction {
    let config = cfg
        .plasma_config
        .as_ref()
        .expect("PlasmaConfig must not be nil");
    let (context, storage) = new_context(PLASMA_CONTRACT, params);

    let mut fused_amount: BTreeMap<Address, BigInt> = BTreeMap::new();
    for entry_opt in &config.fusions {
        let entry = entry_opt.as_ref().expect("Fusion entry must not be nil");
        let def = entry.to_definition();
        deal_with_err(def.save(&*storage));

        fused_amount
            .entry(def.beneficiary)
            .and_modify(|amt| *amt += &def.amount)
            .or_insert(def.amount);
    }
    for (beneficiary, amount) in fused_amount {
        deal_with_err(
            FusedAmount {
                beneficiary,
                amount,
            }
            .save(&*storage),
        );
    }

    wrap(cfg, block_index, &context)
}

fn genesis_swap_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> AccountBlockTransaction {
    let config = cfg
        .swap_config
        .as_ref()
        .expect("SwapConfig must not be nil");
    let (context, storage) = new_context(SWAP_CONTRACT, params);

    for entry_opt in &config.entries {
        let entry = entry_opt.as_ref().expect("Swap entry must not be nil");
        deal_with_err(entry.to_definition().save(&*storage));
    }

    wrap(cfg, block_index, &context)
}

fn genesis_spork_contract_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    params: &Arc<ProtocolParams>,
) -> AccountBlockTransaction {
    let config = cfg
        .spork_config
        .as_ref()
        .expect("SporkConfig must not be nil");
    let (context, storage) = new_context(SPORK_CONTRACT, params);

    for entry_opt in &config.sporks {
        let entry = entry_opt.as_ref().expect("Spork entry must not be nil");
        entry.save(&*storage);
    }

    wrap(cfg, block_index, &context)
}

fn genesis_balance_blocks_config(
    cfg: &GenesisConfig,
    block_index: &HashMap<Address, Vec<usize>>,
    already_set: &mut HashSet<Address>,
    params: &Arc<ProtocolParams>,
) -> Vec<AccountBlockTransaction> {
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
        let (context, _) = new_context(genesis_block.address, params);
        list.push(wrap(cfg, block_index, &context));
    }
    list
}

//! Contract-record listings with go-zenon-v1's RPC rules.
//!
//! The contracts read their storage strictly: a record that does not decode fails the call.
//! go-zenon-v1's RPC leaves such a record out and lists the rest, so these readers are only for
//! the RPC.

use zenon_common::storage::KvRead;
use zenon_common::types::{Address, Hash};

use super::bridge::{parse_network_info_variable, NETWORK_INFO_KEY_PREFIX};
use super::common::{parse_pillar_vote, PILLAR_VOTE_KEY_PREFIX};
use super::error::DefinitionError;
use super::macros::key_with_prefix;
use super::pillars::{
    get_pillar_epoch_history_prefix_key, parse_legacy_pillar_entry,
    parse_pillar_epoch_history_entry, LEGACY_PILLAR_ENTRY_KEY_PREFIX, PILLAR_INFO_KEY_PREFIX,
};
use super::plasma::{parse_fusion_info, FUSION_INFO_KEY_PREFIX};
use super::spork::{parse_spork_info, SPORK_INFO_PREFIX};
use super::swap::parse_swap_assets;
use super::token::{parse_token_info, TOKEN_INFO_KEY_PREFIX};
use super::{
    parse_pillar_info, FusionInfo, LegacyPillarEntry, NetworkInfo, PillarEpochHistory, PillarInfo,
    PillarVote, Spork, SwapAssets, TokenInfo,
};

/// The decodable records under one storage prefix, in key order.
pub struct Listing<T> {
    prefix: Vec<u8>,
    parse: fn(&[u8], &[u8]) -> Result<T, DefinitionError>,
}

impl<T> Listing<T> {
    /// Reads the records, calling `before_each` before every stored entry; its error ends the
    /// walk, so a call that is over stops reading.
    pub fn collect_while<E: From<DefinitionError>>(
        &self,
        db: &dyn KvRead,
        mut before_each: impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<T>, E> {
        let mut list = Vec::new();
        for item in db
            .iter_prefix(&self.prefix)
            .map_err(DefinitionError::from)?
        {
            before_each()?;
            let (key, value) = item.map_err(DefinitionError::from)?;
            if let Ok(record) = (self.parse)(&key, &value) {
                list.push(record);
            }
        }
        Ok(list)
    }

    /// Reads the records.
    pub fn collect(&self, db: &dyn KvRead) -> Result<Vec<T>, DefinitionError> {
        self.collect_while(db, || Ok(()))
    }
}

impl Listing<TokenInfo> {
    pub fn tokens() -> Self {
        Self {
            prefix: TOKEN_INFO_KEY_PREFIX.to_vec(),
            parse: parse_token_info,
        }
    }
}

impl Listing<NetworkInfo> {
    pub fn networks() -> Self {
        Self {
            prefix: NETWORK_INFO_KEY_PREFIX.to_vec(),
            parse: |_, data| parse_network_info_variable(data),
        }
    }
}

impl Listing<Spork> {
    pub fn sporks() -> Self {
        Self {
            prefix: vec![SPORK_INFO_PREFIX],
            parse: |_, data| parse_spork_info(data),
        }
    }
}

impl Listing<SwapAssets> {
    /// Swap entries have no key prefix; a key of any other length is not an entry.
    pub fn swap_entries() -> Self {
        Self {
            prefix: Vec::new(),
            parse: |key, data| parse_swap_assets(data, key),
        }
    }
}

impl Listing<LegacyPillarEntry> {
    pub fn legacy_pillars() -> Self {
        Self {
            prefix: LEGACY_PILLAR_ENTRY_KEY_PREFIX.to_vec(),
            parse: parse_legacy_pillar_entry,
        }
    }
}

impl Listing<PillarInfo> {
    /// Active and revoked pillars.
    pub fn pillars() -> Self {
        Self {
            prefix: PILLAR_INFO_KEY_PREFIX.to_vec(),
            parse: |_, data| parse_pillar_info(data),
        }
    }
}

impl Listing<PillarEpochHistory> {
    pub fn pillar_history(epoch: u64) -> Self {
        Self {
            prefix: get_pillar_epoch_history_prefix_key(epoch),
            parse: parse_pillar_epoch_history_entry,
        }
    }
}

impl Listing<FusionInfo> {
    pub fn fusions_of(owner: Address) -> Self {
        Self {
            prefix: key_with_prefix(FUSION_INFO_KEY_PREFIX[0], &[owner.bytes()]),
            parse: parse_fusion_info,
        }
    }
}

impl Listing<PillarVote> {
    /// Votes on one project or phase.
    pub fn votes_on(id: Hash) -> Self {
        Self {
            prefix: key_with_prefix(PILLAR_VOTE_KEY_PREFIX[0], &[id.bytes()]),
            parse: |_, data| parse_pillar_vote(data),
        }
    }
}

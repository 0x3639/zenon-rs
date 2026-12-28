//! The delegations at the proof momentums of an epoch, in little memory.

use std::collections::HashMap;
use std::sync::Arc;

use zenon_common::math::{I512, U256};
use zenon_common::types::{Address, PillarDelegation, PillarDelegationDetail};

use crate::error::ConsensusError;

/// The backers of a pillar in the order of their addresses, with their balances.
type Backers = Arc<[(Address, U256)]>;

/// Backers, and at how many proof momentums in a row they are the same.
type Run<'a> = (&'a Backers, u64);

/// The delegations at one proof momentum, the pillars in the order that they came in.
///
/// The end of an epoch adds up the backers at all of its ticks, so all of them are kept until then.
/// Little changes from one tick to the next: a pillar whose backers and balances are the same
/// shares them with the entry made before.
#[derive(Clone, Debug)]
pub(crate) struct ProofDelegations(Arc<[(PillarDelegation, Backers)]>);

impl ProofDelegations {
    /// Keeps `details`, and shares with `last` what is the same there.
    pub(crate) fn new(
        details: Vec<PillarDelegationDetail>,
        last: Option<&Self>,
    ) -> Result<Self, ConsensusError> {
        let last: HashMap<&str, &Backers> = last
            .iter()
            .flat_map(|last| last.0.iter())
            .map(|(pillar, backers)| (pillar.name.as_str(), backers))
            .collect();
        let pillars = details.into_iter().map(|detail| {
            let kept = detail.backers.iter().map(to_kept);
            let mut backers = kept.collect::<Result<Vec<_>, _>>()?;
            backers.sort_unstable_by_key(|(backer, _)| *backer);
            let backers = match last.get(detail.delegation.name.as_str()) {
                Some(&same) if **same == *backers => Arc::clone(same),
                _ => backers.into(),
            };
            Ok((detail.delegation, backers))
        });
        Ok(Self(pillars.collect::<Result<_, ConsensusError>>()?))
    }

    /// The pillars without their backers.
    pub(crate) fn pillars(&self) -> Vec<PillarDelegation> {
        self.0.iter().map(|(pillar, _)| pillar.clone()).collect()
    }

    /// What this was made of.
    pub(crate) fn details(&self) -> Vec<PillarDelegationDetail> {
        let details = self.0.iter().map(|(pillar, backers)| {
            let widened = |&(backer, balance): &(Address, U256)| {
                (backer, I512::from_uint(balance.widen::<8>()))
            };
            PillarDelegationDetail {
                delegation: pillar.clone(),
                backers: backers.iter().map(widened).collect(),
            }
        });
        details.collect()
    }

    /// The sum of `all`, by the names of the pillars ([`PillarDelegationDetail::merge`]).
    pub(crate) fn sum<'a>(
        all: impl IntoIterator<Item = &'a Self>,
    ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
        // Mostly the backers are those of the tick before, which are shared. They count once more
        // then, and go into the sum a single time.
        let mut sums: HashMap<&str, (PillarDelegationDetail, Vec<Run<'_>>)> = HashMap::new();
        for (pillar, backers) in all.into_iter().flat_map(|one| one.0.iter()) {
            let (sum, runs) = sums.entry(&pillar.name).or_insert_with(|| {
                let (name, producing) = (pillar.name.as_str(), pillar.producing);
                let sum = PillarDelegationDetail::new(name, producing, I512::ZERO, HashMap::new());
                (sum, Vec::new())
            });
            add(&mut sum.delegation.weight, pillar.weight)?;
            match runs.last_mut() {
                Some((last, count)) if Arc::ptr_eq(last, backers) => *count += 1,
                _ => runs.push((backers, 1)),
            }
        }
        let sums = sums.into_iter().map(|(name, (mut sum, runs))| {
            for (backers, count) in runs {
                for &(backer, balance) in backers.iter() {
                    let all = balance.widen::<8>().checked_mul_u64(count);
                    let all = I512::from_uint(all.ok_or(ConsensusError::WeightOverflow)?);
                    add(sum.backers.entry(backer).or_insert(I512::ZERO), all)?;
                }
            }
            Ok((name.to_string(), sum))
        });
        sums.collect()
    }
}

/// The sums of an epoch of 288 ticks take 265 bits (`docs/NUMERIC_BOUNDS.md` 2.1).
fn add(sum: &mut I512, amount: I512) -> Result<(), ConsensusError> {
    *sum = sum
        .checked_add(amount)
        .ok_or(ConsensusError::WeightOverflow)?;
    Ok(())
}

/// A balance is a [`U256`]. Only sums of them take more.
fn to_kept((&backer, &balance): (&Address, &I512)) -> Result<(Address, U256), ConsensusError> {
    let kept = (!balance.is_negative()).then(|| balance.abs().try_narrow());
    let kept = kept.flatten().ok_or(ConsensusError::WeightOverflow)?;
    Ok((backer, kept))
}

#[cfg(test)]
mod tests {
    use zenon_common::math::U256_MAX;
    use zenon_testkit::{check_prop_with, PropConfig};

    use super::*;

    /// The delegations of one tick after the other come back as they were, their sum is that of the
    /// details, and a pillar has the list of the tick before exactly if its backers are the same.
    #[test]
    fn prop_kept_delegations_are_those_that_came() {
        let config = PropConfig {
            seed: 0x5111_2026,
            cases: 200,
            ..PropConfig::default()
        };
        let mut shared = 0;
        let mut changed = 0;
        check_prop_with("kept_delegations", config, |t| {
            let balances = [
                I512::ZERO,
                I512::ONE,
                I512::from_uint(U256_MAX.widen::<8>()),
            ];
            let mut now: Vec<PillarDelegationDetail> = Vec::new();
            let mut kept: Vec<ProofDelegations> = Vec::new();
            let mut merged: HashMap<String, PillarDelegationDetail> = HashMap::new();
            for _ in 0..t.range_u64(1..=8) {
                let before = now.clone();
                for _ in 0..t.range_u64(0..=6) {
                    let producing = Address([t.range_u64(1..=2) as u8; 20]);
                    let name = format!("pillar {}", t.range_u64(0..=3));
                    let at = now.iter().position(|pillar| pillar.delegation.name == name);
                    let at = at.unwrap_or_else(|| {
                        let new = PillarDelegationDetail::new(
                            name,
                            producing,
                            I512::ZERO,
                            HashMap::new(),
                        );
                        now.push(new);
                        now.len() - 1
                    });
                    let backer = Address([t.range_u64(1..=5) as u8; 20]);
                    match t.range_u64(0..=9) {
                        0 => drop(now.remove(at)),
                        1 => now.reverse(),
                        2 => drop(now[at].backers.remove(&backer)),
                        3 => now[at].delegation.weight = balances[t.range_u64(0..=2) as usize],
                        _ => {
                            let balance = balances[t.range_u64(0..=2) as usize];
                            now[at].backers.insert(backer, balance);
                        }
                    }
                }
                let one = ProofDelegations::new(now.clone(), kept.last()).expect("balances");
                assert_eq!(one.details(), now);
                let pillars: Vec<_> = now.iter().map(|one| one.delegation.clone()).collect();
                assert_eq!(one.pillars(), pillars);

                for (pillar, backers) in one.0.iter() {
                    let of = |all: &[PillarDelegationDetail]| {
                        let same = all.iter().find(|one| one.delegation.name == pillar.name);
                        same.map(|one| one.backers.clone())
                    };
                    let last = kept.last().and_then(|last| {
                        let mut pillars = last.0.iter();
                        pillars.find(|(one, _)| one.name == pillar.name)
                    });
                    let is_shared = last.is_some_and(|(_, last)| Arc::ptr_eq(last, backers));
                    assert_eq!(is_shared, of(&before) == of(&now), "{}", pillar.name);
                    *(if is_shared { &mut shared } else { &mut changed }) += 1;
                }
                for detail in &now {
                    match merged.get_mut(&detail.delegation.name) {
                        Some(sum) => sum.merge(detail),
                        None => drop(merged.insert(detail.delegation.name.clone(), detail.clone())),
                    }
                }
                kept.push(one);
            }
            assert_eq!(ProofDelegations::sum(&kept).expect("sum"), merged);
        });
        assert!(shared > 100 && changed > 100, "{shared} {changed}");
    }

    /// A store can't hold a balance below zero or above 256 bits. If one came nevertheless, the
    /// caller gets an error, as for a weight that does not fit.
    #[test]
    fn balances_that_do_not_fit_are_an_error() {
        let above = I512::from_uint(U256_MAX.widen::<8>()).checked_add(I512::ONE);
        for balance in [I512::ONE.negate(), above.expect("fits in I512")] {
            let backers = HashMap::from([(Address([1; 20]), balance)]);
            let detail =
                PillarDelegationDetail::new("pillar", Address([2; 20]), I512::ZERO, backers);
            let kept = ProofDelegations::new(vec![detail], None);
            assert!(matches!(kept, Err(ConsensusError::WeightOverflow)));
        }
    }
}

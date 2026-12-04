//! Deterministic pillar producer selection (`consensus/election_algorithm.go`).
//!
//! Uses [`crate::go_rand::GoRand`] (exact Go `math/rand` v1 Lagged Fibonacci PRNG) so every
//! producer schedule matches `go-zenon/dev` verbatim across all pillar counts and heights.

use zenon_common::types::{sort_pd_by_weight, HashHeight, PillarDelegation};

use crate::context::Context;
use crate::error::ConsensusError;
use crate::go_rand::GoRand;

/// Input of one producer selection (`consensus.AlgorithmConfig`):
/// the pillar delegations computed at the election's proof momentum and that momentum's
/// `(hash, height)` whose height seeds the deterministic PRNG.
#[derive(Clone, Debug)]
pub struct AlgorithmConfig {
    pub delegations: Vec<PillarDelegation>,
    pub hash_h: HashHeight,
}

impl AlgorithmConfig {
    /// Bundles `delegations` and `hash_h` (`consensus.NewAlgorithmContext`).
    pub fn new(delegations: Vec<PillarDelegation>, hash_h: HashHeight) -> Self {
        Self {
            delegations,
            hash_h,
        }
    }
}

/// Convenience constructor mirroring Go `consensus.NewAlgorithmContext`.
pub fn new_algorithm_context(
    delegations: Vec<PillarDelegation>,
    hash_h: HashHeight,
) -> AlgorithmConfig {
    AlgorithmConfig::new(delegations, hash_h)
}

/// Fills the producer slots of one election tick (`consensus.ElectionAlgorithm`).
pub trait ElectionAlgorithm: Send + Sync {
    /// Picks `NodeCount` pillars from `context.delegations` and returns them in slot order.
    /// Returns [`ConsensusError::NoActivePillars`] when `context.delegations` is empty.
    fn select_producers(
        &self,
        context: &AlgorithmConfig,
    ) -> Result<Vec<PillarDelegation>, ConsensusError>;
}

/// Production election algorithm parameterized by [`Context`]'s `node_count` and `rand_count`
/// (`consensus.electionAlgorithm`).
#[derive(Clone, Debug)]
pub struct DefaultElectionAlgorithm {
    group: Context,
}

impl DefaultElectionAlgorithm {
    /// Creates a new election algorithm (`consensus.NewElectionAlgorithm`).
    pub fn new(group: Context) -> Self {
        Self { group }
    }

    /// Generates the deterministic PRNG seed from the proof momentum height
    /// (`int64(context.hashH.Height)`).
    #[inline]
    fn find_seed(&self, context: &AlgorithmConfig) -> i64 {
        context.hash_h.height as i64
    }

    /// Splits delegations into `group_a` (top `NodeCount`) and `group_b` (remainder).
    fn filter_by_weight(
        &self,
        context: &AlgorithmConfig,
    ) -> (Vec<PillarDelegation>, Vec<PillarDelegation>) {
        let node_count = self.group.consensus.node_count as usize;
        if context.delegations.len() <= node_count {
            return (context.delegations.clone(), Vec::new());
        }

        let mut sorted = context.delegations.clone();
        sort_pd_by_weight(&mut sorted);
        let group_b = sorted.split_off(node_count);
        (sorted, group_b)
    }

    /// Applies `RandCount` rules to pick `NodeCount` producers from `group_a` and `group_b`.
    fn filter_random(
        &self,
        mut group_a: Vec<PillarDelegation>,
        mut group_b: Vec<PillarDelegation>,
        context: &AlgorithmConfig,
    ) -> Vec<PillarDelegation> {
        let mut result = Vec::new();
        let total = self.group.consensus.node_count as usize;
        sort_pd_by_weight(&mut group_a);
        sort_pd_by_weight(&mut group_b);

        let seed = self.find_seed(context);

        // Fewer active pillars than NodeCount: wrap-fill using Perm(len(groupA)) with `seed`.
        if total != group_a.len() {
            while result.len() < total {
                let mut random1 = GoRand::new(seed);
                let arr = random1.perm(group_a.len());
                for index in arr {
                    result.push(group_a[index].clone());
                }
            }
            result.truncate(total);
            return result;
        }

        // Select top pillars (NodeCount - RandCount).
        let rand_count = self.group.consensus.rand_count as usize;
        let top_total = total.saturating_sub(rand_count);
        let top_index = GoRand::new(seed).perm(group_a.len());

        for &idx in &top_index[..top_total] {
            result.push(group_a[idx].clone());
        }

        // Insert unselected top pillars into group_b for a second chance.
        for &idx in &top_index[top_total..total] {
            group_b.push(group_a[idx].clone());
        }

        // Select RandCount random pillars from group_b using `seed + 1`.
        let random_index = GoRand::new(seed.wrapping_add(1)).perm(group_b.len());
        for &v in &random_index[..rand_count] {
            result.push(group_b[v].clone());
        }

        result
    }

    /// Shuffles producer slot order deterministically using `seed`.
    fn shuffle_order(
        &self,
        producers: &[PillarDelegation],
        context: &AlgorithmConfig,
    ) -> Vec<PillarDelegation> {
        let mut random = GoRand::new(self.find_seed(context));
        let perm = random.perm(producers.len());
        perm.into_iter().map(|v| producers[v].clone()).collect()
    }
}

impl ElectionAlgorithm for DefaultElectionAlgorithm {
    fn select_producers(
        &self,
        context: &AlgorithmConfig,
    ) -> Result<Vec<PillarDelegation>, ConsensusError> {
        if context.delegations.is_empty() {
            return Err(ConsensusError::NoActivePillars);
        }

        let (group_a, group_b) = self.filter_by_weight(context);
        let producers = self.filter_random(group_a, group_b, context);
        Ok(self.shuffle_order(&producers, context))
    }
}

/// Convenience constructor mirroring Go `consensus.NewElectionAlgorithm`.
pub fn new_election_algorithm(group: Context) -> DefaultElectionAlgorithm {
    DefaultElectionAlgorithm::new(group)
}

#[cfg(test)]
mod tests {
    //! 1:1 port of Go `consensus/election_algorithm_test.go`.

    use std::collections::HashMap;

    use zenon_common::math::I512;
    use zenon_common::params::ConsensusConfig;
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{Address, Hash, ZNN_TOKEN_STANDARD};

    use super::*;

    fn pillar_name(i: usize) -> String {
        format!("pillar_{i}")
    }

    fn generate_delegation_info(num_pillars: usize) -> Vec<PillarDelegation> {
        (0..num_pillars)
            .map(|i| {
                PillarDelegation::new(
                    pillar_name(i),
                    Address::ZERO,
                    I512::from_i64(1000 - i as i64),
                )
            })
            .collect()
    }

    fn merge_produced_num(merged: &mut HashMap<String, usize>, tmp: &[PillarDelegation]) {
        for v in tmp {
            *merged.entry(v.name.clone()).or_insert(0) += 1;
        }
    }

    fn check_expected_results(a: &HashMap<String, usize>, b: &HashMap<String, usize>, chx: f64) {
        for (name, &val_a) in a {
            let val_b = *b.get(name).unwrap_or(&0);
            let (lo, hi) = if val_a > val_b {
                (val_b, val_a)
            } else {
                (val_a, val_b)
            };
            assert!(
                (lo as f64) / (hi as f64) >= chx,
                "Too much discrepancy for {name}: expected {val_a} and actual {val_b}"
            );
        }
    }

    fn check_unequal_order(a: &[PillarDelegation], b: &[PillarDelegation]) {
        if a.len() != b.len() {
            return;
        }
        for (pa, pb) in a.iter().zip(b.iter()) {
            if pa.name != pb.name {
                return;
            }
        }
        panic!("Expected 2 different orders");
    }

    fn pillar_block_production_chx(cg: &Context, num_pillars: usize) -> (f64, f64) {
        let node_count = cg.consensus.node_count as usize;
        let rand_count = cg.consensus.rand_count as usize;
        let top_percentage = (node_count - rand_count) as f64 / (node_count as f64);
        let rest_chx = (rand_count as f64) / ((num_pillars - (node_count - rand_count)) as f64);
        let top_pillar_chx = top_percentage + (1.0 - top_percentage) * rest_chx;
        (top_pillar_chx, rest_chx)
    }

    /// Port of Go `TestAlgo_fillPillars`.
    #[test]
    fn test_algo_fill_pillars() {
        let small_cg = Context::with_config(
            unix_secs_to_system_time(2_000_000_000),
            ConsensusConfig {
                block_time: 1,
                node_count: 5,
                rand_count: 2,
                counting_zts: ZNN_TOKEN_STANDARD,
            },
        );

        for num_pillars in 1..=5 {
            let delegations = generate_delegation_info(num_pillars);
            let num_iterations = 12_000usize;

            let ag = new_election_algorithm(small_cg.clone());
            let mut merged = HashMap::new();
            for j in 0..num_iterations {
                let tmp = ag
                    .select_producers(&new_algorithm_context(
                        delegations.clone(),
                        HashHeight::new(Hash::ZERO, j as u64),
                    ))
                    .expect("select_producers failed");
                assert_eq!(tmp.len(), 5);
                merge_produced_num(&mut merged, &tmp);
            }

            let total_blocks = 5 * num_iterations;
            let mut expected = HashMap::new();
            for j in 0..num_pillars {
                expected.insert(pillar_name(j), total_blocks / num_pillars);
            }
            check_expected_results(&expected, &merged, 0.98);
        }
    }

    /// Port of Go `TestAlgo_seed`.
    #[test]
    fn test_algo_seed() {
        let small_cg = Context::with_config(
            unix_secs_to_system_time(2_000_000_000),
            ConsensusConfig {
                block_time: 1,
                node_count: 5,
                rand_count: 2,
                counting_zts: ZNN_TOKEN_STANDARD,
            },
        );
        let ag = new_election_algorithm(small_cg);
        let delegations = generate_delegation_info(3);

        let tmp_1 = ag
            .select_producers(&new_algorithm_context(
                delegations.clone(),
                HashHeight::new(Hash::ZERO, 1),
            ))
            .expect("select_producers height 1");
        let tmp_2 = ag
            .select_producers(&new_algorithm_context(
                delegations,
                HashHeight::new(Hash::ZERO, 2),
            ))
            .expect("select_producers height 2");
        check_unequal_order(&tmp_1, &tmp_2);
    }

    /// Port of Go `TestAlgo_bigDistribution`.
    #[test]
    fn test_algo_big_distribution() {
        let cg = Context::with_config(
            unix_secs_to_system_time(2_000_000_000),
            ConsensusConfig {
                block_time: 1,
                node_count: 30,
                rand_count: 15,
                counting_zts: ZNN_TOKEN_STANDARD,
            },
        );

        for num_pillars in [31usize, 50, 75, 100, 150] {
            let delegations = generate_delegation_info(num_pillars);
            let num_iterations = 12_000usize;

            let ag = new_election_algorithm(cg.clone());
            let mut merged = HashMap::new();
            for j in 0..num_iterations {
                let tmp = ag
                    .select_producers(&new_algorithm_context(
                        delegations.clone(),
                        HashHeight::new(Hash::ZERO, j as u64),
                    ))
                    .expect("select_producers failed");
                assert_eq!(tmp.len(), 30);
                merge_produced_num(&mut merged, &tmp);
            }

            let (top, rest) = pillar_block_production_chx(&cg, num_pillars);
            let mut expected = HashMap::new();
            for j in 0..30 {
                expected.insert(pillar_name(j), (num_iterations as f64 * top) as usize);
            }
            for j in 30..num_pillars {
                expected.insert(pillar_name(j), (num_iterations as f64 * rest) as usize);
            }
            check_expected_results(&expected, &merged, 0.9);
        }
    }

    /// Port of Go `TestAlgo_emptyDelegations`.
    #[test]
    fn test_algo_empty_delegations() {
        let cg = Context::with_config(
            unix_secs_to_system_time(2_000_000_000),
            ConsensusConfig {
                block_time: 1,
                node_count: 5,
                rand_count: 2,
                counting_zts: ZNN_TOKEN_STANDARD,
            },
        );
        let ag = new_election_algorithm(cg);
        let err = ag
            .select_producers(&new_algorithm_context(
                Vec::new(),
                HashHeight::new(Hash::ZERO, 1),
            ))
            .unwrap_err();
        assert!(matches!(err, ConsensusError::NoActivePillars));
    }

    #[test]
    fn test_algo_equal_weight_tie_break_is_input_order_independent() {
        let cg = Context::with_config(
            unix_secs_to_system_time(2_000_000_000),
            ConsensusConfig {
                block_time: 10,
                node_count: 5,
                rand_count: 2,
                counting_zts: ZNN_TOKEN_STANDARD,
            },
        );
        let ag = new_election_algorithm(cg);
        let addr = |b: u8| Address([b; 20]);
        let asc = vec![
            PillarDelegation::new("alpha", addr(1), I512::from_u64(500)),
            PillarDelegation::new("beta", addr(2), I512::from_u64(500)),
            PillarDelegation::new("delta", addr(3), I512::from_u64(500)),
            PillarDelegation::new("epsilon", addr(4), I512::from_u64(500)),
            PillarDelegation::new("gamma", addr(5), I512::from_u64(500)),
            PillarDelegation::new("omega", addr(6), I512::from_u64(500)),
            PillarDelegation::new("zeta", addr(7), I512::from_u64(500)),
        ];
        let mut rev = asc.clone();
        rev.reverse();

        let hh = HashHeight::new(Hash::ZERO, 42);
        let out_asc = ag
            .select_producers(&new_algorithm_context(asc, hh))
            .unwrap();
        let out_rev = ag
            .select_producers(&new_algorithm_context(rev, hh))
            .unwrap();
        assert_eq!(out_asc.len(), 5);
        assert_eq!(out_asc, out_rev);
    }
}

//! What a block pays for its plasma (`computeTxPlasmaAndDifficulty`).

use zenon_abi::constants::{self as before_dp, POW_DIFFICULTY_PER_PLASMA};
use zenon_common::math::U256;
use zenon_pow::dp::{MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK, PRICE_SCALE_FACTOR};

/// What `embedded.plasma.getRequiredPoWForAccountBlock` says about a block.
#[derive(Clone, Copy, Debug, Default)]
pub struct Quote {
    /// Plasma that the account has from fusion.
    pub available: u64,
    pub base: u64,
    pub difficulty: u64,
    pub fused: u64,
}

/// The fused plasma and the difficulty for a block, with all the fusion that helps and no more work
/// than needed. `prices` are those of fused plasma and of work, or `None` before Dynamic Plasma.
/// `headroom` is how many times the lowest bid to offer, as far as that is possible.
///
/// A bid pays if `fused * work price + work * fusion price` is at least
/// `base * fusion price * work price / 1000`, where work is `difficulty / 1500`.
pub fn plasma_bid(
    quote: &Quote,
    prices: Option<(u64, u64)>,
    headroom: u64,
) -> Result<(u64, u64), String> {
    let Quote {
        base, available, ..
    } = *quote;
    let Some((fusion_price, work_price)) = prices else {
        return bid_without_prices(quote);
    };
    if fusion_price == 0 || work_price == 0 {
        return Err(format!(
            "invalid Dynamic Plasma resource prices: pF={fusion_price} pW={work_price}"
        ));
    }
    // Fused plasma and work have this limit together, and so has each of them.
    let max = MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK;
    let max_fused = available.min(max);
    let raise = |bid: u64, limit: u64| bid.saturating_mul(headroom.max(1)).min(limit);
    let value = |fused, work| {
        let (fused, work) = (product(fused, work_price), product(work, fusion_price));
        fused.checked_add(work).expect("two products of 128 bits")
    };
    let needed = product(fusion_price, work_price).checked_mul_u64(base);
    let needed = needed.expect("three factors of 64 bits");
    let needed = div_ceil(needed, PRICE_SCALE_FACTOR);

    let fused = to_u64(div_ceil(needed, work_price));
    if let Some(fused) = fused.filter(|&fused| fused <= max_fused) {
        let quoted = Some(quote.fused).filter(|&quoted| quoted <= max_fused);
        return Ok((raise(fused.max(quoted.unwrap_or(0)), max_fused), 0));
    }

    let best = match work_price >= fusion_price {
        true => value(max_fused, max - max_fused),
        false => value(0, max),
    };
    if best < needed {
        return Err(format!("no valid Dynamic Plasma bid exists within block cap {max} (basePlasma={base}, availableFusion={available}, pF={fusion_price}, pW={work_price})"));
    }
    let mut fused = max_fused;
    if fusion_price > work_price {
        // Work is worth more here, so that too much fused plasma leaves too little room for it.
        let spare = value(0, max).saturating_sub(needed);
        let (most, _) = spare.div_rem_u64(fusion_price - work_price);
        fused = fused.min(to_u64(most).unwrap_or(u64::MAX));
    }
    let missing = needed.saturating_sub(value(fused, 0));
    let work = to_u64(div_ceil(missing, fusion_price)).expect("the best bid is enough");
    let work = raise(work, max - fused);
    Ok((fused, difficulty_for(work, max - fused, quote)))
}

fn bid_without_prices(quote: &Quote) -> Result<(u64, u64), String> {
    let Quote {
        base, available, ..
    } = *quote;
    let max = before_dp::MAX_PLASMA_FOR_ACCOUNT_BLOCK;
    if base > max {
        return Err(format!(
            "basePlasma {base} exceeds pre-DP block plasma cap {max}"
        ));
    }
    if available >= base {
        return Ok((base, 0));
    }
    let work = base - available;
    let max_work = (max - available).min(before_dp::MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK);
    if work > max_work {
        return Err(format!("pre-DP work plasma requirement {work} exceeds remaining block PoW budget {max_work} (basePlasma={base}, availableFusion={available})"));
    }
    Ok((available, difficulty_for(work, max_work, quote)))
}

/// At least what the node has asked for, within the limit.
fn difficulty_for(work: u64, max_work: u64, quote: &Quote) -> u64 {
    let limit = max_work * POW_DIFFICULTY_PER_PLASMA;
    (work * POW_DIFFICULTY_PER_PLASMA).max(quote.difficulty.min(limit))
}

fn product(a: u64, b: u64) -> U256 {
    U256::from_u128(u128::from(a) * u128::from(b))
}

fn div_ceil(a: U256, b: u64) -> U256 {
    let (quotient, rest) = a.div_rem_u64(b);
    quotient.saturating_add(U256::from(u64::from(rest > 0)))
}

fn to_u64(n: U256) -> Option<u64> {
    (n.bit_len() <= 64).then(|| n.low_u64())
}

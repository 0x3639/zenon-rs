//! Deliberate node fault-injection hooks for Bend formal verification (`test/bend/node_faults.py`).
//!
//! Strictly gated behind Cargo feature `bend-faults` (never enabled by default or in release
//! builds). When `bend-faults` is disabled, call sites invoke
//! `#[inline(always)] pub const fn is_fault_armed(_) -> bool { false }`, so every fault branch is
//! dead-code eliminated with zero `ZENON_BEND_FAULT` env read or string in default builds.
//!
//! **Thread-safety contract (`docs/BEND_LAWS.md` §4):**
//! Fault hooks MUST NEVER call `println!` directly (worker/background thread output bypasses
//! Rust `libtest` per-test stdout capture). Instead, [`is_fault_armed`] records matched fault
//! activations into a shared thread-safe `BTreeSet<&'static str>`, and the `bend_laws` test
//! harness drains it on the main test thread via [`take_armed_faults`] and prints
//! `bend-fault-armed: <name>` once per armed fault inside `---- <test> stdout ----`.

/// Environment variable selecting a single deliberate fault hook under `--features bend-faults`.
pub const BEND_FAULT_ENV_VAR: &str = "ZENON_BEND_FAULT";

// === Catalog of all 21 Bend node fault names (`test/bend/node_faults.py`) ===

// Rule 1: ledger (3)
pub const OVERSPEND_ACCEPTED: &str = "overspend-accepted";
pub const NO_RECEIVED_CHECK: &str = "no-received-check";
pub const NO_RECIPIENT_RULE: &str = "no-recipient-rule";

// Rule 2: escrow (10)
pub const HTLC_UNLOCK_KEEPS_ENTRY: &str = "htlc-unlock-keeps-entry";
pub const HTLC_EXPIRED_UNLOCK_SUCCEEDS: &str = "htlc-expired-unlock-succeeds";
pub const HTLC_RECLAIM_BEFORE_EXPIRY: &str = "htlc-reclaim-before-expiry";
pub const HTLC_RECLAIM_BY_ANYONE: &str = "htlc-reclaim-by-anyone";
pub const PTLC_UNLOCK_KEEPS_ENTRY: &str = "ptlc-unlock-keeps-entry";
pub const STAKE_CANCEL_KEEPS_AMOUNT: &str = "stake-cancel-keeps-amount";
pub const STAKE_CANCEL_TWICE_AFTER_SPORK: &str = "stake-cancel-twice-after-spork";
pub const FUSION_CANCEL_KEEPS_ENTRY: &str = "fusion-cancel-keeps-entry";
pub const REFUND_MISSING: &str = "refund-missing";
pub const REFUND_DOUBLED: &str = "refund-doubled";

// Rule 3: plasma (4)
pub const PLASMA_ZERO_ACCEPTED: &str = "plasma-zero-accepted";
pub const PLASMA_CANCEL_KEEPS_FUSED: &str = "plasma-cancel-keeps-fused";
pub const PLASMA_POST_SPORK_NO_POW_CAP: &str = "plasma-post-spork-no-pow-cap";
pub const PLASMA_DP_PRICE_SKIPPED: &str = "plasma-dp-price-skipped";

// Rule 4: rewards (4)
pub const REWARDS_DOUBLE_CLAIM: &str = "rewards-double-claim";
pub const REWARDS_REVOKED_EARNS: &str = "rewards-revoked-earns";
pub const REWARDS_UNDELEGATE_KEEPS_DEL: &str = "rewards-undelegate-keeps-del";
pub const REWARDS_EPOCH_RESETTLED: &str = "rewards-epoch-resettled";

/// All 21 fault names recognized by `test/bend/node_faults.py`.
pub const ALL_FAULT_NAMES: [&str; 21] = [
    OVERSPEND_ACCEPTED,
    NO_RECEIVED_CHECK,
    NO_RECIPIENT_RULE,
    HTLC_UNLOCK_KEEPS_ENTRY,
    HTLC_EXPIRED_UNLOCK_SUCCEEDS,
    HTLC_RECLAIM_BEFORE_EXPIRY,
    HTLC_RECLAIM_BY_ANYONE,
    PTLC_UNLOCK_KEEPS_ENTRY,
    STAKE_CANCEL_KEEPS_AMOUNT,
    STAKE_CANCEL_TWICE_AFTER_SPORK,
    FUSION_CANCEL_KEEPS_ENTRY,
    REFUND_MISSING,
    REFUND_DOUBLED,
    PLASMA_ZERO_ACCEPTED,
    PLASMA_CANCEL_KEEPS_FUSED,
    PLASMA_POST_SPORK_NO_POW_CAP,
    PLASMA_DP_PRICE_SKIPPED,
    REWARDS_DOUBLE_CLAIM,
    REWARDS_REVOKED_EARNS,
    REWARDS_UNDELEGATE_KEEPS_DEL,
    REWARDS_EPOCH_RESETTLED,
];

/// `true` when this build compiles the fault-injection hooks in (Cargo feature `bend-faults`).
///
/// Cargo unifies features across every package in one build, so a workspace-wide
/// `cargo build --workspace --all-features` enables `bend-faults` in every binary that links
/// `zenon-vm`, including `znnd` and `libznn`, where `ZENON_BEND_FAULT=<name>` would then switch
/// off consensus checks (for example the balance check). Production entry points check this
/// flag and refuse to run a node.
pub const COMPILED_IN: bool = cfg!(feature = "bend-faults");

// The hooks exist only so `test/bend/node_faults.py` can prove that the Bend models catch
// deliberate consensus faults, and every such build is an unoptimized `cargo test` build.
// Refuse to compile them into an optimized build, which is what gets packaged and deployed.
#[cfg(all(feature = "bend-faults", not(debug_assertions)))]
compile_error!(
    "the `bend-faults` feature compiles deliberate consensus-fault hooks (armed through \
     ZENON_BEND_FAULT) for test/bend and must never be enabled in a release build; build \
     without it (avoid `--all-features` on workspace-wide release builds)"
);

#[cfg(feature = "bend-faults")]
mod imp {
    #[cfg(test)]
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::sync::{Mutex, OnceLock};

    use super::BEND_FAULT_ENV_VAR;

    static ARMED_FAULTS: OnceLock<Mutex<BTreeSet<&'static str>>> = OnceLock::new();

    #[cfg(test)]
    thread_local! {
        /// Scoped per-thread override for deterministic parallel unit tests:
        /// - `None`: defer to `ZENON_BEND_FAULT` environment variable
        /// - `Some(None)`: force unarmed (ignoring any ambient env var)
        /// - `Some(Some(name))`: arm only `name` on the current thread
        static TEST_FAULT_OVERRIDE: Cell<Option<Option<&'static str>>> = const { Cell::new(None) };
    }

    fn registry() -> &'static Mutex<BTreeSet<&'static str>> {
        ARMED_FAULTS.get_or_init(|| Mutex::new(BTreeSet::new()))
    }

    /// Records that fault hook `name` was activated (without printing).
    pub fn record_armed(name: &'static str) {
        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name);
    }

    /// Returns `true` iff `ZENON_BEND_FAULT` exactly matches `name`, recording activation in the
    /// thread-safe armed-faults set. Never prints.
    pub fn is_fault_armed(name: &'static str) -> bool {
        #[cfg(test)]
        if let Some(override_fault) = TEST_FAULT_OVERRIDE.get() {
            if override_fault == Some(name) {
                record_armed(name);
                return true;
            }
            return false;
        }
        if let Ok(val) = std::env::var(BEND_FAULT_ENV_VAR) {
            if val == name {
                record_armed(name);
                return true;
            }
        }
        false
    }

    /// Returns a sorted snapshot of all fault names armed so far.
    pub fn armed_faults() -> Vec<&'static str> {
        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect()
    }

    /// Drains and returns a sorted list of all fault names armed so far.
    pub fn take_armed_faults() -> Vec<&'static str> {
        let mut guard = registry().lock().unwrap_or_else(|e| e.into_inner());
        let out: Vec<&'static str> = guard.iter().copied().collect();
        guard.clear();
        out
    }

    /// Clears all recorded armed fault names.
    pub fn clear_armed_faults() {
        registry().lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Executes `f` with a scoped thread-local fault selection (`Some(name)` or `None` for
    /// unarmed baseline) while serializing access to the shared armed-faults registry so parallel
    /// unit tests exercise fault hooks deterministically without mutating process env vars.
    #[cfg(test)]
    pub(crate) fn with_test_fault<R>(fault: Option<&'static str>, f: impl FnOnce() -> R) -> R {
        static TEST_FAULT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

        struct ResetGuard(Option<Option<&'static str>>);
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                TEST_FAULT_OVERRIDE.set(self.0);
                clear_armed_faults();
            }
        }

        let _lock = TEST_FAULT_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = TEST_FAULT_OVERRIDE.replace(Some(fault));
        let _reset = ResetGuard(prev);
        clear_armed_faults();
        f()
    }
}

#[cfg(not(feature = "bend-faults"))]
mod imp {
    /// Compiled-out no-op when `bend-faults` feature is disabled.
    #[inline(always)]
    pub fn record_armed(_name: &'static str) {}

    /// Always returns `false` when `bend-faults` feature is disabled.
    #[inline(always)]
    pub const fn is_fault_armed(_name: &'static str) -> bool {
        false
    }

    /// Always returns an empty list when `bend-faults` feature is disabled.
    #[inline(always)]
    pub fn armed_faults() -> Vec<&'static str> {
        Vec::new()
    }

    /// Always returns an empty list when `bend-faults` feature is disabled.
    #[inline(always)]
    pub fn take_armed_faults() -> Vec<&'static str> {
        Vec::new()
    }

    /// Compiled-out no-op when `bend-faults` feature is disabled.
    #[inline(always)]
    pub fn clear_armed_faults() {}
}

pub use imp::{armed_faults, clear_armed_faults, is_fault_armed, record_armed, take_armed_faults};

#[cfg(all(test, feature = "bend-faults"))]
pub(crate) use imp::with_test_fault;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_catalog_has_21_unique_names() {
        let set: std::collections::BTreeSet<&str> = ALL_FAULT_NAMES.into_iter().collect();
        assert_eq!(set.len(), 21);
    }

    #[test]
    fn compiled_in_tracks_the_feature() {
        assert_eq!(COMPILED_IN, cfg!(feature = "bend-faults"));
    }

    #[cfg(not(feature = "bend-faults"))]
    #[test]
    fn disabled_feature_never_arms() {
        record_armed(OVERSPEND_ACCEPTED);
        assert!(!is_fault_armed(OVERSPEND_ACCEPTED));
        assert!(armed_faults().is_empty());
        assert!(take_armed_faults().is_empty());
        clear_armed_faults();
    }

    #[cfg(feature = "bend-faults")]
    #[test]
    fn enabled_feature_records_and_drains_cleanly() {
        with_test_fault(None, || {
            assert!(armed_faults().is_empty());
            record_armed(REFUND_MISSING);
            record_armed(OVERSPEND_ACCEPTED);
            record_armed(REFUND_MISSING);
            assert_eq!(armed_faults(), vec![OVERSPEND_ACCEPTED, REFUND_MISSING]);
            assert_eq!(
                take_armed_faults(),
                vec![OVERSPEND_ACCEPTED, REFUND_MISSING]
            );
            assert!(armed_faults().is_empty());
        });

        with_test_fault(Some(NO_RECEIVED_CHECK), || {
            assert!(!is_fault_armed(NO_RECIPIENT_RULE));
            assert!(armed_faults().is_empty());
            assert!(is_fault_armed(NO_RECEIVED_CHECK));
            assert_eq!(take_armed_faults(), vec![NO_RECEIVED_CHECK]);
            assert!(armed_faults().is_empty());
        });
    }
}

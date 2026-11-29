import Base
import ../ledger/ledger.bend as L
import ./plasma.bend as P

# One witness per plasma mutant in mutants.py: a single case of a named law,
# computed directly on plasma.bend (without importing LAWS.bend or PROOF.bend).
# Every witness must print True on the model and False with its mutant applied.

# Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp,
#        max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m,
#        ft, pt, pct, denom, admin, delay}
def params() -> P.Params:
  P.Params{16n, 8n, 12n, 1n, 10n, 15n, 20n, 18n, 4n, 2n, 2n, 20n, 10n, 10n, 10n, 2n, 0n, 2n}

def start() -> P.State:
  P.State{[10n, 0n, 0n], [0n, 0n, 0n], [0n, 0n, 0n], Nil{}, Nil{}, 1n, 0n, P.Spork{False{}, 0n}, P.Prices{10n, 10n, 10n}, 0n, 0n, params()}

def dp_2x() -> P.State:
  P.State{[0n, 0n, 0n], [0n, 10n, 0n], [0n, 0n, 0n], [P.Fusion{0n, 0n, 1n, 10n, 50n}], Nil{}, 10n, 1n, P.Spork{True{}, 5n}, P.Prices{20n, 10n, 10n}, 0n, 0n, params()}

def dp_1x_empty() -> P.State:
  P.State{[10n, 0n, 0n], [0n, 0n, 0n], [0n, 0n, 0n], Nil{}, Nil{}, 10n, 0n, P.Spork{True{}, 5n}, P.Prices{10n, 10n, 10n}, 0n, 0n, params()}

def dp_1x_fused() -> P.State:
  P.State{[0n, 0n, 0n], [0n, 15n, 0n], [0n, 0n, 0n], [P.Fusion{0n, 0n, 1n, 15n, 50n}], Nil{}, 10n, 1n, P.Spork{True{}, 5n}, P.Prices{10n, 10n, 10n}, 0n, 0n, params()}

def pre_1x_fused() -> P.State:
  P.State{[0n, 0n, 0n], [0n, 15n, 0n], [0n, 0n, 0n], [P.Fusion{0n, 0n, 1n, 15n, 50n}], Nil{}, 1n, 1n, P.Spork{False{}, 0n}, P.Prices{10n, 10n, 10n}, 0n, 0n, params()}

def f0() -> P.Fusion:
  P.Fusion{0n, 0n, 1n, 5n, 3n}

def one_fusion() -> +List<P.Fusion>:
  [f0()]

def qsr_plus_fused(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      Nat.add(L.Bal.sum(bals), L.Bal.sum(fused))

def split_sum(+sp: P.BaseSplit) -> Nat:
  match sp:
    case P.BaseSplit{bf, bp}:
      Nat.add(bf, bp)

def is_refused(+o: P.Out) -> Bool:
  match o:
    case P.Refused{}:
      True{}
    case P.Accepted{state}:
      False{}

def not_removed(+c: P.Cancelled) -> Bool:
  match c:
    case P.NotFound{}:
      True{}
    case P.Removed{owner, ben, amount, fs}:
      False{}

def left_fusions(+c: P.Cancelled, +n: Nat) -> Nat:
  match c:
    case P.NotFound{}:
      n
    case P.Removed{owner, ben, amount, fs}:
      1n+P.Fusions.count(fs)

def fusion_price_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, P.Prices{fp, wp, sc}, mf, mp, params}:
      fp

def mom_base_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      Nat.add(mf, mp)

def used_of(+s: P.State, +a: Nat) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      L.Bal.get(a, used)

def pending_len(+ps: +List<P.PendingBlock>) -> Nat:
  match ps:
    case Nil{}:
      0n
    case Con{b, t}:
      1n+pending_len(t)

def pending_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      pending_len(pending)

def spork_enforce_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, P.Spork{act, eh}, prices, mf, mp, params}:
      eh

# LAW 2: fusing 6 QSR keeps balances + cached fused plasma equal to 10.
def fuse_double_fused() -> Bool:
  Nat.is_eq(qsr_plus_fused(P.run([P.Fuse{0n, 1n, 6n}], start())), 10n)

# LAW 2 / LAW 3: fuse, tick twice (expiry = 1 + 2 = 3), cancel keeps balances + cached fused plasma equal to 10.
def cancel_keeps_fused() -> Bool:
  Nat.is_eq(qsr_plus_fused(P.run([P.Fuse{0n, 1n, 6n}, P.Tick{}, P.Tick{}, P.CancelFuse{0n, 0n}], start())), 10n)

# LAW 26: cancelling an expired fusion removes 1 entry from the list.
def cancel_keeps_entry() -> Bool:
  Nat.is_eq(left_fusions(P.Fusions.cancel(one_fusion(), 0n, 0n, 3n), 1n), 1n)

# LAW 27 (owner): account 2 (not owner 0) cannot cancel fusion 0.
def cancel_by_anyone() -> Bool:
  not_removed(P.Fusions.cancel(one_fusion(), 0n, 2n, 3n))

# LAW 27 (expiry): owner 0 cannot cancel fusion 0 at height 2 before expiry 3.
def cancel_before_expiry() -> Bool:
  not_removed(P.Fusions.cancel(one_fusion(), 0n, 0n, 2n))

# LAW 4 (M5): fusing 2 (multiple of fuse_unit 2, but < fuse_min 4) is refused.
def fuse_below_min_accepted() -> Bool:
  is_refused(P.step(start(), P.Fuse{0n, 1n, 2n}))

# LAW 5 (M5): fusing 5 (>= fuse_min 4, but not a multiple of fuse_unit 2) is refused.
def fuse_non_multiple_accepted() -> Bool:
  is_refused(P.step(start(), P.Fuse{0n, 1n, 5n}))

# LAW 6: zero-plasma block (fused_req=0, diff=0) is refused on Submit.
def zero_plasma_accepted() -> Bool:
  is_refused(P.step(start(), P.Submit{1n, 5n, 0n, 0n, 0n}))

# LAW 6: zero-base block (base=0) is refused on Submit.
def zero_base_accepted() -> Bool:
  is_refused(P.step(start(), P.Submit{1n, 0n, 0n, 0n, 0n}))

# LAW 8: block with total plasma 16 > pre-spork max_plasma_pre 15 is refused.
def over_max_plasma_accepted() -> Bool:
  is_refused(P.step(P.State{[0n, 0n, 0n], [0n, 25n, 0n], [0n, 0n, 0n], [P.Fusion{0n, 0n, 1n, 25n, 50n}], Nil{}, 1n, 1n, P.Spork{False{}, 0n}, P.Prices{10n, 10n, 10n}, 0n, 0n, params()}, P.Submit{1n, 5n, 16n, 0n, 0n}))

# LAW 9: requesting 5 fused plasma when beneficiary has 0 is refused.
def unbacked_fusion_accepted() -> Bool:
  is_refused(P.step(start(), P.Submit{1n, 5n, 5n, 0n, 0n}))

# LAW 10 (M5): requesting 19 fused plasma > max_fused_acc (18) even when fused = 25 is refused.
def fusion_cap_dropped() -> Bool:
  is_refused(P.step(P.State{[0n, 0n, 0n], [0n, 25n, 0n], [0n, 0n, 0n], [P.Fusion{0n, 0n, 1n, 25n, 50n}], Nil{}, 10n, 1n, P.Spork{True{}, 5n}, P.Prices{10n, 10n, 10n}, 0n, 0n, params()}, P.Submit{1n, 5n, 19n, 0n, 0n}))

# LAW 11 / LAW 12: under enforced 2x fusion price, base-5 block paying 5 fused is refused on Confirm.
def dp_price_not_enforced() -> Bool:
  is_refused(P.step(dp_2x(), P.Confirm{1n, 5n, 5n, 0n, 0n}))

# LAW 13: nominal base plasma attribution sums exactly to base.
def compute_base_wrong_split() -> Bool:
  Nat.is_eq(split_sum(P.Dp.compute_base(5n, 3n, 2n, 2n, P.Prices{10n, 10n, 10n})), 5n)

# LAW 14 (PR #346): unsigned PoW target is monotonic: target(16, 2) <= target(16, 4).
def pow_target_inverted() -> Bool:
  Nat.is_le(P.Pow.target(16n, 2n), P.Pow.target(16n, 4n))

# LAW 15: strict pool admission (Submit) refuses diff 13 > max_diff_dp 12 even pre-spork.
def strict_pow_cap_dropped() -> Bool:
  is_refused(P.step(start(), P.Submit{1n, 5n, 0n, 13n, 16n}))

# LAW 16: post-spork Confirm refuses difficulty 13 > max_diff_dp 12 even with max digest.
def post_spork_no_pow_cap() -> Bool:
  is_refused(P.step(dp_1x_empty(), P.Confirm{1n, 5n, 0n, 13n, 16n}))

# LAW 16: post-spork Confirm refuses difficulty 8 (target = 16 - 2 = 14) with digest 10 < 14.
def post_spork_bad_nonce_accepted() -> Bool:
  is_refused(P.step(dp_1x_empty(), P.Confirm{1n, 5n, 0n, 8n, 10n}))

# LAW 17 (H4 #1 / PR #346): pre-spork Confirm uses legacy target (diff=8, half=8 -> target=2) so digest=5 is accepted (while unsigned target=14 would refuse it).
def pre_spork_confirm_uses_unsigned() -> Bool:
  Bool.not(is_refused(P.step(start(), P.Confirm{1n, 5n, 0n, 8n, 5n})))

# LAW 18 (H4 #7): pre-spork Confirm refuses total_plasma < base (where dp.valid_price is True).
def confirm_below_threshold_accepted() -> Bool:
  is_refused(P.step(pre_1x_fused(), P.Confirm{1n, 10n, 5n, 0n, 0n}))

# LAW 19 (H4 #6): post-spork Confirm refuses base exceeding remaining MaxBasePlasmaInMomentum (20).
def max_base_in_mom_dropped() -> Bool:
  is_refused(P.step(P.State{[0n, 0n, 0n], [0n, 15n, 0n], [0n, 0n, 0n], [P.Fusion{0n, 0n, 1n, 15n, 50n}], Nil{}, 10n, 1n, P.Spork{True{}, 5n}, P.Prices{10n, 10n, 10n}, 18n, 0n, params()}, P.Confirm{1n, 5n, 5n, 0n, 0n}))

# LAW 20 (H2): Tick retains used[1]=5 and pending=1 for an underpriced pending block.
def tick_clears_unconfirmed_used() -> Bool:
  +s1 = P.run([P.Submit{1n, 5n, 5n, 0n, 0n}, P.Tick{}], dp_2x())
  Bool.and(Nat.is_eq(used_of(s1, 1n), 5n), Nat.is_eq(pending_of(s1), 1n))

# LAW 21 (H4 #2): post-spork Tick advances fusion_price above 10 when mom_fused (15) > target (10).
def tick_never_advances_prices() -> Bool:
  Nat.is_gt(fusion_price_of(P.run([P.Submit{1n, 15n, 15n, 0n, 0n}, P.Tick{}], dp_1x_fused())), 10n)

# LAW 22 (H4 #3): Tick resets momentum base plasma totals (mom_fused + mom_pow) to 0.
def tick_keeps_mom_totals() -> Bool:
  Nat.is_eq(mom_base_of(P.run([P.Submit{1n, 15n, 15n, 0n, 0n}, P.Tick{}], dp_1x_fused())), 0n)

# LAW 23 (H4 #4): pre-spork Tick leaves fusion_price unchanged at 10 even with 15 fused confirmed.
def prices_move_before_spork() -> Bool:
  Nat.is_eq(fusion_price_of(P.run([P.Submit{1n, 15n, 15n, 0n, 0n}, P.Tick{}], pre_1x_fused())), 10n)

# Blocker 2: per-address skip in Select.blocks (pillar/content_selector.go:322-335).
def dp_2x_two_acc() -> P.State:
  P.State{[0n, 0n, 0n], [0n, 15n, 10n], [0n, 0n, 0n], [P.Fusion{0n, 0n, 1n, 15n, 50n}, P.Fusion{1n, 0n, 2n, 10n, 50n}], Nil{}, 10n, 2n, P.Spork{True{}, 5n}, P.Prices{20n, 10n, 10n}, 0n, 0n, params()}

def select_same_account_skip_dropped() -> Bool:
  +s1 = P.run([P.Submit{1n, 5n, 5n, 0n, 0n}, P.Submit{1n, 5n, 10n, 0n, 0n}, P.Submit{2n, 5n, 10n, 0n, 0n}, P.Tick{}], dp_2x_two_acc())
  Bool.and(Nat.is_eq(used_of(s1, 1n), 15n), Bool.and(Nat.is_eq(used_of(s1, 2n), 0n), Nat.is_eq(pending_of(s1), 2n)))

def select_does_not_mark_skipped() -> Bool:
  +s1 = P.run([P.Submit{1n, 5n, 5n, 0n, 0n}, P.Submit{1n, 5n, 10n, 0n, 0n}, P.Submit{2n, 5n, 10n, 0n, 0n}, P.Tick{}], dp_2x_two_acc())
  Bool.and(Nat.is_eq(used_of(s1, 1n), 15n), Bool.and(Nat.is_eq(used_of(s1, 2n), 0n), Nat.is_eq(pending_of(s1), 2n)))

# Blocker 2: Confirm is stateless and Confirm + Tick yields the exact same post-Tick prices as Tick alone.
def dp_2x_at_target() -> P.State:
  P.State{[0n, 0n, 0n], [0n, 10n, 0n], [0n, 0n, 0n], [P.Fusion{0n, 0n, 1n, 10n, 50n}], Nil{}, 10n, 1n, P.Spork{True{}, 5n}, P.Prices{20n, 10n, 10n}, 10n, 0n, params()}

def confirm_mutates_mom_totals() -> Bool:
  Nat.is_eq(fusion_price_of(P.run([P.Confirm{1n, 5n, 10n, 0n, 0n}, P.Tick{}], dp_2x_at_target())), 20n)

# LAW 24: activating an already-active spork is refused.
def spork_reactivate_allowed() -> Bool:
  is_refused(P.step(dp_2x(), P.ActivateSpork{0n}))

# LAW 25: unauthorized caller (account 1 != admin 0) cannot activate spork.
def spork_unauthorized_activate() -> Bool:
  is_refused(P.step(start(), P.ActivateSpork{1n}))

# LAW 26 (H4 #5): ActivateSpork at height 1 with delay 2 sets enforce_height = 3.
def spork_zero_delay() -> Bool:
  Nat.is_eq(spork_enforce_of(P.apply(start(), P.ActivateSpork{0n})), 3n)

# LAW 27: genesis height 1 never enforces any spork (chain/cache/spork.go:19).
def spork_enforced_at_height_1() -> Bool:
  Bool.not(P.Spork.enforced(P.Spork{True{}, 0n}, 1n))

# LAW 28: active spork with enforce_height = 5 is not enforced at height 4.
def spork_enforced_before_height() -> Bool:
  Bool.not(P.Spork.enforced(P.Spork{True{}, 5n}, 4n))

# LAW 29: next_price with cur=10, used=0, target=10, scale=10 stays >= 10.
def dp_floor_dropped() -> Bool:
  Nat.is_ge(P.Dp.next_price(10n, 0n, 10n, 10n, 10n, 20n), 10n)

# LAW 30: above-target usage never lowers the Dynamic Plasma resource price.
def dp_step_up_lowers() -> Bool:
  Nat.is_ge(P.Dp.next_price(15n, 8n, 2n, 5n, 20n, 3n), 15n)

# LAW 31 (H4 #8): Euclidean Div vs truncated Quo step-down: next_price(20, 9, 10, 10, 50, 20) == 19.
def dp_step_down_uses_quo() -> Bool:
  Nat.is_eq(P.Dp.next_price(20n, 9n, 10n, 10n, 50n, 20n), 19n)

# LAW 32: Tick from height 10 never lowers height.
def tick_drops_height() -> Bool:
  Nat.is_ge(P.height_of(P.apply(dp_2x(), P.Tick{})), 10n)

def main() -> IO(Unit):
  do IO<Unit>:
    IO.print("fuse-double-fused " ++ Bool.show(fuse_double_fused()))
    IO.print("cancel-keeps-fused " ++ Bool.show(cancel_keeps_fused()))
    IO.print("cancel-keeps-entry " ++ Bool.show(cancel_keeps_entry()))
    IO.print("cancel-by-anyone " ++ Bool.show(cancel_by_anyone()))
    IO.print("cancel-before-expiry " ++ Bool.show(cancel_before_expiry()))
    IO.print("fuse-below-min-accepted " ++ Bool.show(fuse_below_min_accepted()))
    IO.print("fuse-non-multiple-accepted " ++ Bool.show(fuse_non_multiple_accepted()))
    IO.print("zero-plasma-accepted " ++ Bool.show(zero_plasma_accepted()))
    IO.print("zero-base-accepted " ++ Bool.show(zero_base_accepted()))
    IO.print("over-max-plasma-accepted " ++ Bool.show(over_max_plasma_accepted()))
    IO.print("unbacked-fusion-accepted " ++ Bool.show(unbacked_fusion_accepted()))
    IO.print("fusion-cap-dropped " ++ Bool.show(fusion_cap_dropped()))
    IO.print("dp-price-not-enforced " ++ Bool.show(dp_price_not_enforced()))
    IO.print("compute-base-wrong-split " ++ Bool.show(compute_base_wrong_split()))
    IO.print("pow-target-inverted " ++ Bool.show(pow_target_inverted()))
    IO.print("strict-pow-cap-dropped " ++ Bool.show(strict_pow_cap_dropped()))
    IO.print("post-spork-no-pow-cap " ++ Bool.show(post_spork_no_pow_cap()))
    IO.print("post-spork-bad-nonce-accepted " ++ Bool.show(post_spork_bad_nonce_accepted()))
    IO.print("pre-spork-confirm-uses-unsigned " ++ Bool.show(pre_spork_confirm_uses_unsigned()))
    IO.print("confirm-below-threshold-accepted " ++ Bool.show(confirm_below_threshold_accepted()))
    IO.print("max-base-in-mom-dropped " ++ Bool.show(max_base_in_mom_dropped()))
    IO.print("tick-clears-unconfirmed-used " ++ Bool.show(tick_clears_unconfirmed_used()))
    IO.print("tick-never-advances-prices " ++ Bool.show(tick_never_advances_prices()))
    IO.print("tick-keeps-mom-totals " ++ Bool.show(tick_keeps_mom_totals()))
    IO.print("prices-move-before-spork " ++ Bool.show(prices_move_before_spork()))
    IO.print("select-same-account-skip-dropped " ++ Bool.show(select_same_account_skip_dropped()))
    IO.print("select-does-not-mark-skipped " ++ Bool.show(select_does_not_mark_skipped()))
    IO.print("confirm-mutates-mom-totals " ++ Bool.show(confirm_mutates_mom_totals()))
    IO.print("spork-reactivate-allowed " ++ Bool.show(spork_reactivate_allowed()))
    IO.print("spork-unauthorized-activate " ++ Bool.show(spork_unauthorized_activate()))
    IO.print("spork-zero-delay " ++ Bool.show(spork_zero_delay()))
    IO.print("spork-enforced-at-height-1 " ++ Bool.show(spork_enforced_at_height_1()))
    IO.print("spork-enforced-before-height " ++ Bool.show(spork_enforced_before_height()))
    IO.print("dp-floor-dropped " ++ Bool.show(dp_floor_dropped()))
    IO.print("dp-step-up-lowers " ++ Bool.show(dp_step_up_lowers()))
    IO.print("dp-step-down-uses-quo " ++ Bool.show(dp_step_down_uses_quo()))
    IO.print("tick-drops-height " ++ Bool.show(tick_drops_height()))

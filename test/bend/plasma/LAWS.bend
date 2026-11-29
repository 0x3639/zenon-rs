import Base
import ../ledger/ledger.bend as L
import ./plasma.bend as P

# The rule: Zenon's plasma, fusion, proof-of-work, and Dynamic Plasma rules
# enforce resource conservation, fusion min/unit/fixed-expiry/per-account caps,
# anti-spam plasma floors on both Submit (pool admission) and Confirm (momentum
# inclusion), pending-pool Tick selection releasing used plasma ONLY for
# confirmed blocks, unsigned PoW target monotonicity (PR #346) with pre-spork
# legacy replay, exact Dynamic Plasma pricing (Euclidean floor step-down) &
# nominal base-plasma attribution, and one-way DynamicPlasmaSpork height gating
# (with height-1 genesis guard and activation delay).

# Readings of the model state and outputs
# ---------------------------------------

def qsr_plus_fused(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      Nat.add(L.Bal.sum(bals), L.Bal.sum(fused))

def block_pow_plasma(+s: P.State, +diff: Nat) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      P.Pow.to_plasma(P.Spork.enforced(spork, height), diff, rate, max_pow_pre, max_p_dp)

def block_total_plasma(+s: P.State, +fused_req: Nat, +diff: Nat) -> Nat:
  Nat.add(fused_req, block_pow_plasma(s, diff))

def max_block_plasma_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      P.Plasma.max_block(P.Spork.enforced(spork, height), max_p_pre, max_p_dp)

def max_diff_dp_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      max_diff_dp

def pow_space_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      space

def max_fused_acc_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      max_fused_acc

def fuse_min_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      fuse_min

def fuse_unit_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      fuse_unit

def max_base_m_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      max_base_m

def admin_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      admin

def delay_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      delay

def fused_of(+s: P.State, +acc: Nat) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      L.Bal.get(acc, fused)

def used_of(+s: P.State, +acc: Nat) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      L.Bal.get(acc, used)

def fusion_price_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, P.Prices{fp, wp, sc}, mf, mp, params}:
      fp

def work_price_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, P.Prices{fp, wp, sc}, mf, mp, params}:
      wp

def scale_of(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, P.Prices{fp, wp, sc}, mf, mp, params}:
      sc

def split_sum(+sp: P.BaseSplit) -> Nat:
  match sp:
    case P.BaseSplit{bf, bp}:
      Nat.add(bf, bp)

def selected_base_sum(+sel: P.Selected) -> Nat:
  match sel:
    case P.Selected{kept, used, mf, mp}:
      Nat.add(mf, mp)

def left_fusions(+c: P.Cancelled, +n: Nat) -> Nat:
  match c:
    case P.NotFound{}:
      n
    case P.Removed{owner, ben, amount, fs}:
      1n+P.Fusions.count(fs)

def not_removed(+c: P.Cancelled) -> Bool:
  match c:
    case P.NotFound{}:
      True{}
    case P.Removed{owner, ben, amount, fs}:
      False{}

def owned_by(+fs: +List<P.Fusion>, +want: Nat, +from: Nat) -> Bool:
  match fs:
    case Nil{}:
      False{}
    case Con{P.Fusion{id, owner, ben, amount, expiry}, t}:
      Bool.pick(Bool, Nat.is_eq(id, want), Nat.is_eq(from, owner), owned_by(t, want, from))

def expired(+fs: +List<P.Fusion>, +want: Nat, +height: Nat) -> Bool:
  match fs:
    case Nil{}:
      False{}
    case Con{P.Fusion{id, owner, ben, amount, expiry}, t}:
      Bool.pick(Bool, Nat.is_eq(id, want), Nat.is_ge(height, expiry), expired(t, want, height))

# Conservation of QSR and fusion plasma (Laws 1-4)
# ------------------------------------------------

# LAW 1. Total QSR (account balances plus locked fusions) is conserved across
# every sequence of actions, valid or invalid.
law qsr_conserved:
  for +as: +List<P.Action>
  for +s: P.State
  {P.total_qsr(P.run(as, s)) == P.total_qsr(s) : Nat}

# LAW 2. Account QSR balances plus cached beneficiary fused plasma is conserved
# across every sequence of actions.
law fusion_plasma_balance_conserved:
  for +as: +List<P.Action>
  for +s: P.State
  {qsr_plus_fused(P.run(as, s)) == qsr_plus_fused(s) : Nat}

# LAW 3. Starting from any consistent state where cached fused plasma equals
# locked QSR in active fusions, every sequence of actions preserves that exact
# equality.
law fused_equals_locked_preserved:
  for +as: +List<P.Action>
  for +s: P.State
  for eq: {P.total_fused(s) == P.total_locked(s) : Nat}
  {P.total_fused(P.run(as, s)) == P.total_locked(P.run(as, s)) : Nat}

# Story parameters (genesis starts at height 1):
#   pow_space=16, half_space=8, max_diff_dp=12, pow_rate=1,
#   max_pow_pre=10, max_plasma_pre=15, max_plasma_dp=20, max_fused_acc=20,
#   fuse_min=2, fuse_unit=2, fuse_expiry=2,
#   max_base_in_mom=20, fused_target=10, pow_target_p=10,
#   max_pct=10, price_denom=2, spork_admin=0, spork_delay=2
def story_params() -> P.Params:
  P.Params{16n, 8n, 12n, 1n, 10n, 15n, 20n, 20n, 2n, 2n, 2n, 20n, 10n, 10n, 10n, 2n, 0n, 2n}

def story_start() -> P.State:
  P.State{[10n, 0n, 0n], [0n, 0n, 0n], Nil{}, Nil{}, Nil{}, 1n, 0n, P.Spork{False{}, 0n}, P.Prices{10n, 10n, 10n}, 0n, 0n, story_params()}

# LAW 4. No plasma amplification on cancel and re-fuse (with fixed expiry = height + fuse_expiry):
# account 0 fuses 6 QSR at height 1 (expiry = 3), advances two momentums (to height 3),
# cancels fusion 0, retries cancelling fusion 0 (refused), and re-fuses 6 QSR (expiry = 5).
law cancel_refuse_no_amplification:
  {P.run([P.Fuse{0n, 1n, 6n}, P.Tick{}, P.Tick{}, P.CancelFuse{0n, 0n}, P.CancelFuse{0n, 0n}, P.Fuse{0n, 1n, 6n}], story_start()) == P.State{[4n, 0n, 0n], [0n, 6n, 0n], Nil{}, [P.Fusion{1n, 0n, 1n, 6n, 5n}], Nil{}, 3n, 2n, P.Spork{False{}, 0n}, P.Prices{10n, 10n, 10n}, 0n, 0n, story_params()} : P.State}

# Fusion admission rules: min amount, unit multiple, per-account cap (M5)
# -----------------------------------------------------------------------

law fuse_below_min_refused:
  for +s: P.State
  for +from: Nat
  for +ben: Nat
  for +amount: Nat
  for small: {Nat.is_lt(amount, fuse_min_of(s)) == True{} : Bool}
  {P.step(s, P.Fuse{from, ben, amount}) == P.Refused{} : P.Out}

law fuse_non_multiple_refused:
  for +s: P.State
  for +from: Nat
  for +ben: Nat
  for +amount: Nat
  for rem: {Nat.is_eq(Nat.mod(amount, fuse_unit_of(s)), 0n) == False{} : Bool}
  {P.step(s, P.Fuse{from, ben, amount}) == P.Refused{} : P.Out}

law over_account_fusion_cap_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fp: Nat
  for +diff: Nat
  for +digest: Nat
  for over: {Nat.is_gt(Nat.add(used_of(s, from), 1n+fp), max_fused_acc_of(s)) == True{} : Bool}
  {P.step(s, P.Submit{from, base, 1n+fp, diff, digest}) == P.Refused{} : P.Out}

# Block plasma admission (Submit) and momentum verification (Confirm)
# -------------------------------------------------------------------

law zero_plasma_block_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +digest: Nat
  {P.step(s, P.Submit{from, base, 0n, 0n, digest}) == P.Refused{} : P.Out}

law zero_base_block_refused:
  for +s: P.State
  for +from: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  {P.step(s, P.Submit{from, 0n, fused_req, diff, digest}) == P.Refused{} : P.Out}

law below_threshold_block_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  for short: {Nat.is_lt(block_total_plasma(s, fused_req, diff), base) == True{} : Bool}
  {P.step(s, P.Submit{from, base, fused_req, diff, digest}) == P.Refused{} : P.Out}

law over_max_block_plasma_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  for over: {Nat.is_gt(block_total_plasma(s, fused_req, diff), max_block_plasma_of(s)) == True{} : Bool}
  {P.step(s, P.Submit{from, base, fused_req, diff, digest}) == P.Refused{} : P.Out}

law unbacked_fusion_plasma_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fp: Nat
  for +diff: Nat
  for +digest: Nat
  for short: {Nat.is_gt(Nat.add(used_of(s, from), 1n+fp), fused_of(s, from)) == True{} : Bool}
  {P.step(s, P.Submit{from, base, 1n+fp, diff, digest}) == P.Refused{} : P.Out}

# Inclusion-side (Confirm) plasma checks (H4 #7)
law confirm_zero_plasma_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +digest: Nat
  {P.step(s, P.Confirm{from, base, 0n, 0n, digest}) == P.Refused{} : P.Out}

law confirm_zero_base_refused:
  for +s: P.State
  for +from: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  {P.step(s, P.Confirm{from, 0n, fused_req, diff, digest}) == P.Refused{} : P.Out}

law confirm_below_threshold_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  for short: {Nat.is_lt(block_total_plasma(s, fused_req, diff), base) == True{} : Bool}
  {P.step(s, P.Confirm{from, base, fused_req, diff, digest}) == P.Refused{} : P.Out}

law confirm_over_max_block_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  for over: {Nat.is_gt(block_total_plasma(s, fused_req, diff), max_block_plasma_of(s)) == True{} : Bool}
  {P.step(s, P.Confirm{from, base, fused_req, diff, digest}) == P.Refused{} : P.Out}

law confirm_unbacked_fusion_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fp: Nat
  for +diff: Nat
  for +digest: Nat
  for short: {Nat.is_gt(Nat.add(used_of(s, from), 1n+fp), fused_of(s, from)) == True{} : Bool}
  {P.step(s, P.Confirm{from, base, 1n+fp, diff, digest}) == P.Refused{} : P.Out}

# MaxBasePlasmaInMomentum bound on both Confirm and Tick selection (H4 #6)
law over_max_base_in_mom_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  for enf: {P.is_spork_enforced(s) == True{} : Bool}
  for over: {Nat.is_gt(Nat.add(Nat.add(P.mom_fused_of(s), P.mom_pow_of(s)), base), max_base_m_of(s)) == True{} : Bool}
  {P.step(s, P.Confirm{from, base, fused_req, diff, digest}) == P.Refused{} : P.Out}

law tick_respects_max_base_in_mom:
  for +ps: +List<P.PendingBlock>
  for +used: +List<Nat>
  for +prices: P.Prices
  for +mf: Nat
  for +mp: Nat
  for +max_base_m: Nat
  for +rate: Nat
  for +max_pow_pre: Nat
  for +max_p_dp: Nat
  for ok: {Nat.is_le(Nat.add(mf, mp), max_base_m) == True{} : Bool}
  {Nat.is_le(selected_base_sum(P.Select.blocks(True{}, ps, used, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)), max_base_m) == True{} : Bool}

# Under Dynamic Plasma, Confirm refuses any block violating the cross-multiplied
# arithmetic price floor inequality.
law dp_underpriced_confirm_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  for enf: {P.is_spork_enforced(s) == True{} : Bool}
  for cheap: {Nat.is_lt(Nat.mul(Nat.add(Nat.mul(fused_req, work_price_of(s)), Nat.mul(block_pow_plasma(s, diff), fusion_price_of(s))), scale_of(s)), Nat.mul(Nat.mul(base, fusion_price_of(s)), work_price_of(s))) == True{} : Bool}
  {P.step(s, P.Confirm{from, base, fused_req, diff, digest}) == P.Refused{} : P.Out}

# State with DynamicPlasmaSpork enforced (height 10 >= 5 > 1), 2x fusion price
# (20/10), 1x work price (10/10), and 10 fused plasma for account 1.
def dp_2x_state() -> P.State:
  P.State{[0n, 0n, 0n], [0n, 10n, 0n], Nil{}, [P.Fusion{0n, 0n, 1n, 10n, 50n}], Nil{}, 10n, 1n, P.Spork{True{}, 5n}, P.Prices{20n, 10n, 10n}, 0n, 0n, story_params()}

law dp_multiplier_refuses_1x:
  {P.step(dp_2x_state(), P.Confirm{1n, 5n, 5n, 0n, 0n}) == P.Refused{} : P.Out}

law submit_admits_underpriced_to_pool:
  {P.step(dp_2x_state(), P.Submit{1n, 5n, 5n, 0n, 0n}) == P.Accepted{P.State{[0n, 0n, 0n], [0n, 10n, 0n], [0n, 5n], [P.Fusion{0n, 0n, 1n, 10n, 50n}], [P.PendingBlock{1n, 5n, 5n, 0n, 0n}], 10n, 1n, P.Spork{True{}, 5n}, P.Prices{20n, 10n, 10n}, 0n, 0n, story_params()}} : P.Out}

law dp_multiplier_accepts_2x_nominal_base:
  {P.step(dp_2x_state(), P.Confirm{1n, 5n, 10n, 0n, 0n}) == P.Accepted{dp_2x_state()} : P.Out}

# Standalone Confirm is stateless: it validates a candidate block without mutating
# pending, used, or momentum base-plasma totals, so Confirm followed by Tick yields
# the exact same post-Tick state (including prices) as Tick alone.
law confirm_is_stateless:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  {P.apply(s, P.Confirm{from, base, fused_req, diff, digest}) == s : P.State}

law confirm_then_tick_same_as_tick:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  {P.run([P.Confirm{from, base, fused_req, diff, digest}, P.Tick{}], s) == P.run([P.Tick{}], s) : P.State}

# Per-address skip in Select.blocks (pillar/content_selector.go:322-335):
# once an address is in skipped, every subsequent pending block from that
# address stays pending without confirming or releasing used plasma.
law select_skipped_account_stays_pending:
  for +enforced: Bool
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +digest: Nat
  for +t: +List<P.PendingBlock>
  for +used: +List<Nat>
  for +skipped: +List<Nat>
  for +prices: P.Prices
  for +mf: Nat
  for +mp: Nat
  for +max_base_m: Nat
  for +rate: Nat
  for +max_pow_pre: Nat
  for +max_p_dp: Nat
  for mem: {P.Addr.mem(from, skipped) == True{} : Bool}
  {P.Select.blocks.go(enforced, Con{P.PendingBlock{from, base, fused_req, diff, digest}, t}, used, skipped, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp) == P.Select.prepend(P.PendingBlock{from, base, fused_req, diff, digest}, P.Select.blocks.go(enforced, t, used, Con{from, skipped}, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)) : P.Selected}

def dp_2x_two_acc() -> P.State:
  P.State{[0n, 0n, 0n], [0n, 15n, 10n], Nil{}, [P.Fusion{0n, 0n, 1n, 15n, 50n}, P.Fusion{1n, 0n, 2n, 10n, 50n}], Nil{}, 10n, 2n, P.Spork{True{}, 5n}, P.Prices{20n, 10n, 10n}, 0n, 0n, story_params()}

# End-to-end per-address skip story: account 1 submits an underpriced block (5 < 10)
# followed by a well-priced block (10 >= 10), and account 2 submits a well-priced
# block (10 >= 10). Tick skips BOTH of account 1's blocks (keeping used[1]=15 and
# both pending), while confirming account 2's block (releasing used[2]->0, fp 20->18).
law tick_skips_descendant_of_skipped_account:
  {P.run([P.Submit{1n, 5n, 5n, 0n, 0n}, P.Submit{1n, 5n, 10n, 0n, 0n}, P.Submit{2n, 5n, 10n, 0n, 0n}, P.Tick{}], dp_2x_two_acc()) == P.State{[0n, 0n, 0n], [0n, 15n, 10n], [0n, 15n, 0n], [P.Fusion{0n, 0n, 1n, 15n, 50n}, P.Fusion{1n, 0n, 2n, 10n, 50n}], [P.PendingBlock{1n, 5n, 5n, 0n, 0n}, P.PendingBlock{1n, 5n, 10n, 0n, 0n}], 11n, 2n, P.Spork{True{}, 5n}, P.Prices{18n, 10n, 10n}, 0n, 0n, story_params()} : P.State}

# H2: Tick keeps unconfirmed underpriced block in pending & retains used[1]=5,
# while lowering fusion_price from 20 to 18 (since 0 < target 10).
law tick_keeps_unconfirmed_used_and_pending:
  {P.run([P.Submit{1n, 5n, 5n, 0n, 0n}, P.Tick{}], dp_2x_state()) == P.State{[0n, 0n, 0n], [0n, 10n, 0n], [0n, 5n], [P.Fusion{0n, 0n, 1n, 10n, 50n}], [P.PendingBlock{1n, 5n, 5n, 0n, 0n}], 11n, 1n, P.Spork{True{}, 5n}, P.Prices{18n, 10n, 10n}, 0n, 0n, story_params()} : P.State}

# H2: Tick confirms a properly priced block, releases used[1] back to 0, clears
# pending, attributes nominal base 5 (lowering fusion_price 20->18), and resets
# mom_fused/mom_pow to 0.
law tick_confirms_priced_and_releases_used:
  {P.run([P.Submit{1n, 5n, 10n, 0n, 0n}, P.Tick{}], dp_2x_state()) == P.State{[0n, 0n, 0n], [0n, 10n, 0n], [0n, 0n], [P.Fusion{0n, 0n, 1n, 10n, 50n}], Nil{}, 11n, 1n, P.Spork{True{}, 5n}, P.Prices{18n, 10n, 10n}, 0n, 0n, story_params()} : P.State}

# H4 #2 & #3: Tick advances prices on congestion (20 -> 22 when mom_fused=15 > 10)
# and always resets mom_fused and mom_pow to 0.
law dp_tick_advances_prices_on_congestion:
  {P.prices_of(P.apply(P.State{[0n, 0n, 0n], [0n, 10n, 0n], Nil{}, Nil{}, Nil{}, 10n, 0n, P.Spork{True{}, 5n}, P.Prices{20n, 10n, 10n}, 15n, 0n, story_params()}, P.Tick{})) == P.Prices{22n, 10n, 10n} : P.Prices}

law tick_resets_momentum_base_totals:
  for +s: P.State
  {Bool.and(Nat.is_eq(P.mom_fused_of(P.apply(s, P.Tick{})), 0n), Nat.is_eq(P.mom_pow_of(P.apply(s, P.Tick{})), 0n)) == True{} : Bool}

# H4 #4: Before DynamicPlasmaSpork is enforced, Tick never alters prices.
law pre_spork_tick_keeps_prices:
  for +s: P.State
  for pre: {P.is_spork_enforced(s) == False{} : Bool}
  {P.prices_of(P.apply(s, P.Tick{})) == P.prices_of(s) : P.Prices}

# Nominal base-plasma attribution conserves base plasma exactly.
law compute_base_plasma_exact:
  for +base: Nat
  for +fused_req: Nat
  for +diff: Nat
  for +pow_p: Nat
  for +pr: P.Prices
  {split_sum(P.Dp.compute_base(base, fused_req, diff, pow_p, pr)) == base : Nat}

# Proof-of-Work target monotonicity (PR #346), legacy replay, and strict/post-spork rules
# ---------------------------------------------------------------------------------------

law pow_target_monotonic:
  for +space: Nat
  for +d1: Nat
  for +d2: Nat
  for le: {Nat.is_le(d1, d2) == True{} : Bool}
  {Nat.is_le(P.Pow.target(space, d1), P.Pow.target(space, d2)) == True{} : Bool}

law pow_target_legacy_inverts_at_half:
  {Bool.and(Nat.is_le(P.Pow.target(16n, 7n), P.Pow.target(16n, 8n)), Bool.and(Nat.is_lt(P.Pow.target_legacy(16n, 8n, 8n), P.Pow.target_legacy(16n, 8n, 7n)), Nat.is_eq(P.Pow.target_legacy(16n, 8n, 15n), 0n))) == True{} : Bool}

# H4 #1: Pre-spork Confirm uses Pow.target_legacy (accepts diff=8, digest=5 where
# legacy target=2 <= 5 while unsigned target=14 > 5).
law pre_spork_confirm_uses_legacy_target:
  {P.step(story_start(), P.Confirm{1n, 5n, 0n, 8n, 5n}) == P.Accepted{story_start()} : P.Out}

law strict_submit_pow_cap_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +dp: Nat
  for +digest: Nat
  for over: {Nat.is_gt(1n+dp, max_diff_dp_of(s)) == True{} : Bool}
  {P.step(s, P.Submit{from, base, fused_req, 1n+dp, digest}) == P.Refused{} : P.Out}

law post_spork_pow_cap_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +dp: Nat
  for +digest: Nat
  for enf: {P.is_spork_enforced(s) == True{} : Bool}
  for over: {Nat.is_gt(1n+dp, max_diff_dp_of(s)) == True{} : Bool}
  {P.step(s, P.Confirm{from, base, fused_req, 1n+dp, digest}) == P.Refused{} : P.Out}

law post_spork_bad_nonce_refused:
  for +s: P.State
  for +from: Nat
  for +base: Nat
  for +fused_req: Nat
  for +dp: Nat
  for +digest: Nat
  for enf: {P.is_spork_enforced(s) == True{} : Bool}
  for low: {Nat.is_lt(digest, P.Pow.target(pow_space_of(s), 1n+dp)) == True{} : Bool}
  {P.step(s, P.Confirm{from, base, fused_req, 1n+dp, digest}) == P.Refused{} : P.Out}

# Spork height gating, genesis height-1 guard, delay, irreversibility, monotonicity
# ---------------------------------------------------------------------------------

law height_monotonic:
  for +as: +List<P.Action>
  for +s: P.State
  {Nat.is_ge(P.height_of(P.run(as, s)), P.height_of(s)) == True{} : Bool}

law spork_activation_irreversible:
  for +as: +List<P.Action>
  for +s: P.State
  for +eh: Nat
  for act: {P.spork_of(s) == P.Spork{True{}, eh} : P.Spork}
  {P.spork_of(P.run(as, s)) == P.Spork{True{}, eh} : P.Spork}

law spork_enforcement_irreversible:
  for +as: +List<P.Action>
  for +s: P.State
  for enf: {P.is_spork_enforced(s) == True{} : Bool}
  {P.is_spork_enforced(P.run(as, s)) == True{} : Bool}

law spork_inactive_not_enforced:
  for +eh: Nat
  for +height: Nat
  {P.Spork.enforced(P.Spork{False{}, eh}, height) == False{} : Bool}

law spork_not_enforced_at_genesis:
  for +sp: P.Spork
  {P.Spork.enforced(sp, 1n) == False{} : Bool}

law spork_not_enforced_before_height:
  for +active: Bool
  for +eh: Nat
  for +height: Nat
  for early: {Nat.is_lt(height, eh) == True{} : Bool}
  {P.Spork.enforced(P.Spork{active, eh}, height) == False{} : Bool}

law spork_activate_only_by_admin:
  for +s: P.State
  for +caller: Nat
  for unauth: {Nat.is_eq(caller, admin_of(s)) == False{} : Bool}
  {P.step(s, P.ActivateSpork{caller}) == P.Refused{} : P.Out}

law spork_activate_once:
  for +s: P.State
  for +eh: Nat
  for +caller: Nat
  for act: {P.spork_of(s) == P.Spork{True{}, eh} : P.Spork}
  {P.step(s, P.ActivateSpork{caller}) == P.Refused{} : P.Out}

# H4 #5: Activating an inactive spork as admin sets enforce_height = height + spork_delay.
law spork_activate_sets_delay:
  for +s: P.State
  for +eh: Nat
  for inact: {P.spork_of(s) == P.Spork{False{}, eh} : P.Spork}
  {P.spork_of(P.apply(s, P.ActivateSpork{admin_of(s)})) == P.Spork{True{}, Nat.add(P.height_of(s), delay_of(s))} : P.Spork}

# Dynamic Plasma price update bounds & Euclidean floor precision (H4 #8)
# ----------------------------------------------------------------------

law dp_price_floor_held:
  for +cur: Nat
  for +used: Nat
  for +target: Nat
  for +scale: Nat
  for +pct: Nat
  for +denom: Nat
  for ok_cur: {Nat.is_ge(cur, scale) == True{} : Bool}
  {Nat.is_ge(P.Dp.next_price(cur, used, target, scale, pct, denom), scale) == True{} : Bool}

law dp_congestion_never_lowers_price:
  for +cur: Nat
  for +used: Nat
  for +target: Nat
  for +scale: Nat
  for +pct: Nat
  for +denom: Nat
  for high: {Nat.is_gt(used, target) == True{} : Bool}
  {Nat.is_ge(P.Dp.next_price(cur, used, target, scale, pct, denom), cur) == True{} : Bool}

# H4 #8: Exact under-target price decrease distinguishing Euclidean big.Int.Div
# (-2 / 20 = -1 -> 19) from truncated big.Int.Quo (-2 / 20 = 0 -> 20).
law dp_step_down_euclidean_exact:
  {P.Dp.next_price(20n, 9n, 10n, 10n, 50n, 20n) == 19n : Nat}

# Fusion cancel authorization, expiry, and entry removal
# ------------------------------------------------------

law cancel_takes_the_entry:
  for +fs: +List<P.Fusion>
  for +want: Nat
  for +from: Nat
  for +height: Nat
  {left_fusions(P.Fusions.cancel(fs, want, from, height), P.Fusions.count(fs)) == P.Fusions.count(fs) : Nat}

law cancel_only_by_owner:
  for +fs: +List<P.Fusion>
  for +want: Nat
  for +from: Nat
  for +height: Nat
  {Bool.or(owned_by(fs, want, from), not_removed(P.Fusions.cancel(fs, want, from, height))) == True{} : Bool}

law cancel_only_when_expired:
  for +fs: +List<P.Fusion>
  for +want: Nat
  for +from: Nat
  for +height: Nat
  {Bool.or(expired(fs, want, height), not_removed(P.Fusions.cancel(fs, want, from, height))) == True{} : Bool}

import Base
import ../ledger/ledger.bend as L

# A model of Zenon's plasma, fusion, proof-of-work, and Dynamic Plasma rules
# (vm/plasma.go, vm/vm.go, vm/embedded/implementation/plasma.go,
# vm/embedded/implementation/spork.go, chain/cache/spork.go,
# dp/dp.go, pow/pow.go, verifier/account_block.go, verifier/momentum.go,
# pillar/worker_momentum.go, pillar/content_selector.go).
#
#   node                                                model
#   ----                                                -----
#   plasma.FuseMethod                                   Fuse
#   plasma.CancelFuseMethod                             CancelFuse
#   spork.ActivateSporkMethod                           ActivateSpork
#   vm.enoughPlasma + verifier.AccountBlock (strictPoW) Submit
#   verifier.AccountBlockInMomentum +
#     verifier.Momentum (dp.ValidPrice,
#     dp.ComputeBasePlasma, MaxBasePlasmaInMomentum)    Confirm
#   worker_momentum + content_selector +
#     dp.NextFusionPrice / NextWorkPrice +
#     vm.AvailablePlasma uncommitted release            Tick
#   pow.getTargetByDifficulty (PR #346 unsigned)        Pow.target
#   pow.getTargetByDifficultyLegacy (pre-spork)         Pow.target_legacy
#   cacheStore.IsSporkActive (height != 1 guard)        Spork.enforced
#
# Key parity details matched against go-zenon/dev:
#   - Fuse enforces amount >= fuse_min, amount > 0, amount % fuse_unit == 0
#     (implementation/plasma.go:46-54), and fixes expiry = height + fuse_expiry
#     (implementation/plasma.go:82) rather than letting callers pick expiry.
#   - Usable fused plasma per account is capped at max_fused_acc
#     (vm/plasma.go:64,97,126) while FusedAmount tracks uncapped QSR locked.
#   - Submit models pool admission (strictPoW=True, NO dp.ValidPrice), locks
#     used[from] += fused_req, and enqueues the block into pending.
#   - Tick models momentum closing: selects pending blocks passing dp.ValidPrice
#     and MaxBasePlasmaInMomentum (skipping all later pending blocks from any
#     address once an earlier block from that address is skipped, per
#     pillar/content_selector.go:325-335), attributes nominal base plasma via
#     dp.ComputeBasePlasma, releases used[from] ONLY for confirmed/included
#     blocks (vm/plasma.go:76-101), advances prices post-spork, increments
#     height, and resets momentum base-plasma accumulators to 0.
#   - Confirm models standalone in-momentum verification (strictPoW=False
#     preserving pre-spork legacy PoW target replay, plus post-spork
#     dp.ValidPrice and MaxBasePlasmaInMomentum) without mutating pending,
#     used, or momentum base-plasma totals; Tick is the sole momentum-building
#     and pricing transition.
#   - Spork.enforced is always False at height <= 1 (chain/cache/spork.go:19).
#   - Dp.next_price implements exact Go nextResourcePrice: returns cur unchanged
#     at used == target, divides by target then price_denom (with Euclidean floor
#     rounding toward -infinity via div_ceil on step_down), clamps to
#     [floor(cur*(100-pct)/100), floor(cur*(100+pct)/100)], then applies the
#     MinResourcePrice (scale) floor last.

# One active fusion lock: owner locks QSR amount to grant plasma to
# beneficiary until expiry (= creation height + fuse_expiry).
type Fusion is Data:
  Fusion{id: Nat, owner: Nat, beneficiary: Nat, amount: Nat, expiry: Nat}

# One submitted uncommitted account block waiting in the pool for momentum inclusion.
type PendingBlock is Data:
  PendingBlock{from: Nat, base: Nat, fused_req: Nat, diff: Nat, digest: Nat}

# One-way protocol upgrade switch (DynamicPlasmaSpork).
# Once active is True, enforcement begins at height >= enforce_height (and height > 1).
type Spork is Data:
  Spork{active: Bool, enforce_height: Nat}

# Dynamic Plasma pricing state: fusion_price and work_price are in units of
# scale (PriceScaleFactor = MinResourcePrice).
type Prices is Data:
  Prices{fusion_price: Nat, work_price: Nat, scale: Nat}

# Nominal base plasma split returned by Dp.compute_base (dp/dp.go:157-187).
type BaseSplit is Data:
  BaseSplit{fused_base: Nat, pow_base: Nat}

# Result of selecting pending blocks during Tick (content_selector.go).
type Selected is Data:
  Selected{kept: +List<PendingBlock>, used: +List<Nat>, mom_fused: Nat, mom_pow: Nat}

# Chain/protocol plasma parameters.
#   pow_space       target space M (2^64 on-chain; smaller in traces/tests)
#   half_space      M / 2 (2^63 on-chain, the signed-wrap threshold)
#   max_diff_dp     unified strict/post-spork difficulty cap (dp.MaxDifficultyForAccountBlock)
#   pow_rate        difficulty per unit of PoW plasma (constants.PoWDifficultyPerPlasma)
#   max_pow_pre     pre-spork PoW plasma cap (constants.MaxPoWPlasmaForAccountBlock)
#   max_plasma_pre  pre-spork total block plasma cap (constants.MaxPlasmaForAccountBlock)
#   max_plasma_dp   post-spork PoW & total block plasma cap (dp.MaxPoWPlasmaForAccountBlock)
#   max_fused_acc   per-account fusion plasma cap (MaxFusionPlasmaForAccount)
#   fuse_min        minimum QSR amount to fuse (constants.FuseMinAmount)
#   fuse_unit       fusion unit multiple (constants.CostPerFusionUnit)
#   fuse_expiry     fixed fusion lock duration in momentums (constants.FuseExpiration)
#   max_base_in_mom MaxBasePlasmaInMomentum
#   fused_target    FusedPlasmaTarget
#   pow_target_p    PowPlasmaTarget
#   max_pct         MaxPriceChangePercent (e.g. 10)
#   price_denom     PriceChangeDenominator (e.g. 20)
#   spork_admin     authorized account for ActivateSpork
#   spork_delay     activation delay in momentums (constants.SporkMinHeightDelay)
type Params is Data:
  Params{pow_space: Nat, half_space: Nat, max_diff_dp: Nat, pow_rate: Nat, max_pow_pre: Nat, max_plasma_pre: Nat, max_plasma_dp: Nat, max_fused_acc: Nat, fuse_min: Nat, fuse_unit: Nat, fuse_expiry: Nat, max_base_in_mom: Nat, fused_target: Nat, pow_target_p: Nat, max_pct: Nat, price_denom: Nat, spork_admin: Nat, spork_delay: Nat}

# Operations against the plasma state.
type Action is Data:
  Fuse{from: Nat, beneficiary: Nat, amount: Nat}
  CancelFuse{from: Nat, id: Nat}
  Submit{from: Nat, base: Nat, fused_req: Nat, diff: Nat, digest: Nat}
  Confirm{from: Nat, base: Nat, fused_req: Nat, diff: Nat, digest: Nat}
  ActivateSpork{caller: Nat}
  Tick{}

# Full plasma-subsystem state.
type State is Data:
  State{bals: +List<Nat>, fused: +List<Nat>, used: +List<Nat>, fusions: +List<Fusion>, pending: +List<PendingBlock>, height: Nat, next: Nat, spork: Spork, prices: Prices, mom_fused: Nat, mom_pow: Nat, params: Params}

# The answer to an action: refused, or the state afterwards.
type Out is Data:
  Refused{}
  Accepted{state: State}

# Answer to looking up and cancelling a fusion entry.
type Cancelled is Data:
  NotFound{}
  Removed{owner: Nat, beneficiary: Nat, amount: Nat, fusions: +List<Fusion>}

# Balance release & pending-list helpers
# --------------------------------------

# Release uncommitted used plasma for account a (saturating subtraction).
def Bal.release(+a: Nat, +bs: +List<Nat>, +amt: Nat) -> +List<Nat>:
  match a bs:
    case _ Nil{}:
      Nil{}
    case 0n Con{h, t}:
      Con{Nat.sub(h, amt), t}
    case 1n+ap Con{h, t}:
      Con{h, Bal.release(ap, t, amt)}

# Append a block at the tail of pending (FIFO order).
def Pending.snoc(+ps: +List<PendingBlock>, +b: PendingBlock) -> +List<PendingBlock>:
  match ps:
    case Nil{}:
      [b]
    case Con{h, t}:
      Con{h, Pending.snoc(t, b)}

def Pending.count(+ps: +List<PendingBlock>) -> Nat:
  match ps:
    case Nil{}:
      0n
    case Con{h, t}:
      1n+Pending.count(t)

# Spork helpers (chain/cache/spork.go, vm/embedded/implementation/spork.go)
# -----------------------------------------------------------------------

# Height 1 (genesis) never enforces any spork (chain/cache/spork.go:19);
# on canonical heights >= 1, height != 1 is equivalent to height > 1.
def Spork.enforced(+sp: Spork, +height: Nat) -> Bool:
  match sp:
    case Spork{active, eh}:
      Bool.and(Nat.is_gt(height, 1n), Bool.and(active, Nat.is_ge(height, eh)))

def Spork.activate.go(+ok: Bool, +height: Nat, +delay: Nat) -> Maybe<&2, Spork>:
  match ok:
    case False{}:
      None{}
    case True{}:
      Some{Spork{True{}, Nat.add(height, delay)}}

def Spork.activate(+sp: Spork, +caller: Nat, +admin: Nat, +height: Nat, +delay: Nat) -> Maybe<&2, Spork>:
  match sp:
    case Spork{active, eh}:
      Spork.activate.go(Bool.and(Nat.is_eq(caller, admin), Bool.not(active)), height, delay)

# Proof-of-Work target & plasma conversion (pow/pow.go, PR #346)
# --------------------------------------------------------------

# Unsigned PoW target: 0 when diff == 0, else space - floor(space / diff).
# Monotonically non-decreasing in diff over all natural numbers.
def Pow.target(+space: Nat, +diff: Nat) -> Nat:
  match diff:
    case 0n:
      0n
    case 1n+dp:
      Nat.sub(space, Nat.div(space, 1n+dp))

# Legacy v0.0.10-alphanet target (int64 wrap at diff >= half_space):
#   diff == 0            -> 0
#   0 < diff < half      -> space - floor(space / diff)
#   half <= diff < space -> floor(space / (space - diff)) mod space
#   diff >= space        -> 0
def Pow.target_legacy.hi(+below_space: Bool, +space: Nat, +diff: Nat) -> Nat:
  match below_space:
    case False{}:
      0n
    case True{}:
      Nat.mod(Nat.div(space, Nat.sub(space, diff)), space)

def Pow.target_legacy.go(+below_half: Bool, +space: Nat, +diff: Nat) -> Nat:
  match below_half:
    case True{}:
      Pow.target(space, diff)
    case False{}:
      Pow.target_legacy.hi(Nat.is_lt(diff, space), space, diff)

def Pow.target_legacy(+space: Nat, +half: Nat, +diff: Nat) -> Nat:
  match diff:
    case 0n:
      0n
    case 1n+dp:
      Pow.target_legacy.go(Nat.is_lt(1n+dp, half), space, 1n+dp)

# Difficulty to PoW plasma conversion: capped at max_pow_pre pre-spork and
# max_plasma_dp post-spork (vm.DifficultyToPlasma vs dp.DifficultyToPlasma).
def Pow.to_plasma(+enforced: Bool, +diff: Nat, +rate: Nat, +max_pow_pre: Nat, +max_plasma_dp: Nat) -> Nat:
  Nat.min(Nat.div(diff, rate), Bool.pick(Nat, enforced, max_plasma_dp, max_pow_pre))

# Active total block plasma cap (vm/vm.go:112-118).
def Plasma.max_block(+enforced: Bool, +max_plasma_pre: Nat, +max_plasma_dp: Nat) -> Nat:
  Bool.pick(Nat, enforced, max_plasma_dp, max_plasma_pre)

# Check PoW validity (verifier/account_block.go:331-354, 614-637):
#   - diff == 0: always passes
#   - strict_pow == True (Submit) OR enforced == True (post-spork Confirm):
#       diff <= max_diff_dp AND digest >= Pow.target(space, diff)
#   - strict_pow == False AND enforced == False (pre-spork Confirm replay):
#       digest >= Pow.target_legacy(space, half, diff)
def Pow.valid.nonzero(+strict_or_enforced: Bool, +space: Nat, +half: Nat, +max_diff_dp: Nat, +diff: Nat, +digest: Nat) -> Bool:
  match strict_or_enforced:
    case True{}:
      Bool.and(Nat.is_le(diff, max_diff_dp), Nat.is_ge(digest, Pow.target(space, diff)))
    case False{}:
      Nat.is_ge(digest, Pow.target_legacy(space, half, diff))

def Pow.valid(+strict_pow: Bool, +enforced: Bool, +space: Nat, +half: Nat, +max_diff_dp: Nat, +diff: Nat, +digest: Nat) -> Bool:
  match diff:
    case 0n:
      True{}
    case 1n+dp:
      Pow.valid.nonzero(Bool.or(strict_pow, enforced), space, half, max_diff_dp, 1n+dp, digest)

# Dynamic Plasma pricing & nominal base plasma attribution (dp/dp.go)
# -------------------------------------------------------------------

# Ceiling integer division over Nat: ceil(x / d), returning 0 when d == 0.
# For positive x, d: floor(-x / d) == -div_ceil(x, d), matching Go big.Int.Div
# (Euclidean floor division) on negative dividends in dp/dp.go:126-127.
def Nat.div_ceil(+x: Nat, +d: Nat) -> Nat:
  match d:
    case 0n:
      0n
    case 1n+dp:
      Nat.div(Nat.add(x, dp), 1n+dp)

# Cross-multiplied Dynamic Plasma price floor check (dp/dp.go:197-221):
#   (fused_req * work_price + pow_plasma * fusion_price) * scale
#     >= base * fusion_price * work_price
def Dp.valid_price(+enforced: Bool, +base: Nat, +fused_req: Nat, +pow_plasma: Nat, +pr: Prices) -> Bool:
  match enforced pr:
    case False{} Prices{fp, wp, sc}:
      True{}
    case True{} Prices{fp, wp, sc}:
      Nat.is_ge(Nat.mul(Nat.add(Nat.mul(fused_req, wp), Nat.mul(pow_plasma, fp)), sc), Nat.mul(Nat.mul(base, fp), wp))

# Nominal base plasma attribution (dp/dp.go:157-187):
#   diff == 0       -> (base, 0)
#   fused_req == 0  -> (0, base)
#   mixed           -> f = fused_req * work_price, p = pow_p * fusion_price,
#                      fused_base = floor(f * base / (f + p)), pow_base = base - fused_base
def Dp.compute_base.mix.go(+sum: Nat, +base: Nat, +f: Nat) -> BaseSplit:
  match sum:
    case 0n:
      BaseSplit{0n, base}
    case 1n+sum_p:
      +bf = Nat.div(Nat.mul(f, base), 1n+sum_p)
      BaseSplit{bf, Nat.sub(base, bf)}

def Dp.compute_base.mix(+base: Nat, +f: Nat, +p: Nat) -> BaseSplit:
  Dp.compute_base.mix.go(Nat.add(f, p), base, f)

def Dp.compute_base.fused(+base: Nat, +fused_req: Nat, +pow_p: Nat, +pr: Prices) -> BaseSplit:
  match fused_req pr:
    case 0n Prices{fp, wp, sc}:
      BaseSplit{0n, base}
    case 1n+frp Prices{fp, wp, sc}:
      Dp.compute_base.mix(base, Nat.mul(1n+frp, wp), Nat.mul(pow_p, fp))

def Dp.compute_base(+base: Nat, +fused_req: Nat, +diff: Nat, +pow_p: Nat, +pr: Prices) -> BaseSplit:
  match diff:
    case 0n:
      BaseSplit{base, 0n}
    case 1n+dp:
      Dp.compute_base.fused(base, fused_req, pow_p, pr)

# Per-momentum price adjustment (dp/dp.go:108-153):
#   - used == target: unchanged (returns cur directly)
#   - used > target:  delta = floor(floor(cur * (used - target) / target) / denom),
#                     clamped <= floor(cur * (100 + pct) / 100), floored >= scale
#   - used < target:  delta = ceil(ceil(cur * (target - used) / target) / denom),
#                     clamped >= floor(cur * (100 - pct) / 100), floored >= scale
def Dp.step_up(+cur: Nat, +used: Nat, +target: Nat, +scale: Nat, +pct: Nat, +denom: Nat) -> Nat:
  +delta = Nat.div(Nat.div(Nat.mul(cur, Nat.sub(used, target)), target), denom)
  +max_next = Nat.div(Nat.mul(cur, Nat.add(100n, pct)), 100n)
  Nat.max(scale, Nat.min(Nat.add(cur, delta), max_next))

def Dp.step_down(+cur: Nat, +used: Nat, +target: Nat, +scale: Nat, +pct: Nat, +denom: Nat) -> Nat:
  +delta = Nat.div_ceil(Nat.div_ceil(Nat.mul(cur, Nat.sub(target, used)), target), denom)
  +min_next = Nat.div(Nat.mul(cur, Nat.sub(100n, pct)), 100n)
  Nat.max(scale, Nat.max(Nat.sub(cur, delta), min_next))

def Dp.next_price.cmp(+c: Cmp, +cur: Nat, +used: Nat, +target: Nat, +scale: Nat, +pct: Nat, +denom: Nat) -> Nat:
  match c:
    case EQ{}:
      cur
    case GT{}:
      Dp.step_up(cur, used, target, scale, pct, denom)
    case LT{}:
      Dp.step_down(cur, used, target, scale, pct, denom)

def Dp.next_price(+cur: Nat, +used: Nat, +target: Nat, +scale: Nat, +pct: Nat, +denom: Nat) -> Nat:
  Dp.next_price.cmp(Nat.cmp(used, target), cur, used, target, scale, pct, denom)

def Dp.advance_prices(+enforced: Bool, +pr: Prices, +mom_fused: Nat, +mom_pow: Nat, +ft: Nat, +pt: Nat, +pct: Nat, +denom: Nat) -> Prices:
  match enforced pr:
    case False{} Prices{fp, wp, sc}:
      Prices{fp, wp, sc}
    case True{} Prices{fp, wp, sc}:
      Prices{Dp.next_price(fp, mom_fused, ft, sc, pct, denom), Dp.next_price(wp, mom_pow, pt, sc, pct, denom), sc}

# Pending block selection during Tick (worker_momentum.go + content_selector.go)
# ------------------------------------------------------------------------------

def Addr.mem(+a: Nat, +xs: +List<Nat>) -> Bool:
  match xs:
    case Nil{}:
      False{}
    case Con{h, t}:
      Bool.or(Nat.is_eq(a, h), Addr.mem(a, t))

def Select.prepend(+b: PendingBlock, +res: Selected) -> Selected:
  match res:
    case Selected{kept, used, mf, mp}:
      Selected{Con{b, kept}, used, mf, mp}

def Select.take(+b: PendingBlock, +split: BaseSplit, +used: +List<Nat>, +skipped: +List<Nat>, +mf: Nat, +mp: Nat, go: +List<Nat> -> +List<Nat> -> Nat -> Nat -> Selected) -> Selected:
  match b split:
    case PendingBlock{from, base, fused_req, diff, digest} BaseSplit{bf, bp}:
      go(Bal.release(from, used, fused_req), skipped, Nat.add(mf, bf), Nat.add(mp, bp))

def Select.skip_blk(+b: PendingBlock, +used: +List<Nat>, +skipped: +List<Nat>, +mf: Nat, +mp: Nat, go: +List<Nat> -> +List<Nat> -> Nat -> Nat -> Selected) -> Selected:
  match b:
    case PendingBlock{from, base, fused_req, diff, digest}:
      Select.prepend(PendingBlock{from, base, fused_req, diff, digest}, go(used, Con{from, skipped}, mf, mp))

def Select.one(+take: Bool, +b: PendingBlock, +split: BaseSplit, +used: +List<Nat>, +skipped: +List<Nat>, +mf: Nat, +mp: Nat, go: +List<Nat> -> +List<Nat> -> Nat -> Nat -> Selected) -> Selected:
  match take:
    case False{}:
      Select.skip_blk(b, used, skipped, mf, mp, go)
    case True{}:
      Select.take(b, split, used, skipped, mf, mp, go)

# Select pending blocks in FIFO order (pillar/content_selector.go:322-335):
#   - Pre-spork: all pending blocks confirm and release their used plasma.
#   - Post-spork: only blocks from a non-skipped address passing Dp.valid_price
#     AND fitting in MaxBasePlasmaInMomentum confirm, attribute Dp.compute_base,
#     and release used[from]. Once any block from address `from` is skipped,
#     every subsequent pending block from `from` is also skipped so no per-account
#     height gap can form; unselected blocks stay in pending with used[from] retained.
def Select.blocks.go(+enforced: Bool, +ps: +List<PendingBlock>, +used: +List<Nat>, +skipped: +List<Nat>, +prices: Prices, +mf: Nat, +mp: Nat, +max_base_m: Nat, +rate: Nat, +max_pow_pre: Nat, +max_p_dp: Nat) -> Selected:
  match ps:
    case Nil{}:
      Selected{Nil{}, used, mf, mp}
    case Con{PendingBlock{from, base, fused_req, diff, digest}, t}:
      +blk = {PendingBlock{from, base, fused_req, diff, digest} : PendingBlock}
      +pow_p = Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +not_skipped = Bool.not(Addr.mem(from, skipped))
      +ok_price = Dp.valid_price(enforced, base, fused_req, pow_p, prices)
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
      +take = Bool.and(not_skipped, Bool.and(ok_price, ok_mom))
      +split = Dp.compute_base(base, fused_req, diff, pow_p, prices)
      Select.one(take, blk, split, used, skipped, mf, mp, u => sk => f => p => Select.blocks.go(enforced, t, u, sk, prices, f, p, max_base_m, rate, max_pow_pre, max_p_dp))

def Select.blocks(+enforced: Bool, +ps: +List<PendingBlock>, +used: +List<Nat>, +prices: Prices, +mf: Nat, +mp: Nat, +max_base_m: Nat, +rate: Nat, +max_pow_pre: Nat, +max_p_dp: Nat) -> Selected:
  Select.blocks.go(enforced, ps, used, Nil{}, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)

# Fusion lock entries & validation (implementation/plasma.go)
# -----------------------------------------------------------

def Fuse.amount_ok(+amount: Nat, +fuse_min: Nat, +fuse_unit: Nat) -> Bool:
  Bool.and(Nat.is_gt(amount, 0n), Bool.and(Nat.is_ge(amount, fuse_min), Bool.and(Nat.is_gt(fuse_unit, 0n), Nat.is_eq(Nat.mod(amount, fuse_unit), 0n))))

def Fusions.held(+fs: +List<Fusion>) -> Nat:
  match fs:
    case Nil{}:
      0n
    case Con{Fusion{id, owner, ben, amount, expiry}, t}:
      Nat.add(Fusions.held(t), amount)

def Fusions.count(+fs: +List<Fusion>) -> Nat:
  match fs:
    case Nil{}:
      0n
    case Con{f, t}:
      1n+Fusions.count(t)

def Fusions.pick(+hit: Bool, +here: Cancelled, +rest: Cancelled) -> Cancelled:
  match hit:
    case True{}:
      here
    case False{}:
      rest

def Fusions.skip(+f: Fusion, +c: Cancelled) -> Cancelled:
  match c:
    case NotFound{}:
      NotFound{}
    case Removed{owner, ben, amount, fs}:
      Removed{owner, ben, amount, Con{f, fs}}

def Fusions.here(+ok: Bool, +owner: Nat, +ben: Nat, +amount: Nat, +t: +List<Fusion>) -> Cancelled:
  match ok:
    case False{}:
      NotFound{}
    case True{}:
      Removed{owner, ben, amount, t}

def Fusions.may_cancel(+from: Nat, +owner: Nat, +height: Nat, +expiry: Nat) -> Bool:
  Bool.and(Nat.is_eq(from, owner), Nat.is_ge(height, expiry))

def Fusions.cancel(+fs: +List<Fusion>, +want: Nat, +from: Nat, +height: Nat) -> Cancelled:
  match fs:
    case Nil{}:
      NotFound{}
    case Con{Fusion{id, owner, ben, amount, expiry}, t}:
      Fusions.pick(Nat.is_eq(id, want), Fusions.here(Fusions.may_cancel(from, owner, height, expiry), owner, ben, amount, t), Fusions.skip(Fusion{id, owner, ben, amount, expiry}, Fusions.cancel(t, want, from, height)))

# State transitions
# -----------------

def Step.fuse.pay(+m: Maybe<&2, +List<Nat>>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<Fusion>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat) -> Out:
  match m:
    case None{}:
      Refused{}
    case Some{bals}:
      Accepted{State{bals, L.Bal.credit(ben, fused, amount), used, Con{Fusion{next, from, ben, amount, expiry}, fusions}, pending, height, 1n+next, spork, prices, mf, mp, params}}

def Step.fuse(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<Fusion>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat) -> Out:
  match ok:
    case False{}:
      Refused{}
    case True{}:
      Step.fuse.pay(L.Bal.debit(from, bals, amount), fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry)

def Step.cancel.debit(+m: Maybe<&2, +List<Nat>>, +bals: +List<Nat>, +used: +List<Nat>, +fs: +List<Fusion>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params, +owner: Nat, +amount: Nat) -> Out:
  match m:
    case None{}:
      Refused{}
    case Some{fused}:
      Accepted{State{L.Bal.credit(owner, bals, amount), fused, used, fs, pending, height, next, spork, prices, mf, mp, params}}

def Step.cancel(+c: Cancelled, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params) -> Out:
  match c:
    case NotFound{}:
      Refused{}
    case Removed{owner, ben, amount, fs}:
      Step.cancel.debit(L.Bal.debit(ben, fused, amount), bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount)

# Fusion plasma availability check with per-account fusion cap (vm/plasma.go:64,97,126).
def Step.fusion_ok(+fused_req: Nat, +have: Nat, +spent: Nat, +max_fused_acc: Nat) -> Bool:
  match fused_req:
    case 0n:
      True{}
    case 1n+fp:
      Nat.is_le(Nat.add(spent, 1n+fp), Nat.min(have, max_fused_acc))

# Pool admission (Submit): vm.enoughPlasma + strictPoW=True, NO dp.ValidPrice.
# Locks used[from] += fused_req and enqueues block into pending.
def Step.submit.go(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<Fusion>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat) -> Out:
  match ok:
    case False{}:
      Refused{}
    case True{}:
      Accepted{State{bals, fused, L.Bal.credit(from, used, fused_req), fusions, Pending.snoc(pending, PendingBlock{from, base, fused_req, diff, digest}), height, next, spork, prices, mf, mp, params}}

def Step.submit(+bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<Fusion>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat) -> Out:
  match params:
    case Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}:
      +enforced = Spork.enforced(spork, height)
      +pow_p = Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok_base = Nat.is_gt(base, 0n)
      +ok_fused = Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc)
      +ok_pow = Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest)
      +ok_cap = Nat.is_le(total_p, max_p)
      +ok_enough = Nat.is_ge(total_p, base)
      +ok = Bool.and(ok_base, Bool.and(ok_fused, Bool.and(ok_pow, Bool.and(ok_cap, ok_enough))))
      Step.submit.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, fused_req, diff, digest)

# Standalone in-momentum verification (Confirm): AccountBlockInMomentum
# (strictPoW=False) + verifier/momentum.go (dp.ValidPrice, MaxBasePlasmaInMomentum).
# Validates against the current frontier without mutating pending, used, or
# momentum base-plasma totals; Tick is the sole momentum-building transition.
def Step.confirm.go(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<Fusion>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params) -> Out:
  match ok:
    case False{}:
      Refused{}
    case True{}:
      Accepted{State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}}

def Step.confirm(+bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<Fusion>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat) -> Out:
  match params:
    case Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}:
      +enforced = Spork.enforced(spork, height)
      +pow_p = Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok_base = Nat.is_gt(base, 0n)
      +ok_fused = Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc)
      +ok_pow = Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest)
      +ok_cap = Nat.is_le(total_p, max_p)
      +ok_enough = Nat.is_ge(total_p, base)
      +ok_price = Dp.valid_price(enforced, base, fused_req, pow_p, prices)
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
      +ok = Bool.and(ok_base, Bool.and(ok_fused, Bool.and(ok_pow, Bool.and(ok_cap, Bool.and(ok_enough, Bool.and(ok_price, ok_mom))))))
      Step.confirm.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay})

def Step.activate(+m: Maybe<&2, Spork>, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<Fusion>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params) -> Out:
  match m:
    case None{}:
      Refused{}
    case Some{sp}:
      Accepted{State{bals, fused, used, fusions, pending, height, next, sp, prices, mf, mp, params}}

def Step.tick.finish(+sel: Selected, +enforced: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +fusions: +List<Fusion>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +params: Params, +ft: Nat, +pt: Nat, +pct: Nat, +denom: Nat) -> Out:
  match sel:
    case Selected{kept, used1, mf1, mp1}:
      +next_prices = Dp.advance_prices(enforced, prices, mf1, mp1, ft, pt, pct, denom)
      Accepted{State{bals, fused, used1, fusions, kept, 1n+height, next, spork, next_prices, 0n, 0n, params}}

def Step.tick(+bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<Fusion>, +pending: +List<PendingBlock>, +height: Nat, +next: Nat, +spork: Spork, +prices: Prices, +mf: Nat, +mp: Nat, +params: Params) -> Out:
  match params:
    case Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}:
      +enforced = Spork.enforced(spork, height)
      +sel = Select.blocks(enforced, pending, used, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)
      Step.tick.finish(sel, enforced, bals, fused, fusions, height, next, spork, prices, Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ft, pt, pct, denom)

def step(+s: State, +a: Action) -> Out:
  match s a:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} Fuse{from, ben, amount}:
      Step.fuse(Fuse.amount_ok(amount, fuse_min, fuse_unit), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, ben, amount, Nat.add(height, fuse_expiry))
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} CancelFuse{from, id}:
      Step.cancel(Fusions.cancel(fusions, id, from, height), bals, fused, used, pending, height, next, spork, prices, mf, mp, params)
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} Submit{from, base, fused_req, diff, digest}:
      Step.submit(bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, base, fused_req, diff, digest)
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} Confirm{from, base, fused_req, diff, digest}:
      Step.confirm(bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, base, fused_req, diff, digest)
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} ActivateSpork{caller}:
      Step.activate(Spork.activate(spork, caller, admin, height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay})
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} Tick{}:
      Step.tick(bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params)

def keep(+s: State, +o: Out) -> State:
  match o:
    case Refused{}:
      s
    case Accepted{state}:
      state

def apply(+s: State, +a: Action) -> State:
  keep(s, step(s, a))

def run(+as: +List<Action>, +s: State) -> State:
  match as:
    case Nil{}:
      s
    case Con{a, t}:
      run(t, apply(s, a))

# State measures
# --------------

def total_qsr(+s: State) -> Nat:
  match s:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      Nat.add(L.Bal.sum(bals), Fusions.held(fusions))

def total_fused(+s: State) -> Nat:
  match s:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      L.Bal.sum(fused)

def total_locked(+s: State) -> Nat:
  match s:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      Fusions.held(fusions)

def height_of(+s: State) -> Nat:
  match s:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      height

def spork_of(+s: State) -> Spork:
  match s:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      spork

def prices_of(+s: State) -> Prices:
  match s:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      prices

def mom_fused_of(+s: State) -> Nat:
  match s:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      mf

def mom_pow_of(+s: State) -> Nat:
  match s:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      mp

def is_spork_enforced(+s: State) -> Bool:
  match s:
    case State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      Spork.enforced(spork, height)

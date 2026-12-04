import Base

# Formal model of go-zenon Bridge & Swap embedded contracts
# (vm/embedded/implementation/{bridge,swap,swap_utils,common}.go):
#
#   D1. Guardian nomination & emergency administrator majority
#       (NominateGuardians pre/post DynamicPlasmaSpork, ProposeAdministrator
#        pre-DP uint8(len/2) truncation vs post-DP exact len/2, vote reset).
#   D2. Two-step TimeChallenge (strict height > start + delay), Halt/Unhalt
#       (admin vs TSS nonce bump, post-unhalt strict > cooldown), Emergency,
#       and CanPerformAction 4-gate readiness.
#   D3. PR #347 ChangeTssECDSAPubKey (on-curve send vs unconditional receive,
#       post-DP 65B LeftPad32 vs pre-DP minimal coords, admin soft-delay vs
#       non-admin allowKeyGen + dual signatures + nonce bump) and post-DP
#       CheckSignatureStringLength <= 88.
#   D4. Wrap fee conservation (Owned burn vs non-Owned lock), Unwrap unique
#       (txHash, logIndex) registration, permanent RevokeUnwrapRequest,
#       Redeem claim-once, current-pair RedeemDelay >= boundary, and
#       non-Owned balance conservation.
#   D5. Swap decay schedule (offset=90, +1, tick=30, step=10%, floor at 0%),
#       RetrieveAssets address-bound signature & zero-amount rule, in-place
#       zeroing claim-once, and zero-descendant decay-to-zero claiming.

# =============================================================================
# Helpers
# =============================================================================

def NatList.len(+xs: +List<Nat>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+NatList.len(t)

def NatList.contains(+xs: +List<Nat>, +target: Nat) -> Bool:
  match xs:
    case Nil{}:
      False{}
    case Con{h, t}:
      Bool.or(Nat.is_eq(h, target), NatList.contains(t, target))

def NatList.all_nonzero(+xs: +List<Nat>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{h, t}:
      Bool.and(Nat.is_gt(h, 0n), NatList.all_nonzero(t))

def NatList.unique(+xs: +List<Nat>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{h, t}:
      Bool.and(Bool.not(NatList.contains(t, h)), NatList.unique(t))

# =============================================================================
# D1: Guardian Nomination & Emergency Administrator Majority
# =============================================================================

type GuardianSlot is Data:
  GuardianSlot{addr: Nat, vote: Nat}

type GuardianState is Data:
  GuardianState{admin: Nat, slots: +List<GuardianSlot>}

type ProposeOut is Data:
  ErrNotEmergency{}
  ErrForbiddenParam{}
  ErrNotGuardian{}
  ProposeRecorded{state: GuardianState}
  ProposeElected{state: GuardianState}

def Slots.len(+xs: +List<GuardianSlot>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Slots.len(t)

def Slots.has(+xs: +List<GuardianSlot>, +addr: Nat) -> Bool:
  match xs:
    case Nil{}:
      False{}
    case Con{GuardianSlot{a, _}, t}:
      Bool.or(Nat.is_eq(a, addr), Slots.has(t, addr))

def Slots.set_first_vote.go(
  +eq: Bool,
  +a: Nat,
  +v: Nat,
  +t: +List<GuardianSlot>,
  +rest_updated: +List<GuardianSlot>,
  +proposed: Nat
) -> +List<GuardianSlot>:
  match eq:
    case True{}:
      Con{GuardianSlot{a, proposed}, t}
    case False{}:
      Con{GuardianSlot{a, v}, rest_updated}

# Updates ONLY the first matching slot (bridge.go:2333 `break`).
def Slots.set_first_vote(+xs: +List<GuardianSlot>, +sender: Nat, +proposed: Nat) -> +List<GuardianSlot>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{GuardianSlot{a, v}, t}:
      Slots.set_first_vote.go(Nat.is_eq(a, sender), a, v, t, Slots.set_first_vote(t, sender, proposed), proposed)

def Slots.count_votes.go(+eq: Bool, +rest: Nat) -> Nat:
  match eq:
    case True{}:
      1n+rest
    case False{}:
      rest

def Slots.count_votes(+xs: +List<GuardianSlot>, +proposed: Nat) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{GuardianSlot{_, v}, t}:
      Slots.count_votes.go(Nat.is_eq(v, proposed), Slots.count_votes(t, proposed))

def Slots.reset_votes(+xs: +List<GuardianSlot>) -> +List<GuardianSlot>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{GuardianSlot{a, _}, t}:
      Con{GuardianSlot{a, 0n}, Slots.reset_votes(t)}

def Slots.all_votes_zero(+xs: +List<GuardianSlot>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{GuardianSlot{_, v}, t}:
      Bool.and(Nat.is_eq(v, 0n), Slots.all_votes_zero(t))

# NominateGuardians validation (bridge.go:2200, common.go:668):
# Always requires len >= 5 and all non-zero.
# Post-DynamicPlasmaSpork also enforces len <= 30 and uniqueness.
def Guardian.nominate_valid(+addrs: +List<Nat>, +dp_active: Bool) -> Bool:
  match dp_active:
    case False{}:
      n = NatList.len(addrs)
      Bool.and(Nat.is_ge(n, 5n), NatList.all_nonzero(addrs))
    case True{}:
      base_ok = Bool.and(Nat.is_ge(NatList.len(addrs), 5n), NatList.all_nonzero(addrs))
      Bool.and(base_ok, Bool.and(Nat.is_le(NatList.len(addrs), 30n), NatList.unique(addrs)))

# Majority threshold (bridge.go:2367-2377):
# Pre-DP truncates len/2 to uint8 (mod 256); post-DP uses exact len/2.
def Guardian.threshold(+n: Nat, +dp_active: Bool) -> Nat:
  match dp_active:
    case False{}:
      Nat.mod(Nat.div(n, 2n), 256n)
    case True{}:
      Nat.div(n, 2n)

# Strict majority: votes > threshold.
def Guardian.majority(+votes: Nat, +n: Nat, +dp_active: Bool) -> Bool:
  Nat.is_gt(votes, Guardian.threshold(n, dp_active))

def Guardian.propose_finish.go(+maj: Bool, +updated: +List<GuardianSlot>, +proposed: Nat) -> ProposeOut:
  match maj:
    case True{}:
      ProposeElected{GuardianState{proposed, Slots.reset_votes(updated)}}
    case False{}:
      ProposeRecorded{GuardianState{0n, updated}}

def Guardian.propose_finish(+updated: +List<GuardianSlot>, +proposed: Nat, +dp_active: Bool) -> ProposeOut:
  votes = Slots.count_votes(updated, proposed)
  n = Slots.len(updated)
  Guardian.propose_finish.go(Guardian.majority(votes, n, dp_active), updated, proposed)

def Guardian.propose.has(
  +has: Bool,
  +slots: +List<GuardianSlot>,
  +sender: Nat,
  +proposed: Nat,
  +dp_active: Bool
) -> ProposeOut:
  match has:
    case False{}:
      ErrNotGuardian{}
    case True{}:
      Guardian.propose_finish(Slots.set_first_vote(slots, sender, proposed), proposed, dp_active)

def Guardian.propose(+s: GuardianState, +sender: Nat, +proposed: Nat, +dp_active: Bool) -> ProposeOut:
  match s:
    case GuardianState{admin, slots}:
      match admin:
        case 1n+_:
          ErrNotEmergency{}
        case 0n:
          match proposed:
            case 0n:
              ErrForbiddenParam{}
            case 1n+p:
              Guardian.propose.has(Slots.has(slots, sender), slots, sender, 1n+p, dp_active)

# =============================================================================
# D2: Two-Step TimeChallenge, Halt/Unhalt, Emergency & Readiness Gates
# =============================================================================

type TimeChallenge is Data:
  TimeChallenge{active: Bool, start: Nat, hash: Nat}

type TcOut is Data:
  TcStarted{tc: TimeChallenge}
  TcReady{tc: TimeChallenge}
  TcNotDue{}

def TimeChallenge.step.due(+due: Bool) -> TcOut:
  match due:
    case True{}:
      TcReady{TimeChallenge{False{}, 0n, 0n}}
    case False{}:
      TcNotDue{}

def TimeChallenge.step.go(
  +matched: Bool,
  +start: Nat,
  +now: Nat,
  +delay: Nat,
  +params_hash: Nat
) -> TcOut:
  match matched:
    case False{}:
      TcStarted{TimeChallenge{True{}, now, params_hash}}
    case True{}:
      TimeChallenge.step.due(Nat.is_gt(now, Nat.add(start, delay)))

# common.go:614-644:
# Starts/resets if inactive or params hash changed; completes iff now > start + delay.
def TimeChallenge.step(+tc: TimeChallenge, +now: Nat, +delay: Nat, +params_hash: Nat) -> TcOut:
  match tc:
    case TimeChallenge{active, start, h}:
      TimeChallenge.step.go(Bool.and(active, Nat.is_eq(h, params_hash)), start, now, delay, params_hash)

type BridgeSec is Data:
  BridgeSec{
    admin: Nat,
    guardians_ok: Bool,
    halted: Bool,
    unhalted_at: Nat,
    unhalt_dur: Nat,
    allow_keygen: Bool,
    tss_set: Bool,
    tss_nonce: Nat,
    orch_ok: Bool
  }

# bridge.go:172-177: halted OR (unhalted_at + unhalt_dur >= now).
def Bridge.is_halted(+s: BridgeSec, +now: Nat) -> Bool:
  match s:
    case BridgeSec{_, _, halted, unhalted_at, unhalt_dur, _, _, _, _}:
      Bool.or(halted, Nat.is_ge(Nat.add(unhalted_at, unhalt_dur), now))

# bridge.go:118-137 CanPerformAction: all 4 readiness gates must hold.
def Bridge.can_perform(+s: BridgeSec, +now: Nat) -> Bool:
  match s:
    case BridgeSec{admin, guardians_ok, halted, unhalted_at, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok}:
      bridge_init = Bool.and(tss_set, Nat.is_gt(admin, 0n))
      not_halted = Bool.not(Bridge.is_halted(BridgeSec{admin, guardians_ok, halted, unhalted_at, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok}, now))
      Bool.and(bridge_init, Bool.and(guardians_ok, Bool.and(not_halted, orch_ok)))

type HaltOut is Data:
  HaltErrAlready{}
  HaltErrSig{}
  HaltOk{sec: BridgeSec}

def Bridge.halt.go(
  +is_admin: Bool,
  +admin: Nat,
  +guardians_ok: Bool,
  +unhalted_at: Nat,
  +unhalt_dur: Nat,
  +allow_keygen: Bool,
  +tss_set: Bool,
  +tss_nonce: Nat,
  +orch_ok: Bool,
  +sig_ok: Bool
) -> HaltOut:
  match is_admin:
    case True{}:
      HaltOk{BridgeSec{admin, guardians_ok, True{}, unhalted_at, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok}}
    case False{}:
      match sig_ok:
        case True{}:
          HaltOk{BridgeSec{admin, guardians_ok, True{}, unhalted_at, unhalt_dur, allow_keygen, tss_set, 1n+tss_nonce, orch_ok}}
        case False{}:
          HaltErrSig{}

# bridge.go:1235-1256:
# Already halted -> ErrBridgeHalted; admin skips sig & keeps tss_nonce;
# non-admin requires valid TSS sig & increments tss_nonce += 1.
def Bridge.halt(+s: BridgeSec, +sender: Nat, +sig_ok: Bool) -> HaltOut:
  match s:
    case BridgeSec{admin, guardians_ok, halted, unhalted_at, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok}:
      match halted:
        case True{}:
          HaltErrAlready{}
        case False{}:
          Bridge.halt.go(
            Bool.and(Nat.is_gt(admin, 0n), Nat.is_eq(sender, admin)),
            admin, guardians_ok, unhalted_at, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok, sig_ok
          )

type UnhaltOut is Data:
  UnhaltErrNotAdmin{}
  UnhaltErrNotHalted{}
  UnhaltOk{sec: BridgeSec}

def Bridge.unhalt.go(
  +halted: Bool,
  +is_admin: Bool,
  +admin: Nat,
  +guardians_ok: Bool,
  +now: Nat,
  +unhalt_dur: Nat,
  +allow_keygen: Bool,
  +tss_set: Bool,
  +tss_nonce: Nat,
  +orch_ok: Bool
) -> UnhaltOut:
  match halted:
    case False{}:
      UnhaltErrNotHalted{}
    case True{}:
      match is_admin:
        case False{}:
          UnhaltErrNotAdmin{}
        case True{}:
          UnhaltOk{BridgeSec{admin, guardians_ok, False{}, now, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok}}

# bridge.go:1309-1325: requires halted == true first, then admin-only, records unhalted_at = now.
def Bridge.unhalt(+s: BridgeSec, +sender: Nat, +now: Nat) -> UnhaltOut:
  match s:
    case BridgeSec{admin, guardians_ok, halted, _, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok}:
      Bridge.unhalt.go(
        halted,
        Bool.and(Nat.is_gt(admin, 0n), Nat.is_eq(sender, admin)),
        admin, guardians_ok, now, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok
      )

type EmergOut is Data:
  EmergErrNotAdmin{}
  EmergErrNoSecurity{}
  EmergOk{sec: BridgeSec}

def Bridge.emergency.go(
  +guardians_ok: Bool,
  +is_admin: Bool,
  +unhalted_at: Nat,
  +unhalt_dur: Nat,
  +allow_keygen: Bool,
  +tss_nonce: Nat,
  +orch_ok: Bool
) -> EmergOut:
  match guardians_ok:
    case False{}:
      EmergErrNoSecurity{}
    case True{}:
      match is_admin:
        case False{}:
          EmergErrNotAdmin{}
        case True{}:
          EmergOk{BridgeSec{0n, guardians_ok, True{}, unhalted_at, unhalt_dur, allow_keygen, False{}, tss_nonce, orch_ok}}

# bridge.go:1385-1399: requires security initialized (guardians >= 5) first, then admin-only;
# zeroes admin, clears TSS keys, sets halted = true.
def Bridge.emergency(+s: BridgeSec, +sender: Nat) -> EmergOut:
  match s:
    case BridgeSec{admin, guardians_ok, _, unhalted_at, unhalt_dur, allow_keygen, _, tss_nonce, orch_ok}:
      Bridge.emergency.go(
        guardians_ok,
        Bool.and(Nat.is_gt(admin, 0n), Nat.is_eq(sender, admin)),
        unhalted_at, unhalt_dur, allow_keygen, tss_nonce, orch_ok
      )

# =============================================================================
# D3: PR #347 TSS Key Rotation & Signature String Length Rule
# =============================================================================

# PR #347 (bridge.go:1523-1553):
# Post-DP LeftPad32 always yields 65B; pre-DP strips leading zero bytes from X/Y.
def Tss.decomp_len(+lead_zeros: Nat, +dp_active: Bool) -> Nat:
  match dp_active:
    case True{}:
      65n
    case False{}:
      Nat.sub(65n, lead_zeros)

# PR #347 send rule CheckCompressedECDSAPubKey (bridge.go:88-100):
# Post-DP enforces both 33B length AND on-curve point; pre-DP checks length only.
def Tss.send_valid(+len_ok: Bool, +on_curve: Bool, +dp_active: Bool) -> Bool:
  match dp_active:
    case False{}:
      len_ok
    case True{}:
      Bool.and(len_ok, on_curve)

type TssRotOut is Data:
  RotErrCurve{}
  RotErrNotAllowed{}
  RotErrSig{}
  RotTcStarted{tc: TimeChallenge}
  RotTcNotDue{}
  RotOk{sec: BridgeSec, tc: TimeChallenge, decomp_len: Nat}

def Tss.rotate_admin.go(
  +tco: TcOut,
  +admin: Nat,
  +guardians_ok: Bool,
  +halted: Bool,
  +unhalted_at: Nat,
  +unhalt_dur: Nat,
  +tss_nonce: Nat,
  +orch_ok: Bool,
  +dlen: Nat
) -> TssRotOut:
  match tco:
    case TcStarted{ntc}:
      RotTcStarted{ntc}
    case TcNotDue{}:
      RotTcNotDue{}
    case TcReady{ntc}:
      RotOk{BridgeSec{admin, guardians_ok, halted, unhalted_at, unhalt_dur, False{}, True{}, tss_nonce, orch_ok}, ntc, dlen}

def Tss.rotate_admin(
  +s: BridgeSec,
  +tc: TimeChallenge,
  +now: Nat,
  +soft_delay: Nat,
  +params_hash: Nat,
  +dlen: Nat
) -> TssRotOut:
  match s:
    case BridgeSec{admin, guardians_ok, halted, unhalted_at, unhalt_dur, _, _, tss_nonce, orch_ok}:
      Tss.rotate_admin.go(
        TimeChallenge.step(tc, now, soft_delay, params_hash),
        admin, guardians_ok, halted, unhalted_at, unhalt_dur, tss_nonce, orch_ok, dlen
      )

def Tss.rotate_non_admin.sigs(
  +sigs_ok: Bool,
  +admin: Nat,
  +guardians_ok: Bool,
  +halted: Bool,
  +unhalted_at: Nat,
  +unhalt_dur: Nat,
  +tss_nonce: Nat,
  +orch_ok: Bool,
  +tc: TimeChallenge,
  +dlen: Nat
) -> TssRotOut:
  match sigs_ok:
    case False{}:
      RotErrSig{}
    case True{}:
      RotOk{BridgeSec{admin, guardians_ok, halted, unhalted_at, unhalt_dur, False{}, True{}, 1n+tss_nonce, orch_ok}, tc, dlen}

def Tss.rotate_non_admin(
  +s: BridgeSec,
  +tc: TimeChallenge,
  +old_sig_ok: Bool,
  +new_sig_ok: Bool,
  +dlen: Nat
) -> TssRotOut:
  match s:
    case BridgeSec{admin, guardians_ok, halted, unhalted_at, unhalt_dur, allow_keygen, _, tss_nonce, orch_ok}:
      match allow_keygen:
        case False{}:
          RotErrNotAllowed{}
        case True{}:
          Tss.rotate_non_admin.sigs(
            Bool.and(old_sig_ok, new_sig_ok),
            admin, guardians_ok, halted, unhalted_at, unhalt_dur, tss_nonce, orch_ok, tc, dlen
          )

def Tss.rotate.role(
  +is_admin: Bool,
  +sec: BridgeSec,
  +tc: TimeChallenge,
  +old_sig_ok: Bool,
  +new_sig_ok: Bool,
  +now: Nat,
  +soft_delay: Nat,
  +params_hash: Nat,
  +dlen: Nat
) -> TssRotOut:
  match is_admin:
    case True{}:
      Tss.rotate_admin(sec, tc, now, soft_delay, params_hash, dlen)
    case False{}:
      Tss.rotate_non_admin(sec, tc, old_sig_ok, new_sig_ok, dlen)

def Tss.rotate.on_curve(
  +s: BridgeSec,
  +tc: TimeChallenge,
  +sender: Nat,
  +lead_zeros: Nat,
  +old_sig_ok: Bool,
  +new_sig_ok: Bool,
  +now: Nat,
  +soft_delay: Nat,
  +params_hash: Nat,
  +dp_active: Bool
) -> TssRotOut:
  match s:
    case BridgeSec{admin, guardians_ok, halted, unhalted_at, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok}:
      dlen = Tss.decomp_len(lead_zeros, dp_active)
      Tss.rotate.role(
        Bool.and(Nat.is_gt(admin, 0n), Nat.is_eq(sender, admin)),
        BridgeSec{admin, guardians_ok, halted, unhalted_at, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok},
        tc, old_sig_ok, new_sig_ok, now, soft_delay, params_hash, dlen
      )

def Tss.rotate.curve(
  +curve_ok: Bool,
  +s: BridgeSec,
  +tc: TimeChallenge,
  +sender: Nat,
  +lead_zeros: Nat,
  +old_sig_ok: Bool,
  +new_sig_ok: Bool,
  +now: Nat,
  +soft_delay: Nat,
  +params_hash: Nat,
  +dp_active: Bool
) -> TssRotOut:
  match curve_ok:
    case False{}:
      RotErrCurve{}
    case True{}:
      Tss.rotate.on_curve(s, tc, sender, lead_zeros, old_sig_ok, new_sig_ok, now, soft_delay, params_hash, dp_active)

# ChangeTssECDSAPubKey receive (bridge.go:1520-1590):
# Rejects off-curve keys unconditionally (pre & post DP); does NOT check halted.
def Tss.rotate(
  +s: BridgeSec,
  +tc: TimeChallenge,
  +sender: Nat,
  +on_curve: Bool,
  +lead_zeros: Nat,
  +old_sig_ok: Bool,
  +new_sig_ok: Bool,
  +now: Nat,
  +soft_delay: Nat,
  +params_hash: Nat,
  +dp_active: Bool
) -> TssRotOut:
  Tss.rotate.curve(on_curve, s, tc, sender, lead_zeros, old_sig_ok, new_sig_ok, now, soft_delay, params_hash, dp_active)

# CheckSignatureStringLength (bridge.go:77-82): post-DP rejects len > 88.
def Bridge.sig_str_valid(+sig_str_len: Nat, +dp_active: Bool) -> Bool:
  match dp_active:
    case False{}:
      True{}
    case True{}:
      Nat.is_le(sig_str_len, 88n)

# =============================================================================
# D4: Wrap / Unwrap / Revoke / Redeem Conservation
# =============================================================================

type WrapOut is Data:
  WrapOut{fee: Nat, burned: Nat, locked: Nat}

def Bridge.wrap.go(+ok: Bool, +amount: Nat, +fee_pct: Nat, +owned: Bool) -> Maybe<&2, WrapOut>:
  match ok:
    case False{}:
      None{}
    case True{}:
      match owned:
        case True{}:
          Some{WrapOut{Nat.div(Nat.mul(amount, fee_pct), 10000n), Nat.sub(amount, Nat.div(Nat.mul(amount, fee_pct), 10000n)), Nat.div(Nat.mul(amount, fee_pct), 10000n)}}
        case False{}:
          Some{WrapOut{Nat.div(Nat.mul(amount, fee_pct), 10000n), 0n, amount}}

# WrapToken fee & Owned burn vs non-Owned lock (bridge.go:293-321).
def Bridge.wrap(+amount: Nat, +fee_pct: Nat, +owned: Bool) -> Maybe<&2, WrapOut>:
  Bridge.wrap.go(Nat.is_le(fee_pct, 10000n), amount, fee_pct, owned)

type UnwrapEntry is Data:
  UnwrapEntry{
    tx_hash: Nat,
    log_idx: Nat,
    amount: Nat,
    reg_height: Nat,
    redeemed: Bool,
    revoked: Bool
  }

def UnwrapKey.eq(+tx1: Nat, +log1: Nat, +tx2: Nat, +log2: Nat) -> Bool:
  Bool.and(Nat.is_eq(tx1, tx2), Nat.is_eq(log1, log2))

def UnwrapStore.find.go(
  +eq: Bool,
  +e: UnwrapEntry,
  +rest_res: Maybe<&2, UnwrapEntry>
) -> Maybe<&2, UnwrapEntry>:
  match eq:
    case True{}:
      Some{e}
    case False{}:
      rest_res

def UnwrapStore.find(+xs: +List<UnwrapEntry>, +tx: Nat, +log: Nat) -> Maybe<&2, UnwrapEntry>:
  match xs:
    case Nil{}:
      None{}
    case Con{UnwrapEntry{t, l, amt, rh, red, rev}, rest}:
      UnwrapStore.find.go(UnwrapKey.eq(t, l, tx, log), UnwrapEntry{t, l, amt, rh, red, rev}, UnwrapStore.find(rest, tx, log))

def UnwrapStore.has.go(+m: Maybe<&2, UnwrapEntry>) -> Bool:
  match m:
    case None{}:
      False{}
    case Some{_}:
      True{}

def UnwrapStore.has(+xs: +List<UnwrapEntry>, +tx: Nat, +log: Nat) -> Bool:
  UnwrapStore.has.go(UnwrapStore.find(xs, tx, log))

def UnwrapStore.register.go(
  +exists: Bool,
  +xs: +List<UnwrapEntry>,
  +tx: Nat,
  +log: Nat,
  +amount: Nat,
  +reg_height: Nat
) -> Maybe<&2, +List<UnwrapEntry>>:
  match exists:
    case True{}:
      None{}
    case False{}:
      Some{Con{UnwrapEntry{tx, log, amount, reg_height, False{}, False{}}, xs}}

# UnwrapToken unique (txHash, logIndex) registration (bridge.go:599-601).
def UnwrapStore.register(
  +xs: +List<UnwrapEntry>,
  +tx: Nat,
  +log: Nat,
  +amount: Nat,
  +reg_height: Nat
) -> Maybe<&2, +List<UnwrapEntry>>:
  UnwrapStore.register.go(UnwrapStore.has(xs, tx, log), xs, tx, log, amount, reg_height)

def UnwrapStore.revoke.go(
  +eq: Bool,
  +t: Nat,
  +l: Nat,
  +amt: Nat,
  +rh: Nat,
  +red: Bool,
  +rev: Bool,
  +rest_res: +List<UnwrapEntry>
) -> +List<UnwrapEntry>:
  match eq:
    case True{}:
      Con{UnwrapEntry{t, l, amt, rh, red, True{}}, rest_res}
    case False{}:
      Con{UnwrapEntry{t, l, amt, rh, red, rev}, rest_res}

# RevokeUnwrapRequest (bridge.go:1970-1986): permanently marks revoked = true.
def UnwrapStore.revoke(+xs: +List<UnwrapEntry>, +tx: Nat, +log: Nat) -> +List<UnwrapEntry>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{UnwrapEntry{t, l, amt, rh, red, rev}, rest}:
      UnwrapStore.revoke.go(UnwrapKey.eq(t, l, tx, log), t, l, amt, rh, red, rev, UnwrapStore.revoke(rest, tx, log))

def UnwrapStore.mark_redeemed.go(
  +eq: Bool,
  +t: Nat,
  +l: Nat,
  +amt: Nat,
  +rh: Nat,
  +red: Bool,
  +rev: Bool,
  +rest_res: +List<UnwrapEntry>
) -> +List<UnwrapEntry>:
  match eq:
    case True{}:
      Con{UnwrapEntry{t, l, amt, rh, True{}, rev}, rest_res}
    case False{}:
      Con{UnwrapEntry{t, l, amt, rh, red, rev}, rest_res}

def UnwrapStore.mark_redeemed(+xs: +List<UnwrapEntry>, +tx: Nat, +log: Nat) -> +List<UnwrapEntry>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{UnwrapEntry{t, l, amt, rh, red, rev}, rest}:
      UnwrapStore.mark_redeemed.go(UnwrapKey.eq(t, l, tx, log), t, l, amt, rh, red, rev, UnwrapStore.mark_redeemed(rest, tx, log))

type RedeemOut is Data:
  RedeemErrMissing{}
  RedeemErrAlready{}
  RedeemErrRevoked{}
  RedeemErrDelay{}
  RedeemErrFunds{}
  RedeemOk{store: +List<UnwrapEntry>, bridge_bal: Nat, minted: Nat, paid: Nat}

def Bridge.redeem_payout.funds(
  +short: Bool,
  +store: +List<UnwrapEntry>,
  +bridge_bal: Nat,
  +tx: Nat,
  +log: Nat,
  +amt: Nat
) -> RedeemOut:
  match short:
    case True{}:
      RedeemErrFunds{}
    case False{}:
      RedeemOk{UnwrapStore.mark_redeemed(store, tx, log), Nat.sub(bridge_bal, amt), 0n, amt}

def Bridge.redeem_payout(
  +store: +List<UnwrapEntry>,
  +bridge_bal: Nat,
  +tx: Nat,
  +log: Nat,
  +amt: Nat,
  +owned: Bool
) -> RedeemOut:
  match owned:
    case True{}:
      RedeemOk{UnwrapStore.mark_redeemed(store, tx, log), bridge_bal, amt, amt}
    case False{}:
      Bridge.redeem_payout.funds(Nat.is_lt(bridge_bal, amt), store, bridge_bal, tx, log, amt)

def Bridge.redeem.delay(
  +early: Bool,
  +store: +List<UnwrapEntry>,
  +bridge_bal: Nat,
  +tx: Nat,
  +log: Nat,
  +amt: Nat,
  +owned: Bool
) -> RedeemOut:
  match early:
    case True{}:
      RedeemErrDelay{}
    case False{}:
      Bridge.redeem_payout(store, bridge_bal, tx, log, amt, owned)

def Bridge.redeem.found(
  +m: Maybe<&2, UnwrapEntry>,
  +store: +List<UnwrapEntry>,
  +bridge_bal: Nat,
  +tx: Nat,
  +log: Nat,
  +cur_delay: Nat,
  +owned: Bool,
  +now: Nat
) -> RedeemOut:
  match m:
    case None{}:
      RedeemErrMissing{}
    case Some{UnwrapEntry{_, _, amt, rh, red, rev}}:
      match red:
        case True{}:
          RedeemErrAlready{}
        case False{}:
          match rev:
            case True{}:
              RedeemErrRevoked{}
            case False{}:
              Bridge.redeem.delay(
                Nat.is_lt(Nat.sub(now, rh), cur_delay),
                store, bridge_bal, tx, log, amt, owned
              )

# Redeem (bridge.go:2065-2120):
# Checks redeemed, revoked, current pair's RedeemDelay (now - reg_height < cur_delay),
# then mints (owned) or debits bridge_bal (non-owned).
def Bridge.redeem(
  +store: +List<UnwrapEntry>,
  +bridge_bal: Nat,
  +tx: Nat,
  +log: Nat,
  +cur_delay: Nat,
  +owned: Bool,
  +now: Nat
) -> RedeemOut:
  Bridge.redeem.found(
    UnwrapStore.find(store, tx, log),
    store, bridge_bal, tx, log, cur_delay, owned, now
  )

# =============================================================================
# D5: Swap Decay Schedule, Address-Bound Signature & Claim-Once
# =============================================================================

def Swap.clamp_pct(+over: Bool, +decay_factor: Nat) -> Nat:
  match over:
    case True{}:
      0n
    case False{}:
      Nat.sub(100n, decay_factor)

def Swap.decay_pct.go(+before: Bool, +epoch: Nat) -> Nat:
  match before:
    case True{}:
      100n
    case False{}:
      Swap.clamp_pct(
        Nat.is_gt(Nat.mul(10n, Nat.div(Nat.add(Nat.sub(epoch, 90n), 1n), 30n)), 100n),
        Nat.mul(10n, Nat.div(Nat.add(Nat.sub(epoch, 90n), 1n), 30n))
      )

# ApplyDecay (swap.go:27-45):
# offset=90, tick=30, step=10%, num_ticks = (epoch - 90 + 1) / 30.
def Swap.decay_pct(+epoch: Nat) -> Nat:
  Swap.decay_pct.go(Nat.is_lt(epoch, 90n), epoch)

def Swap.apply_decay(+amt: Nat, +epoch: Nat) -> Nat:
  Nat.div(Nat.mul(amt, Swap.decay_pct(epoch)), 100n)

type SwapEntry is Data:
  SwapEntry{key_id: Nat, znn: Nat, qsr: Nat}

def SwapStore.lookup.go(
  +eq: Bool,
  +e: SwapEntry,
  +rest_res: Maybe<&2, SwapEntry>
) -> Maybe<&2, SwapEntry>:
  match eq:
    case True{}:
      Some{e}
    case False{}:
      rest_res

def SwapStore.lookup(+xs: +List<SwapEntry>, +key_id: Nat) -> Maybe<&2, SwapEntry>:
  match xs:
    case Nil{}:
      None{}
    case Con{SwapEntry{k, z, q}, rest}:
      SwapStore.lookup.go(Nat.is_eq(k, key_id), SwapEntry{k, z, q}, SwapStore.lookup(rest, key_id))

def SwapStore.zero.go(
  +eq: Bool,
  +k: Nat,
  +z: Nat,
  +q: Nat,
  +rest_res: +List<SwapEntry>
) -> +List<SwapEntry>:
  match eq:
    case True{}:
      Con{SwapEntry{k, 0n, 0n}, rest_res}
    case False{}:
      Con{SwapEntry{k, z, q}, rest_res}

# Zeroes (znn, qsr) in place WITHOUT deleting the key (swap.go:154).
def SwapStore.zero(+xs: +List<SwapEntry>, +key_id: Nat) -> +List<SwapEntry>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{SwapEntry{k, z, q}, rest}:
      SwapStore.zero.go(Nat.is_eq(k, key_id), k, z, q, SwapStore.zero(rest, key_id))

def Swap.mint_flag.go(+pos: Bool) -> Nat:
  match pos:
    case True{}:
      1n
    case False{}:
      0n

def Swap.mint_flag(+x: Nat) -> Nat:
  Swap.mint_flag.go(Nat.is_gt(x, 0n))

type SwapOut is Data:
  SwapErrAmount{}
  SwapErrSig{}
  SwapErrNonExistent{}
  SwapOk{entries: +List<SwapEntry>, mint_znn: Nat, mint_qsr: Nat, descendants: Nat}

def Swap.retrieve.nonempty(
  +empty: Bool,
  +entries: +List<SwapEntry>,
  +key_id: Nat,
  +z: Nat,
  +q: Nat,
  +epoch: Nat
) -> SwapOut:
  match empty:
    case True{}:
      SwapErrNonExistent{}
    case False{}:
      SwapOk{
        SwapStore.zero(entries, key_id),
        Swap.apply_decay(z, epoch),
        Swap.apply_decay(q, epoch),
        Nat.add(Swap.mint_flag(Swap.apply_decay(z, epoch)), Swap.mint_flag(Swap.apply_decay(q, epoch)))
      }

def Swap.retrieve.found(
  +m: Maybe<&2, SwapEntry>,
  +entries: +List<SwapEntry>,
  +key_id: Nat,
  +epoch: Nat
) -> SwapOut:
  match m:
    case None{}:
      SwapErrNonExistent{}
    case Some{SwapEntry{_, z, q}}:
      Swap.retrieve.nonempty(Bool.and(Nat.is_eq(z, 0n), Nat.is_eq(q, 0n)), entries, key_id, z, q, epoch)

def Swap.retrieve.sig(
  +sig_ok: Bool,
  +entries: +List<SwapEntry>,
  +key_id: Nat,
  +epoch: Nat
) -> SwapOut:
  match sig_ok:
    case False{}:
      SwapErrSig{}
    case True{}:
      Swap.retrieve.found(SwapStore.lookup(entries, key_id), entries, key_id, epoch)

# RetrieveAssets (swap.go:67-162):
# Rejects non-zero amount, invalid or wrong-sender signature, missing or (0,0) entry;
# emits 1 Mint descendant per >0 decayed asset and zeroes entry in-place.
def Swap.retrieve(
  +entries: +List<SwapEntry>,
  +key_id: Nat,
  +sender: Nat,
  +sig_bound_addr: Nat,
  +sig_valid: Bool,
  +send_amount: Nat,
  +epoch: Nat
) -> SwapOut:
  match send_amount:
    case 1n+_:
      SwapErrAmount{}
    case 0n:
      Swap.retrieve.sig(Bool.and(sig_valid, Nat.is_eq(sig_bound_addr, sender)), entries, key_id, epoch)

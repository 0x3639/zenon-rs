import Base
import ../ledger/nat.bend as N
import ../plasma/arith.bend as A
import ./storage_overlay.bend as M
import ./LAWS.bend as Laws

# Machine-checked proofs of all 24 laws in storage_overlay/LAWS.bend.
# Verified by native Bend 2.0.40 and Lean 4.34.0 --verdict.

# =============================================================================
# 0. Shared Bool / Nat / Cmp / KvMap helpers
# =============================================================================

def and_true_l(+a: Bool, +b: Bool, e: {Bool.and(a, b) == True{} : Bool}) -> {a == True{} : Bool}:
  match a:
    case False{}:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(e))
    case True{}:
      {==}

def and_true_r(+a: Bool, +b: Bool, e: {Bool.and(a, b) == True{} : Bool}) -> {b == True{} : Bool}:
  match a:
    case False{}:
      Empty.absurd({b == True{} : Bool}, N.false_is_not_true(e))
    case True{}:
      e

def and_intro(+a: Bool, +b: Bool, ea: {a == True{} : Bool}, eb: {b == True{} : Bool}) -> {Bool.and(a, b) == True{} : Bool}:
  %Equal.sym(Bool, a, True{}, ea) : {Bool.and(_, b) == True{} : Bool}
  eb

def or_false_l(+a: Bool, +b: Bool, e: {Bool.or(a, b) == False{} : Bool}) -> {a == False{} : Bool}:
  match a:
    case False{}:
      {==}
    case True{}:
      Empty.absurd({True{} == False{} : Bool}, A.true_is_not_false(e))

def or_false_r(+a: Bool, +b: Bool, e: {Bool.or(a, b) == False{} : Bool}) -> {b == False{} : Bool}:
  match a:
    case False{}:
      e
    case True{}:
      Empty.absurd({b == False{} : Bool}, A.true_is_not_false(e))

def cmp_eq_sym(+a: Nat, +b: Nat) -> {Nat.is_eq(a, b) == Nat.is_eq(b, a) : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      cmp_eq_sym(ap, bp)

def cmp_eq_is_eq(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == EQ{} : Cmp}) -> {a == b : Nat}:
  N.is_eq_sound(a, b, Equal.cong(Cmp, Bool, Cmp.is_eq, Nat.cmp(a, b), EQ{}, e))

def Cmp.flip(c: Cmp) -> Cmp:
  match c:
    case LT{}:
      GT{}
    case EQ{}:
      EQ{}
    case GT{}:
      LT{}

def cmp_flip(+a: Nat, +b: Nat) -> {Cmp.flip(Nat.cmp(a, b)) == Nat.cmp(b, a) : Cmp}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      cmp_flip(ap, bp)

def cmp_lt_flip(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == LT{} : Cmp}) -> {Nat.cmp(b, a) == GT{} : Cmp}:
  Equal.trans(Cmp, Nat.cmp(b, a), Cmp.flip(Nat.cmp(a, b)), GT{}, Equal.sym(Cmp, Cmp.flip(Nat.cmp(a, b)), Nat.cmp(b, a), cmp_flip(a, b)), Equal.cong(Cmp, Cmp, Cmp.flip, Nat.cmp(a, b), LT{}, e))

def cmp_gt_flip(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == GT{} : Cmp}) -> {Nat.cmp(b, a) == LT{} : Cmp}:
  Equal.trans(Cmp, Nat.cmp(b, a), Cmp.flip(Nat.cmp(a, b)), LT{}, Equal.sym(Cmp, Cmp.flip(Nat.cmp(a, b)), Nat.cmp(b, a), cmp_flip(a, b)), Equal.cong(Cmp, Cmp, Cmp.flip, Nat.cmp(a, b), GT{}, e))

def cmp_lt_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_lt(a, b) == True{} : Bool}, bc: {Nat.is_lt(b, c) == True{} : Bool}) -> {Nat.is_lt(a, c) == True{} : Bool}:
  match a b c:
    case 0n 0n _:
      Empty.absurd({Nat.is_lt(0n, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 0n 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 0n 1n+bp 1n+cp:
      {==}
    case 1n+ap 0n _:
      Empty.absurd({Nat.is_lt(1n+ap, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 1n+ap 1n+bp 1n+cp:
      cmp_lt_trans(ap, bp, cp, ab, bc)

def cmp_lt_to_eq_false(+a: Nat, +b: Nat, e: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_eq(a, b) == False{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({False{} == False{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      cmp_lt_to_eq_false(ap, bp, e)

def cmp_lt_is_lt(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == LT{} : Cmp}) -> {Nat.is_lt(a, b) == True{} : Bool}:
  Equal.cong(Cmp, Bool, Cmp.is_lt, Nat.cmp(a, b), LT{}, e)

def cmp_gt_is_lt(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == GT{} : Cmp}) -> {Nat.is_lt(b, a) == True{} : Bool}:
  Equal.cong(Cmp, Bool, Cmp.is_lt, Nat.cmp(b, a), LT{}, cmp_gt_flip(a, b, e))

def lt_is_cmp_lt_go(+c: Cmp, e: {Cmp.is_lt(c) == True{} : Bool}) -> {c == LT{} : Cmp}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      Empty.absurd({EQ{} == LT{} : Cmp}, N.false_is_not_true(e))
    case GT{}:
      Empty.absurd({GT{} == LT{} : Cmp}, N.false_is_not_true(e))

def lt_is_cmp_lt(+a: Nat, +b: Nat, e: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.cmp(a, b) == LT{} : Cmp}:
  lt_is_cmp_lt_go(Nat.cmp(a, b), e)

def lt_le_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_lt(a, b) == True{} : Bool}, bc: {Nat.is_le(b, c) == True{} : Bool}) -> {Nat.is_lt(a, c) == True{} : Bool}:
  match a b c:
    case 0n 0n _:
      Empty.absurd({Nat.is_lt(0n, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 0n 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 0n 1n+bp 1n+cp:
      {==}
    case 1n+ap 0n _:
      Empty.absurd({Nat.is_lt(1n+ap, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 1n+ap 1n+bp 1n+cp:
      lt_le_trans(ap, bp, cp, ab, bc)

def le_lt_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_le(a, b) == True{} : Bool}, bc: {Nat.is_lt(b, c) == True{} : Bool}) -> {Nat.is_lt(a, c) == True{} : Bool}:
  match a b c:
    case 0n 0n 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 0n 0n 1n+cp:
      {==}
    case 0n 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 0n 1n+bp 1n+cp:
      {==}
    case 1n+ap 0n _:
      Empty.absurd({Nat.is_lt(1n+ap, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 1n+ap 1n+bp 1n+cp:
      le_lt_trans(ap, bp, cp, ab, bc)

def lt_imp_le(+a: Nat, +b: Nat, lt: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_le(a, b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == True{} : Bool}, N.false_is_not_true(lt))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(lt))
    case 1n+ap 1n+bp:
      lt_imp_le(ap, bp, lt)

def lt_to_le_swap_false(+a: Nat, +b: Nat, lt: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_le(b, a) == False{} : Bool}:
  Equal.trans(Bool, Nat.is_le(b, a), Nat.is_ge(a, b), False{}, Equal.sym(Bool, Nat.is_ge(a, b), Nat.is_le(b, a), A.cmp_swap_le_ge(a, b)), A.lt_to_ge_false(a, b, lt))

def lt_self_absurd(+a: Nat, e: {Nat.is_lt(a, a) == True{} : Bool}) -> Empty:
  match a:
    case 0n:
      N.false_is_not_true(e)
    case 1n+ap:
      lt_self_absurd(ap, e)

def gt_self_false(+a: Nat) -> {Nat.is_gt(a, a) == False{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      gt_self_false(ap)

def gt_succ_self(+a: Nat) -> {Nat.is_gt(1n+a, a) == True{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      gt_succ_self(ap)

def gt_of_le_succ(+cp: Nat, +n: Nat, le: {Nat.is_le(cp, n) == True{} : Bool}) -> {Nat.is_gt(1n+n, cp) == True{} : Bool}:
  match cp n:
    case 0n _:
      {==}
    case 1n+cpp 0n:
      Empty.absurd({Nat.is_gt(1n+0n, 1n+cpp) == True{} : Bool}, N.false_is_not_true(le))
    case 1n+cpp 1n+np:
      gt_of_le_succ(cpp, np, le)

def same_maybe_nat_refl(+m: Maybe<&2, Nat>) -> {Laws.same_maybe_nat(m, m) == True{} : Bool}:
  match m:
    case None{}:
      {==}
    case Some{x}:
      N.is_eq_same(x)

def same_maybe_nat_sound(+a: Maybe<&2, Nat>, +b: Maybe<&2, Nat>, e: {a == b : Maybe<&2, Nat>}) -> {Laws.same_maybe_nat(a, b) == True{} : Bool}:
  %Equal.sym(Maybe<&2, Nat>, a, b, e) : {Laws.same_maybe_nat(_, b) == True{} : Bool}
  same_maybe_nat_refl(b)

def same_maybe_nat_to_eq(+a: Maybe<&2, Nat>, +b: Maybe<&2, Nat>, e: {Laws.same_maybe_nat(a, b) == True{} : Bool}) -> {a == b : Maybe<&2, Nat>}:
  match a b:
    case None{} None{}:
      {==}
    case None{} Some{y}:
      Empty.absurd({None{} == Some{y} : Maybe<&2, Nat>}, N.false_is_not_true(e))
    case Some{x} None{}:
      Empty.absurd({Some{x} == None{} : Maybe<&2, Nat>}, N.false_is_not_true(e))
    case Some{x} Some{y}:
      Equal.cong(Nat, Maybe<&2, Nat>, z => Some{z}, x, y, N.is_eq_sound(x, y, e))

def ne_to_eq_false_go(+b: Bool, e: {Bool.not(b) == True{} : Bool}) -> {b == False{} : Bool}:
  match b:
    case False{}:
      {==}
    case True{}:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))

def ne_to_eq_false(+a: Nat, +b: Nat, e: {Nat.is_ne(a, b) == True{} : Bool}) -> {Nat.is_eq(a, b) == False{} : Bool}:
  ne_to_eq_false_go(Nat.is_eq(a, b), e)

def kvmap_get_del_nil(+b: Bool) -> {None{} == Bool.pick(Maybe<&2, Nat>, b, None{}, None{}) : Maybe<&2, Nat>}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def kvmap_get_del_go(+eq_hk: Bool, +eq_qk: Bool, +hk: Nat, +hv: Nat, +t: +List<M.Kv>, +k: Nat, +q: Nat, eh: {Nat.is_eq(hk, k) == eq_hk : Bool}, eq: {Nat.is_eq(q, k) == eq_qk : Bool}, ih: {M.KvMap.get(M.KvMap.del(t, k), q) == Bool.pick(Maybe<&2, Nat>, eq_qk, None{}, M.KvMap.get(t, q)) : Maybe<&2, Nat>}) -> {M.KvMap.get(Bool.pick(+List<M.Kv>, eq_hk, M.KvMap.del(t, k), Con{M.Kv{hk, hv}, M.KvMap.del(t, k)}), q) == Bool.pick(Maybe<&2, Nat>, eq_qk, None{}, Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, hk), Some{hv}, M.KvMap.get(t, q))) : Maybe<&2, Nat>}:
  match eq_hk eq_qk:
    case True{} True{}:
      ih
    case True{} False{}:
      +hk_eq_k = N.is_eq_sound(hk, k, eh)
      +q_ne_hk = Equal.trans(Bool, Nat.is_eq(q, hk), Nat.is_eq(q, k), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(q, x), hk, k, hk_eq_k), eq)
      %Equal.sym(Bool, Nat.is_eq(q, hk), False{}, q_ne_hk) : {M.KvMap.get(M.KvMap.del(t, k), q) == Bool.pick(Maybe<&2, Nat>, _, Some{hv}, M.KvMap.get(t, q)) : Maybe<&2, Nat>}
      ih
    case False{} True{}:
      +q_eq_k = N.is_eq_sound(q, k, eq)
      +q_ne_hk = Equal.trans(Bool, Nat.is_eq(q, hk), Nat.is_eq(hk, q), False{}, cmp_eq_sym(q, hk), Equal.trans(Bool, Nat.is_eq(hk, q), Nat.is_eq(hk, k), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(hk, x), q, k, q_eq_k), eh))
      %Equal.sym(Bool, Nat.is_eq(q, hk), False{}, q_ne_hk) : {Bool.pick(Maybe<&2, Nat>, _, Some{hv}, M.KvMap.get(M.KvMap.del(t, k), q)) == None{} : Maybe<&2, Nat>}
      ih
    case False{} False{}:
      Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, r => Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, hk), Some{hv}, r), M.KvMap.get(M.KvMap.del(t, k), q), M.KvMap.get(t, q), ih)

def kvmap_get_del(+m: +List<M.Kv>, +k: Nat, +q: Nat) -> {M.KvMap.get(M.KvMap.del(m, k), q) == Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), None{}, M.KvMap.get(m, q)) : Maybe<&2, Nat>}:
  match m:
    case Nil{}:
      kvmap_get_del_nil(Nat.is_eq(q, k))
    case Con{M.Kv{hk, hv}, t}:
      kvmap_get_del_go(Nat.is_eq(hk, k), Nat.is_eq(q, k), hk, hv, t, k, q, {==}, {==}, kvmap_get_del(t, k, q))

def kvmap_get_set_go(+b: Bool, +m: +List<M.Kv>, +k: Nat, +v: Nat, +q: Nat, eq: {Nat.is_eq(q, k) == b : Bool}) -> {Bool.pick(Maybe<&2, Nat>, b, Some{v}, M.KvMap.get(M.KvMap.del(m, k), q)) == Bool.pick(Maybe<&2, Nat>, b, Some{v}, M.KvMap.get(m, q)) : Maybe<&2, Nat>}:
  match b:
    case True{}:
      {==}
    case False{}:
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.KvMap.del(m, k), q), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), None{}, M.KvMap.get(m, q)), M.KvMap.get(m, q), kvmap_get_del(m, k, q), Equal.cong(Bool, Maybe<&2, Nat>, x => Bool.pick(Maybe<&2, Nat>, x, None{}, M.KvMap.get(m, q)), Nat.is_eq(q, k), False{}, eq))

def kvmap_get_set(+m: +List<M.Kv>, +k: Nat, +v: Nat, +q: Nat) -> {M.KvMap.get(M.KvMap.set(m, k, v), q) == Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), Some{v}, M.KvMap.get(m, q)) : Maybe<&2, Nat>}:
  kvmap_get_set_go(Nat.is_eq(q, k), m, k, v, q, {==})

# =============================================================================
# 1. Proofs for Laws 1-7 (FlatOverlay save/reset/done & untouched-vs-tombstone)
# =============================================================================

# Law 1: overlay_reset_without_save_noop
def Laws.overlay_reset_without_save_noop(es, u):
  {==}

# Law 2: overlay_reset_twice_idempotent
def unwind_cp_none_pick(+gt: Bool, +k: Nat, +prev: M.Slot, +rest: +List<M.UndoEntry>, +es: +List<M.OvEntry>, +cp: Nat, ih: {M.Overlay.cp_of(M.Overlay.unwind(rest, M.Overlay.restore_slot(es, k, prev), cp)) == None{} : Maybe<&2, Nat>}) -> {M.Overlay.cp_of(Bool.pick(M.Overlay, gt, M.Overlay.unwind(rest, M.Overlay.restore_slot(es, k, prev), cp), M.Overlay{es, Con{M.UndoEntry{k, prev}, rest}, None{}})) == None{} : Maybe<&2, Nat>}:
  match gt:
    case False{}:
      {==}
    case True{}:
      ih

def unwind_cp_none(+u: +List<M.UndoEntry>, +es: +List<M.OvEntry>, +cp: Nat) -> {M.Overlay.cp_of(M.Overlay.unwind(u, es, cp)) == None{} : Maybe<&2, Nat>}:
  match u:
    case Nil{}:
      {==}
    case Con{M.UndoEntry{k, prev}, rest}:
      unwind_cp_none_pick(Nat.is_gt(1n+M.Undo.len(rest), cp), k, prev, rest, es, cp, unwind_cp_none(rest, M.Overlay.restore_slot(es, k, prev), cp))

def reset_of_cp_none(+ov: M.Overlay, e: {M.Overlay.cp_of(ov) == None{} : Maybe<&2, Nat>}) -> {M.Overlay.reset(ov) == ov : M.Overlay}:
  match ov:
    case M.Overlay{es, u, cp}:
      %Equal.sym(Maybe<&2, Nat>, cp, None{}, e) : {M.Overlay.reset(M.Overlay{es, u, _}) == M.Overlay{es, u, _} : M.Overlay}
      {==}

def Laws.overlay_reset_twice_idempotent(ov):
  match ov:
    case M.Overlay{es, u, None{}}:
      {==}
    case M.Overlay{es, u, Some{cp}}:
      reset_of_cp_none(M.Overlay.unwind(u, es, cp), unwind_cp_none(u, es, cp))

# Law 3: overlay_done_preserves_mutations_and_clears_savepoint
def Laws.overlay_done_preserves_mutations_and_clears_savepoint(es, u, cp):
  {==}

# Overlay slot_of / remove_key / set_slot / unwind lemmas
def slot_of_remove_nil(+b: Bool) -> {M.Untouched{} == Bool.pick(M.Slot, b, M.Untouched{}, M.Untouched{}) : M.Slot}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def slot_of_remove_go(+eq_hk: Bool, +eq_qk: Bool, +hk: Nat, +hs: M.Slot, +t: +List<M.OvEntry>, +k: Nat, +q: Nat, eh: {Nat.is_eq(hk, k) == eq_hk : Bool}, eq: {Nat.is_eq(q, k) == eq_qk : Bool}, ih: {M.Overlay.slot_of(M.Overlay.remove_key(t, k), q) == Bool.pick(M.Slot, eq_qk, M.Untouched{}, M.Overlay.slot_of(t, q)) : M.Slot}) -> {M.Overlay.slot_of(Bool.pick(+List<M.OvEntry>, eq_hk, M.Overlay.remove_key(t, k), Con{M.OvEntry{hk, hs}, M.Overlay.remove_key(t, k)}), q) == Bool.pick(M.Slot, eq_qk, M.Untouched{}, Bool.pick(M.Slot, Nat.is_eq(q, hk), hs, M.Overlay.slot_of(t, q))) : M.Slot}:
  match eq_hk eq_qk:
    case True{} True{}:
      ih
    case True{} False{}:
      +hk_eq_k = N.is_eq_sound(hk, k, eh)
      +q_ne_hk = Equal.trans(Bool, Nat.is_eq(q, hk), Nat.is_eq(q, k), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(q, x), hk, k, hk_eq_k), eq)
      %Equal.sym(Bool, Nat.is_eq(q, hk), False{}, q_ne_hk) : {M.Overlay.slot_of(M.Overlay.remove_key(t, k), q) == Bool.pick(M.Slot, _, hs, M.Overlay.slot_of(t, q)) : M.Slot}
      ih
    case False{} True{}:
      +q_eq_k = N.is_eq_sound(q, k, eq)
      +q_ne_hk = Equal.trans(Bool, Nat.is_eq(q, hk), Nat.is_eq(hk, q), False{}, cmp_eq_sym(q, hk), Equal.trans(Bool, Nat.is_eq(hk, q), Nat.is_eq(hk, k), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(hk, x), q, k, q_eq_k), eh))
      %Equal.sym(Bool, Nat.is_eq(q, hk), False{}, q_ne_hk) : {Bool.pick(M.Slot, _, hs, M.Overlay.slot_of(M.Overlay.remove_key(t, k), q)) == M.Untouched{} : M.Slot}
      ih
    case False{} False{}:
      Equal.cong(M.Slot, M.Slot, r => Bool.pick(M.Slot, Nat.is_eq(q, hk), hs, r), M.Overlay.slot_of(M.Overlay.remove_key(t, k), q), M.Overlay.slot_of(t, q), ih)

def slot_of_remove(+es: +List<M.OvEntry>, +k: Nat, +q: Nat) -> {M.Overlay.slot_of(M.Overlay.remove_key(es, k), q) == Bool.pick(M.Slot, Nat.is_eq(q, k), M.Untouched{}, M.Overlay.slot_of(es, q)) : M.Slot}:
  match es:
    case Nil{}:
      slot_of_remove_nil(Nat.is_eq(q, k))
    case Con{M.OvEntry{hk, hs}, t}:
      slot_of_remove_go(Nat.is_eq(hk, k), Nat.is_eq(q, k), hk, hs, t, k, q, {==}, {==}, slot_of_remove(t, k, q))

def slot_of_set_go(+b: Bool, +es: +List<M.OvEntry>, +k: Nat, +s: M.Slot, +q: Nat, eq: {Nat.is_eq(q, k) == b : Bool}) -> {Bool.pick(M.Slot, b, s, M.Overlay.slot_of(M.Overlay.remove_key(es, k), q)) == Bool.pick(M.Slot, b, s, M.Overlay.slot_of(es, q)) : M.Slot}:
  match b:
    case True{}:
      {==}
    case False{}:
      Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.remove_key(es, k), q), Bool.pick(M.Slot, Nat.is_eq(q, k), M.Untouched{}, M.Overlay.slot_of(es, q)), M.Overlay.slot_of(es, q), slot_of_remove(es, k, q), Equal.cong(Bool, M.Slot, x => Bool.pick(M.Slot, x, M.Untouched{}, M.Overlay.slot_of(es, q)), Nat.is_eq(q, k), False{}, eq))

def slot_of_set(+es: +List<M.OvEntry>, +k: Nat, +s: M.Slot, +q: Nat) -> {M.Overlay.slot_of(M.Overlay.set_slot(es, k, s), q) == Bool.pick(M.Slot, Nat.is_eq(q, k), s, M.Overlay.slot_of(es, q)) : M.Slot}:
  slot_of_set_go(Nat.is_eq(q, k), es, k, s, q, {==})

def restore_slot_is_set(+es: +List<M.OvEntry>, +k: Nat, +prev: M.Slot) -> {M.Overlay.restore_slot(es, k, prev) == M.Overlay.set_slot(es, k, prev) : +List<M.OvEntry>}:
  match prev:
    case M.Untouched{}:
      {==}
    case M.Touched{sp}:
      {==}

def slot_of_restore_after_set_go(+b: Bool, +es: +List<M.OvEntry>, +k: Nat, +s: M.Slot, +q: Nat, eq: {Nat.is_eq(q, k) == b : Bool}) -> {Bool.pick(M.Slot, b, M.Overlay.slot_of(es, k), Bool.pick(M.Slot, b, s, M.Overlay.slot_of(es, q))) == M.Overlay.slot_of(es, q) : M.Slot}:
  match b:
    case True{}:
      Equal.cong(Nat, M.Slot, x => M.Overlay.slot_of(es, x), k, q, Equal.sym(Nat, q, k, N.is_eq_sound(q, k, eq)))
    case False{}:
      {==}

def slot_of_restore_after_set(+es: +List<M.OvEntry>, +k: Nat, +s: M.Slot, +q: Nat) -> {M.Overlay.slot_of(M.Overlay.restore_slot(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k)), q) == M.Overlay.slot_of(es, q) : M.Slot}:
  +e1 = Equal.cong(+List<M.OvEntry>, M.Slot, xs => M.Overlay.slot_of(xs, q), M.Overlay.restore_slot(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k)), M.Overlay.set_slot(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k)), restore_slot_is_set(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k)))
  +e2 = slot_of_set(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k), q)
  +e3 = Equal.cong(M.Slot, M.Slot, r => Bool.pick(M.Slot, Nat.is_eq(q, k), M.Overlay.slot_of(es, k), r), M.Overlay.slot_of(M.Overlay.set_slot(es, k, s), q), Bool.pick(M.Slot, Nat.is_eq(q, k), s, M.Overlay.slot_of(es, q)), slot_of_set(es, k, s, q))
  +e4 = slot_of_restore_after_set_go(Nat.is_eq(q, k), es, k, s, q, {==})
  Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.restore_slot(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k)), q), M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k)), q), M.Overlay.slot_of(es, q), e1, Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k)), q), Bool.pick(M.Slot, Nat.is_eq(q, k), M.Overlay.slot_of(es, k), M.Overlay.slot_of(M.Overlay.set_slot(es, k, s), q)), M.Overlay.slot_of(es, q), e2, Equal.trans(M.Slot, Bool.pick(M.Slot, Nat.is_eq(q, k), M.Overlay.slot_of(es, k), M.Overlay.slot_of(M.Overlay.set_slot(es, k, s), q)), Bool.pick(M.Slot, Nat.is_eq(q, k), M.Overlay.slot_of(es, k), Bool.pick(M.Slot, Nat.is_eq(q, k), s, M.Overlay.slot_of(es, q))), M.Overlay.slot_of(es, q), e3, e4)))

def unwind_ext_pick(+gt: Bool, +u: +List<M.UndoEntry>, +k: Nat, +prev: M.Slot, +e1: +List<M.OvEntry>, +e2: +List<M.OvEntry>, +cp: Nat, +q: Nat, eq_all: @+x:Nat -> {M.Overlay.slot_of(e1, x) == M.Overlay.slot_of(e2, x) : M.Slot}, ih: (@+x:Nat -> {M.Overlay.slot_of(M.Overlay.restore_slot(e1, k, prev), x) == M.Overlay.slot_of(M.Overlay.restore_slot(e2, k, prev), x) : M.Slot}) -> {M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, M.Overlay.restore_slot(e1, k, prev), cp)), q) == M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, M.Overlay.restore_slot(e2, k, prev), cp)), q) : M.Slot}) -> {M.Overlay.slot_of(M.Overlay.entries_of(Bool.pick(M.Overlay, gt, M.Overlay.unwind(u, M.Overlay.restore_slot(e1, k, prev), cp), M.Overlay{e1, Con{M.UndoEntry{k, prev}, u}, None{}})), q) == M.Overlay.slot_of(M.Overlay.entries_of(Bool.pick(M.Overlay, gt, M.Overlay.unwind(u, M.Overlay.restore_slot(e2, k, prev), cp), M.Overlay{e2, Con{M.UndoEntry{k, prev}, u}, None{}})), q) : M.Slot}:
  match gt:
    case False{}:
      eq_all(q)
    case True{}:
      ih(+x => Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.restore_slot(e1, k, prev), x), Bool.pick(M.Slot, Nat.is_eq(x, k), prev, M.Overlay.slot_of(e1, x)), M.Overlay.slot_of(M.Overlay.restore_slot(e2, k, prev), x), Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.restore_slot(e1, k, prev), x), M.Overlay.slot_of(M.Overlay.set_slot(e1, k, prev), x), Bool.pick(M.Slot, Nat.is_eq(x, k), prev, M.Overlay.slot_of(e1, x)), Equal.cong(+List<M.OvEntry>, M.Slot, xs => M.Overlay.slot_of(xs, x), M.Overlay.restore_slot(e1, k, prev), M.Overlay.set_slot(e1, k, prev), restore_slot_is_set(e1, k, prev)), slot_of_set(e1, k, prev, x)), Equal.trans(M.Slot, Bool.pick(M.Slot, Nat.is_eq(x, k), prev, M.Overlay.slot_of(e1, x)), Bool.pick(M.Slot, Nat.is_eq(x, k), prev, M.Overlay.slot_of(e2, x)), M.Overlay.slot_of(M.Overlay.restore_slot(e2, k, prev), x), Equal.cong(M.Slot, M.Slot, r => Bool.pick(M.Slot, Nat.is_eq(x, k), prev, r), M.Overlay.slot_of(e1, x), M.Overlay.slot_of(e2, x), eq_all(x)), Equal.sym(M.Slot, M.Overlay.slot_of(M.Overlay.restore_slot(e2, k, prev), x), Bool.pick(M.Slot, Nat.is_eq(x, k), prev, M.Overlay.slot_of(e2, x)), Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.restore_slot(e2, k, prev), x), M.Overlay.slot_of(M.Overlay.set_slot(e2, k, prev), x), Bool.pick(M.Slot, Nat.is_eq(x, k), prev, M.Overlay.slot_of(e2, x)), Equal.cong(+List<M.OvEntry>, M.Slot, xs => M.Overlay.slot_of(xs, x), M.Overlay.restore_slot(e2, k, prev), M.Overlay.set_slot(e2, k, prev), restore_slot_is_set(e2, k, prev)), slot_of_set(e2, k, prev, x))))))

def unwind_ext(+u: +List<M.UndoEntry>, +e1: +List<M.OvEntry>, +e2: +List<M.OvEntry>, +cp: Nat, +q: Nat, eq_all: @+x:Nat -> {M.Overlay.slot_of(e1, x) == M.Overlay.slot_of(e2, x) : M.Slot}) -> {M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, e1, cp)), q) == M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, e2, cp)), q) : M.Slot}:
  match u:
    case Nil{}:
      eq_all(q)
    case Con{M.UndoEntry{k, prev}, rest}:
      unwind_ext_pick(Nat.is_gt(1n+M.Undo.len(rest), cp), rest, k, prev, e1, e2, cp, q, eq_all, h => unwind_ext(rest, M.Overlay.restore_slot(e1, k, prev), M.Overlay.restore_slot(e2, k, prev), cp, q, h))

def unwind_at_len(+u: +List<M.UndoEntry>, +es: +List<M.OvEntry>) -> {M.Overlay.unwind(u, es, M.Undo.len(u)) == M.Overlay{es, u, None{}} : M.Overlay}:
  match u:
    case Nil{}:
      {==}
    case Con{M.UndoEntry{k, prev}, rest}:
      %Equal.sym(Bool, Nat.is_gt(1n+M.Undo.len(rest), 1n+M.Undo.len(rest)), False{}, gt_self_false(1n+M.Undo.len(rest))) : {Bool.pick(M.Overlay, _, M.Overlay.unwind(rest, M.Overlay.restore_slot(es, k, prev), 1n+M.Undo.len(rest)), M.Overlay{es, Con{M.UndoEntry{k, prev}, rest}, None{}}) == M.Overlay{es, Con{M.UndoEntry{k, prev}, rest}, None{}} : M.Overlay}
      {==}

def apply_op_unwind_one(+es: +List<M.OvEntry>, +u: +List<M.UndoEntry>, +cp: Nat, +k: Nat, +s: M.Slot, +q: Nat, le: {Nat.is_le(cp, M.Undo.len(u)) == True{} : Bool}) -> {M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(Con{M.UndoEntry{k, M.Overlay.slot_of(es, k)}, u}, M.Overlay.set_slot(es, k, s), cp)), q) == M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, es, cp)), q) : M.Slot}:
  +gt_t = gt_of_le_succ(cp, M.Undo.len(u), le)
  %Equal.sym(Bool, Nat.is_gt(1n+M.Undo.len(u), cp), True{}, gt_t) : {M.Overlay.slot_of(M.Overlay.entries_of(Bool.pick(M.Overlay, _, M.Overlay.unwind(u, M.Overlay.restore_slot(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k)), cp), M.Overlay{M.Overlay.set_slot(es, k, s), Con{M.UndoEntry{k, M.Overlay.slot_of(es, k)}, u}, None{}})), q) == M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, es, cp)), q) : M.Slot}
  unwind_ext(u, M.Overlay.restore_slot(M.Overlay.set_slot(es, k, s), k, M.Overlay.slot_of(es, k)), es, cp, q, +x => slot_of_restore_after_set(es, k, s, x))

def apply_ops_reset_inv(+ops: +List<M.OvOp>, +es: +List<M.OvEntry>, +u: +List<M.UndoEntry>, +cp: Nat, +q: Nat, +le: {Nat.is_le(cp, M.Undo.len(u)) == True{} : Bool}) -> {M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.reset(M.Overlay.apply_ops(ops, M.Overlay{es, u, Some{cp}}))), q) == M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, es, cp)), q) : M.Slot}:
  match ops:
    case Nil{}:
      {==}
    case Con{M.OvPut{k, v}, rest}:
      +le1 = A.le_trans(cp, M.Undo.len(u), 1n+M.Undo.len(u), le, A.le_succ(M.Undo.len(u)))
      +ih = apply_ops_reset_inv(rest, M.Overlay.set_slot(es, k, M.Touched{M.Live{v}}), Con{M.UndoEntry{k, M.Overlay.slot_of(es, k)}, u}, cp, q, le1)
      Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.reset(M.Overlay.apply_ops(rest, M.Overlay.put(M.Overlay{es, u, Some{cp}}, k, v)))), q), M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(Con{M.UndoEntry{k, M.Overlay.slot_of(es, k)}, u}, M.Overlay.set_slot(es, k, M.Touched{M.Live{v}}), cp)), q), M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, es, cp)), q), ih, apply_op_unwind_one(es, u, cp, k, M.Touched{M.Live{v}}, q, le))
    case Con{M.OvDel{k}, rest}:
      +le1 = A.le_trans(cp, M.Undo.len(u), 1n+M.Undo.len(u), le, A.le_succ(M.Undo.len(u)))
      +ih = apply_ops_reset_inv(rest, M.Overlay.set_slot(es, k, M.Touched{M.Deleted{}}), Con{M.UndoEntry{k, M.Overlay.slot_of(es, k)}, u}, cp, q, le1)
      Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.reset(M.Overlay.apply_ops(rest, M.Overlay.delete(M.Overlay{es, u, Some{cp}}, k)))), q), M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(Con{M.UndoEntry{k, M.Overlay.slot_of(es, k)}, u}, M.Overlay.set_slot(es, k, M.Touched{M.Deleted{}}), cp)), q), M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, es, cp)), q), ih, apply_op_unwind_one(es, u, cp, k, M.Touched{M.Deleted{}}, q, le))

# Law 4: overlay_save_ops_reset_restores_slots
def Laws.overlay_save_ops_reset_restores_slots(ov, ops, q):
  match ov:
    case M.Overlay{es, u, cp}:
      +h1 = apply_ops_reset_inv(ops, es, u, M.Undo.len(u), q, A.le_refl(M.Undo.len(u)))
      +h2 = Equal.cong(M.Overlay, M.Slot, o => M.Overlay.slot_of(M.Overlay.entries_of(o), q), M.Overlay.unwind(u, es, M.Undo.len(u)), M.Overlay{es, u, None{}}, unwind_at_len(u, es))
      Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.reset(M.Overlay.apply_ops(ops, M.Overlay{es, u, Some{M.Undo.len(u)}}))), q), M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.unwind(u, es, M.Undo.len(u))), q), M.Overlay.slot_of(es, q), h1, h2)

# Patch sorting, remove, and lookup lemmas
def patch_all_gt_weaken(+p: +List<M.PatchItem>, +a: Nat, +b: Nat, +ab: {Nat.is_lt(a, b) == True{} : Bool}, +gt: {M.Patch.all_gt(p, b) == True{} : Bool}) -> {M.Patch.all_gt(p, a) == True{} : Bool}:
  match p:
    case Nil{}:
      {==}
    case Con{M.PatchItem{hk, _}, t}:
      +b_lt_hk = and_true_l(Nat.is_lt(b, hk), M.Patch.all_gt(t, hk), gt)
      +t_gt = and_true_r(Nat.is_lt(b, hk), M.Patch.all_gt(t, hk), gt)
      and_intro(Nat.is_lt(a, hk), M.Patch.all_gt(t, hk), cmp_lt_trans(a, b, hk, ab, b_lt_hk), t_gt)

def patch_sorted_tail(+hk: Nat, +t: +List<M.PatchItem>, +gt: {M.Patch.all_gt(t, hk) == True{} : Bool}) -> {M.Patch.is_strictly_sorted(t) == True{} : Bool}:
  match t:
    case Nil{}:
      {==}
    case Con{M.PatchItem{hk2, _}, t2}:
      and_true_r(Nat.is_lt(hk, hk2), M.Patch.all_gt(t2, hk2), gt)

def patch_remove_all_gt_pick(+eq: Bool, +hk: Nat, +hop: M.PatchOp, +t: +List<M.PatchItem>, +k: Nat, +lo: Nat, +lo_hk: {Nat.is_lt(lo, hk) == True{} : Bool}, +t_gt: {M.Patch.all_gt(t, hk) == True{} : Bool}, +ih_lo: {M.Patch.all_gt(M.Patch.remove(t, k), lo) == True{} : Bool}, +ih_hk: {M.Patch.all_gt(M.Patch.remove(t, k), hk) == True{} : Bool}) -> {M.Patch.all_gt(Bool.pick(+List<M.PatchItem>, eq, M.Patch.remove(t, k), Con{M.PatchItem{hk, hop}, M.Patch.remove(t, k)}), lo) == True{} : Bool}:
  match eq:
    case True{}:
      ih_lo
    case False{}:
      and_intro(Nat.is_lt(lo, hk), M.Patch.all_gt(M.Patch.remove(t, k), hk), lo_hk, ih_hk)

def patch_remove_all_gt(+p: +List<M.PatchItem>, +k: Nat, +lo: Nat, +gt: {M.Patch.all_gt(p, lo) == True{} : Bool}) -> {M.Patch.all_gt(M.Patch.remove(p, k), lo) == True{} : Bool}:
  match p:
    case Nil{}:
      {==}
    case Con{M.PatchItem{hk, hop}, t}:
      +lo_hk = and_true_l(Nat.is_lt(lo, hk), M.Patch.all_gt(t, hk), gt)
      +t_gt = and_true_r(Nat.is_lt(lo, hk), M.Patch.all_gt(t, hk), gt)
      patch_remove_all_gt_pick(Nat.is_eq(hk, k), hk, hop, t, k, lo, lo_hk, t_gt, patch_remove_all_gt(t, k, lo, patch_all_gt_weaken(t, lo, hk, lo_hk, t_gt)), patch_remove_all_gt(t, k, hk, t_gt))

def patch_remove_sorted_pick(+eq: Bool, +hk: Nat, +hop: M.PatchOp, +t: +List<M.PatchItem>, +k: Nat, +ih_s: {M.Patch.is_strictly_sorted(M.Patch.remove(t, k)) == True{} : Bool}, +ih_gt: {M.Patch.all_gt(M.Patch.remove(t, k), hk) == True{} : Bool}) -> {M.Patch.is_strictly_sorted(Bool.pick(+List<M.PatchItem>, eq, M.Patch.remove(t, k), Con{M.PatchItem{hk, hop}, M.Patch.remove(t, k)})) == True{} : Bool}:
  match eq:
    case True{}:
      ih_s
    case False{}:
      ih_gt

def patch_remove_preserves_sorted(+p: +List<M.PatchItem>, +k: Nat, +sorted: {M.Patch.is_strictly_sorted(p) == True{} : Bool}) -> {M.Patch.is_strictly_sorted(M.Patch.remove(p, k)) == True{} : Bool}:
  match p:
    case Nil{}:
      {==}
    case Con{M.PatchItem{hk, hop}, t}:
      patch_remove_sorted_pick(Nat.is_eq(hk, k), hk, hop, t, k, patch_remove_preserves_sorted(t, k, patch_sorted_tail(hk, t, sorted)), patch_remove_all_gt(t, k, hk, sorted))

def patch_insert_all_gt_go(+c: Cmp, +k: Nat, +op: M.PatchOp, +hk: Nat, +hop: M.PatchOp, +t: +List<M.PatchItem>, +lo: Nat, +ec: {Nat.cmp(k, hk) == c : Cmp}, +lo_k: {Nat.is_lt(lo, k) == True{} : Bool}, +lo_hk: {Nat.is_lt(lo, hk) == True{} : Bool}, +t_gt: {M.Patch.all_gt(t, hk) == True{} : Bool}, ih: {Nat.is_lt(hk, k) == True{} : Bool} -> {M.Patch.all_gt(M.Patch.insert_sorted(t, k, op), hk) == True{} : Bool}) -> {M.Patch.all_gt(M.Patch.insert_sorted.cmp(c, k, op, hk, hop, t, M.Patch.insert_sorted(t, k, op)), lo) == True{} : Bool}:
  match c:
    case LT{}:
      and_intro(Nat.is_lt(lo, k), Bool.and(Nat.is_lt(k, hk), M.Patch.all_gt(t, hk)), lo_k, and_intro(Nat.is_lt(k, hk), M.Patch.all_gt(t, hk), cmp_lt_is_lt(k, hk, ec), t_gt))
    case EQ{}:
      +k_eq_hk = cmp_eq_is_eq(k, hk, ec)
      %Equal.sym(Nat, k, hk, k_eq_hk) : {Bool.and(Nat.is_lt(lo, _), M.Patch.all_gt(t, _)) == True{} : Bool}
      and_intro(Nat.is_lt(lo, hk), M.Patch.all_gt(t, hk), lo_hk, t_gt)
    case GT{}:
      +hk_lt_k = cmp_gt_is_lt(k, hk, ec)
      and_intro(Nat.is_lt(lo, hk), M.Patch.all_gt(M.Patch.insert_sorted(t, k, op), hk), lo_hk, ih(hk_lt_k))

def patch_insert_all_gt(+p: +List<M.PatchItem>, +k: Nat, +op: M.PatchOp, +lo: Nat, +lo_k: {Nat.is_lt(lo, k) == True{} : Bool}, +p_gt: {M.Patch.all_gt(p, lo) == True{} : Bool}) -> {M.Patch.all_gt(M.Patch.insert_sorted(p, k, op), lo) == True{} : Bool}:
  match p:
    case Nil{}:
      and_intro(Nat.is_lt(lo, k), True{}, lo_k, {==})
    case Con{M.PatchItem{hk, hop}, t}:
      +lo_hk = and_true_l(Nat.is_lt(lo, hk), M.Patch.all_gt(t, hk), p_gt)
      +t_gt = and_true_r(Nat.is_lt(lo, hk), M.Patch.all_gt(t, hk), p_gt)
      patch_insert_all_gt_go(Nat.cmp(k, hk), k, op, hk, hop, t, lo, {==}, lo_k, lo_hk, t_gt, h => patch_insert_all_gt(t, k, op, hk, h, t_gt))

def patch_insert_sorted_go(+c: Cmp, +k: Nat, +op: M.PatchOp, +hk: Nat, +hop: M.PatchOp, +t: +List<M.PatchItem>, +ec: {Nat.cmp(k, hk) == c : Cmp}, +t_gt: {M.Patch.all_gt(t, hk) == True{} : Bool}) -> {M.Patch.is_strictly_sorted(M.Patch.insert_sorted.cmp(c, k, op, hk, hop, t, M.Patch.insert_sorted(t, k, op))) == True{} : Bool}:
  match c:
    case LT{}:
      and_intro(Nat.is_lt(k, hk), M.Patch.all_gt(t, hk), cmp_lt_is_lt(k, hk, ec), t_gt)
    case EQ{}:
      +k_eq_hk = cmp_eq_is_eq(k, hk, ec)
      %Equal.sym(Nat, k, hk, k_eq_hk) : {M.Patch.all_gt(t, _) == True{} : Bool}
      t_gt
    case GT{}:
      patch_insert_all_gt(t, k, op, hk, cmp_gt_is_lt(k, hk, ec), t_gt)

def patch_insert_preserves_sorted(+p: +List<M.PatchItem>, +k: Nat, +op: M.PatchOp, +sorted: {M.Patch.is_strictly_sorted(p) == True{} : Bool}) -> {M.Patch.is_strictly_sorted(M.Patch.insert_sorted(p, k, op)) == True{} : Bool}:
  match p:
    case Nil{}:
      {==}
    case Con{M.PatchItem{hk, hop}, t}:
      patch_insert_sorted_go(Nat.cmp(k, hk), k, op, hk, hop, t, {==}, sorted)

def into_patch_entries_sorted(+es: +List<M.OvEntry>) -> {M.Patch.is_strictly_sorted(M.Overlay.into_patch_entries(es)) == True{} : Bool}:
  match es:
    case Nil{}:
      {==}
    case Con{M.OvEntry{k, M.Untouched{}}, t}:
      patch_remove_preserves_sorted(M.Overlay.into_patch_entries(t), k, into_patch_entries_sorted(t))
    case Con{M.OvEntry{k, M.Touched{M.Live{v}}}, t}:
      patch_insert_preserves_sorted(M.Overlay.into_patch_entries(t), k, M.PatchPut{v}, into_patch_entries_sorted(t))
    case Con{M.OvEntry{k, M.Touched{M.Deleted{}}}, t}:
      patch_insert_preserves_sorted(M.Overlay.into_patch_entries(t), k, M.PatchDel{}, into_patch_entries_sorted(t))

def patch_lookup_remove_nil(+b: Bool) -> {None{} == Bool.pick(Maybe<&2, M.PatchOp>, b, None{}, None{}) : Maybe<&2, M.PatchOp>}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def patch_lookup_remove_go(+eq_hk: Bool, +eq_qk: Bool, +hk: Nat, +hop: M.PatchOp, +t: +List<M.PatchItem>, +k: Nat, +q: Nat, +eh: {Nat.is_eq(hk, k) == eq_hk : Bool}, +eq: {Nat.is_eq(q, k) == eq_qk : Bool}, +ih: {M.Patch.lookup(M.Patch.remove(t, k), q) == Bool.pick(Maybe<&2, M.PatchOp>, eq_qk, None{}, M.Patch.lookup(t, q)) : Maybe<&2, M.PatchOp>}) -> {M.Patch.lookup(Bool.pick(+List<M.PatchItem>, eq_hk, M.Patch.remove(t, k), Con{M.PatchItem{hk, hop}, M.Patch.remove(t, k)}), q) == Bool.pick(Maybe<&2, M.PatchOp>, eq_qk, None{}, Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, hk), Some{hop}, M.Patch.lookup(t, q))) : Maybe<&2, M.PatchOp>}:
  match eq_hk eq_qk:
    case True{} True{}:
      ih
    case True{} False{}:
      +hk_eq_k = N.is_eq_sound(hk, k, eh)
      +q_ne_hk = Equal.trans(Bool, Nat.is_eq(q, hk), Nat.is_eq(q, k), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(q, x), hk, k, hk_eq_k), eq)
      %Equal.sym(Bool, Nat.is_eq(q, hk), False{}, q_ne_hk) : {M.Patch.lookup(M.Patch.remove(t, k), q) == Bool.pick(Maybe<&2, M.PatchOp>, _, Some{hop}, M.Patch.lookup(t, q)) : Maybe<&2, M.PatchOp>}
      ih
    case False{} True{}:
      +q_eq_k = N.is_eq_sound(q, k, eq)
      +q_ne_hk = Equal.trans(Bool, Nat.is_eq(q, hk), Nat.is_eq(hk, q), False{}, cmp_eq_sym(q, hk), Equal.trans(Bool, Nat.is_eq(hk, q), Nat.is_eq(hk, k), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(hk, x), q, k, q_eq_k), eh))
      %Equal.sym(Bool, Nat.is_eq(q, hk), False{}, q_ne_hk) : {Bool.pick(Maybe<&2, M.PatchOp>, _, Some{hop}, M.Patch.lookup(M.Patch.remove(t, k), q)) == None{} : Maybe<&2, M.PatchOp>}
      ih
    case False{} False{}:
      Equal.cong(Maybe<&2, M.PatchOp>, Maybe<&2, M.PatchOp>, r => Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, hk), Some{hop}, r), M.Patch.lookup(M.Patch.remove(t, k), q), M.Patch.lookup(t, q), ih)

def patch_lookup_remove(+p: +List<M.PatchItem>, +k: Nat, +q: Nat) -> {M.Patch.lookup(M.Patch.remove(p, k), q) == Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), None{}, M.Patch.lookup(p, q)) : Maybe<&2, M.PatchOp>}:
  match p:
    case Nil{}:
      patch_lookup_remove_nil(Nat.is_eq(q, k))
    case Con{M.PatchItem{hk, hop}, t}:
      patch_lookup_remove_go(Nat.is_eq(hk, k), Nat.is_eq(q, k), hk, hop, t, k, q, {==}, {==}, patch_lookup_remove(t, k, q))

def patch_lookup_insert_eq_branch(+b: Bool, +op: M.PatchOp, +hop: M.PatchOp, +rest: Maybe<&2, M.PatchOp>) -> {Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op}, rest) == Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op}, Bool.pick(Maybe<&2, M.PatchOp>, b, Some{hop}, rest)) : Maybe<&2, M.PatchOp>}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def patch_lookup_insert_gt_branch(+eq_qhk: Bool, +eq_qk: Bool, +hk: Nat, +k: Nat, +op: M.PatchOp, +hop: M.PatchOp, +t: +List<M.PatchItem>, +q: Nat, +hk_lt_k: {Nat.is_lt(hk, k) == True{} : Bool}, +e1: {Nat.is_eq(q, hk) == eq_qhk : Bool}, +e2: {Nat.is_eq(q, k) == eq_qk : Bool}, +ih: {M.Patch.lookup(M.Patch.insert_sorted(t, k, op), q) == Bool.pick(Maybe<&2, M.PatchOp>, eq_qk, Some{op}, M.Patch.lookup(t, q)) : Maybe<&2, M.PatchOp>}) -> {Bool.pick(Maybe<&2, M.PatchOp>, eq_qhk, Some{hop}, M.Patch.lookup(M.Patch.insert_sorted(t, k, op), q)) == Bool.pick(Maybe<&2, M.PatchOp>, eq_qk, Some{op}, Bool.pick(Maybe<&2, M.PatchOp>, eq_qhk, Some{hop}, M.Patch.lookup(t, q))) : Maybe<&2, M.PatchOp>}:
  match eq_qhk eq_qk:
    case True{} True{}:
      +q_eq_hk = N.is_eq_sound(q, hk, e1)
      +q_eq_k = N.is_eq_sound(q, k, e2)
      +hk_eq_k = Equal.trans(Nat, hk, q, k, Equal.sym(Nat, q, hk, q_eq_hk), q_eq_k)
      +lt_self = Equal.trans(Bool, Nat.is_lt(k, k), Nat.is_lt(hk, k), True{}, Equal.cong(Nat, Bool, x => Nat.is_lt(x, k), k, hk, Equal.sym(Nat, hk, k, hk_eq_k)), hk_lt_k)
      Empty.absurd({Some{hop} == Some{op} : Maybe<&2, M.PatchOp>}, lt_self_absurd(k, lt_self))
    case True{} False{}:
      {==}
    case False{} True{}:
      ih
    case False{} False{}:
      ih

def patch_lookup_insert_go(+c: Cmp, +k: Nat, +op: M.PatchOp, +hk: Nat, +hop: M.PatchOp, +t: +List<M.PatchItem>, +q: Nat, +ec: {Nat.cmp(k, hk) == c : Cmp}, +ih: {M.Patch.lookup(M.Patch.insert_sorted(t, k, op), q) == Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{op}, M.Patch.lookup(t, q)) : Maybe<&2, M.PatchOp>}) -> {M.Patch.lookup(M.Patch.insert_sorted.cmp(c, k, op, hk, hop, t, M.Patch.insert_sorted(t, k, op)), q) == Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{op}, Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, hk), Some{hop}, M.Patch.lookup(t, q))) : Maybe<&2, M.PatchOp>}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      +k_eq_hk = cmp_eq_is_eq(k, hk, ec)
      %Equal.sym(Nat, k, hk, k_eq_hk) : {Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, _), Some{op}, M.Patch.lookup(t, q)) == Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, _), Some{op}, Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, hk), Some{hop}, M.Patch.lookup(t, q))) : Maybe<&2, M.PatchOp>}
      patch_lookup_insert_eq_branch(Nat.is_eq(q, hk), op, hop, M.Patch.lookup(t, q))
    case GT{}:
      +hk_lt_k = cmp_gt_is_lt(k, hk, ec)
      patch_lookup_insert_gt_branch(Nat.is_eq(q, hk), Nat.is_eq(q, k), hk, k, op, hop, t, q, hk_lt_k, {==}, {==}, ih)

def patch_lookup_insert(+p: +List<M.PatchItem>, +k: Nat, +op: M.PatchOp, +q: Nat) -> {M.Patch.lookup(M.Patch.insert_sorted(p, k, op), q) == Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{op}, M.Patch.lookup(p, q)) : Maybe<&2, M.PatchOp>}:
  match p:
    case Nil{}:
      {==}
    case Con{M.PatchItem{hk, hop}, t}:
      patch_lookup_insert_go(Nat.cmp(k, hk), k, op, hk, hop, t, q, {==}, patch_lookup_insert(t, k, op, q))

def slot_to_patch_op(s: M.Slot) -> Maybe<&2, M.PatchOp>:
  match s:
    case M.Untouched{}:
      None{}
    case M.Touched{M.Live{v}}:
      Some{M.PatchPut{v}}
    case M.Touched{M.Deleted{}}:
      Some{M.PatchDel{}}

def pick_slot_to_patch(+b: Bool, +s: M.Slot, +t: M.Slot) -> {Bool.pick(Maybe<&2, M.PatchOp>, b, slot_to_patch_op(s), slot_to_patch_op(t)) == slot_to_patch_op(Bool.pick(M.Slot, b, s, t)) : Maybe<&2, M.PatchOp>}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def into_patch_lookup_eq_slot(+es: +List<M.OvEntry>, +q: Nat) -> {M.Patch.lookup(M.Overlay.into_patch_entries(es), q) == slot_to_patch_op(M.Overlay.slot_of(es, q)) : Maybe<&2, M.PatchOp>}:
  match es:
    case Nil{}:
      {==}
    case Con{M.OvEntry{k, M.Untouched{}}, t}:
      +h1 = patch_lookup_remove(M.Overlay.into_patch_entries(t), k, q)
      +h2 = Equal.cong(Maybe<&2, M.PatchOp>, Maybe<&2, M.PatchOp>, r => Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), None{}, r), M.Patch.lookup(M.Overlay.into_patch_entries(t), q), slot_to_patch_op(M.Overlay.slot_of(t, q)), into_patch_lookup_eq_slot(t, q))
      Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Patch.remove(M.Overlay.into_patch_entries(t), k), q), Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), None{}, M.Patch.lookup(M.Overlay.into_patch_entries(t), q)), slot_to_patch_op(Bool.pick(M.Slot, Nat.is_eq(q, k), M.Untouched{}, M.Overlay.slot_of(t, q))), h1, Equal.trans(Maybe<&2, M.PatchOp>, Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), None{}, M.Patch.lookup(M.Overlay.into_patch_entries(t), q)), Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), None{}, slot_to_patch_op(M.Overlay.slot_of(t, q))), slot_to_patch_op(Bool.pick(M.Slot, Nat.is_eq(q, k), M.Untouched{}, M.Overlay.slot_of(t, q))), h2, pick_slot_to_patch(Nat.is_eq(q, k), M.Untouched{}, M.Overlay.slot_of(t, q))))
    case Con{M.OvEntry{k, M.Touched{M.Live{v}}}, t}:
      +h1 = patch_lookup_insert(M.Overlay.into_patch_entries(t), k, M.PatchPut{v}, q)
      +h2 = Equal.cong(Maybe<&2, M.PatchOp>, Maybe<&2, M.PatchOp>, r => Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchPut{v}}, r), M.Patch.lookup(M.Overlay.into_patch_entries(t), q), slot_to_patch_op(M.Overlay.slot_of(t, q)), into_patch_lookup_eq_slot(t, q))
      Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Patch.insert_sorted(M.Overlay.into_patch_entries(t), k, M.PatchPut{v}), q), Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchPut{v}}, M.Patch.lookup(M.Overlay.into_patch_entries(t), q)), slot_to_patch_op(Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v}}, M.Overlay.slot_of(t, q))), h1, Equal.trans(Maybe<&2, M.PatchOp>, Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchPut{v}}, M.Patch.lookup(M.Overlay.into_patch_entries(t), q)), Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchPut{v}}, slot_to_patch_op(M.Overlay.slot_of(t, q))), slot_to_patch_op(Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v}}, M.Overlay.slot_of(t, q))), h2, pick_slot_to_patch(Nat.is_eq(q, k), M.Touched{M.Live{v}}, M.Overlay.slot_of(t, q))))
    case Con{M.OvEntry{k, M.Touched{M.Deleted{}}}, t}:
      +h1 = patch_lookup_insert(M.Overlay.into_patch_entries(t), k, M.PatchDel{}, q)
      +h2 = Equal.cong(Maybe<&2, M.PatchOp>, Maybe<&2, M.PatchOp>, r => Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchDel{}}, r), M.Patch.lookup(M.Overlay.into_patch_entries(t), q), slot_to_patch_op(M.Overlay.slot_of(t, q)), into_patch_lookup_eq_slot(t, q))
      Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Patch.insert_sorted(M.Overlay.into_patch_entries(t), k, M.PatchDel{}), q), Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchDel{}}, M.Patch.lookup(M.Overlay.into_patch_entries(t), q)), slot_to_patch_op(Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Deleted{}}, M.Overlay.slot_of(t, q))), h1, Equal.trans(Maybe<&2, M.PatchOp>, Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchDel{}}, M.Patch.lookup(M.Overlay.into_patch_entries(t), q)), Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchDel{}}, slot_to_patch_op(M.Overlay.slot_of(t, q))), slot_to_patch_op(Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Deleted{}}, M.Overlay.slot_of(t, q))), h2, pick_slot_to_patch(Nat.is_eq(q, k), M.Touched{M.Deleted{}}, M.Overlay.slot_of(t, q))))

def overlay_get_via_entries(+ov: M.Overlay, +base: +List<M.Kv>, +k: Nat) -> {M.Overlay.get(ov, base, k) == M.Overlay.get_slot(M.Overlay.slot_of(M.Overlay.entries_of(ov), k), M.KvMap.get(base, k)) : Maybe<&2, Nat>}:
  match ov:
    case M.Overlay{es, u, cp}:
      {==}

def overlay_into_patch_via_entries(+ov: M.Overlay) -> {M.Overlay.into_patch(ov) == M.Overlay.into_patch_entries(M.Overlay.entries_of(ov)) : +List<M.PatchItem>}:
  match ov:
    case M.Overlay{es, u, cp}:
      {==}

# Law 5: overlay_rollback_untouched_falls_through_and_omits_patch
def Laws.overlay_rollback_untouched_falls_through_and_omits_patch(ov, ops, base, k, untouched):
  +ov_r = M.Overlay.reset(M.Overlay.apply_ops(ops, M.Overlay.save(ov)))
  +sl_eq = Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.entries_of(ov_r), k), M.Overlay.slot_of(M.Overlay.entries_of(ov), k), M.Untouched{}, Laws.overlay_save_ops_reset_restores_slots(ov, ops, k), untouched)
  +get_eq = Equal.trans(Maybe<&2, Nat>, M.Overlay.get(ov_r, base, k), M.Overlay.get_slot(M.Overlay.slot_of(M.Overlay.entries_of(ov_r), k), M.KvMap.get(base, k)), M.KvMap.get(base, k), overlay_get_via_entries(ov_r, base, k), Equal.cong(M.Slot, Maybe<&2, Nat>, s => M.Overlay.get_slot(s, M.KvMap.get(base, k)), M.Overlay.slot_of(M.Overlay.entries_of(ov_r), k), M.Untouched{}, sl_eq))
  +pat_eq = Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Overlay.into_patch(ov_r), k), M.Patch.lookup(M.Overlay.into_patch_entries(M.Overlay.entries_of(ov_r)), k), None{}, Equal.cong(+List<M.PatchItem>, Maybe<&2, M.PatchOp>, p => M.Patch.lookup(p, k), M.Overlay.into_patch(ov_r), M.Overlay.into_patch_entries(M.Overlay.entries_of(ov_r)), overlay_into_patch_via_entries(ov_r)), Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Overlay.into_patch_entries(M.Overlay.entries_of(ov_r)), k), slot_to_patch_op(M.Overlay.slot_of(M.Overlay.entries_of(ov_r), k)), None{}, into_patch_lookup_eq_slot(M.Overlay.entries_of(ov_r), k), Equal.cong(M.Slot, Maybe<&2, M.PatchOp>, slot_to_patch_op, M.Overlay.slot_of(M.Overlay.entries_of(ov_r), k), M.Untouched{}, sl_eq)))
  +b1 = same_maybe_nat_sound(M.Overlay.get(ov_r, base, k), M.KvMap.get(base, k), get_eq)
  +b2 = Equal.cong(Maybe<&2, M.PatchOp>, Bool, m => Laws.same_maybe_patch_op(m, None{}), M.Patch.lookup(M.Overlay.into_patch(ov_r), k), None{}, pat_eq)
  and_intro(Laws.same_maybe_nat(M.Overlay.get(ov_r, base, k), M.KvMap.get(base, k)), Laws.same_maybe_patch_op(M.Patch.lookup(M.Overlay.into_patch(ov_r), k), None{}), b1, b2)

# Law 6: overlay_rollback_restores_presave_value
def ov_put_slot(+ov: M.Overlay, +k: Nat, +v0: Nat) -> {M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.put(ov, k, v0)), k) == Bool.pick(M.Slot, Nat.is_eq(k, k), M.Touched{M.Live{v0}}, M.Overlay.slot_of(M.Overlay.entries_of(ov), k)) : M.Slot}:
  match ov:
    case M.Overlay{es, u, cp}:
      slot_of_set(es, k, M.Touched{M.Live{v0}}, k)

def Laws.overlay_rollback_restores_presave_value(ov, ops, base, k, v0):
  +ov1 = M.Overlay.put(ov, k, v0)
  +ov_r = M.Overlay.reset(M.Overlay.apply_ops(ops, M.Overlay.save(ov1)))
  +sl_ov1 = Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.entries_of(ov1), k), Bool.pick(M.Slot, Nat.is_eq(k, k), M.Touched{M.Live{v0}}, M.Overlay.slot_of(M.Overlay.entries_of(ov), k)), M.Touched{M.Live{v0}}, ov_put_slot(ov, k, v0), Equal.cong(Bool, M.Slot, b => Bool.pick(M.Slot, b, M.Touched{M.Live{v0}}, M.Overlay.slot_of(M.Overlay.entries_of(ov), k)), Nat.is_eq(k, k), True{}, N.is_eq_same(k)))
  +sl_eq = Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.entries_of(ov_r), k), M.Overlay.slot_of(M.Overlay.entries_of(ov1), k), M.Touched{M.Live{v0}}, Laws.overlay_save_ops_reset_restores_slots(ov1, ops, k), sl_ov1)
  Equal.trans(Maybe<&2, Nat>, M.Overlay.get(ov_r, base, k), M.Overlay.get_slot(M.Overlay.slot_of(M.Overlay.entries_of(ov_r), k), M.KvMap.get(base, k)), Some{v0}, overlay_get_via_entries(ov_r, base, k), Equal.cong(M.Slot, Maybe<&2, Nat>, s => M.Overlay.get_slot(s, M.KvMap.get(base, k)), M.Overlay.slot_of(M.Overlay.entries_of(ov_r), k), M.Touched{M.Live{v0}}, sl_eq))

# Law 7: overlay_explicit_delete_emits_patch_tombstone
def Laws.overlay_explicit_delete_emits_patch_tombstone(ov, base, k):
  match ov:
    case M.Overlay{es, u, cp}:
      +ov1 = M.Overlay.delete(M.Overlay{es, u, cp}, k)
      +sl_eq = Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Deleted{}}), k), Bool.pick(M.Slot, Nat.is_eq(k, k), M.Touched{M.Deleted{}}, M.Overlay.slot_of(es, k)), M.Touched{M.Deleted{}}, slot_of_set(es, k, M.Touched{M.Deleted{}}, k), Equal.cong(Bool, M.Slot, b => Bool.pick(M.Slot, b, M.Touched{M.Deleted{}}, M.Overlay.slot_of(es, k)), Nat.is_eq(k, k), True{}, N.is_eq_same(k)))
      +get_eq = Equal.cong(M.Slot, Maybe<&2, Nat>, s => M.Overlay.get_slot(s, M.KvMap.get(base, k)), M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Deleted{}}), k), M.Touched{M.Deleted{}}, sl_eq)
      +pat_eq = Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Overlay.into_patch_entries(M.Overlay.set_slot(es, k, M.Touched{M.Deleted{}})), k), slot_to_patch_op(M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Deleted{}}), k)), Some{M.PatchDel{}}, into_patch_lookup_eq_slot(M.Overlay.set_slot(es, k, M.Touched{M.Deleted{}}), k), Equal.cong(M.Slot, Maybe<&2, M.PatchOp>, slot_to_patch_op, M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Deleted{}}), k), M.Touched{M.Deleted{}}, sl_eq))
      +b1 = same_maybe_nat_sound(M.Overlay.get(ov1, base, k), None{}, get_eq)
      +b2 = Equal.cong(Maybe<&2, M.PatchOp>, Bool, m => Laws.same_maybe_patch_op(m, Some{M.PatchDel{}}), M.Patch.lookup(M.Overlay.into_patch(ov1), k), Some{M.PatchDel{}}, pat_eq)
      and_intro(Laws.same_maybe_nat(M.Overlay.get(ov1, base, k), None{}), Laws.same_maybe_patch_op(M.Patch.lookup(M.Overlay.into_patch(ov1), k), Some{M.PatchDel{}}), b1, b2)

# =============================================================================
# 2. Proofs for Laws 8-10 (Lexicographic ChangesHash / Patch Determinism)
# =============================================================================

# Law 8: patch_strictly_sorted_no_dups
def Laws.patch_strictly_sorted_no_dups(ov):
  match ov:
    case M.Overlay{es, u, cp}:
      into_patch_entries_sorted(es)

# Uniqueness of strictly-sorted patches with identical Patch.lookup!
# If p1, p2 are strictly sorted and forall q, Patch.lookup(p1, q) == Patch.lookup(p2, q),
# then p1 == p2!
def patch_lookup_all_gt_none(+p: +List<M.PatchItem>, +lo: Nat, +q: Nat, +q_le_lo: {Nat.is_le(q, lo) == True{} : Bool}, +gt: {M.Patch.all_gt(p, lo) == True{} : Bool}) -> {M.Patch.lookup(p, q) == None{} : Maybe<&2, M.PatchOp>}:
  match p:
    case Nil{}:
      {==}
    case Con{M.PatchItem{hk, hop}, t}:
      +lo_lt_hk = and_true_l(Nat.is_lt(lo, hk), M.Patch.all_gt(t, hk), gt)
      +t_gt = and_true_r(Nat.is_lt(lo, hk), M.Patch.all_gt(t, hk), gt)
      +q_lt_hk = le_lt_trans(q, lo, hk, q_le_lo, lo_lt_hk)
      +eq_f = cmp_lt_to_eq_false(q, hk, q_lt_hk)
      %Equal.sym(Bool, Nat.is_eq(q, hk), False{}, eq_f) : {Bool.pick(Maybe<&2, M.PatchOp>, _, Some{hop}, M.Patch.lookup(t, q)) == None{} : Maybe<&2, M.PatchOp>}
      patch_lookup_all_gt_none(t, hk, q, lt_imp_le(q, hk, q_lt_hk), t_gt)

def some_patch_is_not_none(+op: M.PatchOp, e: {Some{op} == None{} : Maybe<&2, M.PatchOp>}) -> Empty:
  +b = Equal.cong(Maybe<&2, M.PatchOp>, Bool, m => Laws.same_maybe_patch_op(m, None{}), Some{op}, None{}, e)
  N.false_is_not_true(b)

def unwrap_patch_op(+m: Maybe<&2, M.PatchOp>, +d: M.PatchOp) -> M.PatchOp:
  match m:
    case None{}:
      d
    case Some{x}:
      x

def some_patch_inj(+a: M.PatchOp, +b: M.PatchOp, e: {Some{a} == Some{b} : Maybe<&2, M.PatchOp>}) -> {a == b : M.PatchOp}:
  Equal.cong(Maybe<&2, M.PatchOp>, M.PatchOp, m => unwrap_patch_op(m, a), Some{a}, Some{b}, e)

def same_patch_op_refl(+a: M.PatchOp) -> {Laws.same_patch_op(a, a) == True{} : Bool}:
  match a:
    case M.PatchDel{}:
      {==}
    case M.PatchPut{x}:
      N.is_eq_same(x)

def same_maybe_patch_op_refl(+m: Maybe<&2, M.PatchOp>) -> {Laws.same_maybe_patch_op(m, m) == True{} : Bool}:
  match m:
    case None{}:
      {==}
    case Some{x}:
      same_patch_op_refl(x)

def same_maybe_patch_op_sound(+a: Maybe<&2, M.PatchOp>, +b: Maybe<&2, M.PatchOp>, e: {a == b : Maybe<&2, M.PatchOp>}) -> {Laws.same_maybe_patch_op(a, b) == True{} : Bool}:
  %Equal.sym(Maybe<&2, M.PatchOp>, a, b, e) : {Laws.same_maybe_patch_op(_, b) == True{} : Bool}
  same_maybe_patch_op_refl(b)

def same_patch_op_to_eq(+a: M.PatchOp, +b: M.PatchOp, e: {Laws.same_patch_op(a, b) == True{} : Bool}) -> {a == b : M.PatchOp}:
  match a b:
    case M.PatchDel{} M.PatchDel{}:
      {==}
    case M.PatchDel{} M.PatchPut{y}:
      Empty.absurd({M.PatchDel{} == M.PatchPut{y} : M.PatchOp}, N.false_is_not_true(e))
    case M.PatchPut{x} M.PatchDel{}:
      Empty.absurd({M.PatchPut{x} == M.PatchDel{} : M.PatchOp}, N.false_is_not_true(e))
    case M.PatchPut{x} M.PatchPut{y}:
      Equal.cong(Nat, M.PatchOp, z => M.PatchPut{z}, x, y, N.is_eq_sound(x, y, e))

def same_maybe_patch_op_to_eq(+a: Maybe<&2, M.PatchOp>, +b: Maybe<&2, M.PatchOp>, e: {Laws.same_maybe_patch_op(a, b) == True{} : Bool}) -> {a == b : Maybe<&2, M.PatchOp>}:
  match a b:
    case None{} None{}:
      {==}
    case None{} Some{y}:
      Empty.absurd({None{} == Some{y} : Maybe<&2, M.PatchOp>}, N.false_is_not_true(e))
    case Some{x} None{}:
      Empty.absurd({Some{x} == None{} : Maybe<&2, M.PatchOp>}, N.false_is_not_true(e))
    case Some{x} Some{y}:
      Equal.cong(M.PatchOp, Maybe<&2, M.PatchOp>, z => Some{z}, x, y, same_patch_op_to_eq(x, y, e))

def patch_eq_on_keys(+ks: +List<M.PatchItem>, +p1: +List<M.PatchItem>, +p2: +List<M.PatchItem>) -> Bool:
  match ks:
    case Nil{}:
      True{}
    case Con{M.PatchItem{k, _}, t}:
      Bool.and(Laws.same_maybe_patch_op(M.Patch.lookup(p1, k), M.Patch.lookup(p2, k)), patch_eq_on_keys(t, p1, p2))

def patch_eq_on_drop_heads(+ks: +List<M.PatchItem>, +k1: Nat, +k2: Nat, +op1: M.PatchOp, +op2: M.PatchOp, +t1: +List<M.PatchItem>, +t2: +List<M.PatchItem>, +keq: {k1 == k2 : Nat}, +gt: {M.Patch.all_gt(ks, k1) == True{} : Bool}, +eq_ks: {patch_eq_on_keys(ks, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}) == True{} : Bool}) -> {patch_eq_on_keys(ks, t1, t2) == True{} : Bool}:
  match ks:
    case Nil{}:
      {==}
    case Con{M.PatchItem{q, _}, rest}:
      +k1_lt_q = and_true_l(Nat.is_lt(k1, q), M.Patch.all_gt(rest, q), gt)
      +rest_gt = and_true_r(Nat.is_lt(k1, q), M.Patch.all_gt(rest, q), gt)
      +eq_q_b = and_true_l(Laws.same_maybe_patch_op(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, q), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, q)), patch_eq_on_keys(rest, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}), eq_ks)
      +eq_rest = and_true_r(Laws.same_maybe_patch_op(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, q), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, q)), patch_eq_on_keys(rest, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}), eq_ks)
      +q_ne_k1 = Equal.trans(Bool, Nat.is_eq(q, k1), Nat.is_eq(k1, q), False{}, cmp_eq_sym(q, k1), cmp_lt_to_eq_false(k1, q, k1_lt_q))
      +q_ne_k2 = Equal.trans(Bool, Nat.is_eq(q, k2), Nat.is_eq(q, k1), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(q, x), k2, k1, Equal.sym(Nat, k1, k2, keq)), q_ne_k1)
      +h1 = Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op1}, M.Patch.lookup(t1, q)), False{}, Nat.is_eq(q, k1), Equal.sym(Bool, Nat.is_eq(q, k1), False{}, q_ne_k1))
      +h2 = Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op2}, M.Patch.lookup(t2, q)), Nat.is_eq(q, k2), False{}, q_ne_k2)
      +eq_q = same_maybe_patch_op_to_eq(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, q), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, q), eq_q_b)
      +t_eq_q = Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(t1, q), M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, q), M.Patch.lookup(t2, q), h1, Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, q), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, q), M.Patch.lookup(t2, q), eq_q, h2))
      and_intro(Laws.same_maybe_patch_op(M.Patch.lookup(t1, q), M.Patch.lookup(t2, q)), patch_eq_on_keys(rest, t1, t2), same_maybe_patch_op_sound(M.Patch.lookup(t1, q), M.Patch.lookup(t2, q), t_eq_q), patch_eq_on_drop_heads(rest, k1, k2, op1, op2, t1, t2, keq, patch_all_gt_weaken(rest, k1, q, k1_lt_q, rest_gt), eq_rest))

def patch_ext_cmp(+c: Cmp, +k1: Nat, +op1: M.PatchOp, +t1: +List<M.PatchItem>, +k2: Nat, +op2: M.PatchOp, +t2: +List<M.PatchItem>, +ec: {Nat.cmp(k1, k2) == c : Cmp}, +g1: {M.Patch.all_gt(t1, k1) == True{} : Bool}, +g2: {M.Patch.all_gt(t2, k2) == True{} : Bool}, +eq12: {patch_eq_on_keys(Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}) == True{} : Bool}, +eq21: {patch_eq_on_keys(Con{M.PatchItem{k2, op2}, t2}, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}) == True{} : Bool}, ih: {patch_eq_on_keys(t1, t1, t2) == True{} : Bool} -> {patch_eq_on_keys(t2, t1, t2) == True{} : Bool} -> {t1 == t2 : +List<M.PatchItem>}) -> {Con{M.PatchItem{k1, op1}, t1} == Con{M.PatchItem{k2, op2}, t2} : +List<M.PatchItem>}:
  match c:
    case LT{}:
      +k1_lt_k2 = cmp_lt_is_lt(k1, k2, ec)
      +eq_k1_b = and_true_l(Laws.same_maybe_patch_op(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k1)), patch_eq_on_keys(t1, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}), eq12)
      +eq_k1 = same_maybe_patch_op_to_eq(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k1), eq_k1_b)
      +lhs_k1 = Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op1}, M.Patch.lookup(t1, k1)), True{}, Nat.is_eq(k1, k1), Equal.sym(Bool, Nat.is_eq(k1, k1), True{}, N.is_eq_same(k1)))
      +rhs_k1 = Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k1), M.Patch.lookup(t2, k1), None{}, Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op2}, M.Patch.lookup(t2, k1)), Nat.is_eq(k1, k2), False{}, cmp_lt_to_eq_false(k1, k2, k1_lt_k2)), patch_lookup_all_gt_none(t2, k2, k1, lt_imp_le(k1, k2, k1_lt_k2), g2))
      +contra = Equal.trans(Maybe<&2, M.PatchOp>, Some{op1}, M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), None{}, lhs_k1, Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k1), None{}, eq_k1, rhs_k1))
      Empty.absurd({Con{M.PatchItem{k1, op1}, t1} == Con{M.PatchItem{k2, op2}, t2} : +List<M.PatchItem>}, some_patch_is_not_none(op1, contra))
    case GT{}:
      +k2_lt_k1 = cmp_gt_is_lt(k1, k2, ec)
      +eq_k2_b = and_true_l(Laws.same_maybe_patch_op(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k2), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2)), patch_eq_on_keys(t2, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}), eq21)
      +eq_k2 = same_maybe_patch_op_to_eq(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k2), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2), eq_k2_b)
      +rhs_k2 = Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op2}, M.Patch.lookup(t2, k2)), True{}, Nat.is_eq(k2, k2), Equal.sym(Bool, Nat.is_eq(k2, k2), True{}, N.is_eq_same(k2)))
      +lhs_k2 = Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k2), M.Patch.lookup(t1, k2), None{}, Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op1}, M.Patch.lookup(t1, k2)), Nat.is_eq(k2, k1), False{}, cmp_lt_to_eq_false(k2, k1, k2_lt_k1)), patch_lookup_all_gt_none(t1, k1, k2, lt_imp_le(k2, k1, k2_lt_k1), g1))
      +contra = Equal.trans(Maybe<&2, M.PatchOp>, Some{op2}, M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2), None{}, rhs_k2, Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2), M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k2), None{}, Equal.sym(Maybe<&2, M.PatchOp>, M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k2), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2), eq_k2), lhs_k2))
      Empty.absurd({Con{M.PatchItem{k1, op1}, t1} == Con{M.PatchItem{k2, op2}, t2} : +List<M.PatchItem>}, some_patch_is_not_none(op2, contra))
    case EQ{}:
      +keq = cmp_eq_is_eq(k1, k2, ec)
      +eq_k1_b = and_true_l(Laws.same_maybe_patch_op(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k1)), patch_eq_on_keys(t1, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}), eq12)
      +eq_k1 = same_maybe_patch_op_to_eq(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k1), eq_k1_b)
      +eq12_rest = and_true_r(Laws.same_maybe_patch_op(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k1)), patch_eq_on_keys(t1, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}), eq12)
      +eq21_rest = and_true_r(Laws.same_maybe_patch_op(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k2), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2)), patch_eq_on_keys(t2, Con{M.PatchItem{k1, op1}, t1}, Con{M.PatchItem{k2, op2}, t2}), eq21)
      +h1 = Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op1}, M.Patch.lookup(t1, k1)), True{}, Nat.is_eq(k1, k1), Equal.sym(Bool, Nat.is_eq(k1, k1), True{}, N.is_eq_same(k1)))
      +h2 = Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k1), Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(k1, k1), Some{op2}, M.Patch.lookup(t2, k1)), Some{op2}, Equal.cong(Nat, Maybe<&2, M.PatchOp>, x => Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(k1, x), Some{op2}, M.Patch.lookup(t2, k1)), k2, k1, Equal.sym(Nat, k1, k2, keq)), Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op2}, M.Patch.lookup(t2, k1)), Nat.is_eq(k1, k1), True{}, N.is_eq_same(k1)))
      +opeq = some_patch_inj(op1, op2, Equal.trans(Maybe<&2, M.PatchOp>, Some{op1}, M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), Some{op2}, h1, Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k1), Some{op2}, eq_k1, h2)))
      +g2_k1 = Equal.trans(Bool, M.Patch.all_gt(t2, k1), M.Patch.all_gt(t2, k2), True{}, Equal.cong(Nat, Bool, x => M.Patch.all_gt(t2, x), k1, k2, keq), g2)
      +t1_eq = patch_eq_on_drop_heads(t1, k1, k2, op1, op2, t1, t2, keq, g1, eq12_rest)
      +t2_eq = patch_eq_on_drop_heads(t2, k1, k2, op1, op2, t1, t2, keq, g2_k1, eq21_rest)
      +teq = ih(t1_eq, t2_eq)
      %keq : {Con{M.PatchItem{k1, op1}, t1} == Con{M.PatchItem{_, op2}, t2} : +List<M.PatchItem>}
      %opeq : {Con{M.PatchItem{k1, op1}, t1} == Con{M.PatchItem{k1, _}, t2} : +List<M.PatchItem>}
      %teq : {Con{M.PatchItem{k1, op1}, t1} == Con{M.PatchItem{k1, op1}, _} : +List<M.PatchItem>}
      {==}

def patch_ext_sorted(+p1: +List<M.PatchItem>, +p2: +List<M.PatchItem>, +s1: {M.Patch.is_strictly_sorted(p1) == True{} : Bool}, +s2: {M.Patch.is_strictly_sorted(p2) == True{} : Bool}, +eq12: {patch_eq_on_keys(p1, p1, p2) == True{} : Bool}, +eq21: {patch_eq_on_keys(p2, p1, p2) == True{} : Bool}) -> {p1 == p2 : +List<M.PatchItem>}:
  match p1 p2:
    case Nil{} Nil{}:
      {==}
    case Nil{} Con{M.PatchItem{k2, op2}, t2}:
      +eq_k2_b = and_true_l(Laws.same_maybe_patch_op(None{}, M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2)), patch_eq_on_keys(t2, Nil{}, Con{M.PatchItem{k2, op2}, t2}), eq21)
      +eq_k2 = same_maybe_patch_op_to_eq(None{}, M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2), eq_k2_b)
      +h = Equal.trans(Maybe<&2, M.PatchOp>, Some{op2}, M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2), None{}, Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op2}, M.Patch.lookup(t2, k2)), True{}, Nat.is_eq(k2, k2), Equal.sym(Bool, Nat.is_eq(k2, k2), True{}, N.is_eq_same(k2))), Equal.sym(Maybe<&2, M.PatchOp>, None{}, M.Patch.lookup(Con{M.PatchItem{k2, op2}, t2}, k2), eq_k2))
      Empty.absurd({Nil{} == Con{M.PatchItem{k2, op2}, t2} : +List<M.PatchItem>}, some_patch_is_not_none(op2, h))
    case Con{M.PatchItem{k1, op1}, t1} Nil{}:
      +eq_k1_b = and_true_l(Laws.same_maybe_patch_op(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), None{}), patch_eq_on_keys(t1, Con{M.PatchItem{k1, op1}, t1}, Nil{}), eq12)
      +eq_k1 = same_maybe_patch_op_to_eq(M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), None{}, eq_k1_b)
      +h = Equal.trans(Maybe<&2, M.PatchOp>, Some{op1}, M.Patch.lookup(Con{M.PatchItem{k1, op1}, t1}, k1), None{}, Equal.cong(Bool, Maybe<&2, M.PatchOp>, b => Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op1}, M.Patch.lookup(t1, k1)), True{}, Nat.is_eq(k1, k1), Equal.sym(Bool, Nat.is_eq(k1, k1), True{}, N.is_eq_same(k1))), eq_k1)
      Empty.absurd({Con{M.PatchItem{k1, op1}, t1} == Nil{} : +List<M.PatchItem>}, some_patch_is_not_none(op1, h))
    case Con{M.PatchItem{k1, op1}, t1} Con{M.PatchItem{k2, op2}, t2}:
      patch_ext_cmp(Nat.cmp(k1, k2), k1, op1, t1, k2, op2, t2, {==}, s1, s2, eq12, eq21, a => b => patch_ext_sorted(t1, t2, patch_sorted_tail(k1, t1, s1), patch_sorted_tail(k2, t2, s2), a, b))

def pick_comm_neq(+b1: Bool, +b2: Bool, +k1: Nat, +k2: Nat, +q: Nat, +x1: M.Slot, +x2: M.Slot, +rest: M.Slot, +ne: {Nat.is_eq(k1, k2) == False{} : Bool}, +e1: {Nat.is_eq(q, k1) == b1 : Bool}, +e2: {Nat.is_eq(q, k2) == b2 : Bool}) -> {Bool.pick(M.Slot, b2, x2, Bool.pick(M.Slot, b1, x1, rest)) == Bool.pick(M.Slot, b1, x1, Bool.pick(M.Slot, b2, x2, rest)) : M.Slot}:
  match b1 b2:
    case True{} True{}:
      +k1_eq_k2 = Equal.trans(Nat, k1, q, k2, Equal.sym(Nat, q, k1, N.is_eq_sound(q, k1, e1)), N.is_eq_sound(q, k2, e2))
      +eq_t = Equal.trans(Bool, True{}, Nat.is_eq(k1, k1), False{}, Equal.sym(Bool, Nat.is_eq(k1, k1), True{}, N.is_eq_same(k1)), Equal.trans(Bool, Nat.is_eq(k1, k1), Nat.is_eq(k1, k2), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(k1, x), k1, k2, k1_eq_k2), ne))
      Empty.absurd({x2 == x1 : M.Slot}, A.true_is_not_false(eq_t))
    case True{} False{}:
      {==}
    case False{} True{}:
      {==}
    case False{} False{}:
      {==}

# Law 9: patch_order_independent
def put_put_slot_comm(+es: +List<M.OvEntry>, +k1: Nat, +v1: Nat, +k2: Nat, +v2: Nat, +q: Nat, +ne: {Nat.is_eq(k1, k2) == False{} : Bool}) -> {M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k1, M.Touched{M.Live{v1}}), k2, M.Touched{M.Live{v2}}), q) == M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}}), q) : M.Slot}:
  +l1 = slot_of_set(M.Overlay.set_slot(es, k1, M.Touched{M.Live{v1}}), k2, M.Touched{M.Live{v2}}, q)
  +l2 = Equal.cong(M.Slot, M.Slot, r => Bool.pick(M.Slot, Nat.is_eq(q, k2), M.Touched{M.Live{v2}}, r), M.Overlay.slot_of(M.Overlay.set_slot(es, k1, M.Touched{M.Live{v1}}), q), Bool.pick(M.Slot, Nat.is_eq(q, k1), M.Touched{M.Live{v1}}, M.Overlay.slot_of(es, q)), slot_of_set(es, k1, M.Touched{M.Live{v1}}, q))
  +mid = pick_comm_neq(Nat.is_eq(q, k1), Nat.is_eq(q, k2), k1, k2, q, M.Touched{M.Live{v1}}, M.Touched{M.Live{v2}}, M.Overlay.slot_of(es, q), ne, {==}, {==})
  +r2 = Equal.cong(M.Slot, M.Slot, r => Bool.pick(M.Slot, Nat.is_eq(q, k1), M.Touched{M.Live{v1}}, r), Bool.pick(M.Slot, Nat.is_eq(q, k2), M.Touched{M.Live{v2}}, M.Overlay.slot_of(es, q)), M.Overlay.slot_of(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), q), Equal.sym(M.Slot, M.Overlay.slot_of(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), q), Bool.pick(M.Slot, Nat.is_eq(q, k2), M.Touched{M.Live{v2}}, M.Overlay.slot_of(es, q)), slot_of_set(es, k2, M.Touched{M.Live{v2}}, q)))
  +r1 = Equal.sym(M.Slot, M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}}), q), Bool.pick(M.Slot, Nat.is_eq(q, k1), M.Touched{M.Live{v1}}, M.Overlay.slot_of(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), q)), slot_of_set(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}}, q))
  Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k1, M.Touched{M.Live{v1}}), k2, M.Touched{M.Live{v2}}), q), Bool.pick(M.Slot, Nat.is_eq(q, k2), M.Touched{M.Live{v2}}, M.Overlay.slot_of(M.Overlay.set_slot(es, k1, M.Touched{M.Live{v1}}), q)), M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}}), q), l1, Equal.trans(M.Slot, Bool.pick(M.Slot, Nat.is_eq(q, k2), M.Touched{M.Live{v2}}, M.Overlay.slot_of(M.Overlay.set_slot(es, k1, M.Touched{M.Live{v1}}), q)), Bool.pick(M.Slot, Nat.is_eq(q, k2), M.Touched{M.Live{v2}}, Bool.pick(M.Slot, Nat.is_eq(q, k1), M.Touched{M.Live{v1}}, M.Overlay.slot_of(es, q))), M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}}), q), l2, Equal.trans(M.Slot, Bool.pick(M.Slot, Nat.is_eq(q, k2), M.Touched{M.Live{v2}}, Bool.pick(M.Slot, Nat.is_eq(q, k1), M.Touched{M.Live{v1}}, M.Overlay.slot_of(es, q))), Bool.pick(M.Slot, Nat.is_eq(q, k1), M.Touched{M.Live{v1}}, Bool.pick(M.Slot, Nat.is_eq(q, k2), M.Touched{M.Live{v2}}, M.Overlay.slot_of(es, q))), M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}}), q), mid, Equal.trans(M.Slot, Bool.pick(M.Slot, Nat.is_eq(q, k1), M.Touched{M.Live{v1}}, Bool.pick(M.Slot, Nat.is_eq(q, k2), M.Touched{M.Live{v2}}, M.Overlay.slot_of(es, q))), Bool.pick(M.Slot, Nat.is_eq(q, k1), M.Touched{M.Live{v1}}, M.Overlay.slot_of(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), q)), M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}}), q), r2, r1))))

def put_put_patch_eq_on(+ks: +List<M.PatchItem>, +es: +List<M.OvEntry>, +k1: Nat, +v1: Nat, +k2: Nat, +v2: Nat, +eqf: {Nat.is_eq(k1, k2) == False{} : Bool}) -> {patch_eq_on_keys(ks, M.Overlay.into_patch_entries(M.Overlay.set_slot(M.Overlay.set_slot(es, k1, M.Touched{M.Live{v1}}), k2, M.Touched{M.Live{v2}})), M.Overlay.into_patch_entries(M.Overlay.set_slot(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}}))) == True{} : Bool}:
  match ks:
    case Nil{}:
      {==}
    case Con{M.PatchItem{q, _}, t}:
      +e1 = M.Overlay.set_slot(M.Overlay.set_slot(es, k1, M.Touched{M.Live{v1}}), k2, M.Touched{M.Live{v2}})
      +e2 = M.Overlay.set_slot(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}})
      +lq = Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Overlay.into_patch_entries(e1), q), slot_to_patch_op(M.Overlay.slot_of(e1, q)), M.Patch.lookup(M.Overlay.into_patch_entries(e2), q), into_patch_lookup_eq_slot(e1, q), Equal.trans(Maybe<&2, M.PatchOp>, slot_to_patch_op(M.Overlay.slot_of(e1, q)), slot_to_patch_op(M.Overlay.slot_of(e2, q)), M.Patch.lookup(M.Overlay.into_patch_entries(e2), q), Equal.cong(M.Slot, Maybe<&2, M.PatchOp>, slot_to_patch_op, M.Overlay.slot_of(e1, q), M.Overlay.slot_of(e2, q), put_put_slot_comm(es, k1, v1, k2, v2, q, eqf)), Equal.sym(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Overlay.into_patch_entries(e2), q), slot_to_patch_op(M.Overlay.slot_of(e2, q)), into_patch_lookup_eq_slot(e2, q))))
      and_intro(Laws.same_maybe_patch_op(M.Patch.lookup(M.Overlay.into_patch_entries(e1), q), M.Patch.lookup(M.Overlay.into_patch_entries(e2), q)), patch_eq_on_keys(t, M.Overlay.into_patch_entries(e1), M.Overlay.into_patch_entries(e2)), same_maybe_patch_op_sound(M.Patch.lookup(M.Overlay.into_patch_entries(e1), q), M.Patch.lookup(M.Overlay.into_patch_entries(e2), q), lq), put_put_patch_eq_on(t, es, k1, v1, k2, v2, eqf))

def Laws.patch_order_independent(ov, k1, v1, k2, v2, ne):
  match ov:
    case M.Overlay{es, u, cp}:
      +e1 = M.Overlay.set_slot(M.Overlay.set_slot(es, k1, M.Touched{M.Live{v1}}), k2, M.Touched{M.Live{v2}})
      +e2 = M.Overlay.set_slot(M.Overlay.set_slot(es, k2, M.Touched{M.Live{v2}}), k1, M.Touched{M.Live{v1}})
      +p1 = M.Overlay.into_patch_entries(e1)
      +p2 = M.Overlay.into_patch_entries(e2)
      +eqf = ne_to_eq_false(k1, k2, ne)
      patch_ext_sorted(p1, p2, into_patch_entries_sorted(e1), into_patch_entries_sorted(e2), put_put_patch_eq_on(p1, es, k1, v1, k2, v2, eqf), put_put_patch_eq_on(p2, es, k1, v1, k2, v2, eqf))

# Law 10: patch_overwrite_keeps_latest
def pick_overwrite_same(+b: Bool, +x1: M.Slot, +x2: M.Slot, +rest: M.Slot) -> {Bool.pick(M.Slot, b, x2, Bool.pick(M.Slot, b, x1, rest)) == Bool.pick(M.Slot, b, x2, rest) : M.Slot}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def put_overwrite_slot(+es: +List<M.OvEntry>, +k: Nat, +v1: Nat, +v2: Nat, +q: Nat) -> {M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k, M.Touched{M.Live{v1}}), k, M.Touched{M.Live{v2}}), q) == M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Live{v2}}), q) : M.Slot}:
  +l1 = slot_of_set(M.Overlay.set_slot(es, k, M.Touched{M.Live{v1}}), k, M.Touched{M.Live{v2}}, q)
  +l2 = Equal.cong(M.Slot, M.Slot, r => Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v2}}, r), M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Live{v1}}), q), Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v1}}, M.Overlay.slot_of(es, q)), slot_of_set(es, k, M.Touched{M.Live{v1}}, q))
  +mid = pick_overwrite_same(Nat.is_eq(q, k), M.Touched{M.Live{v1}}, M.Touched{M.Live{v2}}, M.Overlay.slot_of(es, q))
  +r1 = Equal.sym(M.Slot, M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Live{v2}}), q), Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v2}}, M.Overlay.slot_of(es, q)), slot_of_set(es, k, M.Touched{M.Live{v2}}, q))
  Equal.trans(M.Slot, M.Overlay.slot_of(M.Overlay.set_slot(M.Overlay.set_slot(es, k, M.Touched{M.Live{v1}}), k, M.Touched{M.Live{v2}}), q), Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v2}}, M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Live{v1}}), q)), M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Live{v2}}), q), l1, Equal.trans(M.Slot, Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v2}}, M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Live{v1}}), q)), Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v2}}, Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v1}}, M.Overlay.slot_of(es, q))), M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Live{v2}}), q), l2, Equal.trans(M.Slot, Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v2}}, Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v1}}, M.Overlay.slot_of(es, q))), Bool.pick(M.Slot, Nat.is_eq(q, k), M.Touched{M.Live{v2}}, M.Overlay.slot_of(es, q)), M.Overlay.slot_of(M.Overlay.set_slot(es, k, M.Touched{M.Live{v2}}), q), mid, r1)))

def put_overwrite_patch_eq_on(+ks: +List<M.PatchItem>, +es: +List<M.OvEntry>, +k: Nat, +v1: Nat, +v2: Nat) -> {patch_eq_on_keys(ks, M.Overlay.into_patch_entries(M.Overlay.set_slot(M.Overlay.set_slot(es, k, M.Touched{M.Live{v1}}), k, M.Touched{M.Live{v2}})), M.Overlay.into_patch_entries(M.Overlay.set_slot(es, k, M.Touched{M.Live{v2}}))) == True{} : Bool}:
  match ks:
    case Nil{}:
      {==}
    case Con{M.PatchItem{q, _}, t}:
      +e1 = M.Overlay.set_slot(M.Overlay.set_slot(es, k, M.Touched{M.Live{v1}}), k, M.Touched{M.Live{v2}})
      +e2 = M.Overlay.set_slot(es, k, M.Touched{M.Live{v2}})
      +lq = Equal.trans(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Overlay.into_patch_entries(e1), q), slot_to_patch_op(M.Overlay.slot_of(e1, q)), M.Patch.lookup(M.Overlay.into_patch_entries(e2), q), into_patch_lookup_eq_slot(e1, q), Equal.trans(Maybe<&2, M.PatchOp>, slot_to_patch_op(M.Overlay.slot_of(e1, q)), slot_to_patch_op(M.Overlay.slot_of(e2, q)), M.Patch.lookup(M.Overlay.into_patch_entries(e2), q), Equal.cong(M.Slot, Maybe<&2, M.PatchOp>, slot_to_patch_op, M.Overlay.slot_of(e1, q), M.Overlay.slot_of(e2, q), put_overwrite_slot(es, k, v1, v2, q)), Equal.sym(Maybe<&2, M.PatchOp>, M.Patch.lookup(M.Overlay.into_patch_entries(e2), q), slot_to_patch_op(M.Overlay.slot_of(e2, q)), into_patch_lookup_eq_slot(e2, q))))
      and_intro(Laws.same_maybe_patch_op(M.Patch.lookup(M.Overlay.into_patch_entries(e1), q), M.Patch.lookup(M.Overlay.into_patch_entries(e2), q)), patch_eq_on_keys(t, M.Overlay.into_patch_entries(e1), M.Overlay.into_patch_entries(e2)), same_maybe_patch_op_sound(M.Patch.lookup(M.Overlay.into_patch_entries(e1), q), M.Patch.lookup(M.Overlay.into_patch_entries(e2), q), lq), put_overwrite_patch_eq_on(t, es, k, v1, v2))

def Laws.patch_overwrite_keeps_latest(ov, k, v1, v2):
  match ov:
    case M.Overlay{es, u, cp}:
      +e1 = M.Overlay.set_slot(M.Overlay.set_slot(es, k, M.Touched{M.Live{v1}}), k, M.Touched{M.Live{v2}})
      +e2 = M.Overlay.set_slot(es, k, M.Touched{M.Live{v2}})
      +p1 = M.Overlay.into_patch_entries(e1)
      +p2 = M.Overlay.into_patch_entries(e2)
      patch_ext_sorted(p1, p2, into_patch_entries_sorted(e1), into_patch_entries_sorted(e2), put_overwrite_patch_eq_on(p1, es, k, v1, v2), put_overwrite_patch_eq_on(p2, es, k, v1, v2))

# =============================================================================
# 3. Proofs for Laws 11-16 (BatchCommitter Stage-5 & rb_patch Left-Inverse)
# =============================================================================

def read_over_pick(+b: Bool, +op: M.PatchOp, +rest: Maybe<&2, M.PatchOp>, +fb: Maybe<&2, Nat>) -> {M.Patch.read_over.go(Bool.pick(Maybe<&2, M.PatchOp>, b, Some{op}, rest), fb) == Bool.pick(Maybe<&2, Nat>, b, M.Patch.read_over.go(Some{op}, fb), M.Patch.read_over.go(rest, fb)) : Maybe<&2, Nat>}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def apply_to_map_eq_read_over(+p: +List<M.PatchItem>, +m: +List<M.Kv>, +q: Nat) -> {M.KvMap.get(M.Patch.apply_to_map(p, m), q) == M.Patch.read_over(p, M.KvMap.get(m, q), q) : Maybe<&2, Nat>}:
  match p:
    case Nil{}:
      {==}
    case Con{M.PatchItem{k, M.PatchPut{v}}, t}:
      +h1 = kvmap_get_set(M.Patch.apply_to_map(t, m), k, v, q)
      +h2 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, r => Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), Some{v}, r), M.KvMap.get(M.Patch.apply_to_map(t, m), q), M.Patch.read_over(t, M.KvMap.get(m, q), q), apply_to_map_eq_read_over(t, m, q))
      +h3 = Equal.sym(Maybe<&2, Nat>, M.Patch.read_over.go(Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchPut{v}}, M.Patch.lookup(t, q)), M.KvMap.get(m, q)), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), Some{v}, M.Patch.read_over(t, M.KvMap.get(m, q), q)), read_over_pick(Nat.is_eq(q, k), M.PatchPut{v}, M.Patch.lookup(t, q), M.KvMap.get(m, q)))
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.KvMap.set(M.Patch.apply_to_map(t, m), k, v), q), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), Some{v}, M.KvMap.get(M.Patch.apply_to_map(t, m), q)), M.Patch.read_over(Con{M.PatchItem{k, M.PatchPut{v}}, t}, M.KvMap.get(m, q), q), h1, Equal.trans(Maybe<&2, Nat>, Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), Some{v}, M.KvMap.get(M.Patch.apply_to_map(t, m), q)), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), Some{v}, M.Patch.read_over(t, M.KvMap.get(m, q), q)), M.Patch.read_over(Con{M.PatchItem{k, M.PatchPut{v}}, t}, M.KvMap.get(m, q), q), h2, h3))
    case Con{M.PatchItem{k, M.PatchDel{}}, t}:
      +h1 = kvmap_get_del(M.Patch.apply_to_map(t, m), k, q)
      +h2 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, r => Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), None{}, r), M.KvMap.get(M.Patch.apply_to_map(t, m), q), M.Patch.read_over(t, M.KvMap.get(m, q), q), apply_to_map_eq_read_over(t, m, q))
      +h3 = Equal.sym(Maybe<&2, Nat>, M.Patch.read_over.go(Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{M.PatchDel{}}, M.Patch.lookup(t, q)), M.KvMap.get(m, q)), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), None{}, M.Patch.read_over(t, M.KvMap.get(m, q), q)), read_over_pick(Nat.is_eq(q, k), M.PatchDel{}, M.Patch.lookup(t, q), M.KvMap.get(m, q)))
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.KvMap.del(M.Patch.apply_to_map(t, m), k), q), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), None{}, M.KvMap.get(M.Patch.apply_to_map(t, m), q)), M.Patch.read_over(Con{M.PatchItem{k, M.PatchDel{}}, t}, M.KvMap.get(m, q), q), h1, Equal.trans(Maybe<&2, Nat>, Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), None{}, M.KvMap.get(M.Patch.apply_to_map(t, m), q)), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), None{}, M.Patch.read_over(t, M.KvMap.get(m, q), q)), M.Patch.read_over(Con{M.PatchItem{k, M.PatchDel{}}, t}, M.KvMap.get(m, q), q), h2, h3))

def read_over_some_indep(+op: M.PatchOp, +f1: Maybe<&2, Nat>, +f2: Maybe<&2, Nat>) -> {M.Patch.read_over.go(Some{op}, f1) == M.Patch.read_over.go(Some{op}, f2) : Maybe<&2, Nat>}:
  match op:
    case M.PatchDel{}:
      {==}
    case M.PatchPut{v}:
      {==}

def read_over_compose(+newer: +List<M.PatchItem>, +older: +List<M.PatchItem>, +fb: Maybe<&2, Nat>, +q: Nat) -> {M.Patch.read_over(M.Patch.compose(newer, older), fb, q) == M.Patch.read_over(newer, M.Patch.read_over(older, fb, q), q) : Maybe<&2, Nat>}:
  match newer:
    case Nil{}:
      {==}
    case Con{M.PatchItem{k, op}, t}:
      +h1 = Equal.cong(Maybe<&2, M.PatchOp>, Maybe<&2, Nat>, r => M.Patch.read_over.go(r, fb), M.Patch.lookup(M.Patch.insert_sorted(M.Patch.compose(t, older), k, op), q), Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{op}, M.Patch.lookup(M.Patch.compose(t, older), q)), patch_lookup_insert(M.Patch.compose(t, older), k, op, q))
      +h2 = read_over_pick(Nat.is_eq(q, k), op, M.Patch.lookup(M.Patch.compose(t, older), q), fb)
      +h3 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, r => Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), M.Patch.read_over.go(Some{op}, fb), r), M.Patch.read_over(M.Patch.compose(t, older), fb, q), M.Patch.read_over(t, M.Patch.read_over(older, fb, q), q), read_over_compose(t, older, fb, q))
      +h4 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, x => Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), x, M.Patch.read_over(t, M.Patch.read_over(older, fb, q), q)), M.Patch.read_over.go(Some{op}, fb), M.Patch.read_over.go(Some{op}, M.Patch.read_over(older, fb, q)), read_over_some_indep(op, fb, M.Patch.read_over(older, fb, q)))
      +h5 = Equal.sym(Maybe<&2, Nat>, M.Patch.read_over.go(Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{op}, M.Patch.lookup(t, q)), M.Patch.read_over(older, fb, q)), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), M.Patch.read_over.go(Some{op}, M.Patch.read_over(older, fb, q)), M.Patch.read_over(t, M.Patch.read_over(older, fb, q), q)), read_over_pick(Nat.is_eq(q, k), op, M.Patch.lookup(t, q), M.Patch.read_over(older, fb, q)))
      Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(M.Patch.insert_sorted(M.Patch.compose(t, older), k, op), fb, q), M.Patch.read_over.go(Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{op}, M.Patch.lookup(M.Patch.compose(t, older), q)), fb), M.Patch.read_over(Con{M.PatchItem{k, op}, t}, M.Patch.read_over(older, fb, q), q), h1, Equal.trans(Maybe<&2, Nat>, M.Patch.read_over.go(Bool.pick(Maybe<&2, M.PatchOp>, Nat.is_eq(q, k), Some{op}, M.Patch.lookup(M.Patch.compose(t, older), q)), fb), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), M.Patch.read_over.go(Some{op}, fb), M.Patch.read_over(M.Patch.compose(t, older), fb, q)), M.Patch.read_over(Con{M.PatchItem{k, op}, t}, M.Patch.read_over(older, fb, q), q), h2, Equal.trans(Maybe<&2, Nat>, Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), M.Patch.read_over.go(Some{op}, fb), M.Patch.read_over(M.Patch.compose(t, older), fb, q)), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), M.Patch.read_over.go(Some{op}, fb), M.Patch.read_over(t, M.Patch.read_over(older, fb, q), q)), M.Patch.read_over(Con{M.PatchItem{k, op}, t}, M.Patch.read_over(older, fb, q), q), h3, Equal.trans(Maybe<&2, Nat>, Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), M.Patch.read_over.go(Some{op}, fb), M.Patch.read_over(t, M.Patch.read_over(older, fb, q), q)), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), M.Patch.read_over.go(Some{op}, M.Patch.read_over(older, fb, q)), M.Patch.read_over(t, M.Patch.read_over(older, fb, q), q)), M.Patch.read_over(Con{M.PatchItem{k, op}, t}, M.Patch.read_over(older, fb, q), q), h4, h5))))

def batch_step_preserves_serial(+bs: M.BatchState, +m: +List<M.Kv>, +op: M.BatchOp, +q: Nat, inv: {M.Batch.effective_get(bs, q) == M.KvMap.get(m, q) : Maybe<&2, Nat>}) -> {M.Batch.effective_get(M.Batch.step(bs, op), q) == M.KvMap.get(M.Serial.step(m, op), q) : Maybe<&2, Nat>}:
  match bs op:
    case M.BatchState{base, frozen, staging, rbs} M.BStage{p}:
      +fb = M.Patch.read_over(frozen, M.KvMap.get(base, q), q)
      +h1 = read_over_compose(p, staging, fb, q)
      +h2 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, r => M.Patch.read_over(p, r, q), M.Patch.read_over(staging, fb, q), M.KvMap.get(m, q), inv)
      +h3 = Equal.sym(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_to_map(p, m), q), M.Patch.read_over(p, M.KvMap.get(m, q), q), apply_to_map_eq_read_over(p, m, q))
      Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(M.Patch.compose(p, staging), fb, q), M.Patch.read_over(p, M.Patch.read_over(staging, fb, q), q), M.KvMap.get(M.Patch.apply_to_map(p, m), q), h1, Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(p, M.Patch.read_over(staging, fb, q), q), M.Patch.read_over(p, M.KvMap.get(m, q), q), M.KvMap.get(M.Patch.apply_to_map(p, m), q), h2, h3))
    case M.BatchState{base, frozen, staging, rbs} M.BFreezeFlush{}:
      +h1 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, r => M.Patch.read_over(staging, r, q), M.KvMap.get(M.Patch.apply_to_map(frozen, base), q), M.Patch.read_over(frozen, M.KvMap.get(base, q), q), apply_to_map_eq_read_over(frozen, base, q))
      Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(staging, M.KvMap.get(M.Patch.apply_to_map(frozen, base), q), q), M.Patch.read_over(staging, M.Patch.read_over(frozen, M.KvMap.get(base, q), q), q), M.KvMap.get(m, q), h1, inv)
    case M.BatchState{base, frozen, staging, rbs} M.BFlushFrozen{}:
      +h1 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, r => M.Patch.read_over(staging, r, q), M.KvMap.get(M.Patch.apply_to_map(frozen, base), q), M.Patch.read_over(frozen, M.KvMap.get(base, q), q), apply_to_map_eq_read_over(frozen, base, q))
      Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(staging, M.KvMap.get(M.Patch.apply_to_map(frozen, base), q), q), M.Patch.read_over(staging, M.Patch.read_over(frozen, M.KvMap.get(base, q), q), q), M.KvMap.get(m, q), h1, inv)

def batch_run_matches_serial_go(+ops: +List<M.BatchOp>, +bs: M.BatchState, +m: +List<M.Kv>, +q: Nat, inv: {M.Batch.effective_get(bs, q) == M.KvMap.get(m, q) : Maybe<&2, Nat>}) -> {M.Batch.effective_get(M.Batch.run(ops, bs), q) == M.KvMap.get(M.Serial.run(ops, m), q) : Maybe<&2, Nat>}:
  match ops:
    case Nil{}:
      inv
    case Con{op, t}:
      batch_run_matches_serial_go(t, M.Batch.step(bs, op), M.Serial.step(m, op), q, batch_step_preserves_serial(bs, m, op, q, inv))

# Law 11: batch_read_hierarchy_matches_serial
def Laws.batch_read_hierarchy_matches_serial(ops, base, q):
  batch_run_matches_serial_go(ops, M.Batch.init(base), base, q, {==})

# Law 12: batch_overlay_read_matches_serial
def Laws.batch_overlay_read_matches_serial(ov, ops, base, q):
  Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, fb => M.Overlay.get_over(ov, fb, q), M.Batch.effective_get(M.Batch.run(ops, M.Batch.init(base)), q), M.KvMap.get(M.Serial.run(ops, base), q), Laws.batch_read_hierarchy_matches_serial(ops, base, q))

# Law 13: rb_patch_left_inverse_native_delete
def apply_synth_rb_entry_eq(+k: Nat, +prior: Maybe<&2, Nat>, +m: +List<M.Kv>, +q: Nat) -> {M.KvMap.get(M.Patch.apply_item(M.Patch.synth_rb_entry(k, prior), m), q) == Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), prior, M.KvMap.get(m, q)) : Maybe<&2, Nat>}:
  match prior:
    case None{}:
      kvmap_get_del(m, k, q)
    case Some{v}:
      kvmap_get_set(m, k, v, q)

def item_key(+it: M.PatchItem) -> Nat:
  match it:
    case M.PatchItem{k, _}:
      k

def apply_item_other_key(+item: M.PatchItem, +m: +List<M.Kv>, +q: Nat, ne: {Nat.is_eq(q, item_key(item)) == False{} : Bool}) -> {M.KvMap.get(M.Patch.apply_item(item, m), q) == M.KvMap.get(m, q) : Maybe<&2, Nat>}:
  match item:
    case M.PatchItem{k, M.PatchPut{v}}:
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.KvMap.set(m, k, v), q), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), Some{v}, M.KvMap.get(m, q)), M.KvMap.get(m, q), kvmap_get_set(m, k, v, q), Equal.cong(Bool, Maybe<&2, Nat>, b => Bool.pick(Maybe<&2, Nat>, b, Some{v}, M.KvMap.get(m, q)), Nat.is_eq(q, k), False{}, ne))
    case M.PatchItem{k, M.PatchDel{}}:
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.KvMap.del(m, k), q), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), None{}, M.KvMap.get(m, q)), M.KvMap.get(m, q), kvmap_get_del(m, k, q), Equal.cong(Bool, Maybe<&2, Nat>, b => Bool.pick(Maybe<&2, Nat>, b, None{}, M.KvMap.get(m, q)), Nat.is_eq(q, k), False{}, ne))

def rb_left_inv_branch(+eq_qk: Bool, +k: Nat, +op: M.PatchOp, +t: +List<M.PatchItem>, +m: +List<M.Kv>, +q: Nat, +eqb: {Nat.is_eq(q, k) == eq_qk : Bool}, +ih: {M.KvMap.get(M.Patch.apply_to_map(M.Patch.synth_rb_map(t, m), M.Patch.apply_to_map(t, m)), q) == M.KvMap.get(m, q) : Maybe<&2, Nat>}) -> {Bool.pick(Maybe<&2, Nat>, eq_qk, M.KvMap.get(m, k), M.KvMap.get(M.Patch.apply_to_map(M.Patch.synth_rb_map(t, m), M.Patch.apply_item(M.PatchItem{k, op}, M.Patch.apply_to_map(t, m))), q)) == M.KvMap.get(m, q) : Maybe<&2, Nat>}:
  match eq_qk:
    case True{}:
      Equal.cong(Nat, Maybe<&2, Nat>, x => M.KvMap.get(m, x), k, q, Equal.sym(Nat, q, k, N.is_eq_sound(q, k, eqb)))
    case False{}:
      +rb_t = M.Patch.synth_rb_map(t, m)
      +m1 = M.Patch.apply_to_map(t, m)
      +m2 = M.Patch.apply_item(M.PatchItem{k, op}, m1)
      +h1 = apply_to_map_eq_read_over(rb_t, m2, q)
      +h2 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, fb => M.Patch.read_over(rb_t, fb, q), M.KvMap.get(m2, q), M.KvMap.get(m1, q), apply_item_other_key(M.PatchItem{k, op}, m1, q, eqb))
      +h3 = Equal.sym(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_to_map(rb_t, m1), q), M.Patch.read_over(rb_t, M.KvMap.get(m1, q), q), apply_to_map_eq_read_over(rb_t, m1, q))
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_to_map(rb_t, m2), q), M.Patch.read_over(rb_t, M.KvMap.get(m2, q), q), M.KvMap.get(m, q), h1, Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(rb_t, M.KvMap.get(m2, q), q), M.Patch.read_over(rb_t, M.KvMap.get(m1, q), q), M.KvMap.get(m, q), h2, Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(rb_t, M.KvMap.get(m1, q), q), M.KvMap.get(M.Patch.apply_to_map(rb_t, m1), q), M.KvMap.get(m, q), h3, ih)))

def Laws.rb_patch_left_inverse_native_delete(fwd, m, q):
  match fwd:
    case Nil{}:
      {==}
    case Con{M.PatchItem{k, op}, t}:
      +m_after = M.Patch.apply_item(M.PatchItem{k, op}, M.Patch.apply_to_map(t, m))
      +h1 = apply_synth_rb_entry_eq(k, M.KvMap.get(m, k), M.Patch.apply_to_map(M.Patch.synth_rb_map(t, m), m_after), q)
      +ih = Laws.rb_patch_left_inverse_native_delete(t, m, q)
      +h2 = rb_left_inv_branch(Nat.is_eq(q, k), k, op, t, m, q, {==}, ih)
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_item(M.Patch.synth_rb_entry(k, M.KvMap.get(m, k)), M.Patch.apply_to_map(M.Patch.synth_rb_map(t, m), m_after)), q), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(q, k), M.KvMap.get(m, k), M.KvMap.get(M.Patch.apply_to_map(M.Patch.synth_rb_map(t, m), m_after), q)), M.KvMap.get(m, q), h1, h2)

# Law 14: batch_synth_rb_matches_serial
def synth_rb_batch_serial(+fwd: +List<M.PatchItem>, +ops: +List<M.BatchOp>, +base: +List<M.Kv>) -> {M.Patch.synth_rb_staged(fwd, M.Batch.run(ops, M.Batch.init(base))) == M.Patch.synth_rb_map(fwd, M.Serial.run(ops, base)) : +List<M.PatchItem>}:
  match fwd:
    case Nil{}:
      {==}
    case Con{M.PatchItem{k, _}, t}:
      +bs = M.Batch.run(ops, M.Batch.init(base))
      +m = M.Serial.run(ops, base)
      +eh = Equal.cong(Maybe<&2, Nat>, M.PatchItem, p => M.Patch.synth_rb_entry(k, p), M.Batch.effective_get(bs, k), M.KvMap.get(m, k), Laws.batch_read_hierarchy_matches_serial(ops, base, k))
      +et = synth_rb_batch_serial(t, ops, base)
      %eh : {Con{M.Patch.synth_rb_entry(k, M.Batch.effective_get(bs, k)), M.Patch.synth_rb_staged(t, bs)} == Con{_, M.Patch.synth_rb_map(t, m)} : +List<M.PatchItem>}
      %et : {Con{M.Patch.synth_rb_entry(k, M.Batch.effective_get(bs, k)), M.Patch.synth_rb_staged(t, bs)} == Con{M.Patch.synth_rb_entry(k, M.Batch.effective_get(bs, k)), _} : +List<M.PatchItem>}
      {==}

def Laws.batch_synth_rb_matches_serial(ops, base, fwd):
  synth_rb_batch_serial(fwd, ops, base)

# Law 15: batch_drain_flushes_durably
def drain_base_get_eq(+bs: M.BatchState, +q: Nat) -> {M.KvMap.get(M.Batch.base_of(M.Batch.drain(bs)), q) == M.Batch.effective_get(bs, q) : Maybe<&2, Nat>}:
  match bs:
    case M.BatchState{base, frozen, staging, rbs}:
      +b1 = M.Patch.apply_to_map(frozen, base)
      +h1 = apply_to_map_eq_read_over(staging, b1, q)
      +h2 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, fb => M.Patch.read_over(staging, fb, q), M.KvMap.get(b1, q), M.Patch.read_over(frozen, M.KvMap.get(base, q), q), apply_to_map_eq_read_over(frozen, base, q))
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_to_map(staging, b1), q), M.Patch.read_over(staging, M.KvMap.get(b1, q), q), M.Patch.read_over(staging, M.Patch.read_over(frozen, M.KvMap.get(base, q), q), q), h1, h2)

def Laws.batch_drain_flushes_durably(bs, q):
  match bs:
    case M.BatchState{base, frozen, staging, rbs}:
      same_maybe_nat_sound(M.KvMap.get(M.Batch.base_of(M.Batch.drain(M.BatchState{base, frozen, staging, rbs})), q), M.Batch.effective_get(M.BatchState{base, frozen, staging, rbs}, q), drain_base_get_eq(M.BatchState{base, frozen, staging, rbs}, q))

# Law 16: batch_pop_restores_ancestor_multi_height
def batch_rbs_of(bs: M.BatchState) -> +List<+List<M.PatchItem>>:
  match bs:
    case M.BatchState{base, frozen, staging, rbs}:
      rbs

def synth_rb_drain(+fwd: +List<M.PatchItem>, +bs: M.BatchState) -> {M.Patch.synth_rb_staged(fwd, bs) == M.Patch.synth_rb_map(fwd, M.Batch.base_of(M.Batch.drain(bs))) : +List<M.PatchItem>}:
  match fwd:
    case Nil{}:
      {==}
    case Con{M.PatchItem{k, _}, t}:
      +m0 = M.Batch.base_of(M.Batch.drain(bs))
      +eh = Equal.cong(Maybe<&2, Nat>, M.PatchItem, p => M.Patch.synth_rb_entry(k, p), M.Batch.effective_get(bs, k), M.KvMap.get(m0, k), Equal.sym(Maybe<&2, Nat>, M.KvMap.get(m0, k), M.Batch.effective_get(bs, k), drain_base_get_eq(bs, k)))
      +et = synth_rb_drain(t, bs)
      %eh : {Con{M.Patch.synth_rb_entry(k, M.Batch.effective_get(bs, k)), M.Patch.synth_rb_staged(t, bs)} == Con{_, M.Patch.synth_rb_map(t, m0)} : +List<M.PatchItem>}
      %et : {Con{M.Patch.synth_rb_entry(k, M.Batch.effective_get(bs, k)), M.Patch.synth_rb_staged(t, bs)} == Con{M.Patch.synth_rb_entry(k, M.Batch.effective_get(bs, k)), _} : +List<M.PatchItem>}
      {==}

def pop_one_after_stage_get(+bs: M.BatchState, +h: +List<M.PatchItem>, +q: Nat) -> {M.Batch.effective_get(M.Batch.pop_one(M.Batch.stage(bs, h)), q) == M.Batch.effective_get(bs, q) : Maybe<&2, Nat>}:
  match bs:
    case M.BatchState{base, frozen, staging, rbs}:
      +m0 = M.Batch.base_of(M.Batch.drain(M.BatchState{base, frozen, staging, rbs}))
      +rb = M.Patch.synth_rb_staged(h, M.BatchState{base, frozen, staging, rbs})
      +rb_eq = synth_rb_drain(h, M.BatchState{base, frozen, staging, rbs})
      +m1 = M.Batch.base_of(M.Batch.drain(M.Batch.stage(M.BatchState{base, frozen, staging, rbs}, h)))
      +m1_get = Equal.trans(Maybe<&2, Nat>, M.KvMap.get(m1, q), M.Batch.effective_get(M.Batch.stage(M.BatchState{base, frozen, staging, rbs}, h), q), M.KvMap.get(M.Patch.apply_to_map(h, m0), q), drain_base_get_eq(M.Batch.stage(M.BatchState{base, frozen, staging, rbs}, h), q), batch_step_preserves_serial(M.BatchState{base, frozen, staging, rbs}, m0, M.BStage{h}, q, Equal.sym(Maybe<&2, Nat>, M.KvMap.get(m0, q), M.Batch.effective_get(M.BatchState{base, frozen, staging, rbs}, q), drain_base_get_eq(M.BatchState{base, frozen, staging, rbs}, q))))
      +g1 = apply_to_map_eq_read_over(rb, m1, q)
      +g2 = Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, fb => M.Patch.read_over(rb, fb, q), M.KvMap.get(m1, q), M.KvMap.get(M.Patch.apply_to_map(h, m0), q), m1_get)
      +g3 = Equal.cong(+List<M.PatchItem>, Maybe<&2, Nat>, p => M.Patch.read_over(p, M.KvMap.get(M.Patch.apply_to_map(h, m0), q), q), rb, M.Patch.synth_rb_map(h, m0), rb_eq)
      +g4 = Equal.sym(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_to_map(M.Patch.synth_rb_map(h, m0), M.Patch.apply_to_map(h, m0)), q), M.Patch.read_over(M.Patch.synth_rb_map(h, m0), M.KvMap.get(M.Patch.apply_to_map(h, m0), q), q), apply_to_map_eq_read_over(M.Patch.synth_rb_map(h, m0), M.Patch.apply_to_map(h, m0), q))
      +g5 = Laws.rb_patch_left_inverse_native_delete(h, m0, q)
      +g6 = drain_base_get_eq(M.BatchState{base, frozen, staging, rbs}, q)
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_to_map(rb, m1), q), M.Patch.read_over(rb, M.KvMap.get(m1, q), q), M.Batch.effective_get(M.BatchState{base, frozen, staging, rbs}, q), g1, Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(rb, M.KvMap.get(m1, q), q), M.Patch.read_over(rb, M.KvMap.get(M.Patch.apply_to_map(h, m0), q), q), M.Batch.effective_get(M.BatchState{base, frozen, staging, rbs}, q), g2, Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(rb, M.KvMap.get(M.Patch.apply_to_map(h, m0), q), q), M.Patch.read_over(M.Patch.synth_rb_map(h, m0), M.KvMap.get(M.Patch.apply_to_map(h, m0), q), q), M.Batch.effective_get(M.BatchState{base, frozen, staging, rbs}, q), g3, Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(M.Patch.synth_rb_map(h, m0), M.KvMap.get(M.Patch.apply_to_map(h, m0), q), q), M.KvMap.get(M.Patch.apply_to_map(M.Patch.synth_rb_map(h, m0), M.Patch.apply_to_map(h, m0)), q), M.Batch.effective_get(M.BatchState{base, frozen, staging, rbs}, q), g4, Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_to_map(M.Patch.synth_rb_map(h, m0), M.Patch.apply_to_map(h, m0)), q), M.KvMap.get(m0, q), M.Batch.effective_get(M.BatchState{base, frozen, staging, rbs}, q), g5, g6)))))

def pop_one_after_stage_rbs(+bs: M.BatchState, +h: +List<M.PatchItem>) -> {batch_rbs_of(M.Batch.pop_one(M.Batch.stage(bs, h))) == batch_rbs_of(bs) : +List<+List<M.PatchItem>>}:
  match bs:
    case M.BatchState{base, frozen, staging, rbs}:
      {==}

def pop_drained_ext_get(+rbs: +List<+List<M.PatchItem>>, +d1: +List<M.Kv>, +d2: +List<M.Kv>, +q: Nat, deq: {M.KvMap.get(d1, q) == M.KvMap.get(d2, q) : Maybe<&2, Nat>}) -> {M.Batch.effective_get(M.Batch.pop_drained(M.BatchState{d1, Nil{}, Nil{}, rbs}), q) == M.Batch.effective_get(M.Batch.pop_drained(M.BatchState{d2, Nil{}, Nil{}, rbs}), q) : Maybe<&2, Nat>}:
  match rbs:
    case Nil{}:
      deq
    case Con{rb, rest}:
      Equal.trans(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_to_map(rb, d1), q), M.Patch.read_over(rb, M.KvMap.get(d1, q), q), M.KvMap.get(M.Patch.apply_to_map(rb, d2), q), apply_to_map_eq_read_over(rb, d1, q), Equal.trans(Maybe<&2, Nat>, M.Patch.read_over(rb, M.KvMap.get(d1, q), q), M.Patch.read_over(rb, M.KvMap.get(d2, q), q), M.KvMap.get(M.Patch.apply_to_map(rb, d2), q), Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, fb => M.Patch.read_over(rb, fb, q), M.KvMap.get(d1, q), M.KvMap.get(d2, q), deq), Equal.sym(Maybe<&2, Nat>, M.KvMap.get(M.Patch.apply_to_map(rb, d2), q), M.Patch.read_over(rb, M.KvMap.get(d2, q), q), apply_to_map_eq_read_over(rb, d2, q))))

def pop_one_ext_get(+b1: M.BatchState, +b2: M.BatchState, +q: Nat, eq_get: {M.Batch.effective_get(b1, q) == M.Batch.effective_get(b2, q) : Maybe<&2, Nat>}, eq_rbs: {batch_rbs_of(b1) == batch_rbs_of(b2) : +List<+List<M.PatchItem>>}) -> {M.Batch.effective_get(M.Batch.pop_one(b1), q) == M.Batch.effective_get(M.Batch.pop_one(b2), q) : Maybe<&2, Nat>}:
  match b1 b2:
    case M.BatchState{ba1, fr1, st1, rb1} M.BatchState{ba2, fr2, st2, rb2}:
      +d1 = M.Batch.base_of(M.Batch.drain(M.BatchState{ba1, fr1, st1, rb1}))
      +d2 = M.Batch.base_of(M.Batch.drain(M.BatchState{ba2, fr2, st2, rb2}))
      +deq = Equal.trans(Maybe<&2, Nat>, M.KvMap.get(d1, q), M.Batch.effective_get(M.BatchState{ba1, fr1, st1, rb1}, q), M.KvMap.get(d2, q), drain_base_get_eq(M.BatchState{ba1, fr1, st1, rb1}, q), Equal.trans(Maybe<&2, Nat>, M.Batch.effective_get(M.BatchState{ba1, fr1, st1, rb1}, q), M.Batch.effective_get(M.BatchState{ba2, fr2, st2, rb2}, q), M.KvMap.get(d2, q), eq_get, Equal.sym(Maybe<&2, Nat>, M.KvMap.get(d2, q), M.Batch.effective_get(M.BatchState{ba2, fr2, st2, rb2}, q), drain_base_get_eq(M.BatchState{ba2, fr2, st2, rb2}, q))))
      %Equal.sym(+List<+List<M.PatchItem>>, rb1, rb2, eq_rbs) : {M.Batch.effective_get(M.Batch.pop_drained(M.BatchState{d1, Nil{}, Nil{}, _}), q) == M.Batch.effective_get(M.Batch.pop_drained(M.BatchState{d2, Nil{}, Nil{}, rb2}), q) : Maybe<&2, Nat>}
      pop_drained_ext_get(rb2, d1, d2, q, deq)

def pop_drained_ext_rbs(+rbs: +List<+List<M.PatchItem>>, +d1: +List<M.Kv>, +d2: +List<M.Kv>) -> {batch_rbs_of(M.Batch.pop_drained(M.BatchState{d1, Nil{}, Nil{}, rbs})) == batch_rbs_of(M.Batch.pop_drained(M.BatchState{d2, Nil{}, Nil{}, rbs})) : +List<+List<M.PatchItem>>}:
  match rbs:
    case Nil{}:
      {==}
    case Con{rb, rest}:
      {==}

def pop_one_ext_rbs(+b1: M.BatchState, +b2: M.BatchState, eq_rbs: {batch_rbs_of(b1) == batch_rbs_of(b2) : +List<+List<M.PatchItem>>}) -> {batch_rbs_of(M.Batch.pop_one(b1)) == batch_rbs_of(M.Batch.pop_one(b2)) : +List<+List<M.PatchItem>>}:
  match b1 b2:
    case M.BatchState{ba1, fr1, st1, rb1} M.BatchState{ba2, fr2, st2, rb2}:
      %Equal.sym(+List<+List<M.PatchItem>>, rb1, rb2, eq_rbs) : {batch_rbs_of(M.Batch.pop_drained(M.BatchState{M.Patch.apply_to_map(st1, M.Patch.apply_to_map(fr1, ba1)), Nil{}, Nil{}, _})) == batch_rbs_of(M.Batch.pop_drained(M.BatchState{M.Patch.apply_to_map(st2, M.Patch.apply_to_map(fr2, ba2)), Nil{}, Nil{}, rb2})) : +List<+List<M.PatchItem>>}
      pop_drained_ext_rbs(rb2, M.Patch.apply_to_map(st1, M.Patch.apply_to_map(fr1, ba1)), M.Patch.apply_to_map(st2, M.Patch.apply_to_map(fr2, ba2)))

def pop_n_succ_comm(+n: Nat, +bs: M.BatchState) -> {M.Batch.pop_n(1n+n, bs) == M.Batch.pop_one(M.Batch.pop_n(n, bs)) : M.BatchState}:
  match n:
    case 0n:
      {==}
    case 1n+np:
      pop_n_succ_comm(np, M.Batch.pop_one(bs))

def stage_pop_rbs_inv(+hs: +List<+List<M.PatchItem>>, +bs: M.BatchState) -> {batch_rbs_of(M.Batch.pop_n(M.Patches.len(hs), M.Batch.stage_heights(hs, bs))) == batch_rbs_of(bs) : +List<+List<M.PatchItem>>}:
  match hs:
    case Nil{}:
      {==}
    case Con{h, t}:
      +bs1 = M.Batch.stage(bs, h)
      +e1 = Equal.cong(M.BatchState, +List<+List<M.PatchItem>>, batch_rbs_of, M.Batch.pop_n(1n+M.Patches.len(t), M.Batch.stage_heights(t, bs1)), M.Batch.pop_one(M.Batch.pop_n(M.Patches.len(t), M.Batch.stage_heights(t, bs1))), pop_n_succ_comm(M.Patches.len(t), M.Batch.stage_heights(t, bs1)))
      +ih = stage_pop_rbs_inv(t, bs1)
      +e2 = pop_one_ext_rbs(M.Batch.pop_n(M.Patches.len(t), M.Batch.stage_heights(t, bs1)), bs1, ih)
      Equal.trans(+List<+List<M.PatchItem>>, batch_rbs_of(M.Batch.pop_n(1n+M.Patches.len(t), M.Batch.stage_heights(t, bs1))), batch_rbs_of(M.Batch.pop_one(M.Batch.pop_n(M.Patches.len(t), M.Batch.stage_heights(t, bs1)))), batch_rbs_of(bs), e1, Equal.trans(+List<+List<M.PatchItem>>, batch_rbs_of(M.Batch.pop_one(M.Batch.pop_n(M.Patches.len(t), M.Batch.stage_heights(t, bs1)))), batch_rbs_of(M.Batch.pop_one(bs1)), batch_rbs_of(bs), e2, pop_one_after_stage_rbs(bs, h)))

def stage_pop_get_inv(+hs: +List<+List<M.PatchItem>>, +bs: M.BatchState, +q: Nat) -> {M.Batch.effective_get(M.Batch.pop_n(M.Patches.len(hs), M.Batch.stage_heights(hs, bs)), q) == M.Batch.effective_get(bs, q) : Maybe<&2, Nat>}:
  match hs:
    case Nil{}:
      {==}
    case Con{h, t}:
      +bs1 = M.Batch.stage(bs, h)
      +e1 = Equal.cong(M.BatchState, Maybe<&2, Nat>, x => M.Batch.effective_get(x, q), M.Batch.pop_n(1n+M.Patches.len(t), M.Batch.stage_heights(t, bs1)), M.Batch.pop_one(M.Batch.pop_n(M.Patches.len(t), M.Batch.stage_heights(t, bs1))), pop_n_succ_comm(M.Patches.len(t), M.Batch.stage_heights(t, bs1)))
      +ih_get = stage_pop_get_inv(t, bs1, q)
      +ih_rbs = stage_pop_rbs_inv(t, bs1)
      +e2 = pop_one_ext_get(M.Batch.pop_n(M.Patches.len(t), M.Batch.stage_heights(t, bs1)), bs1, q, ih_get, ih_rbs)
      Equal.trans(Maybe<&2, Nat>, M.Batch.effective_get(M.Batch.pop_n(1n+M.Patches.len(t), M.Batch.stage_heights(t, bs1)), q), M.Batch.effective_get(M.Batch.pop_one(M.Batch.pop_n(M.Patches.len(t), M.Batch.stage_heights(t, bs1))), q), M.Batch.effective_get(bs, q), e1, Equal.trans(Maybe<&2, Nat>, M.Batch.effective_get(M.Batch.pop_one(M.Batch.pop_n(M.Patches.len(t), M.Batch.stage_heights(t, bs1))), q), M.Batch.effective_get(M.Batch.pop_one(bs1), q), M.Batch.effective_get(bs, q), e2, pop_one_after_stage_get(bs, h, q)))

def Laws.batch_pop_restores_ancestor_multi_height(hs, base, q):
  stage_pop_get_inv(hs, M.Batch.init(base), q)

# =============================================================================
# 4. Proofs for Laws 17-20 (HotStateCache C1 committed_tx_id == T Coherence)
# =============================================================================

# Law 17: hot_cache_stale_prefetch_discarded
def Laws.hot_cache_stale_prefetch_discarded(sh, snap_tx_id, k, val, stale):
  match sh:
    case M.Shard{tx, es}:
      +eqf = ne_to_eq_false(snap_tx_id, tx, stale)
      %Equal.sym(Bool, Nat.is_eq(snap_tx_id, tx), False{}, eqf) : {Bool.pick(M.Shard, _, M.Shard{tx, M.CacheEntries.set(es, k, val)}, M.Shard{tx, es}) == M.Shard{tx, es} : M.Shard}
      {==}

# Law 18: hot_cache_reader_bypasses_mismatched_tx_id
def Laws.hot_cache_reader_bypasses_mismatched_tx_id(sh, reader_tx_id, snap, k, mismatch):
  match sh:
    case M.Shard{tx, es}:
      +eqf = ne_to_eq_false(tx, reader_tx_id, mismatch)
      %Equal.sym(Bool, Nat.is_eq(tx, reader_tx_id), False{}, eqf) : {M.Frontier.read.go(Bool.pick(Maybe<&2, M.CachedVal>, _, M.CacheEntries.get(es, k), None{}), snap, k) == M.KvMap.get(snap, k) : Maybe<&2, Nat>}
      {==}

# Law 19: hot_cache_commit_preserves_reader_coherence
def cache_get_del_nil(+b: Bool) -> {None{} == Bool.pick(Maybe<&2, M.CachedVal>, b, None{}, None{}) : Maybe<&2, M.CachedVal>}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def cache_get_del_go(+eq_hk: Bool, +eq_qk: Bool, +hk: Nat, +hv: M.CachedVal, +t: +List<M.CacheEntry>, +k: Nat, +q: Nat, +eh: {Nat.is_eq(hk, k) == eq_hk : Bool}, +eq: {Nat.is_eq(q, k) == eq_qk : Bool}, +ih: {M.CacheEntries.get(M.CacheEntries.del(t, k), q) == Bool.pick(Maybe<&2, M.CachedVal>, eq_qk, None{}, M.CacheEntries.get(t, q)) : Maybe<&2, M.CachedVal>}) -> {M.CacheEntries.get(Bool.pick(+List<M.CacheEntry>, eq_hk, M.CacheEntries.del(t, k), Con{M.CacheEntry{hk, hv}, M.CacheEntries.del(t, k)}), q) == Bool.pick(Maybe<&2, M.CachedVal>, eq_qk, None{}, Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(q, hk), Some{hv}, M.CacheEntries.get(t, q))) : Maybe<&2, M.CachedVal>}:
  match eq_hk eq_qk:
    case True{} True{}:
      ih
    case True{} False{}:
      +hk_eq_k = N.is_eq_sound(hk, k, eh)
      +q_ne_hk = Equal.trans(Bool, Nat.is_eq(q, hk), Nat.is_eq(q, k), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(q, x), hk, k, hk_eq_k), eq)
      %Equal.sym(Bool, Nat.is_eq(q, hk), False{}, q_ne_hk) : {M.CacheEntries.get(M.CacheEntries.del(t, k), q) == Bool.pick(Maybe<&2, M.CachedVal>, _, Some{hv}, M.CacheEntries.get(t, q)) : Maybe<&2, M.CachedVal>}
      ih
    case False{} True{}:
      +q_eq_k = N.is_eq_sound(q, k, eq)
      +q_ne_hk = Equal.trans(Bool, Nat.is_eq(q, hk), Nat.is_eq(hk, q), False{}, cmp_eq_sym(q, hk), Equal.trans(Bool, Nat.is_eq(hk, q), Nat.is_eq(hk, k), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(hk, x), q, k, q_eq_k), eh))
      %Equal.sym(Bool, Nat.is_eq(q, hk), False{}, q_ne_hk) : {Bool.pick(Maybe<&2, M.CachedVal>, _, Some{hv}, M.CacheEntries.get(M.CacheEntries.del(t, k), q)) == None{} : Maybe<&2, M.CachedVal>}
      ih
    case False{} False{}:
      Equal.cong(Maybe<&2, M.CachedVal>, Maybe<&2, M.CachedVal>, r => Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(q, hk), Some{hv}, r), M.CacheEntries.get(M.CacheEntries.del(t, k), q), M.CacheEntries.get(t, q), ih)

def cache_get_del(+es: +List<M.CacheEntry>, +k: Nat, +q: Nat) -> {M.CacheEntries.get(M.CacheEntries.del(es, k), q) == Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(q, k), None{}, M.CacheEntries.get(es, q)) : Maybe<&2, M.CachedVal>}:
  match es:
    case Nil{}:
      cache_get_del_nil(Nat.is_eq(q, k))
    case Con{M.CacheEntry{hk, hv}, t}:
      cache_get_del_go(Nat.is_eq(hk, k), Nat.is_eq(q, k), hk, hv, t, k, q, {==}, {==}, cache_get_del(t, k, q))

def cache_get_set_go(+b: Bool, +es: +List<M.CacheEntry>, +k: Nat, +v: M.CachedVal, +q: Nat, eq: {Nat.is_eq(q, k) == b : Bool}) -> {Bool.pick(Maybe<&2, M.CachedVal>, b, Some{v}, M.CacheEntries.get(M.CacheEntries.del(es, k), q)) == Bool.pick(Maybe<&2, M.CachedVal>, b, Some{v}, M.CacheEntries.get(es, q)) : Maybe<&2, M.CachedVal>}:
  match b:
    case True{}:
      {==}
    case False{}:
      Equal.trans(Maybe<&2, M.CachedVal>, M.CacheEntries.get(M.CacheEntries.del(es, k), q), Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(q, k), None{}, M.CacheEntries.get(es, q)), M.CacheEntries.get(es, q), cache_get_del(es, k, q), Equal.cong(Bool, Maybe<&2, M.CachedVal>, x => Bool.pick(Maybe<&2, M.CachedVal>, x, None{}, M.CacheEntries.get(es, q)), Nat.is_eq(q, k), False{}, eq))

def cache_get_set(+es: +List<M.CacheEntry>, +k: Nat, +v: M.CachedVal, +q: Nat) -> {M.CacheEntries.get(M.CacheEntries.set(es, k, v), q) == Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(q, k), Some{v}, M.CacheEntries.get(es, q)) : Maybe<&2, M.CachedVal>}:
  cache_get_set_go(Nat.is_eq(q, k), es, k, v, q, {==})

def frontier_read_of_coherent(+hit: Maybe<&2, M.CachedVal>, +snap: +List<M.Kv>, +k: Nat, coh: {Laws.cached_matches_snap(hit, M.KvMap.get(snap, k)) == True{} : Bool}) -> {M.Frontier.read.go(hit, snap, k) == M.KvMap.get(snap, k) : Maybe<&2, Nat>}:
  match hit:
    case None{}:
      {==}
    case Some{cv}:
      same_maybe_nat_to_eq(M.Cache.to_maybe(cv), M.KvMap.get(snap, k), coh)

def coherent_pick_put(+b: Bool, +v: Nat, +rest_hit: Maybe<&2, M.CachedVal>, +rest_val: Maybe<&2, Nat>, +coh: {Laws.cached_matches_snap(rest_hit, rest_val) == True{} : Bool}) -> {Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, b, Some{M.CachePresent{v}}, rest_hit), Bool.pick(Maybe<&2, Nat>, b, Some{v}, rest_val)) == True{} : Bool}:
  match b:
    case True{}:
      N.is_eq_same(v)
    case False{}:
      coh

def coherent_pick_del(+b: Bool, +rest_hit: Maybe<&2, M.CachedVal>, +rest_val: Maybe<&2, Nat>, +coh: {Laws.cached_matches_snap(rest_hit, rest_val) == True{} : Bool}) -> {Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, b, Some{M.CacheAbsent{}}, rest_hit), Bool.pick(Maybe<&2, Nat>, b, None{}, rest_val)) == True{} : Bool}:
  match b:
    case True{}:
      {==}
    case False{}:
      coh

def apply_patch_preserves_coherent(+p: +List<M.PatchItem>, +es: +List<M.CacheEntry>, +snap: +List<M.Kv>, +k: Nat, coh: {Laws.cached_matches_snap(M.CacheEntries.get(es, k), M.KvMap.get(snap, k)) == True{} : Bool}) -> {Laws.cached_matches_snap(M.CacheEntries.get(M.CacheEntries.apply_patch(p, es), k), M.KvMap.get(M.Patch.apply_to_map(p, snap), k)) == True{} : Bool}:
  match p:
    case Nil{}:
      coh
    case Con{M.PatchItem{pk, M.PatchPut{v}}, t}:
      +ih = apply_patch_preserves_coherent(t, es, snap, k, coh)
      +es1 = M.CacheEntries.apply_patch(t, es)
      +sn1 = M.Patch.apply_to_map(t, snap)
      +h1 = Equal.cong(Maybe<&2, M.CachedVal>, Bool, c => Laws.cached_matches_snap(c, M.KvMap.get(M.KvMap.set(sn1, pk, v), k)), M.CacheEntries.get(M.CacheEntries.set(es1, pk, M.CachePresent{v}), k), Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CachePresent{v}}, M.CacheEntries.get(es1, k)), cache_get_set(es1, pk, M.CachePresent{v}, k))
      +h2 = Equal.cong(Maybe<&2, Nat>, Bool, m => Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CachePresent{v}}, M.CacheEntries.get(es1, k)), m), M.KvMap.get(M.KvMap.set(sn1, pk, v), k), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(k, pk), Some{v}, M.KvMap.get(sn1, k)), kvmap_get_set(sn1, pk, v, k))
      Equal.trans(Bool, Laws.cached_matches_snap(M.CacheEntries.get(M.CacheEntries.set(es1, pk, M.CachePresent{v}), k), M.KvMap.get(M.KvMap.set(sn1, pk, v), k)), Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CachePresent{v}}, M.CacheEntries.get(es1, k)), M.KvMap.get(M.KvMap.set(sn1, pk, v), k)), True{}, h1, Equal.trans(Bool, Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CachePresent{v}}, M.CacheEntries.get(es1, k)), M.KvMap.get(M.KvMap.set(sn1, pk, v), k)), Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CachePresent{v}}, M.CacheEntries.get(es1, k)), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(k, pk), Some{v}, M.KvMap.get(sn1, k))), True{}, h2, coherent_pick_put(Nat.is_eq(k, pk), v, M.CacheEntries.get(es1, k), M.KvMap.get(sn1, k), ih)))
    case Con{M.PatchItem{pk, M.PatchDel{}}, t}:
      +ih = apply_patch_preserves_coherent(t, es, snap, k, coh)
      +es1 = M.CacheEntries.apply_patch(t, es)
      +sn1 = M.Patch.apply_to_map(t, snap)
      +h1 = Equal.cong(Maybe<&2, M.CachedVal>, Bool, c => Laws.cached_matches_snap(c, M.KvMap.get(M.KvMap.del(sn1, pk), k)), M.CacheEntries.get(M.CacheEntries.set(es1, pk, M.CacheAbsent{}), k), Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CacheAbsent{}}, M.CacheEntries.get(es1, k)), cache_get_set(es1, pk, M.CacheAbsent{}, k))
      +h2 = Equal.cong(Maybe<&2, Nat>, Bool, m => Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CacheAbsent{}}, M.CacheEntries.get(es1, k)), m), M.KvMap.get(M.KvMap.del(sn1, pk), k), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(k, pk), None{}, M.KvMap.get(sn1, k)), kvmap_get_del(sn1, pk, k))
      Equal.trans(Bool, Laws.cached_matches_snap(M.CacheEntries.get(M.CacheEntries.set(es1, pk, M.CacheAbsent{}), k), M.KvMap.get(M.KvMap.del(sn1, pk), k)), Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CacheAbsent{}}, M.CacheEntries.get(es1, k)), M.KvMap.get(M.KvMap.del(sn1, pk), k)), True{}, h1, Equal.trans(Bool, Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CacheAbsent{}}, M.CacheEntries.get(es1, k)), M.KvMap.get(M.KvMap.del(sn1, pk), k)), Laws.cached_matches_snap(Bool.pick(Maybe<&2, M.CachedVal>, Nat.is_eq(k, pk), Some{M.CacheAbsent{}}, M.CacheEntries.get(es1, k)), Bool.pick(Maybe<&2, Nat>, Nat.is_eq(k, pk), None{}, M.KvMap.get(sn1, k))), True{}, h2, coherent_pick_del(Nat.is_eq(k, pk), M.CacheEntries.get(es1, k), M.KvMap.get(sn1, k), ih)))

def Laws.hot_cache_commit_preserves_reader_coherence(sh, p, snap, k, coherent):
  match sh:
    case M.Shard{tx, es}:
      %Equal.sym(Bool, Nat.is_eq(1n+tx, 1n+tx), True{}, N.is_eq_same(1n+tx)) : {M.Frontier.read.go(Bool.pick(Maybe<&2, M.CachedVal>, _, M.CacheEntries.get(M.CacheEntries.apply_patch(p, es), k), None{}), M.Patch.apply_to_map(p, snap), k) == M.KvMap.get(M.Patch.apply_to_map(p, snap), k) : Maybe<&2, Nat>}
      frontier_read_of_coherent(M.CacheEntries.get(M.CacheEntries.apply_patch(p, es), k), M.Patch.apply_to_map(p, snap), k, apply_patch_preserves_coherent(p, es, snap, k, coherent))

# Law 20: hot_cache_commit_and_pop_advance_all_shards_monotonically
def step_shards_all_at(+shards: +List<M.Shard>, +idx: Nat, +new_tx: Nat, +muts: +List<M.ShardMut>) -> {M.HotCache.all_shards_at(M.HotCache.step_shards_go(shards, idx, new_tx, muts), new_tx) == True{} : Bool}:
  match shards:
    case Nil{}:
      {==}
    case Con{M.Shard{stx, es}, t}:
      and_intro(Nat.is_eq(new_tx, new_tx), M.HotCache.all_shards_at(M.HotCache.step_shards_go(t, 1n+idx, new_tx, muts), new_tx), N.is_eq_same(new_tx), step_shards_all_at(t, 1n+idx, new_tx, muts))

def next_tx_is_succ(+cur_tx: Nat, +is_pop: Bool) -> {M.HotCache.next_tx_id(cur_tx, is_pop) == 1n+cur_tx : Nat}:
  match is_pop:
    case False{}:
      {==}
    case True{}:
      {==}

def Laws.hot_cache_commit_and_pop_advance_all_shards_monotonically(shards, cur_tx, is_pop, muts):
  +ntx = next_tx_is_succ(cur_tx, is_pop)
  +h1 = Equal.trans(Bool, M.HotCache.all_shards_at(M.HotCache.step_shards_go(shards, 0n, M.HotCache.next_tx_id(cur_tx, is_pop), muts), 1n+cur_tx), M.HotCache.all_shards_at(M.HotCache.step_shards_go(shards, 0n, 1n+cur_tx, muts), 1n+cur_tx), True{}, Equal.cong(Nat, Bool, x => M.HotCache.all_shards_at(M.HotCache.step_shards_go(shards, 0n, x, muts), 1n+cur_tx), M.HotCache.next_tx_id(cur_tx, is_pop), 1n+cur_tx, ntx), step_shards_all_at(shards, 0n, 1n+cur_tx, muts))
  +h2 = Equal.trans(Bool, Nat.is_gt(M.HotCache.next_tx_id(cur_tx, is_pop), cur_tx), Nat.is_gt(1n+cur_tx, cur_tx), True{}, Equal.cong(Nat, Bool, x => Nat.is_gt(x, cur_tx), M.HotCache.next_tx_id(cur_tx, is_pop), 1n+cur_tx, ntx), gt_succ_self(cur_tx))
  and_intro(M.HotCache.all_shards_at(M.HotCache.step_tx(shards, cur_tx, is_pop, muts), 1n+cur_tx), Nat.is_gt(M.HotCache.next_tx_id(cur_tx, is_pop), cur_tx), h1, h2)

# =============================================================================
# 5. Proofs for Laws 21-24 (ChainCache 3-State [0x01] Shadow & Prune)
# =============================================================================

def cc_sorted_tail(+rh: Nat, +t: +List<M.CacheRow>, +gt: {M.ChainCache.all_gt(t, rh) == True{} : Bool}) -> {M.ChainCache.is_sorted(t) == True{} : Bool}:
  match t:
    case Nil{}:
      {==}
    case Con{M.CacheRow{rh2, _}, t2}:
      and_true_r(Nat.is_lt(rh, rh2), M.ChainCache.all_gt(t2, rh2), gt)

# Law 21: chain_cache_empty_shadow_zeros_at_and_after
def cc_gt_and_le_nil(+t: +List<M.CacheRow>, +lo: Nat, +hi: Nat, +hi_le_lo: {Nat.is_le(hi, lo) == True{} : Bool}, +gt: {M.ChainCache.all_gt(t, lo) == True{} : Bool}, +le: {M.ChainCache.all_le(t, hi) == True{} : Bool}) -> {t == Nil{} : +List<M.CacheRow>}:
  match t:
    case Nil{}:
      {==}
    case Con{M.CacheRow{rh, rc}, rest}:
      +lo_lt_rh = and_true_l(Nat.is_lt(lo, rh), M.ChainCache.all_gt(rest, rh), gt)
      +rh_le_hi = and_true_l(Nat.is_le(rh, hi), M.ChainCache.all_le(rest, hi), le)
      +lo_lt_lo = lt_le_trans(lo, rh, lo, lo_lt_rh, A.le_trans(rh, hi, lo, rh_le_hi, hi_le_lo))
      Empty.absurd({Con{M.CacheRow{rh, rc}, rest} == Nil{} : +List<M.CacheRow>}, lt_self_absurd(lo, lo_lt_lo))

def cc_find_upsert_le_go(+c: Cmp, +h: Nat, +cell: M.CacheCell, +rh: Nat, +rc: M.CacheCell, +t: +List<M.CacheRow>, +q: Nat, +best: Maybe<&2, M.CacheCell>, +ec: {Nat.cmp(h, rh) == c : Cmp}, +rh_le_h: {Nat.is_le(rh, h) == True{} : Bool}, +h_le_q: {Nat.is_le(h, q) == True{} : Bool}, +t_gt: {M.ChainCache.all_gt(t, rh) == True{} : Bool}, +t_le: {M.ChainCache.all_le(t, h) == True{} : Bool}, +ih: {M.ChainCache.find_cell_go(M.ChainCache.upsert(t, h, cell), q, Some{rc}) == Some{cell} : Maybe<&2, M.CacheCell>}) -> {M.ChainCache.find_cell_go(M.ChainCache.upsert.cmp(c, h, cell, rh, rc, t, M.ChainCache.upsert(t, h, cell)), q, best) == Some{cell} : Maybe<&2, M.CacheCell>}:
  match c:
    case LT{}:
      +h_lt_rh = cmp_lt_is_lt(h, rh, ec)
      +h_lt_h = lt_le_trans(h, rh, h, h_lt_rh, rh_le_h)
      Empty.absurd({M.ChainCache.find_cell_go(Con{M.CacheRow{h, cell}, Con{M.CacheRow{rh, rc}, t}}, q, best) == Some{cell} : Maybe<&2, M.CacheCell>}, lt_self_absurd(h, h_lt_h))
    case EQ{}:
      # rh == h, and t has all_gt(t, rh) and all_le(t, h) ==> t must be Nil{}!
      +h_eq_rh = cmp_eq_is_eq(h, rh, ec)
      +t_nil = cc_gt_and_le_nil(t, rh, h, Equal.trans(Bool, Nat.is_le(h, rh), Nat.is_le(rh, rh), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, rh), h, rh, h_eq_rh), A.le_refl(rh)), t_gt, t_le)
      %Equal.sym(+List<M.CacheRow>, t, Nil{}, t_nil) : {M.ChainCache.find_cell_go(Con{M.CacheRow{h, cell}, _}, q, best) == Some{cell} : Maybe<&2, M.CacheCell>}
      %Equal.sym(Bool, Nat.is_le(h, q), True{}, h_le_q) : {Bool.pick(Maybe<&2, M.CacheCell>, _, Some{cell}, best) == Some{cell} : Maybe<&2, M.CacheCell>}
      {==}
    case GT{}:
      +rh_le_q = A.le_trans(rh, h, q, rh_le_h, h_le_q)
      %Equal.sym(Bool, Nat.is_le(rh, q), True{}, rh_le_q) : {Bool.pick(Maybe<&2, M.CacheCell>, _, M.ChainCache.find_cell_go(M.ChainCache.upsert(t, h, cell), q, Some{rc}), best) == Some{cell} : Maybe<&2, M.CacheCell>}
      ih

def cc_find_upsert_le(+rs: +List<M.CacheRow>, +h: Nat, +cell: M.CacheCell, +q: Nat, +best: Maybe<&2, M.CacheCell>, +sorted: {M.ChainCache.is_sorted(rs) == True{} : Bool}, +hist: {M.ChainCache.all_le(rs, h) == True{} : Bool}, +h_le_q: {Nat.is_le(h, q) == True{} : Bool}) -> {M.ChainCache.find_cell_go(M.ChainCache.upsert(rs, h, cell), q, best) == Some{cell} : Maybe<&2, M.CacheCell>}:
  match rs:
    case Nil{}:
      %Equal.sym(Bool, Nat.is_le(h, q), True{}, h_le_q) : {Bool.pick(Maybe<&2, M.CacheCell>, _, Some{cell}, best) == Some{cell} : Maybe<&2, M.CacheCell>}
      {==}
    case Con{M.CacheRow{rh, rc}, t}:
      +rh_le_h = and_true_l(Nat.is_le(rh, h), M.ChainCache.all_le(t, h), hist)
      +t_le = and_true_r(Nat.is_le(rh, h), M.ChainCache.all_le(t, h), hist)
      cc_find_upsert_le_go(Nat.cmp(h, rh), h, cell, rh, rc, t, q, best, {==}, rh_le_h, h_le_q, sorted, t_le, cc_find_upsert_le(t, h, cell, q, Some{rc}, cc_sorted_tail(rh, t, sorted), t_le, h_le_q))

def Laws.chain_cache_empty_shadow_zeros_at_and_after(rows, h, q, sorted, hist, ge):
  +h_le_q = Equal.trans(Bool, Nat.is_le(h, q), Nat.is_ge(q, h), True{}, Equal.sym(Bool, Nat.is_ge(q, h), Nat.is_le(h, q), A.cmp_swap_le_ge(q, h)), ge)
  Equal.cong(Maybe<&2, M.CacheCell>, Nat, c => M.ChainCache.unwrap_cell(c), M.ChainCache.find_cell_go(M.ChainCache.write_empty(rows, h), q, None{}), Some{M.CacheEmpty{}}, cc_find_upsert_le(rows, h, M.CacheEmpty{}, q, None{}, sorted, hist, h_le_q))

# Law 22: chain_cache_empty_preserves_earlier_heights
def cc_find_upsert_after_q_go(+c: Cmp, +h: Nat, +cell: M.CacheCell, +rh: Nat, +rc: M.CacheCell, +t: +List<M.CacheRow>, +q: Nat, +best: Maybe<&2, M.CacheCell>, +ec: {Nat.cmp(h, rh) == c : Cmp}, +q_lt_h: {Nat.is_lt(q, h) == True{} : Bool}, +ih: {M.ChainCache.find_cell_go(M.ChainCache.upsert(t, h, cell), q, Some{rc}) == M.ChainCache.find_cell_go(t, q, Some{rc}) : Maybe<&2, M.CacheCell>}) -> {M.ChainCache.find_cell_go(M.ChainCache.upsert.cmp(c, h, cell, rh, rc, t, M.ChainCache.upsert(t, h, cell)), q, best) == M.ChainCache.find_cell_go(Con{M.CacheRow{rh, rc}, t}, q, best) : Maybe<&2, M.CacheCell>}:
  match c:
    case LT{}:
      +h_le_q_f = lt_to_le_swap_false(q, h, q_lt_h)
      +h_lt_rh = cmp_lt_is_lt(h, rh, ec)
      +q_lt_rh = cmp_lt_trans(q, h, rh, q_lt_h, h_lt_rh)
      +rh_le_q_f = lt_to_le_swap_false(q, rh, q_lt_rh)
      %Equal.sym(Bool, Nat.is_le(h, q), False{}, h_le_q_f) : {Bool.pick(Maybe<&2, M.CacheCell>, _, M.ChainCache.find_cell_go(Con{M.CacheRow{rh, rc}, t}, q, Some{cell}), best) == Bool.pick(Maybe<&2, M.CacheCell>, Nat.is_le(rh, q), M.ChainCache.find_cell_go(t, q, Some{rc}), best) : Maybe<&2, M.CacheCell>}
      %Equal.sym(Bool, Nat.is_le(rh, q), False{}, rh_le_q_f) : {best == Bool.pick(Maybe<&2, M.CacheCell>, _, M.ChainCache.find_cell_go(t, q, Some{rc}), best) : Maybe<&2, M.CacheCell>}
      {==}
    case EQ{}:
      +h_eq_rh = cmp_eq_is_eq(h, rh, ec)
      +h_le_q_f = lt_to_le_swap_false(q, h, q_lt_h)
      +rh_le_q_f = Equal.trans(Bool, Nat.is_le(rh, q), Nat.is_le(h, q), False{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, q), rh, h, Equal.sym(Nat, h, rh, h_eq_rh)), h_le_q_f)
      %Equal.sym(Bool, Nat.is_le(h, q), False{}, h_le_q_f) : {Bool.pick(Maybe<&2, M.CacheCell>, _, M.ChainCache.find_cell_go(t, q, Some{cell}), best) == Bool.pick(Maybe<&2, M.CacheCell>, Nat.is_le(rh, q), M.ChainCache.find_cell_go(t, q, Some{rc}), best) : Maybe<&2, M.CacheCell>}
      %Equal.sym(Bool, Nat.is_le(rh, q), False{}, rh_le_q_f) : {best == Bool.pick(Maybe<&2, M.CacheCell>, _, M.ChainCache.find_cell_go(t, q, Some{rc}), best) : Maybe<&2, M.CacheCell>}
      {==}
    case GT{}:
      Equal.cong(Maybe<&2, M.CacheCell>, Maybe<&2, M.CacheCell>, r => Bool.pick(Maybe<&2, M.CacheCell>, Nat.is_le(rh, q), r, best), M.ChainCache.find_cell_go(M.ChainCache.upsert(t, h, cell), q, Some{rc}), M.ChainCache.find_cell_go(t, q, Some{rc}), ih)

def cc_find_upsert_after_q(+rs: +List<M.CacheRow>, +h: Nat, +cell: M.CacheCell, +q: Nat, +best: Maybe<&2, M.CacheCell>, +q_lt_h: {Nat.is_lt(q, h) == True{} : Bool}) -> {M.ChainCache.find_cell_go(M.ChainCache.upsert(rs, h, cell), q, best) == M.ChainCache.find_cell_go(rs, q, best) : Maybe<&2, M.CacheCell>}:
  match rs:
    case Nil{}:
      +h_le_q_f = lt_to_le_swap_false(q, h, q_lt_h)
      %Equal.sym(Bool, Nat.is_le(h, q), False{}, h_le_q_f) : {Bool.pick(Maybe<&2, M.CacheCell>, _, Some{cell}, best) == best : Maybe<&2, M.CacheCell>}
      {==}
    case Con{M.CacheRow{rh, rc}, t}:
      cc_find_upsert_after_q_go(Nat.cmp(h, rh), h, cell, rh, rc, t, q, best, {==}, q_lt_h, cc_find_upsert_after_q(t, h, cell, q, Some{rc}, q_lt_h))

def Laws.chain_cache_empty_preserves_earlier_heights(rows, h, q, earlier):
  Equal.cong(Maybe<&2, M.CacheCell>, Nat, c => M.ChainCache.unwrap_cell(c), M.ChainCache.find_cell_go(M.ChainCache.write_empty(rows, h), q, None{}), M.ChainCache.find_cell_go(rows, q, None{}), cc_find_upsert_after_q(rows, h, M.CacheEmpty{}, q, None{}, earlier))

# Law 23: chain_cache_phys_delete_exposes_earlier
def cc_phys_del_absent(+rs: +List<M.CacheRow>, +h: Nat, +abs: {M.ChainCache.has_height(rs, h) == False{} : Bool}) -> {M.ChainCache.phys_delete(rs, h) == rs : +List<M.CacheRow>}:
  match rs:
    case Nil{}:
      {==}
    case Con{M.CacheRow{rh, rc}, t}:
      +ne = or_false_l(Nat.is_eq(rh, h), M.ChainCache.has_height(t, h), abs)
      +t_abs = or_false_r(Nat.is_eq(rh, h), M.ChainCache.has_height(t, h), abs)
      %Equal.sym(Bool, Nat.is_eq(rh, h), False{}, ne) : {Bool.pick(+List<M.CacheRow>, _, M.ChainCache.phys_delete(t, h), Con{M.CacheRow{rh, rc}, M.ChainCache.phys_delete(t, h)}) == Con{M.CacheRow{rh, rc}, t} : +List<M.CacheRow>}
      Equal.cong(+List<M.CacheRow>, +List<M.CacheRow>, xs => Con{M.CacheRow{rh, rc}, xs}, M.ChainCache.phys_delete(t, h), t, cc_phys_del_absent(t, h, t_abs))

def cc_phys_del_upsert_go(+c: Cmp, +h: Nat, +cell: M.CacheCell, +rh: Nat, +rc: M.CacheCell, +t: +List<M.CacheRow>, +ec: {Nat.cmp(h, rh) == c : Cmp}, +ne: {Nat.is_eq(rh, h) == False{} : Bool}, +t_abs: {M.ChainCache.has_height(t, h) == False{} : Bool}, +ih: {M.ChainCache.phys_delete(M.ChainCache.upsert(t, h, cell), h) == t : +List<M.CacheRow>}) -> {M.ChainCache.phys_delete(M.ChainCache.upsert.cmp(c, h, cell, rh, rc, t, M.ChainCache.upsert(t, h, cell)), h) == Con{M.CacheRow{rh, rc}, t} : +List<M.CacheRow>}:
  match c:
    case LT{}:
      %Equal.sym(Bool, Nat.is_eq(h, h), True{}, N.is_eq_same(h)) : {Bool.pick(+List<M.CacheRow>, _, M.ChainCache.phys_delete(Con{M.CacheRow{rh, rc}, t}, h), Con{M.CacheRow{h, cell}, M.ChainCache.phys_delete(Con{M.CacheRow{rh, rc}, t}, h)}) == Con{M.CacheRow{rh, rc}, t} : +List<M.CacheRow>}
      %Equal.sym(Bool, Nat.is_eq(rh, h), False{}, ne) : {Bool.pick(+List<M.CacheRow>, _, M.ChainCache.phys_delete(t, h), Con{M.CacheRow{rh, rc}, M.ChainCache.phys_delete(t, h)}) == Con{M.CacheRow{rh, rc}, t} : +List<M.CacheRow>}
      Equal.cong(+List<M.CacheRow>, +List<M.CacheRow>, xs => Con{M.CacheRow{rh, rc}, xs}, M.ChainCache.phys_delete(t, h), t, cc_phys_del_absent(t, h, t_abs))
    case EQ{}:
      +h_eq_rh = cmp_eq_is_eq(h, rh, ec)
      +eq_t = Equal.trans(Bool, True{}, Nat.is_eq(h, h), False{}, Equal.sym(Bool, Nat.is_eq(h, h), True{}, N.is_eq_same(h)), Equal.trans(Bool, Nat.is_eq(h, h), Nat.is_eq(rh, h), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, h), h, rh, h_eq_rh), ne))
      Empty.absurd({M.ChainCache.phys_delete(Con{M.CacheRow{h, cell}, t}, h) == Con{M.CacheRow{rh, rc}, t} : +List<M.CacheRow>}, A.true_is_not_false(eq_t))
    case GT{}:
      %Equal.sym(Bool, Nat.is_eq(rh, h), False{}, ne) : {Bool.pick(+List<M.CacheRow>, _, M.ChainCache.phys_delete(M.ChainCache.upsert(t, h, cell), h), Con{M.CacheRow{rh, rc}, M.ChainCache.phys_delete(M.ChainCache.upsert(t, h, cell), h)}) == Con{M.CacheRow{rh, rc}, t} : +List<M.CacheRow>}
      Equal.cong(+List<M.CacheRow>, +List<M.CacheRow>, xs => Con{M.CacheRow{rh, rc}, xs}, M.ChainCache.phys_delete(M.ChainCache.upsert(t, h, cell), h), t, ih)

def cc_phys_del_upsert_absent(+rs: +List<M.CacheRow>, +h: Nat, +cell: M.CacheCell, +abs: {M.ChainCache.has_height(rs, h) == False{} : Bool}) -> {M.ChainCache.phys_delete(M.ChainCache.upsert(rs, h, cell), h) == rs : +List<M.CacheRow>}:
  match rs:
    case Nil{}:
      %Equal.sym(Bool, Nat.is_eq(h, h), True{}, N.is_eq_same(h)) : {Bool.pick(+List<M.CacheRow>, _, Nil{}, Con{M.CacheRow{h, cell}, Nil{}}) == Nil{} : +List<M.CacheRow>}
      {==}
    case Con{M.CacheRow{rh, rc}, t}:
      +ne = or_false_l(Nat.is_eq(rh, h), M.ChainCache.has_height(t, h), abs)
      +t_abs = or_false_r(Nat.is_eq(rh, h), M.ChainCache.has_height(t, h), abs)
      cc_phys_del_upsert_go(Nat.cmp(h, rh), h, cell, rh, rc, t, {==}, ne, t_abs, cc_phys_del_upsert_absent(t, h, cell, t_abs))

def Laws.chain_cache_phys_delete_exposes_earlier(rows, h, q, absent):
  Equal.cong(+List<M.CacheRow>, Nat, rs => M.ChainCache.find_value(rs, q), M.ChainCache.phys_delete(M.ChainCache.write_empty(rows, h), h), rows, cc_phys_del_upsert_absent(rows, h, M.CacheEmpty{}, absent))

# Law 24: chain_cache_prune_preserves_find_value_ge_ack
def opt_row_cell(+m: Maybe<&2, M.CacheRow>) -> Maybe<&2, M.CacheCell>:
  match m:
    case None{}:
      None{}
    case Some{M.CacheRow{_, c}}:
      Some{c}

def opt_row_le(+m: Maybe<&2, M.CacheRow>, +bound: Nat) -> Bool:
  match m:
    case None{}:
      True{}
    case Some{M.CacheRow{bh, _}}:
      Nat.is_le(bh, bound)

def find_cons_opt(+base: Maybe<&2, M.CacheRow>, +rs: +List<M.CacheRow>, +q: Nat, ble: {opt_row_le(base, q) == True{} : Bool}) -> {M.ChainCache.find_cell_go(M.ChainCache.cons_opt(base, rs), q, None{}) == M.ChainCache.find_cell_go(rs, q, opt_row_cell(base)) : Maybe<&2, M.CacheCell>}:
  match base:
    case None{}:
      {==}
    case Some{M.CacheRow{bh, bc}}:
      %Equal.sym(Bool, Nat.is_le(bh, q), True{}, ble) : {Bool.pick(Maybe<&2, M.CacheCell>, _, M.ChainCache.find_cell_go(rs, q, Some{bc}), None{}) == M.ChainCache.find_cell_go(rs, q, Some{bc}) : Maybe<&2, M.CacheCell>}
      {==}

def opt_row_le_trans(+base: Maybe<&2, M.CacheRow>, +ack_h: Nat, +q: Nat, ble: {opt_row_le(base, ack_h) == True{} : Bool}, aq: {Nat.is_le(ack_h, q) == True{} : Bool}) -> {opt_row_le(base, q) == True{} : Bool}:
  match base:
    case None{}:
      {==}
    case Some{M.CacheRow{bh, _}}:
      A.le_trans(bh, ack_h, q, ble, aq)

def cc_prune_find_go_pick(+le_ack: Bool, +rh: Nat, +rc: M.CacheCell, +t: +List<M.CacheRow>, +ack_h: Nat, +q: Nat, +base: Maybe<&2, M.CacheRow>, +ela: {Nat.is_le(rh, ack_h) == le_ack : Bool}, +aq: {Nat.is_le(ack_h, q) == True{} : Bool}, +ble: {opt_row_le(base, ack_h) == True{} : Bool}, ih: {Nat.is_le(rh, ack_h) == True{} : Bool} -> {M.ChainCache.find_cell_go(M.ChainCache.prune_go(t, ack_h, Some{M.CacheRow{rh, rc}}), q, None{}) == M.ChainCache.find_cell_go(t, q, Some{rc}) : Maybe<&2, M.CacheCell>}) -> {M.ChainCache.find_cell_go(Bool.pick(+List<M.CacheRow>, le_ack, M.ChainCache.prune_go(t, ack_h, Some{M.CacheRow{rh, rc}}), M.ChainCache.cons_opt(base, Con{M.CacheRow{rh, rc}, t})), q, None{}) == M.ChainCache.find_cell_go(Con{M.CacheRow{rh, rc}, t}, q, opt_row_cell(base)) : Maybe<&2, M.CacheCell>}:
  match le_ack:
    case True{}:
      +rh_le_q = A.le_trans(rh, ack_h, q, ela, aq)
      %Equal.sym(Bool, Nat.is_le(rh, q), True{}, rh_le_q) : {M.ChainCache.find_cell_go(M.ChainCache.prune_go(t, ack_h, Some{M.CacheRow{rh, rc}}), q, None{}) == Bool.pick(Maybe<&2, M.CacheCell>, _, M.ChainCache.find_cell_go(t, q, Some{rc}), opt_row_cell(base)) : Maybe<&2, M.CacheCell>}
      ih(ela)
    case False{}:
      find_cons_opt(base, Con{M.CacheRow{rh, rc}, t}, q, opt_row_le_trans(base, ack_h, q, ble, aq))

def cc_prune_find_go(+rs: +List<M.CacheRow>, +ack_h: Nat, +q: Nat, +base: Maybe<&2, M.CacheRow>, +aq: {Nat.is_le(ack_h, q) == True{} : Bool}, +ble: {opt_row_le(base, ack_h) == True{} : Bool}) -> {M.ChainCache.find_cell_go(M.ChainCache.prune_go(rs, ack_h, base), q, None{}) == M.ChainCache.find_cell_go(rs, q, opt_row_cell(base)) : Maybe<&2, M.CacheCell>}:
  match rs:
    case Nil{}:
      find_cons_opt(base, Nil{}, q, opt_row_le_trans(base, ack_h, q, ble, aq))
    case Con{M.CacheRow{rh, rc}, t}:
      cc_prune_find_go_pick(Nat.is_le(rh, ack_h), rh, rc, t, ack_h, q, base, {==}, aq, ble, h => cc_prune_find_go(t, ack_h, q, Some{M.CacheRow{rh, rc}}, aq, h))

def cc_count_le_all_gt_zero(+rs: +List<M.CacheRow>, +lo: Nat, +ack_h: Nat, +ack_lt_lo: {Nat.is_lt(ack_h, lo) == True{} : Bool}, +gt: {M.ChainCache.all_gt(rs, lo) == True{} : Bool}) -> {M.ChainCache.count_le(rs, ack_h) == 0n : Nat}:
  match rs:
    case Nil{}:
      {==}
    case Con{M.CacheRow{rh, _}, t}:
      +lo_lt_rh = and_true_l(Nat.is_lt(lo, rh), M.ChainCache.all_gt(t, rh), gt)
      +t_gt = and_true_r(Nat.is_lt(lo, rh), M.ChainCache.all_gt(t, rh), gt)
      +ack_lt_rh = cmp_lt_trans(ack_h, lo, rh, ack_lt_lo, lo_lt_rh)
      +le_f = lt_to_le_swap_false(ack_h, rh, ack_lt_rh)
      %Equal.sym(Bool, Nat.is_le(rh, ack_h), False{}, le_f) : {Bool.pick(Nat, _, 1n+M.ChainCache.count_le(t, ack_h), M.ChainCache.count_le(t, ack_h)) == 0n : Nat}
      cc_count_le_all_gt_zero(t, rh, ack_h, ack_lt_rh, t_gt)

def cc_pick_one_le_one(+b: Bool) -> {Nat.is_le(Bool.pick(Nat, b, 1n, 0n), 1n) == True{} : Bool}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def cc_count_le_cons_opt_zero(+base: Maybe<&2, M.CacheRow>, +rs: +List<M.CacheRow>, +ack_h: Nat, cz: {M.ChainCache.count_le(rs, ack_h) == 0n : Nat}) -> {Nat.is_le(M.ChainCache.count_le(M.ChainCache.cons_opt(base, rs), ack_h), 1n) == True{} : Bool}:
  match base:
    case None{}:
      %Equal.sym(Nat, M.ChainCache.count_le(rs, ack_h), 0n, cz) : {Nat.is_le(_, 1n) == True{} : Bool}
      {==}
    case Some{M.CacheRow{bh, _}}:
      %Equal.sym(Nat, M.ChainCache.count_le(rs, ack_h), 0n, cz) : {Nat.is_le(Bool.pick(Nat, Nat.is_le(bh, ack_h), 1n+_, _), 1n) == True{} : Bool}
      cc_pick_one_le_one(Nat.is_le(bh, ack_h))

def gt_to_lt_succ(+b: Nat) -> {Nat.is_lt(b, 1n+b) == True{} : Bool}:
  match b:
    case 0n:
      {==}
    case 1n+bp:
      gt_to_lt_succ(bp)

def le_false_to_lt_swap(+a: Nat, +b: Nat, f: {Nat.is_le(a, b) == False{} : Bool}) -> {Nat.is_lt(b, a) == True{} : Bool}:
  +h = A.le_false_to_succ_le(a, b, f)
  le_lt_trans(b, b, a, A.le_refl(b), lt_le_trans(b, 1n+b, a, gt_to_lt_succ(b), h))

def cc_prune_count_le_pick(+le_ack: Bool, +rh: Nat, +rc: M.CacheCell, +t: +List<M.CacheRow>, +ack_h: Nat, +base: Maybe<&2, M.CacheRow>, +ela: {Nat.is_le(rh, ack_h) == le_ack : Bool}, +t_gt: {M.ChainCache.all_gt(t, rh) == True{} : Bool}, +ih: {Nat.is_le(M.ChainCache.count_le(M.ChainCache.prune_go(t, ack_h, Some{M.CacheRow{rh, rc}}), ack_h), 1n) == True{} : Bool}) -> {Nat.is_le(M.ChainCache.count_le(Bool.pick(+List<M.CacheRow>, le_ack, M.ChainCache.prune_go(t, ack_h, Some{M.CacheRow{rh, rc}}), M.ChainCache.cons_opt(base, Con{M.CacheRow{rh, rc}, t})), ack_h), 1n) == True{} : Bool}:
  match le_ack:
    case True{}:
      ih
    case False{}:
      +ack_lt_rh = le_false_to_lt_swap(rh, ack_h, ela)
      +tz = cc_count_le_all_gt_zero(t, rh, ack_h, ack_lt_rh, t_gt)
      +cz = Equal.trans(Nat, M.ChainCache.count_le(Con{M.CacheRow{rh, rc}, t}, ack_h), M.ChainCache.count_le(t, ack_h), 0n, Equal.cong(Bool, Nat, b => Bool.pick(Nat, b, 1n+M.ChainCache.count_le(t, ack_h), M.ChainCache.count_le(t, ack_h)), Nat.is_le(rh, ack_h), False{}, ela), tz)
      cc_count_le_cons_opt_zero(base, Con{M.CacheRow{rh, rc}, t}, ack_h, cz)

def cc_prune_count_le(+rs: +List<M.CacheRow>, +ack_h: Nat, +base: Maybe<&2, M.CacheRow>, +sorted: {M.ChainCache.is_sorted(rs) == True{} : Bool}) -> {Nat.is_le(M.ChainCache.count_le(M.ChainCache.prune_go(rs, ack_h, base), ack_h), 1n) == True{} : Bool}:
  match rs:
    case Nil{}:
      cc_count_le_cons_opt_zero(base, Nil{}, ack_h, {==})
    case Con{M.CacheRow{rh, rc}, t}:
      cc_prune_count_le_pick(Nat.is_le(rh, ack_h), rh, rc, t, ack_h, base, {==}, sorted, cc_prune_count_le(t, ack_h, Some{M.CacheRow{rh, rc}}, cc_sorted_tail(rh, t, sorted)))

def Laws.chain_cache_prune_preserves_find_value_ge_ack(rows, ack_h, q, sorted, ge):
  +aq = Equal.trans(Bool, Nat.is_le(ack_h, q), Nat.is_ge(q, ack_h), True{}, Equal.sym(Bool, Nat.is_ge(q, ack_h), Nat.is_le(ack_h, q), A.cmp_swap_le_ge(q, ack_h)), ge)
  +fc_eq = cc_prune_find_go(rows, ack_h, q, None{}, aq, {==})
  +fv_eq = Equal.cong(Maybe<&2, M.CacheCell>, Nat, c => M.ChainCache.unwrap_cell(c), M.ChainCache.find_cell_go(M.ChainCache.prune(rows, ack_h), q, None{}), M.ChainCache.find_cell_go(rows, q, None{}), fc_eq)
  +b1 = Equal.trans(Bool, Nat.is_eq(M.ChainCache.find_value(M.ChainCache.prune(rows, ack_h), q), M.ChainCache.find_value(rows, q)), Nat.is_eq(M.ChainCache.find_value(rows, q), M.ChainCache.find_value(rows, q)), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, M.ChainCache.find_value(rows, q)), M.ChainCache.find_value(M.ChainCache.prune(rows, ack_h), q), M.ChainCache.find_value(rows, q), fv_eq), N.is_eq_same(M.ChainCache.find_value(rows, q)))
  +b2 = cc_prune_count_le(rows, ack_h, None{}, sorted)
  and_intro(Nat.is_eq(M.ChainCache.find_value(M.ChainCache.prune(rows, ack_h), q), M.ChainCache.find_value(rows, q)), Nat.is_le(M.ChainCache.count_le(M.ChainCache.prune(rows, ack_h), ack_h), 1n), b1, b2)

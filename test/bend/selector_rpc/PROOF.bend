import Base
import ./selector_rpc.bend as M
import ./LAWS.bend as L

# Machine-checked proofs of all 16 laws in test/bend/selector_rpc/LAWS.bend.
# ZERO @unsafe, ZERO ?TODO.

# =============================================================================
# Logic Lemmas
# =============================================================================

def BoolT(b: Bool, P: Type) -> Type:
  match b:
    case False{}:
      Unit
    case True{}:
      P

def bool_absurd(-P: Type, h: {False{} == True{} : Bool}) -> P:
  %h : BoolT(_, P)
  Unit{}

def or_true_r(+y: Bool, +z: Bool, h: {z == True{} : Bool}) -> {Bool.or(y, z) == True{} : Bool}:
  match y:
    case True{}:
      {==}
    case False{}:
      h

def and_intro(+a: Bool, +b: Bool, ha: {a == True{} : Bool}, hb: {b == True{} : Bool}) -> {Bool.and(a, b) == True{} : Bool}:
  %Equal.sym(Bool, a, True{}, ha) : {Bool.and(_, b) == True{} : Bool}
  hb

def and_not_l(+y: Bool, +z: Bool, h: {Bool.and(Bool.not(y), z) == True{} : Bool}) -> {y == False{} : Bool}:
  match y:
    case True{}:
      Equal.sym(Bool, False{}, True{}, h)
    case False{}:
      {==}

def and_not_r(+y: Bool, +z: Bool, h: {Bool.and(Bool.not(y), z) == True{} : Bool}) -> {z == True{} : Bool}:
  match y:
    case True{}:
      bool_absurd({z == True{} : Bool}, h)
    case False{}:
      h

# =============================================================================
# Nat Lemmas
# =============================================================================

def cmp_refl(+n: Nat) -> {Nat.cmp(n, n) == EQ{} : Cmp}:
  match n:
    case 0n:
      {==}
    case 1n+k:
      cmp_refl(k)

def nat_eq_refl(+n: Nat) -> {Nat.is_eq(n, n) == True{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+k:
      nat_eq_refl(k)

def nat_le_refl(+n: Nat) -> {Nat.is_le(n, n) == True{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+k:
      nat_le_refl(k)

def nat_le_zero(+n: Nat) -> {Nat.is_le(0n, n) == True{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+_:
      {==}

def nat_add_succ_r(+a: Nat, +b: Nat) -> {Nat.add(a, 1n+b) == 1n+Nat.add(a, b) : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+k:
      %Equal.sym(Nat, Nat.add(k, 1n+b), 1n+Nat.add(k, b), nat_add_succ_r(k, b)) : {1n+_ == 1n+1n+Nat.add(k, b) : Nat}
      {==}

def nat_is_eq_true(+a: Nat, +b: Nat, h: {Nat.is_eq(a, b) == True{} : Bool}) -> {a == b : Nat}:
  match a:
    case 0n:
      match b:
        case 0n:
          {==}
        case 1n+bp:
          bool_absurd({0n == 1n+bp : Nat}, h)
    case 1n+ap:
      match b:
        case 0n:
          bool_absurd({1n+ap == 0n : Nat}, h)
        case 1n+bp:
          %nat_is_eq_true(ap, bp, h) : {1n+ap == 1n+_ : Nat}
          {==}

def gt_false_le(+a: Nat, +b: Nat, h: {Nat.is_gt(a, b) == False{} : Bool}) -> {Nat.is_le(a, b) == True{} : Bool}:
  match a:
    case 0n:
      nat_le_zero(b)
    case 1n+ap:
      match b:
        case 0n:
          Equal.sym(Bool, True{}, False{}, h)
        case 1n+bp:
          gt_false_le(ap, bp, h)

def le_gt_false(+a: Nat, +b: Nat, h: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.is_gt(a, b) == False{} : Bool}:
  match a:
    case 0n:
      match b:
        case 0n:
          {==}
        case 1n+_:
          {==}
    case 1n+ap:
      match b:
        case 0n:
          Equal.sym(Bool, False{}, True{}, h)
        case 1n+bp:
          le_gt_false(ap, bp, h)

def le_trans(+a: Nat, +b: Nat, +c: Nat, hab: {Nat.is_le(a, b) == True{} : Bool}, hbc: {Nat.is_le(b, c) == True{} : Bool}) -> {Nat.is_le(a, c) == True{} : Bool}:
  match a:
    case 0n:
      nat_le_zero(c)
    case 1n+ap:
      match b:
        case 0n:
          bool_absurd({Nat.is_le(1n+ap, c) == True{} : Bool}, hab)
        case 1n+bp:
          match c:
            case 0n:
              hbc
            case 1n+cp:
              le_trans(ap, bp, cp, hab, hbc)

def le_add_r(+a: Nat, +k: Nat) -> {Nat.is_le(a, Nat.add(a, k)) == True{} : Bool}:
  match a:
    case 0n:
      nat_le_zero(k)
    case 1n+ap:
      le_add_r(ap, k)

# =============================================================================
# S1 Proofs (Laws 1-2): Ordering
# =============================================================================

def L.selector_price_tie_larger_hash_first_vs_pool_smaller_hash(a, b, tie):
  %Equal.sym(Cmp, M.Dp.higher_price(a, b), EQ{}, tie) : {(Cmp.is_gt(M.Sel.compare.go(_, M.Blk.hash(a), M.Blk.hash(b))), M.Pool.replaces.go(_, M.Blk.hash(a), M.Blk.hash(b))) == (Nat.is_gt(M.Blk.hash(a), M.Blk.hash(b)), Nat.is_lt(M.Blk.hash(a), M.Blk.hash(b))) : Bool & Bool}
  {==}

def L.selector_contract_groups_first_then_price_merge_by_height(h1, h2, h3, h4, h5):
  {==}

# =============================================================================
# S4 Proofs (Laws 13-16): JSON-RPC Batch Caps
# =============================================================================

def parse_len(+xs: +List<M.RpcItem>, +k: Nat) -> {M.Rpc.parse(xs, k) == Bool.not(Nat.is_gt(M.Rpc.items_len(xs), k)) : Bool}:
  match xs:
    case Nil{}:
      match k:
        case 0n:
          {==}
        case 1n+_:
          {==}
    case Con{_, t}:
      match k:
        case 0n:
          {==}
        case 1n+j:
          parse_len(t, j)

def cap_go(+g: Bool, +mb: Nat, +xs: +List<M.RpcItem>) -> {L.item_cap_ok(g, M.Rpc.serve.go(Bool.not(g), mb, xs)) == True{} : Bool}:
  match g:
    case True{}:
      {==}
    case False{}:
      match xs:
        case Nil{}:
          {==}
        case Con{_, _}:
          {==}

def L.rpc_batch_over_1000_items_rejected_whole(xs, mb):
  %Equal.sym(Bool, M.Rpc.parse(xs, M.Rpc.max_batch_items()), Bool.not(Nat.is_gt(M.Rpc.items_len(xs), M.Rpc.max_batch_items())), parse_len(xs, M.Rpc.max_batch_items())) : {L.item_cap_ok(Nat.is_gt(M.Rpc.items_len(xs), M.Rpc.max_batch_items()), M.Rpc.serve.go(_, mb, xs)) == True{} : Bool}
  cap_go(Nat.is_gt(M.Rpc.items_len(xs), M.Rpc.max_batch_items()), mb, xs)

def reject_len(+xs: +List<M.RpcItem>) -> {M.Ans.len(M.Rpc.reject_rest(xs)) == M.Rpc.count_answerable(xs) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.RCall{_, _}, t}:
      %reject_len(t) : {1n+M.Ans.len(M.Rpc.reject_rest(t)) == 1n+_ : Nat}
      {==}
    case Con{M.RNotif{}, t}:
      reject_len(t)
    case Con{M.RInvalidId{_, _}, t}:
      %reject_len(t) : {1n+M.Ans.len(M.Rpc.reject_rest(t)) == 1n+_ : Nat}
      {==}
    case Con{M.RInvalid{_}, t}:
      %reject_len(t) : {1n+M.Ans.len(M.Rpc.reject_rest(t)) == 1n+_ : Nat}
      {==}

def exec_len_step(+over: Bool, +it: M.RpcItem, +t: +List<M.RpcItem>, +rest: M.ExecOut, ih: {M.Ans.len(L.ExecOut.answers(rest)) == M.Rpc.count_answerable(t) : Nat}) -> {M.Ans.len(L.ExecOut.answers(M.Rpc.exec.step(over, it, t, rest))) == Nat.add(M.Rpc.answerable(it), M.Rpc.count_answerable(t)) : Nat}:
  match over:
    case True{}:
      reject_len(Con{it, t})
    case False{}:
      match it:
        case M.RCall{_, _}:
          match rest:
            case M.ExecOut{ans, _}:
              %ih : {1n+M.Ans.len(ans) == 1n+_ : Nat}
              {==}
        case M.RNotif{}:
          match rest:
            case M.ExecOut{ans, _}:
              ih
        case M.RInvalidId{_, _}:
          match rest:
            case M.ExecOut{ans, _}:
              %ih : {1n+M.Ans.len(ans) == 1n+_ : Nat}
              {==}
        case M.RInvalid{_}:
          match rest:
            case M.ExecOut{ans, _}:
              %ih : {1n+M.Ans.len(ans) == 1n+_ : Nat}
              {==}

def L.rpc_batch_answers_every_non_notification_once(xs, bytes, max):
  match xs:
    case Nil{}:
      {==}
    case Con{it, t}:
      exec_len_step(
        Nat.is_gt(Nat.add(bytes, M.Rpc.payload(it)), max),
        it,
        t,
        M.Rpc.exec(t, Nat.add(bytes, M.Rpc.payload(it)), max),
        L.rpc_batch_answers_every_non_notification_once(t, Nat.add(bytes, M.Rpc.payload(it)), max)
      )

def pay_fold_ge(+xs: +List<M.RpcItem>, +acc: Nat) -> {Nat.is_le(acc, L.Pay.fold(xs, acc)) == True{} : Bool}:
  match xs:
    case Nil{}:
      nat_le_refl(acc)
    case Con{it, t}:
      le_trans(
        acc,
        Nat.add(acc, M.Rpc.payload(it)),
        L.Pay.fold(t, Nat.add(acc, M.Rpc.payload(it))),
        le_add_r(acc, M.Rpc.payload(it)),
        pay_fold_ge(t, Nat.add(acc, M.Rpc.payload(it)))
      )

def within_step(
  +nb: Nat,
  +max: Nat,
  +it: M.RpcItem,
  +t: +List<M.RpcItem>,
  hg: {Nat.is_gt(nb, max) == False{} : Bool},
  ih: {M.Rpc.exec(t, nb, max) == M.ExecOut{L.Rpc.all_answers(t), L.Rpc.all_executes(t)} : M.ExecOut}
) -> {M.Rpc.exec.step(Nat.is_gt(nb, max), it, t, M.Rpc.exec(t, nb, max)) == M.ExecOut{M.Ans.app(M.Rpc.answers_of(it), L.Rpc.all_answers(t)), Nat.add(M.Rpc.executes(it), L.Rpc.all_executes(t))} : M.ExecOut}:
  %Equal.sym(Bool, Nat.is_gt(nb, max), False{}, hg) : {M.Rpc.exec.step(_, it, t, M.Rpc.exec(t, nb, max)) == M.ExecOut{M.Ans.app(M.Rpc.answers_of(it), L.Rpc.all_answers(t)), Nat.add(M.Rpc.executes(it), L.Rpc.all_executes(t))} : M.ExecOut}
  %Equal.sym(M.ExecOut, M.Rpc.exec(t, nb, max), M.ExecOut{L.Rpc.all_answers(t), L.Rpc.all_executes(t)}, ih) : {M.Rpc.exec.step(False{}, it, t, _) == M.ExecOut{M.Ans.app(M.Rpc.answers_of(it), L.Rpc.all_answers(t)), Nat.add(M.Rpc.executes(it), L.Rpc.all_executes(t))} : M.ExecOut}
  {==}

def L.rpc_batch_within_response_cap_executes_every_element(xs, bytes, max, within):
  match xs:
    case Nil{}:
      {==}
    case Con{it, t}:
      within_step(
        Nat.add(bytes, M.Rpc.payload(it)),
        max,
        it,
        t,
        le_gt_false(
          Nat.add(bytes, M.Rpc.payload(it)),
          max,
          le_trans(
            Nat.add(bytes, M.Rpc.payload(it)),
            L.Pay.fold(t, Nat.add(bytes, M.Rpc.payload(it))),
            max,
            pay_fold_ge(t, Nat.add(bytes, M.Rpc.payload(it))),
            within
          )
        ),
        L.rpc_batch_within_response_cap_executes_every_element(t, Nat.add(bytes, M.Rpc.payload(it)), max, within)
      )

def reject_too_large(+xs: +List<M.RpcItem>) -> {L.Ans.all_too_large(M.Rpc.reject_rest(xs)) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.RCall{_, _}, t}:
      reject_too_large(t)
    case Con{M.RNotif{}, t}:
      reject_too_large(t)
    case Con{M.RInvalidId{_, _}, t}:
      reject_too_large(t)
    case Con{M.RInvalid{_}, t}:
      reject_too_large(t)

def L.rpc_batch_over_response_cap_answers_rest_32003_unexecuted(id, size, bytes, max, rest, over):
  %Equal.sym(Bool, Nat.is_gt(Nat.add(bytes, M.Rpc.payload(M.RCall{id, size})), max), True{}, over) : {(M.Rpc.exec.step(_, M.RCall{id, size}, rest, M.Rpc.exec(rest, Nat.add(bytes, M.Rpc.payload(M.RCall{id, size})), max)), L.Ans.all_too_large(M.Rpc.reject_rest(rest))) == (M.ExecOut{Con{M.AErr{id, M.CodeResponseTooLarge{}}, M.Rpc.reject_rest(rest)}, 1n}, True{}) : M.ExecOut & Bool}
  %Equal.sym(Bool, L.Ans.all_too_large(M.Rpc.reject_rest(rest)), True{}, reject_too_large(rest)) : {(M.Rpc.exec.step(True{}, M.RCall{id, size}, rest, M.Rpc.exec(rest, Nat.add(bytes, M.Rpc.payload(M.RCall{id, size})), max)), _) == (M.ExecOut{Con{M.AErr{id, M.CodeResponseTooLarge{}}, M.Rpc.reject_rest(rest)}, 1n}, True{}) : M.ExecOut & Bool}
  {==}

# =============================================================================
# S2 List & Accumulator Lemmas
# =============================================================================

def All.contract(+xs: +List<M.Blk>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{M.Blk{_, _, _, c, _, _, _, _, _, _, _, _, _}, t}:
      Bool.and(c, All.contract(t))

# A pending contract batch holds only ContractSend blocks of embedded addresses.
def Batch.ok(+xs: +List<M.Blk>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{M.Blk{_, _, _, c, s, _, _, _, _, _, _, _, _}, t}:
      Bool.and(Bool.and(c, s), Batch.ok(t))

def wire_app(+xs: +List<M.Blk>, +ys: +List<M.Blk>, +s: Nat) -> {M.Wire.fold(M.Blks.app(xs, ys), s) == M.Wire.fold(ys, M.Wire.fold(xs, s)) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.Blk{_, _, _, _, _, _, _, _, _, w, e, _, _}, t}:
      wire_app(t, ys, Nat.add(s, Nat.add(w, e)))

def proto_app(+xs: +List<M.Blk>, +ys: +List<M.Blk>, +s: Nat) -> {M.Proto.fold(M.Blks.app(xs, ys), s) == M.Proto.fold(ys, M.Proto.fold(xs, s)) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.Blk{_, _, _, _, _, _, _, _, _, _, _, p, _}, t}:
      proto_app(t, ys, Nat.add(s, p))

def plasma_app(+xs: +List<M.Blk>, +ys: +List<M.Blk>, +s: Nat) -> {M.Plasma.fold(M.Blks.app(xs, ys), s) == M.Plasma.fold(ys, M.Plasma.fold(xs, s)) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.Blk{_, _, _, c, _, _, bp, _, _, _, _, _, _}, t}:
      match c:
        case True{}:
          plasma_app(t, ys, s)
        case False{}:
          plasma_app(t, ys, Nat.add(s, bp))

def ccount_app(+xs: +List<M.Blk>, +ys: +List<M.Blk>, +s: Nat) -> {M.CCount.fold(M.Blks.app(xs, ys), s) == M.CCount.fold(ys, M.CCount.fold(xs, s)) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.Blk{_, _, _, c, _, _, _, _, _, _, _, _, _}, t}:
      match c:
        case True{}:
          ccount_app(t, ys, 1n+s)
        case False{}:
          ccount_app(t, ys, s)

def plasma_contract(+xs: +List<M.Blk>, +acc: Nat, +h: {All.contract(xs) == True{} : Bool}) -> {M.Plasma.fold(xs, acc) == acc : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.Blk{_, _, _, c, _, _, fbp, _, _, _, _, _, _}, t}:
      match c:
        case True{}:
          plasma_contract(t, acc, h)
        case False{}:
          bool_absurd({M.Plasma.fold(t, Nat.add(acc, fbp)) == acc : Nat}, h)

def ccount_contract(+xs: +List<M.Blk>, +acc: Nat, +h: {All.contract(xs) == True{} : Bool}) -> {M.CCount.fold(xs, acc) == Nat.add(M.Blks.len(xs), acc) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.Blk{_, _, _, c, _, _, _, _, _, _, _, _, _}, t}:
      match c:
        case True{}:
          Equal.trans(Nat, M.CCount.fold(t, 1n+acc), Nat.add(M.Blks.len(t), 1n+acc), 1n+Nat.add(M.Blks.len(t), acc), ccount_contract(t, 1n+acc, h), nat_add_succ_r(M.Blks.len(t), acc))
        case False{}:
          bool_absurd({M.CCount.fold(t, acc) == 1n+Nat.add(M.Blks.len(t), acc) : Nat}, h)

def price_contract(+xs: +List<M.Blk>, +h: {All.contract(xs) == True{} : Bool}) -> {L.Price.all_ok(xs) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.Blk{_, _, _, c, _, _, _, fpok, _, _, _, _, _}, t}:
      match c:
        case True{}:
          price_contract(t, h)
        case False{}:
          bool_absurd({Bool.and(fpok, L.Price.all_ok(t)) == True{} : Bool}, h)

def price_app(+xs: +List<M.Blk>, +ys: +List<M.Blk>, +hx: {L.Price.all_ok(xs) == True{} : Bool}, +hy: {L.Price.all_ok(ys) == True{} : Bool}) -> {L.Price.all_ok(M.Blks.app(xs, ys)) == True{} : Bool}:
  match xs:
    case Nil{}:
      hy
    case Con{M.Blk{_, _, _, c, _, _, _, pok, _, _, _, _, _}, t}:
      match c:
        case True{}:
          price_app(t, ys, hx, hy)
        case False{}:
          match pok:
            case True{}:
              price_app(t, ys, hx, hy)
            case False{}:
              hx

def batch_contract(+batch: +List<M.Blk>, +b: M.Blk, +hB: {Batch.ok(batch) == True{} : Bool}, +hc: {M.Blk.contract(b) == True{} : Bool}) -> {All.contract(M.Blks.app(batch, Con{b, Nil{}})) == True{} : Bool}:
  match batch:
    case Nil{}:
      match b:
        case M.Blk{_, _, _, c, _, _, _, _, _, _, _, _, _}:
          %Equal.sym(Bool, c, True{}, hc) : {Bool.and(_, True{}) == True{} : Bool}
          {==}
    case Con{M.Blk{_, _, _, c, s, _, _, _, _, _, _, _, _}, t}:
      match c:
        case True{}:
          match s:
            case True{}:
              batch_contract(t, b, hB, hc)
            case False{}:
              bool_absurd({All.contract(M.Blks.app(t, Con{b, Nil{}})) == True{} : Bool}, hB)
        case False{}:
          hB

def batch_snoc(+batch: +List<M.Blk>, +b: M.Blk, +hB: {Batch.ok(batch) == True{} : Bool}, +hcs: {Bool.and(M.Blk.contract(b), M.Blk.send(b)) == True{} : Bool}) -> {Batch.ok(M.Blks.app(batch, Con{b, Nil{}})) == True{} : Bool}:
  match batch:
    case Nil{}:
      match b:
        case M.Blk{_, _, _, c, s, _, _, _, _, _, _, _, _}:
          %Equal.sym(Bool, Bool.and(c, s), True{}, hcs) : {Bool.and(_, True{}) == True{} : Bool}
          {==}
    case Con{M.Blk{_, _, _, c, s, _, _, _, _, _, _, _, _}, t}:
      match c:
        case True{}:
          match s:
            case True{}:
              batch_snoc(t, b, hB, hcs)
            case False{}:
              hB
        case False{}:
          hB

# Dangle: a list that ends with nothing pending composes by restarting at False.
def dangle_app(+xs: +List<M.Blk>, +ys: +List<M.Blk>, +p: Bool, +h: {L.Dangle.go(xs, p) == True{} : Bool}) -> {L.Dangle.go(M.Blks.app(xs, ys), p) == L.Dangle.go(ys, False{}) : Bool}:
  match xs:
    case Nil{}:
      match p:
        case True{}:
          bool_absurd({L.Dangle.go(ys, True{}) == L.Dangle.go(ys, False{}) : Bool}, h)
        case False{}:
          {==}
    case Con{M.Blk{_, _, _, c, s, _, _, _, _, _, _, _, _}, t}:
      match c:
        case True{}:
          match s:
            case True{}:
              dangle_app(t, ys, True{}, h)
            case False{}:
              dangle_app(t, ys, False{}, h)
        case False{}:
          match p:
            case True{}:
              bool_absurd({Bool.and(False{}, L.Dangle.go(M.Blks.app(t, ys), False{})) == L.Dangle.go(ys, False{}) : Bool}, h)
            case False{}:
              dangle_app(t, ys, False{}, h)

# A batch of ContractSends closed by a ContractReceive leaves nothing pending.
def dangle_batch(+batch: +List<M.Blk>, +b: M.Blk, +p: Bool, +hB: {Batch.ok(batch) == True{} : Bool}, +hr: {Bool.and(M.Blk.contract(b), Bool.not(M.Blk.send(b))) == True{} : Bool}) -> {L.Dangle.go(M.Blks.app(batch, Con{b, Nil{}}), p) == True{} : Bool}:
  match batch:
    case Nil{}:
      match b:
        case M.Blk{_, _, _, c, s, _, _, _, _, _, _, _, _}:
          match c:
            case True{}:
              match s:
                case True{}:
                  hr
                case False{}:
                  {==}
            case False{}:
              bool_absurd({Bool.and(Bool.not(p), True{}) == True{} : Bool}, hr)
    case Con{M.Blk{_, _, _, c, s, _, _, _, _, _, _, _, _}, t}:
      match c:
        case True{}:
          match s:
            case True{}:
              dangle_batch(t, b, True{}, hB, hr)
            case False{}:
              bool_absurd({L.Dangle.go(M.Blks.app(t, Con{b, Nil{}}), False{}) == True{} : Bool}, hB)
        case False{}:
          bool_absurd({Bool.and(Bool.not(p), L.Dangle.go(M.Blks.app(t, Con{b, Nil{}}), False{})) == True{} : Bool}, hB)

# =============================================================================
# S2 Decision Lemmas (Contract.decide / User.decide)
# =============================================================================

def cdec_cnt(+cnt: Bool, +enc: Bool, +wo: Bool, +po: Bool, +h: {M.Contract.decide(cnt, enc, wo, po) == True{} : Bool}) -> {cnt == False{} : Bool}:
  match cnt:
    case True{}:
      Equal.sym(Bool, False{}, True{}, h)
    case False{}:
      {==}

def cdec_wire(+cnt: Bool, +enc: Bool, +wo: Bool, +po: Bool, +h: {M.Contract.decide(cnt, enc, wo, po) == True{} : Bool}) -> {wo == False{} : Bool}:
  match cnt:
    case True{}:
      bool_absurd({wo == False{} : Bool}, h)
    case False{}:
      match enc:
        case False{}:
          bool_absurd({wo == False{} : Bool}, h)
        case True{}:
          match wo:
            case True{}:
              Equal.sym(Bool, False{}, True{}, h)
            case False{}:
              {==}

def cdec_proto(+cnt: Bool, +enc: Bool, +wo: Bool, +po: Bool, +h: {M.Contract.decide(cnt, enc, wo, po) == True{} : Bool}) -> {po == False{} : Bool}:
  match cnt:
    case True{}:
      bool_absurd({po == False{} : Bool}, h)
    case False{}:
      match enc:
        case False{}:
          bool_absurd({po == False{} : Bool}, h)
        case True{}:
          match wo:
            case True{}:
              bool_absurd({po == False{} : Bool}, h)
            case False{}:
              match po:
                case True{}:
                  Equal.sym(Bool, False{}, True{}, h)
                case False{}:
                  {==}

def cdec_false(+cnt: Bool, +enc: Bool, +wo: Bool, +po: Bool, +h: {Bool.or(Bool.not(enc), Bool.or(wo, po)) == True{} : Bool}) -> {M.Contract.decide(cnt, enc, wo, po) == False{} : Bool}:
  match cnt:
    case True{}:
      {==}
    case False{}:
      match enc:
        case False{}:
          {==}
        case True{}:
          match wo:
            case True{}:
              {==}
            case False{}:
              match po:
                case True{}:
                  {==}
                case False{}:
                  Equal.sym(Bool, False{}, True{}, h)

def udec_plasma(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +h: {M.User.decide(a, b, c, d, e, f) == True{} : Bool}) -> {a == False{} : Bool}:
  match a:
    case True{}:
      Equal.sym(Bool, False{}, True{}, h)
    case False{}:
      {==}

def udec_price(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +h: {M.User.decide(a, b, c, d, e, f) == True{} : Bool}) -> {b == True{} : Bool}:
  match a:
    case True{}:
      bool_absurd({b == True{} : Bool}, h)
    case False{}:
      match b:
        case False{}:
          h
        case True{}:
          {==}

def udec_wire(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +h: {M.User.decide(a, b, c, d, e, f) == True{} : Bool}) -> {e == False{} : Bool}:
  match a:
    case True{}:
      bool_absurd({e == False{} : Bool}, h)
    case False{}:
      match b:
        case False{}:
          bool_absurd({e == False{} : Bool}, h)
        case True{}:
          match c:
            case True{}:
              bool_absurd({e == False{} : Bool}, h)
            case False{}:
              match d:
                case False{}:
                  bool_absurd({e == False{} : Bool}, h)
                case True{}:
                  match e:
                    case True{}:
                      Equal.sym(Bool, False{}, True{}, h)
                    case False{}:
                      {==}

def udec_proto(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +h: {M.User.decide(a, b, c, d, e, f) == True{} : Bool}) -> {f == False{} : Bool}:
  match a:
    case True{}:
      bool_absurd({f == False{} : Bool}, h)
    case False{}:
      match b:
        case False{}:
          bool_absurd({f == False{} : Bool}, h)
        case True{}:
          match c:
            case True{}:
              bool_absurd({f == False{} : Bool}, h)
            case False{}:
              match d:
                case False{}:
                  bool_absurd({f == False{} : Bool}, h)
                case True{}:
                  match e:
                    case True{}:
                      bool_absurd({f == False{} : Bool}, h)
                    case False{}:
                      match f:
                        case True{}:
                          Equal.sym(Bool, False{}, True{}, h)
                        case False{}:
                          {==}

# =============================================================================
# S2 Commit Lemmas (budget accumulators after appending a committed chunk)
# =============================================================================

def wire_commit(+start: Nat, +mw: Nat, +out: +List<M.Blk>, +ys: +List<M.Blk>, +hgt: {Nat.is_gt(M.Wire.fold(ys, M.Wire.fold(out, start)), mw) == False{} : Bool}) -> {Nat.is_le(M.Wire.fold(M.Blks.app(out, ys), start), mw) == True{} : Bool}:
  %Equal.sym(Nat, M.Wire.fold(M.Blks.app(out, ys), start), M.Wire.fold(ys, M.Wire.fold(out, start)), wire_app(out, ys, start)) : {Nat.is_le(_, mw) == True{} : Bool}
  gt_false_le(M.Wire.fold(ys, M.Wire.fold(out, start)), mw, hgt)

def proto_commit(+mp: Nat, +out: +List<M.Blk>, +ys: +List<M.Blk>, +hgt: {Nat.is_gt(M.Proto.fold(ys, M.Proto.fold(out, 0n)), mp) == False{} : Bool}) -> {Nat.is_le(M.Proto.fold(M.Blks.app(out, ys), 0n), mp) == True{} : Bool}:
  %Equal.sym(Nat, M.Proto.fold(M.Blks.app(out, ys), 0n), M.Proto.fold(ys, M.Proto.fold(out, 0n)), proto_app(out, ys, 0n)) : {Nat.is_le(_, mp) == True{} : Bool}
  gt_false_le(M.Proto.fold(ys, M.Proto.fold(out, 0n)), mp, hgt)

def plasma_commit(+mpl: Nat, +out: +List<M.Blk>, +ys: +List<M.Blk>, +hle: {Nat.is_le(M.Plasma.fold(ys, M.Plasma.fold(out, 0n)), mpl) == True{} : Bool}) -> {Nat.is_le(M.Plasma.fold(M.Blks.app(out, ys), 0n), mpl) == True{} : Bool}:
  %Equal.sym(Nat, M.Plasma.fold(M.Blks.app(out, ys), 0n), M.Plasma.fold(ys, M.Plasma.fold(out, 0n)), plasma_app(out, ys, 0n)) : {Nat.is_le(_, mpl) == True{} : Bool}
  hle

def ccount_commit(+mc: Nat, +out: +List<M.Blk>, +ys: +List<M.Blk>, +hle: {Nat.is_le(M.CCount.fold(ys, M.CCount.fold(out, 0n)), mc) == True{} : Bool}) -> {Nat.is_le(M.CCount.fold(M.Blks.app(out, ys), 0n), mc) == True{} : Bool}:
  %Equal.sym(Nat, M.CCount.fold(M.Blks.app(out, ys), 0n), M.CCount.fold(ys, M.CCount.fold(out, 0n)), ccount_app(out, ys, 0n)) : {Nat.is_le(_, mc) == True{} : Bool}
  hle

def plasma_le_contract(+mpl: Nat, +ys: +List<M.Blk>, +pl: Nat, +hall: {All.contract(ys) == True{} : Bool}, +hpl: {Nat.is_le(pl, mpl) == True{} : Bool}) -> {Nat.is_le(M.Plasma.fold(ys, pl), mpl) == True{} : Bool}:
  %Equal.sym(Nat, M.Plasma.fold(ys, pl), pl, plasma_contract(ys, pl, hall)) : {Nat.is_le(_, mpl) == True{} : Bool}
  hpl

def ccount_le_contract(+mc: Nat, +ys: +List<M.Blk>, +cc: Nat, +hall: {All.contract(ys) == True{} : Bool}, +hgt: {Nat.is_gt(Nat.add(M.Blks.len(ys), cc), mc) == False{} : Bool}) -> {Nat.is_le(M.CCount.fold(ys, cc), mc) == True{} : Bool}:
  %Equal.sym(Nat, M.CCount.fold(ys, cc), Nat.add(M.Blks.len(ys), cc), ccount_contract(ys, cc, hall)) : {Nat.is_le(_, mc) == True{} : Bool}
  gt_false_le(Nat.add(M.Blks.len(ys), cc), mc, hgt)

def price_user(+bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +hp: {bpok == True{} : Bool}) -> {L.Price.all_ok(Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}) == True{} : Bool}:
  %Equal.sym(Bool, bpok, True{}, hp) : {Bool.and(_, True{}) == True{} : Bool}
  {==}

# =============================================================================
# S2 Invariant A: RLP wire budget (Law 3)
# =============================================================================

def InvW(+start: Nat, +mw: Nat, +st: M.St) -> Bool:
  Nat.is_le(M.Wire.fold(M.St.out(st), start), mw)

def w_flush(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +ok: Bool, +hok: {M.Contract.admit(M.Cfg{start, mw, mp, mpl, mc}, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})) == ok : Bool}, +h: {Nat.is_le(M.Wire.fold(out, start), mw) == True{} : Bool}) -> {InvW(start, mw, M.Sel.flush(ok, out, batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, skipped)) == True{} : Bool}:
  match ok:
    case True{}:
      wire_commit(start, mw, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), cdec_wire(Nat.is_gt(Nat.add(M.Blks.len(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), M.CCount.fold(out, 0n)), mc), M.Blks.all_enc(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), Nat.is_gt(M.Wire.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Wire.fold(out, start)), mw), Nat.is_gt(M.Proto.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Proto.fold(out, 0n)), mp), hok))
    case False{}:
      h

def w_user(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +ok: Bool, +hok: {M.User.admit(M.Cfg{start, mw, mp, mpl, mc}, out, M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}) == ok : Bool}, +h: {Nat.is_le(M.Wire.fold(out, start), mw) == True{} : Bool}) -> {InvW(start, mw, M.Sel.user(ok, out, batch, skipped, M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc})) == True{} : Bool}:
  match ok:
    case True{}:
      wire_commit(start, mw, out, Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}, udec_wire(Nat.is_gt(Nat.add(M.Plasma.fold(out, 0n), bbp), mpl), bpok, Nat.is_gt(Nat.add(Nat.add(M.Wire.fold(out, start), blw), be), mw), benc, Nat.is_gt(Nat.add(M.Wire.fold(out, start), Nat.add(bw, be)), mw), Nat.is_gt(Nat.add(M.Proto.fold(out, 0n), bpr), mp), hok))
    case False{}:
      h

def w_kind(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +bc: Bool, +bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +h: {Nat.is_le(M.Wire.fold(out, start), mw) == True{} : Bool}) -> {InvW(start, mw, M.Sel.step.kind(bc, M.Cfg{start, mw, mp, mpl, mc}, out, batch, skipped, M.Blk{ba, bh, bhs, bc, bs, bv, bbp, bpok, blw, bw, be, bpr, benc})) == True{} : Bool}:
  match bc:
    case True{}:
      match bs:
        case True{}:
          h
        case False{}:
          w_flush(start, mw, mp, mpl, mc, out, batch, skipped, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, M.Contract.admit(M.Cfg{start, mw, mp, mpl, mc}, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), {==}, h)
    case False{}:
      w_user(start, mw, mp, mpl, mc, out, batch, skipped, bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, M.User.admit(M.Cfg{start, mw, mp, mpl, mc}, out, M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}), {==}, h)

def w_skip(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +bc: Bool, +bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +sk: Bool, +h: {Nat.is_le(M.Wire.fold(out, start), mw) == True{} : Bool}) -> {InvW(start, mw, M.Sel.step.skip(sk, M.Cfg{start, mw, mp, mpl, mc}, out, batch, skipped, M.Blk{ba, bh, bhs, bc, bs, bv, bbp, bpok, blw, bw, be, bpr, benc})) == True{} : Bool}:
  match sk:
    case True{}:
      h
    case False{}:
      w_kind(start, mw, mp, mpl, mc, out, batch, skipped, bc, bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, h)

def w_step(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +st: M.St, +b: M.Blk, +h: {InvW(start, mw, st) == True{} : Bool}) -> {InvW(start, mw, M.Sel.step(M.Cfg{start, mw, mp, mpl, mc}, st, b)) == True{} : Bool}:
  match st b:
    case M.St{out, batch, skipped} M.Blk{ba, bh, bhs, bc, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}:
      w_skip(start, mw, mp, mpl, mc, out, batch, skipped, bc, bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, M.Addrs.mem(ba, skipped), h)

def w_go(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +xs: +List<M.Blk>, +st: M.St, +h: {InvW(start, mw, st) == True{} : Bool}) -> {InvW(start, mw, M.Sel.go(xs, M.Cfg{start, mw, mp, mpl, mc}, st)) == True{} : Bool}:
  match xs:
    case Nil{}:
      h
    case Con{b, t}:
      w_go(start, mw, mp, mpl, mc, t, M.Sel.step(M.Cfg{start, mw, mp, mpl, mc}, st, b), w_step(start, mw, mp, mpl, mc, st, b, h))

def L.selector_wire_budget_never_exceeded(start, mw, mp, mpl, mc, xs, fits):
  w_go(start, mw, mp, mpl, mc, xs, M.St{Nil{}, Nil{}, Nil{}}, fits)

# =============================================================================
# S2 Invariant B: protobuf, base plasma, contract count, price floor,
# no dangling ContractSend, pending batch shape (Laws 4-8)
# =============================================================================

def St.batch(+st: M.St) -> +List<M.Blk>:
  match st:
    case M.St{_, b, _}:
      b

def St.skipped(+st: M.St) -> +List<Nat>:
  match st:
    case M.St{_, _, s}:
      s

def InvT(+mp: Nat, +mpl: Nat, +mc: Nat, +st: M.St) -> Type:
  {Nat.is_le(M.Proto.fold(M.St.out(st), 0n), mp) == True{} : Bool} & ({Nat.is_le(M.Plasma.fold(M.St.out(st), 0n), mpl) == True{} : Bool} & ({Nat.is_le(M.CCount.fold(M.St.out(st), 0n), mc) == True{} : Bool} & ({L.Price.all_ok(M.St.out(st)) == True{} : Bool} & ({L.Dangle.go(M.St.out(st), False{}) == True{} : Bool} & {Batch.ok(St.batch(st)) == True{} : Bool}))))

def i_flush(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +ok: Bool, +hok: {M.Contract.admit(M.Cfg{start, mw, mp, mpl, mc}, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})) == ok : Bool}, +h1: {Nat.is_le(M.Proto.fold(out, 0n), mp) == True{} : Bool}, +h2: {Nat.is_le(M.Plasma.fold(out, 0n), mpl) == True{} : Bool}, +h3: {Nat.is_le(M.CCount.fold(out, 0n), mc) == True{} : Bool}, +h4: {L.Price.all_ok(out) == True{} : Bool}, +h5: {L.Dangle.go(out, False{}) == True{} : Bool}, +h6: {Batch.ok(batch) == True{} : Bool}) -> InvT(mp, mpl, mc, M.Sel.flush(ok, out, batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, skipped)):
  match ok:
    case True{}:
      (proto_commit(mp, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), cdec_proto(Nat.is_gt(Nat.add(M.Blks.len(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), M.CCount.fold(out, 0n)), mc), M.Blks.all_enc(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), Nat.is_gt(M.Wire.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Wire.fold(out, start)), mw), Nat.is_gt(M.Proto.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Proto.fold(out, 0n)), mp), hok)), (plasma_commit(mpl, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), plasma_le_contract(mpl, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Plasma.fold(out, 0n), batch_contract(batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, h6, {==}), h2)), (ccount_commit(mc, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), ccount_le_contract(mc, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.CCount.fold(out, 0n), batch_contract(batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, h6, {==}), cdec_cnt(Nat.is_gt(Nat.add(M.Blks.len(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), M.CCount.fold(out, 0n)), mc), M.Blks.all_enc(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), Nat.is_gt(M.Wire.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Wire.fold(out, start)), mw), Nat.is_gt(M.Proto.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Proto.fold(out, 0n)), mp), hok))), (price_app(out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), h4, price_contract(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), batch_contract(batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, h6, {==}))), (Equal.trans(Bool, L.Dangle.go(M.Blks.app(out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), False{}), L.Dangle.go(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), False{}), True{}, dangle_app(out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), False{}, h5), dangle_batch(batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, False{}, h6, {==})), {==})))))
    case False{}:
      (h1, (h2, (h3, (h4, (h5, {==})))))

def i_user(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +ok: Bool, +hok: {M.User.admit(M.Cfg{start, mw, mp, mpl, mc}, out, M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}) == ok : Bool}, +h1: {Nat.is_le(M.Proto.fold(out, 0n), mp) == True{} : Bool}, +h2: {Nat.is_le(M.Plasma.fold(out, 0n), mpl) == True{} : Bool}, +h3: {Nat.is_le(M.CCount.fold(out, 0n), mc) == True{} : Bool}, +h4: {L.Price.all_ok(out) == True{} : Bool}, +h5: {L.Dangle.go(out, False{}) == True{} : Bool}, +h6: {Batch.ok(batch) == True{} : Bool}) -> InvT(mp, mpl, mc, M.Sel.user(ok, out, batch, skipped, M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc})):
  match ok:
    case True{}:
      (proto_commit(mp, out, Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}, udec_proto(Nat.is_gt(Nat.add(M.Plasma.fold(out, 0n), bbp), mpl), bpok, Nat.is_gt(Nat.add(Nat.add(M.Wire.fold(out, start), blw), be), mw), benc, Nat.is_gt(Nat.add(M.Wire.fold(out, start), Nat.add(bw, be)), mw), Nat.is_gt(Nat.add(M.Proto.fold(out, 0n), bpr), mp), hok)), (plasma_commit(mpl, out, Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}, gt_false_le(Nat.add(M.Plasma.fold(out, 0n), bbp), mpl, udec_plasma(Nat.is_gt(Nat.add(M.Plasma.fold(out, 0n), bbp), mpl), bpok, Nat.is_gt(Nat.add(Nat.add(M.Wire.fold(out, start), blw), be), mw), benc, Nat.is_gt(Nat.add(M.Wire.fold(out, start), Nat.add(bw, be)), mw), Nat.is_gt(Nat.add(M.Proto.fold(out, 0n), bpr), mp), hok))), (ccount_commit(mc, out, Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}, h3), (price_app(out, Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}, h4, price_user(bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, udec_price(Nat.is_gt(Nat.add(M.Plasma.fold(out, 0n), bbp), mpl), bpok, Nat.is_gt(Nat.add(Nat.add(M.Wire.fold(out, start), blw), be), mw), benc, Nat.is_gt(Nat.add(M.Wire.fold(out, start), Nat.add(bw, be)), mw), Nat.is_gt(Nat.add(M.Proto.fold(out, 0n), bpr), mp), hok))), (Equal.trans(Bool, L.Dangle.go(M.Blks.app(out, Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), False{}), L.Dangle.go(Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}, False{}), True{}, dangle_app(out, Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}, False{}, h5), {==}), h6)))))
    case False{}:
      (h1, (h2, (h3, (h4, (h5, h6)))))

def i_kind(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +bc: Bool, +bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +h1: {Nat.is_le(M.Proto.fold(out, 0n), mp) == True{} : Bool}, +h2: {Nat.is_le(M.Plasma.fold(out, 0n), mpl) == True{} : Bool}, +h3: {Nat.is_le(M.CCount.fold(out, 0n), mc) == True{} : Bool}, +h4: {L.Price.all_ok(out) == True{} : Bool}, +h5: {L.Dangle.go(out, False{}) == True{} : Bool}, +h6: {Batch.ok(batch) == True{} : Bool}) -> InvT(mp, mpl, mc, M.Sel.step.kind(bc, M.Cfg{start, mw, mp, mpl, mc}, out, batch, skipped, M.Blk{ba, bh, bhs, bc, bs, bv, bbp, bpok, blw, bw, be, bpr, benc})):
  match bc:
    case True{}:
      match bs:
        case True{}:
          (h1, (h2, (h3, (h4, (h5, batch_snoc(batch, M.Blk{ba, bh, bhs, True{}, True{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, h6, {==}))))))
        case False{}:
          i_flush(start, mw, mp, mpl, mc, out, batch, skipped, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, M.Contract.admit(M.Cfg{start, mw, mp, mpl, mc}, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), {==}, h1, h2, h3, h4, h5, h6)
    case False{}:
      i_user(start, mw, mp, mpl, mc, out, batch, skipped, bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, M.User.admit(M.Cfg{start, mw, mp, mpl, mc}, out, M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}), {==}, h1, h2, h3, h4, h5, h6)

def i_skip(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +bc: Bool, +bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +sk: Bool, +h1: {Nat.is_le(M.Proto.fold(out, 0n), mp) == True{} : Bool}, +h2: {Nat.is_le(M.Plasma.fold(out, 0n), mpl) == True{} : Bool}, +h3: {Nat.is_le(M.CCount.fold(out, 0n), mc) == True{} : Bool}, +h4: {L.Price.all_ok(out) == True{} : Bool}, +h5: {L.Dangle.go(out, False{}) == True{} : Bool}, +h6: {Batch.ok(batch) == True{} : Bool}) -> InvT(mp, mpl, mc, M.Sel.step.skip(sk, M.Cfg{start, mw, mp, mpl, mc}, out, batch, skipped, M.Blk{ba, bh, bhs, bc, bs, bv, bbp, bpok, blw, bw, be, bpr, benc})):
  match sk:
    case True{}:
      (h1, (h2, (h3, (h4, (h5, h6)))))
    case False{}:
      i_kind(start, mw, mp, mpl, mc, out, batch, skipped, bc, bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, h1, h2, h3, h4, h5, h6)

def i_step(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +st: M.St, +b: M.Blk, h: InvT(mp, mpl, mc, st)) -> InvT(mp, mpl, mc, M.Sel.step(M.Cfg{start, mw, mp, mpl, mc}, st, b)):
  match st b:
    case M.St{out, batch, skipped} M.Blk{ba, bh, bhs, bc, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}:
      match h:
        case (h1, (h2, (h3, (h4, (h5, h6))))):
          i_skip(start, mw, mp, mpl, mc, out, batch, skipped, bc, bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, M.Addrs.mem(ba, skipped), h1, h2, h3, h4, h5, h6)

def i_go(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +xs: +List<M.Blk>, +st: M.St, h: InvT(mp, mpl, mc, st)) -> InvT(mp, mpl, mc, M.Sel.go(xs, M.Cfg{start, mw, mp, mpl, mc}, st)):
  match xs:
    case Nil{}:
      h
    case Con{b, t}:
      i_go(start, mw, mp, mpl, mc, t, M.Sel.step(M.Cfg{start, mw, mp, mpl, mc}, st, b), i_step(start, mw, mp, mpl, mc, st, b, h))

def i_final(+start: Nat, +mw: Nat, +mp: Nat, +mpl: Nat, +mc: Nat, +xs: +List<M.Blk>) -> InvT(mp, mpl, mc, M.Sel.go(xs, M.Cfg{start, mw, mp, mpl, mc}, M.St{Nil{}, Nil{}, Nil{}})):
  i_go(start, mw, mp, mpl, mc, xs, M.St{Nil{}, Nil{}, Nil{}}, (nat_le_zero(mp), (nat_le_zero(mpl), (nat_le_zero(mc), ({==}, ({==}, {==}))))))

def i_get1(+mp: Nat, +mpl: Nat, +mc: Nat, +st: M.St, h: InvT(mp, mpl, mc, st)) -> {Nat.is_le(M.Proto.fold(M.St.out(st), 0n), mp) == True{} : Bool}:
  match h:
    case (h1, _):
      h1

def i_get2(+mp: Nat, +mpl: Nat, +mc: Nat, +st: M.St, h: InvT(mp, mpl, mc, st)) -> {Nat.is_le(M.Plasma.fold(M.St.out(st), 0n), mpl) == True{} : Bool}:
  match h:
    case (_, (h2, _)):
      h2

def i_get3(+mp: Nat, +mpl: Nat, +mc: Nat, +st: M.St, h: InvT(mp, mpl, mc, st)) -> {Nat.is_le(M.CCount.fold(M.St.out(st), 0n), mc) == True{} : Bool}:
  match h:
    case (_, (_, (h3, _))):
      h3

def i_get4(+mp: Nat, +mpl: Nat, +mc: Nat, +st: M.St, h: InvT(mp, mpl, mc, st)) -> {L.Price.all_ok(M.St.out(st)) == True{} : Bool}:
  match h:
    case (_, (_, (_, (h4, _)))):
      h4

def i_get5(+mp: Nat, +mpl: Nat, +mc: Nat, +st: M.St, h: InvT(mp, mpl, mc, st)) -> {L.Dangle.go(M.St.out(st), False{}) == True{} : Bool}:
  match h:
    case (_, (_, (_, (_, (h5, _))))):
      h5

def L.selector_proto_budget_never_exceeded(start, mw, mp, mpl, mc, xs):
  i_get1(mp, mpl, mc, M.Sel.go(xs, M.Cfg{start, mw, mp, mpl, mc}, M.St{Nil{}, Nil{}, Nil{}}), i_final(start, mw, mp, mpl, mc, xs))

def L.selector_base_plasma_budget_never_exceeded(start, mw, mp, mpl, mc, xs):
  i_get2(mp, mpl, mc, M.Sel.go(xs, M.Cfg{start, mw, mp, mpl, mc}, M.St{Nil{}, Nil{}, Nil{}}), i_final(start, mw, mp, mpl, mc, xs))

def L.selector_contract_block_budget_never_exceeded(start, mw, mp, mpl, mc, xs):
  i_get3(mp, mpl, mc, M.Sel.go(xs, M.Cfg{start, mw, mp, mpl, mc}, M.St{Nil{}, Nil{}, Nil{}}), i_final(start, mw, mp, mpl, mc, xs))

def L.selector_commits_only_valid_price_blocks(start, mw, mp, mpl, mc, xs):
  i_get4(mp, mpl, mc, M.Sel.go(xs, M.Cfg{start, mw, mp, mpl, mc}, M.St{Nil{}, Nil{}, Nil{}}), i_final(start, mw, mp, mpl, mc, xs))

def L.selector_never_commits_dangling_contract_send(start, mw, mp, mpl, mc, xs):
  i_get5(mp, mpl, mc, M.Sel.go(xs, M.Cfg{start, mw, mp, mpl, mc}, M.St{Nil{}, Nil{}, Nil{}}), i_final(start, mw, mp, mpl, mc, xs))

# =============================================================================
# S3 Address-Set Lemmas
# =============================================================================

def neq_of_mem(+a: Nat, +x: Nat, +s: +List<Nat>, +e: Bool, +he: {Nat.is_eq(a, x) == e : Bool}, +h1: {M.Addrs.mem(a, s) == False{} : Bool}, +h2: {M.Addrs.mem(x, s) == True{} : Bool}) -> {Nat.is_eq(a, x) == False{} : Bool}:
  match e:
    case True{}:
      bool_absurd({Nat.is_eq(a, x) == False{} : Bool}, Equal.trans(Bool, False{}, M.Addrs.mem(x, s), True{}, Equal.trans(Bool, False{}, M.Addrs.mem(a, s), M.Addrs.mem(x, s), Equal.sym(Bool, M.Addrs.mem(a, s), False{}, h1), Equal.cong(Nat, Bool, y => M.Addrs.mem(y, s), a, x, nat_is_eq_true(a, x, he))), h2))
    case False{}:
      he

def none_app(+x: Nat, +xs: +List<M.Blk>, +ys: +List<M.Blk>, +h1: {L.Addr.none(x, xs) == True{} : Bool}, +h2: {L.Addr.none(x, ys) == True{} : Bool}) -> {L.Addr.none(x, M.Blks.app(xs, ys)) == True{} : Bool}:
  match xs:
    case Nil{}:
      h2
    case Con{b, t}:
      %Equal.sym(Bool, Nat.is_eq(M.Blk.addr(b), x), False{}, and_not_l(Nat.is_eq(M.Blk.addr(b), x), L.Addr.none(x, t), h1)) : {Bool.and(Bool.not(_), L.Addr.none(x, M.Blks.app(t, ys))) == True{} : Bool}
      none_app(x, t, ys, and_not_r(Nat.is_eq(M.Blk.addr(b), x), L.Addr.none(x, t), h1), h2)

def none_single(+x: Nat, +b: M.Blk, +hne: {Nat.is_eq(M.Blk.addr(b), x) == False{} : Bool}) -> {L.Addr.none(x, Con{b, Nil{}}) == True{} : Bool}:
  %Equal.sym(Bool, Nat.is_eq(M.Blk.addr(b), x), False{}, hne) : {Bool.and(Bool.not(_), True{}) == True{} : Bool}
  {==}

def none_snoc(+x: Nat, +batch: +List<M.Blk>, +b: M.Blk, +hb: {L.Addr.none(x, batch) == True{} : Bool}, +hne: {Nat.is_eq(M.Blk.addr(b), x) == False{} : Bool}) -> {L.Addr.none(x, M.Blks.app(batch, Con{b, Nil{}})) == True{} : Bool}:
  none_app(x, batch, Con{b, Nil{}}, hb, none_single(x, b, hne))

def count_none(+x: Nat, +ys: +List<M.Blk>, +h: {L.Addr.none(x, ys) == True{} : Bool}) -> {L.Addr.count(x, ys) == 0n : Nat}:
  match ys:
    case Nil{}:
      {==}
    case Con{b, t}:
      %Equal.sym(Bool, Nat.is_eq(M.Blk.addr(b), x), False{}, and_not_l(Nat.is_eq(M.Blk.addr(b), x), L.Addr.none(x, t), h)) : {L.Addr.count.go(_, L.Addr.count(x, t)) == 0n : Nat}
      count_none(x, t, and_not_r(Nat.is_eq(M.Blk.addr(b), x), L.Addr.none(x, t), h))

def count_app_none(+x: Nat, +xs: +List<M.Blk>, +ys: +List<M.Blk>, +h: {L.Addr.none(x, ys) == True{} : Bool}) -> {L.Addr.count(x, M.Blks.app(xs, ys)) == L.Addr.count(x, xs) : Nat}:
  match xs:
    case Nil{}:
      count_none(x, ys, h)
    case Con{b, t}:
      %count_app_none(x, t, ys, h) : {L.Addr.count.go(Nat.is_eq(M.Blk.addr(b), x), L.Addr.count(x, M.Blks.app(t, ys))) == L.Addr.count.go(Nat.is_eq(M.Blk.addr(b), x), _) : Nat}
      {==}

def count_commit(+x: Nat, +k: Nat, +out: +List<M.Blk>, +ys: +List<M.Blk>, +hn: {L.Addr.none(x, ys) == True{} : Bool}, +hk: {Nat.is_eq(L.Addr.count(x, out), k) == True{} : Bool}) -> {Nat.is_eq(L.Addr.count(x, M.Blks.app(out, ys)), k) == True{} : Bool}:
  %Equal.sym(Nat, L.Addr.count(x, M.Blks.app(out, ys)), L.Addr.count(x, out), count_app_none(x, out, ys, hn)) : {Nat.is_eq(_, k) == True{} : Bool}
  hk

def mark_mono(+xs: +List<M.Blk>, +s: +List<Nat>, +x: Nat, +h: {M.Addrs.mem(x, s) == True{} : Bool}) -> {M.Addrs.mem(x, M.Addrs.mark(xs, s)) == True{} : Bool}:
  match xs:
    case Nil{}:
      h
    case Con{b, t}:
      mark_mono(t, Con{M.Blk.addr(b), s}, x, or_true_r(Nat.is_eq(M.Blk.addr(b), x), M.Addrs.mem(x, s), h))

def mem_head(+y: Nat, +s: +List<Nat>) -> {M.Addrs.mem(y, Con{y, s}) == True{} : Bool}:
  %Equal.sym(Bool, Nat.is_eq(y, y), True{}, nat_eq_refl(y)) : {Bool.or(_, M.Addrs.mem(y, s)) == True{} : Bool}
  {==}

def all_marked_mark(+xs: +List<M.Blk>, +s: +List<Nat>) -> {L.Blks.all_marked(xs, M.Addrs.mark(xs, s)) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{b, t}:
      and_intro(M.Addrs.mem(M.Blk.addr(b), M.Addrs.mark(t, Con{M.Blk.addr(b), s})), L.Blks.all_marked(t, M.Addrs.mark(t, Con{M.Blk.addr(b), s})), mark_mono(t, Con{M.Blk.addr(b), s}, M.Blk.addr(b), mem_head(M.Blk.addr(b), s)), all_marked_mark(t, Con{M.Blk.addr(b), s}))

# =============================================================================
# S3 Proofs (Laws 9-10): Whole-Batch Drops
# =============================================================================

def L.selector_contract_batch_over_count_cap_dropped_whole_and_poisoned(start, mw, mp, mpl, mc, out, batch, skipped, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, fresh, over):
  %Equal.sym(Bool, M.Addrs.mem(ba, skipped), False{}, fresh) : {(M.Sel.step.skip(_, M.Cfg{start, mw, mp, mpl, mc}, out, batch, skipped, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}), L.Blks.all_marked(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped))) == (M.St{out, Nil{}, M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)}, True{}) : M.St & Bool}
  %Equal.sym(Bool, Nat.is_gt(Nat.add(M.Blks.len(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), M.CCount.fold(out, 0n)), mc), True{}, over) : {(M.Sel.flush(M.Contract.decide(_, M.Blks.all_enc(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), Nat.is_gt(M.Wire.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Wire.fold(out, start)), mw), Nat.is_gt(M.Proto.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Proto.fold(out, 0n)), mp)), out, batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, skipped), L.Blks.all_marked(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped))) == (M.St{out, Nil{}, M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)}, True{}) : M.St & Bool}
  %Equal.sym(Bool, L.Blks.all_marked(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)), True{}, all_marked_mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)) : {(M.St{out, Nil{}, M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)}, _) == (M.St{out, Nil{}, M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)}, True{}) : M.St & Bool}
  {==}

def L.selector_contract_batch_over_byte_budget_dropped_whole_and_poisoned(start, mw, mp, mpl, mc, out, batch, skipped, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, fresh, over):
  %Equal.sym(Bool, M.Addrs.mem(ba, skipped), False{}, fresh) : {(M.Sel.step.skip(_, M.Cfg{start, mw, mp, mpl, mc}, out, batch, skipped, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}), L.Blks.all_marked(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped))) == (M.St{out, Nil{}, M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)}, True{}) : M.St & Bool}
  %Equal.sym(Bool, M.Contract.decide(Nat.is_gt(Nat.add(M.Blks.len(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), M.CCount.fold(out, 0n)), mc), M.Blks.all_enc(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), Nat.is_gt(M.Wire.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Wire.fold(out, start)), mw), Nat.is_gt(M.Proto.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Proto.fold(out, 0n)), mp)), False{}, cdec_false(Nat.is_gt(Nat.add(M.Blks.len(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), M.CCount.fold(out, 0n)), mc), M.Blks.all_enc(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), Nat.is_gt(M.Wire.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Wire.fold(out, start)), mw), Nat.is_gt(M.Proto.fold(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Proto.fold(out, 0n)), mp), over)) : {(M.Sel.flush(_, out, batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, skipped), L.Blks.all_marked(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped))) == (M.St{out, Nil{}, M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)}, True{}) : M.St & Bool}
  %Equal.sym(Bool, L.Blks.all_marked(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)), True{}, all_marked_mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)) : {(M.St{out, Nil{}, M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)}, _) == (M.St{out, Nil{}, M.Addrs.mark(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped)}, True{}) : M.St & Bool}
  {==}

# =============================================================================
# S3 Invariant C: skippedAddresses contiguity (Law 11)
# =============================================================================

def QT(+x: Nat, +k: Nat, +st: M.St) -> Type:
  {M.Addrs.mem(x, St.skipped(st)) == True{} : Bool} & ({L.Addr.none(x, St.batch(st)) == True{} : Bool} & {Nat.is_eq(L.Addr.count(x, M.St.out(st)), k) == True{} : Bool})

def q_flush(+x: Nat, +k: Nat, +cfg: M.Cfg, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +ok: Bool, +hx: {M.Addrs.mem(x, skipped) == True{} : Bool}, +hb: {L.Addr.none(x, batch) == True{} : Bool}, +hk: {Nat.is_eq(L.Addr.count(x, out), k) == True{} : Bool}, +hne: {Nat.is_eq(ba, x) == False{} : Bool}) -> QT(x, k, M.Sel.flush(ok, out, batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, skipped)):
  match ok:
    case True{}:
      (hx, ({==}, count_commit(x, k, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), none_snoc(x, batch, M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, hb, hne), hk)))
    case False{}:
      (mark_mono(M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}), skipped, x, hx), ({==}, hk))

def q_user(+x: Nat, +k: Nat, +cfg: M.Cfg, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +ok: Bool, +hx: {M.Addrs.mem(x, skipped) == True{} : Bool}, +hb: {L.Addr.none(x, batch) == True{} : Bool}, +hk: {Nat.is_eq(L.Addr.count(x, out), k) == True{} : Bool}, +hne: {Nat.is_eq(ba, x) == False{} : Bool}) -> QT(x, k, M.Sel.user(ok, out, batch, skipped, M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc})):
  match ok:
    case True{}:
      (hx, (hb, count_commit(x, k, out, Con{M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}}, none_single(x, M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}, hne), hk)))
    case False{}:
      (or_true_r(Nat.is_eq(ba, x), M.Addrs.mem(x, skipped), hx), (hb, hk))

def q_kind(+x: Nat, +k: Nat, +cfg: M.Cfg, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +bc: Bool, +bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +hx: {M.Addrs.mem(x, skipped) == True{} : Bool}, +hb: {L.Addr.none(x, batch) == True{} : Bool}, +hk: {Nat.is_eq(L.Addr.count(x, out), k) == True{} : Bool}, +hne: {Nat.is_eq(ba, x) == False{} : Bool}) -> QT(x, k, M.Sel.step.kind(bc, cfg, out, batch, skipped, M.Blk{ba, bh, bhs, bc, bs, bv, bbp, bpok, blw, bw, be, bpr, benc})):
  match bc:
    case True{}:
      match bs:
        case True{}:
          (hx, (none_snoc(x, batch, M.Blk{ba, bh, bhs, True{}, True{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, hb, hne), hk))
        case False{}:
          q_flush(x, k, cfg, out, batch, skipped, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, M.Contract.admit(cfg, out, M.Blks.app(batch, Con{M.Blk{ba, bh, bhs, True{}, False{}, bv, bbp, bpok, blw, bw, be, bpr, benc}, Nil{}})), hx, hb, hk, hne)
    case False{}:
      q_user(x, k, cfg, out, batch, skipped, bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, M.User.admit(cfg, out, M.Blk{ba, bh, bhs, False{}, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}), hx, hb, hk, hne)

def q_skip(+x: Nat, +k: Nat, +cfg: M.Cfg, +out: +List<M.Blk>, +batch: +List<M.Blk>, +skipped: +List<Nat>, +bc: Bool, +bs: Bool, +ba: Nat, +bh: Nat, +bhs: Nat, +bv: Nat, +bbp: Nat, +bpok: Bool, +blw: Nat, +bw: Nat, +be: Nat, +bpr: Nat, +benc: Bool, +sk: Bool, +hsk: {M.Addrs.mem(ba, skipped) == sk : Bool}, +hx: {M.Addrs.mem(x, skipped) == True{} : Bool}, +hb: {L.Addr.none(x, batch) == True{} : Bool}, +hk: {Nat.is_eq(L.Addr.count(x, out), k) == True{} : Bool}) -> QT(x, k, M.Sel.step.skip(sk, cfg, out, batch, skipped, M.Blk{ba, bh, bhs, bc, bs, bv, bbp, bpok, blw, bw, be, bpr, benc})):
  match sk:
    case True{}:
      (hx, (hb, hk))
    case False{}:
      q_kind(x, k, cfg, out, batch, skipped, bc, bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, hx, hb, hk, neq_of_mem(ba, x, skipped, Nat.is_eq(ba, x), {==}, hsk, hx))

def q_step(+x: Nat, +k: Nat, +cfg: M.Cfg, +st: M.St, +b: M.Blk, h: QT(x, k, st)) -> QT(x, k, M.Sel.step(cfg, st, b)):
  match st b:
    case M.St{out, batch, skipped} M.Blk{ba, bh, bhs, bc, bs, bv, bbp, bpok, blw, bw, be, bpr, benc}:
      match h:
        case (hx, (hb, hk)):
          q_skip(x, k, cfg, out, batch, skipped, bc, bs, ba, bh, bhs, bv, bbp, bpok, blw, bw, be, bpr, benc, M.Addrs.mem(ba, skipped), {==}, hx, hb, hk)

def q_go(+x: Nat, +k: Nat, +cfg: M.Cfg, +xs: +List<M.Blk>, +st: M.St, h: QT(x, k, st)) -> QT(x, k, M.Sel.go(xs, cfg, st)):
  match xs:
    case Nil{}:
      h
    case Con{b, t}:
      q_go(x, k, cfg, t, M.Sel.step(cfg, st, b), q_step(x, k, cfg, st, b, h))

def q_get3(+x: Nat, +k: Nat, +st: M.St, h: QT(x, k, st)) -> {Nat.is_eq(L.Addr.count(x, M.St.out(st)), k) == True{} : Bool}:
  match h:
    case (_, (_, hk)):
      hk

def L.selector_skipped_address_never_commits_again(x, xs, cfg, out, batch, skipped, hx, hb):
  q_get3(x, L.Addr.count(x, out), M.Sel.go(xs, cfg, M.St{out, batch, skipped}), q_go(x, L.Addr.count(x, out), cfg, xs, M.St{out, batch, skipped}, (hx, (hb, nat_eq_refl(L.Addr.count(x, out))))))

# =============================================================================
# S3 Proof (Law 12): any skip reason poisons only its own address
# =============================================================================

def L.selector_any_skip_poisons_only_its_address(ha1, ha2, hb1, hb2, hc1, hc2, hc3):
  {==}

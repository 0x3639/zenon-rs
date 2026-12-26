import Base
import ./selector_rpc.bend as M

# Concrete witnesses for all 10 selector_rpc mutants in test/bend/mutants.py.
# Self-contained (imports only Base and ./selector_rpc.bend).
# Every witness evaluates to True on the verified model and False on its mutant.

def hashes(+xs: +List<M.Blk>) -> +List<Nat>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{b, t}:
      Con{M.Blk.hash(b), hashes(t)}

def nats_eq(+a: +List<Nat>, +b: +List<Nat>) -> Bool:
  match a b:
    case Nil{} Nil{}:
      True{}
    case Con{x, xt} Con{y, yt}:
      Bool.and(Nat.is_eq(x, y), nats_eq(xt, yt))
    case _ _:
      False{}

def code_eq(+a: M.RpcCode, +b: M.RpcCode) -> Bool:
  match a b:
    case M.CodeResponseTooLarge{} M.CodeResponseTooLarge{}:
      True{}
    case M.CodeInvalidRequest{} M.CodeInvalidRequest{}:
      True{}
    case _ _:
      False{}

def ans_eq(+a: M.RpcAns, +b: M.RpcAns) -> Bool:
  match a b:
    case M.AOk{i} M.AOk{j}:
      Nat.is_eq(i, j)
    case M.AErr{i, c} M.AErr{j, d}:
      Bool.and(Nat.is_eq(i, j), code_eq(c, d))
    case M.ANull{c} M.ANull{d}:
      code_eq(c, d)
    case _ _:
      False{}

def answers_eq(+a: +List<M.RpcAns>, +b: +List<M.RpcAns>) -> Bool:
  match a b:
    case Nil{} Nil{}:
      True{}
    case Con{x, xt} Con{y, yt}:
      Bool.and(ans_eq(x, y), answers_eq(xt, yt))
    case _ _:
      False{}

def is_reject_too_large(+o: M.RpcOut) -> Bool:
  match o:
    case M.RpcRejectTooLarge{}:
      True{}
    case _:
      False{}

def is_reply_n(+o: M.RpcOut, +n: Nat) -> Bool:
  match o:
    case M.RpcReply{M.ExecOut{a, k}}:
      Bool.and(Nat.is_eq(M.Ans.len(a), n), Nat.is_eq(k, n))
    case _:
      False{}

# A user block: addr, hash, value, base, price_ok, wire, proto, enc_ok
# (height 1, lower bound 0, content entry 1).
def ub(+a: Nat, +hs: Nat, +v: Nat, +bp: Nat, +pok: Bool, +w: Nat, +p: Nat, +enc: Bool) -> M.Blk:
  M.Blk{a, 1n, hs, False{}, False{}, v, bp, pok, 0n, w, 1n, p, enc}

# A contract (embedded-address) block: addr, height, hash, is ContractSend.
def cb(+a: Nat, +h: Nat, +hs: Nat, +s: Bool) -> M.Blk:
  M.Blk{a, h, hs, True{}, s, 0n, 0n, True{}, 0n, 1n, 1n, 1n, True{}}

def cfg0() -> M.Cfg:
  M.Cfg{0n, 100n, 100n, 100n, 10n}

def cfg_one_contract() -> M.Cfg:
  M.Cfg{0n, 100n, 100n, 100n, 1n}

def calls(+n: Nat) -> +List<M.RpcItem>:
  match n:
    case 0n:
      Nil{}
    case 1n+k:
      Con{M.RCall{n, 0n}, calls(k)}

# Law 8 predicate: no committed ContractSend is left without its ContractReceive.
def dangle_go(+xs: +List<M.Blk>, +pending: Bool) -> Bool:
  match xs:
    case Nil{}:
      Bool.not(pending)
    case Con{M.Blk{_, _, _, True{}, True{}, _, _, _, _, _, _, _, _}, t}:
      dangle_go(t, True{})
    case Con{M.Blk{_, _, _, True{}, False{}, _, _, _, _, _, _, _, _}, t}:
      dangle_go(t, False{})
    case Con{M.Blk{_, _, _, False{}, _, _, _, _, _, _, _, _, _}, t}:
      Bool.and(Bool.not(pending), dangle_go(t, False{}))

# Law 12 scenario block: address, height, hash, base plasma, price_ok, lower, wire, proto, enc_ok.
def sb(+a: Nat, +h: Nat, +hs: Nat, +bp: Nat, +pok: Bool, +lw: Nat, +w: Nat, +p: Nat, +enc: Bool) -> M.Blk:
  M.Blk{a, h, hs, False{}, False{}, 1n, bp, pok, lw, w, 1n, p, enc}

def oks(+ids: +List<Nat>) -> +List<M.RpcAns>:
  match ids:
    case Nil{}:
      Nil{}
    case Con{i, t}:
      Con{M.AOk{i}, oks(t)}

def nats_len(+xs: +List<Nat>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+nats_len(t)

def exec_all_ok(+o: M.ExecOut, +ids: +List<Nat>) -> Bool:
  match o:
    case M.ExecOut{a, k}:
      Bool.and(answers_eq(a, oks(ids)), Nat.is_eq(k, nats_len(ids)))

# 1. selector-tiebreak-smaller-hash (Law 1 at a=hash 9, b=hash 5, equal price; and its sort-level effect)
def w_selector_tiebreak_smaller_hash() -> Bool:
  +a = ub(2n, 9n, 1n, 1n, True{}, 1n, 1n, True{})
  +b = ub(1n, 5n, 1n, 1n, True{}, 1n, 1n, True{})
  Bool.and(
    Bool.and(M.Sel.prefers(a, b), Bool.not(M.Pool.replaces(a, b))),
    Bool.and(
      nats_eq(hashes(M.Sort.content([b, a])), [9n, 5n]),
      nats_eq(hashes(M.Sort.content([a, b])), [9n, 5n])
    )
  )

# 2. selector-user-skip-forgets-poison (Law 12, price-floor case, hashes 11/12/21/22)
def w_selector_user_skip_forgets_poison() -> Bool:
  nats_eq(
    hashes(M.Sel.filter(cfg_one_contract(), [sb(1n, 1n, 11n, 1n, False{}, 0n, 1n, 1n, True{}), sb(1n, 2n, 12n, 1n, True{}, 0n, 1n, 1n, True{}), sb(2n, 1n, 21n, 1n, True{}, 0n, 1n, 1n, True{}), sb(2n, 2n, 22n, 1n, True{}, 0n, 1n, 1n, True{})])),
    [21n, 22n]
  )

# 3. selector-commits-dangling-contract-send (Law 8)
def w_selector_commits_dangling_contract_send() -> Bool:
  dangle_go(M.Sel.filter(cfg0(), [cb(7n, 1n, 71n, True{}), cb(7n, 2n, 72n, True{})]), False{})

# 4. selector-contract-partial-commit (Law 9 at a count-overflowing batch; Law 8 on its result)
def w_selector_contract_partial_commit() -> Bool:
  Bool.and(
    nats_eq(hashes(M.Sel.filter(cfg_one_contract(), [cb(7n, 1n, 71n, True{}), cb(7n, 2n, 72n, False{})])), []),
    dangle_go(M.Sel.filter(cfg_one_contract(), [cb(7n, 1n, 71n, True{}), cb(7n, 2n, 72n, False{})]), False{})
  )

# 5. selector-drops-wire-cap (Law 3: start 0, max_wire 100)
def w_selector_drops_wire_cap() -> Bool:
  Nat.is_le(M.Wire.fold(M.Sel.filter(cfg0(), [ub(1n, 11n, 1n, 1n, True{}, 200n, 1n, True{})]), 0n), 100n)

# 6. selector-drops-proto-cap (Law 4: max_proto 100)
def w_selector_drops_proto_cap() -> Bool:
  Nat.is_le(M.Proto.fold(M.Sel.filter(cfg0(), [ub(1n, 11n, 1n, 1n, True{}, 1n, 200n, True{})]), 0n), 100n)

# 7. selector-drops-contract-count-cap (Law 6: max_contract 1)
def w_selector_drops_contract_count_cap() -> Bool:
  Nat.is_le(M.CCount.fold(M.Sel.filter(cfg_one_contract(), [cb(7n, 1n, 71n, True{}), cb(7n, 2n, 72n, False{}), cb(7n, 3n, 73n, False{})]), 0n), 1n)

# 8. selector-drops-base-plasma-cap (Law 5: max_plasma 100)
def w_selector_drops_base_plasma_cap() -> Bool:
  Nat.is_le(M.Plasma.fold(M.Sel.filter(cfg0(), [ub(1n, 11n, 1n, 200n, True{}, 1n, 1n, True{})]), 0n), 100n)

# 9. rpc-response-cap-uses-ge (Law 15: answers of 4 + 6 + 0 bytes, one more byte each == cap 13 exactly)
def w_rpc_response_cap_uses_ge() -> Bool:
  exec_all_ok(M.Rpc.exec([M.RCall{1n, 4n}, M.RCall{2n, 6n}, M.RCall{3n, 0n}], 0n, 13n), [1n, 2n, 3n])

# 10. rpc-omits-batch-item-cap (Law 13 at 1000 and 1001 elements)
def w_rpc_omits_batch_item_cap() -> Bool:
  Bool.and(
    is_reply_n(M.Rpc.serve(M.RpcCfg{M.Rpc.max_batch_items(), 1001n}, calls(1000n)), 1000n),
    is_reject_too_large(M.Rpc.serve(M.RpcCfg{M.Rpc.max_batch_items(), 1001n}, calls(1001n)))
  )

def main() -> IO(Unit):
  do IO<Unit>:
    IO.print("selector-tiebreak-smaller-hash " ++ Bool.show(w_selector_tiebreak_smaller_hash()) ++ "\n")
    IO.print("selector-user-skip-forgets-poison " ++ Bool.show(w_selector_user_skip_forgets_poison()) ++ "\n")
    IO.print("selector-commits-dangling-contract-send " ++ Bool.show(w_selector_commits_dangling_contract_send()) ++ "\n")
    IO.print("selector-contract-partial-commit " ++ Bool.show(w_selector_contract_partial_commit()) ++ "\n")
    IO.print("selector-drops-wire-cap " ++ Bool.show(w_selector_drops_wire_cap()) ++ "\n")
    IO.print("selector-drops-proto-cap " ++ Bool.show(w_selector_drops_proto_cap()) ++ "\n")
    IO.print("selector-drops-contract-count-cap " ++ Bool.show(w_selector_drops_contract_count_cap()) ++ "\n")
    IO.print("selector-drops-base-plasma-cap " ++ Bool.show(w_selector_drops_base_plasma_cap()) ++ "\n")
    IO.print("rpc-response-cap-uses-ge " ++ Bool.show(w_rpc_response_cap_uses_ge()) ++ "\n")
    IO.print("rpc-omits-batch-item-cap " ++ Bool.show(w_rpc_omits_batch_item_cap()) ++ "\n")

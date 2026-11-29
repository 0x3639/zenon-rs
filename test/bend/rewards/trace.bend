import Base
import ../ledger/trace.bend as T
import ./rewards.bend as R

# Prints what the rewards model does with a sequence of actions, in the form
# the Go/Rust comparison harness prints for the node: one letter per action
# (A accepted, R refused), then account ZNN balances, total dynamically
# delegated ZNN weight, epoch ratchets (cur pillar sentinel stake), per-contract
# pending RewardDeposits (pdeps, sdeps, stdeps), and cumulative payouts.

def Trace.mark(o: R.Out) -> String:
  match o:
    case R.Refused{}:
      "R"
    case R.Accepted{state}:
      "A"

def Trace.steps(+as: +List<R.Action>, +s: R.State) -> String:
  match as:
    case Nil{}:
      ""
    case Con{a, t}:
      Trace.mark(R.step(s, a)) ++ Trace.steps(t, R.apply(s, a))

def Trace.pad(+ks: +List<Nat>, +vs: +List<Nat>) -> +List<Nat>:
  match ks vs:
    case Nil{} _:
      Nil{}
    case Con{_, kt} Nil{}:
      Con{0n, Trace.pad(kt, Nil{})}
    case Con{_, kt} Con{v, vt}:
      Con{v, Trace.pad(kt, vt)}

def Trace.end(+s: R.State) -> String:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, R.Deposits{pdeps, sdeps, stdeps}, pay, bt, sdp, st, mep}:
      T.Trace.nats(znn) ++ " del " ++ Nat.show(R.Dels.total_weight(dels, znn)) ++ " epochs " ++ Nat.show(ce) ++ " " ++ Nat.show(pe) ++ " " ++ Nat.show(se) ++ " " ++ Nat.show(ste) ++ " pdeps" ++ T.Trace.nats(Trace.pad(znn, pdeps)) ++ " sdeps" ++ T.Trace.nats(Trace.pad(znn, sdeps)) ++ " stdeps" ++ T.Trace.nats(Trace.pad(znn, stdeps)) ++ " payouts" ++ T.Trace.nats(Trace.pad(znn, pay))

def Trace.run(+as: +List<R.Action>, +s: R.State) -> String:
  Trace.steps(as, s) ++ Trace.end(R.run(as, s))

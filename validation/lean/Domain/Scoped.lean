import Domain.Finalization

-- An explicit core CFG. An edge out of a scope selects its cleanup and continuation
-- by the actual exit cause, including cancellation or panic during the join.
namespace ZIL.Domain.Scoped
open Extension Async Parallel Cleanup

structure Scope (H : Host) where
  domain : Id
  parent : Option Id
  dispatch : Dispatch
  effects : Touch → Prop
  plan : Reason → Plan H
  next : Reason → Nat
  onAlias : Nat

-- Atomic trust calls model undefined behavior by none, including an internal
-- invalid access even if it would leave the final bytes unchanged.
structure Boundary (H : Host) where
  spec : List (Source H)
  invoke : State H → Option (State H)

inductive Node (H : Host) where
  | stop
  | act (i : Source H) (next : Bool → Nat)
  | scope (w : Scope H)
  | trusted (api : Boundary H) (next : Nat)

abbrev Code (H : Host) := Nat → Node H

variable {H : Host} {L : Layout} {w : Scope H} {t : Static H} {s u : State H} {b : Book}
variable {pc : Nat} {q : Watch} {code : Code H} {cert : Cert H}

-- A source task may choose any of its declared operations in any order.
-- No type information or safety predicates are available to the execution rules.
def offered (w : Scope H) : Signal → Prop
  | .issue e => w.effects e
  | _ => True

inductive Within (w : Scope H) (s : State H) : Book → State H → Prop
  | start : Within w s {} s
  | step {b u z} (pre : Within w s b u) (scheduler : Accept b z) (task : offered w z) :
      Within w s (tick b z) (commit u z)

def close (w : Scope H) (r : Reason) (u : State H) :=
  clean (w.plan r) u w.domain (target w.parent r)

-- q records actions for the theorem only. No rule branches on it.
inductive Runs (code : Code H) : Nat → State H → Watch → Prop
  | init : Runs code 0 (empty H) (fun _ => none)
  | step {pc : Nat} {s : State H} {q : Watch} {a : _} {n : Bool → Nat}
      (pre : Runs code pc s q) (f : code pc = .act a n) :
      Runs code (n (nextBit s (compile a))) (execute s (compile a)) (event q a)
  | call {pc : Nat} {s : State H} {q : Watch} {api : _} {n : Nat} {u : State H}
      (pre : Runs code pc s q) (f : code pc = .trusted api n)
      (result : api.invoke s = some u) : Runs code n u (watch q api.spec)
  | alias {pc : Nat} {s : State H} {q : Watch} {w : Scope H}
      (pre : Runs code pc s q) (f : code pc = .scope w)
      (same : ¬ w.dispatch.enabled s.graph) : Runs code w.onAlias s q
  | leave {pc : Nat} {s : State H} {q : Watch} {w : Scope H} {b : Book} {u : State H} {r : Reason}
      (pre : Runs code pc s q) (f : code pc = .scope w)
      (enabled : w.dispatch.enabled s.graph) (run : Within w s b u) (j : Joined b r) :
      Runs code (w.next r) (close w r u) (watch q (w.plan r).before)

-- A single static derivation must cover every permitted worker effect and every exit.
def Admits (L : Layout) (cert : Cert H) (t : Static H) : Node H → Prop
  | .stop => ∀ d, ¬ t.ctx.live d
  | .act a n => ordinary a ∧ ∃ k, Typed L t a k ∧ ∀ hit, cert (n hit) (k hit)
  | .trusted api n => (∀ i ∈ api.spec, ordinary i) ∧ Checks L t (cert n) api.spec
  | .scope w => w.parent = L.parent w.domain ∧
      (∀ e, w.effects e → Allowed L t.ctx w.dispatch e) ∧
      (∀ x y o, w.dispatch = .split o x y → cert w.onAlias t) ∧
      ∀ r, Legal L t (w.plan r) w.domain (target w.parent r) (cert (w.next r))

def WellTyped (L : Layout) (code : Code H) (cert : Cert H) :=
  cert 0 (Extension.initial H) ∧ ∀ pc t, cert pc t → Admits L cert t (code pc)

-- A separate obligation on implementers, universally quantified over clients.
-- A signature alone cannot turn a faulty implementation into a safe one.
def Refines (L : Layout) (api : Boundary H) :=
  ∀ (t : Static H) s m (post : Post H), Match L t s m → Checks L t post api.spec →
    api.invoke s = some (eval s api.spec)

def Contracts (L : Layout) (code : Code H) :=
  ∀ pc api n, code pc = .trusted api n → Refines L api

theorem scheduled (types : Admits L cert t (.scope w)) (tr : Within w s b u) :
    Schedule L t.ctx w.dispatch s b u := by
  induction tr with
  | start => exact .start
  | @step b u z _ ok issued ih =>
    refine .step ih ok ?_
    cases z with
    | issue e => exact types.2.1 e issued
    | _ => trivial

theorem preservation (h : BaseSound H) (v : WellTyped L code cert)
    (contracts : Contracts L code) (tr : Runs code pc s q) :
    ∃ t m, cert pc t ∧ Match L t s m ∧ q = observe t.ctx := by
  induction tr with
  | init => exact ⟨_, blank, v.1, beginMatch h L, rfl⟩
  | @step pc s q a n _ f ih =>
    obtain ⟨t, m, valid, sim, rfl⟩ := ih
    have ok := v.2 pc t valid
    rw [f] at ok
    obtain ⟨_, k, allow, cont⟩ := ok
    obtain ⟨audit, u, post⟩ := composeStep h sim allow
    exact ⟨_, u, cont _, post, audit⟩
  | @call pc s q api n u _ f result ih =>
    obtain ⟨t, m, valid, sim, rfl⟩ := ih
    have ok := v.2 pc t valid
    rw [f] at ok
    rw [contracts pc api n f t s m _ sim ok.2] at result
    cases result
    exact (traceSafety h sim ok.2).2
  | @alias pc s q w _ f same ih =>
    obtain ⟨t, m, valid, sim, rfl⟩ := ih
    have ok := v.2 pc t valid
    rw [f] at ok
    refine ⟨t, m, ?_, sim, rfl⟩
    cases eq : w.dispatch with
    | loans => exact (same (by rw [eq]; trivial)).elim
    | split o x y => exact ok.2.2.1 x y o eq
  | @leave pc s q w b u r _ f _ run j ih =>
    obtain ⟨t, m, valid, sim, rfl⟩ := ih
    have ok := v.2 pc t valid
    rw [f] at ok
    obtain ⟨_, _, _, _, n, joined⟩ := suspensionSafety sim h (scheduled ok run)
    obtain ⟨_, a, k, cont, endState, _, audit⟩ := exitSafety h joined (ok.2.2.2 r)
    exact ⟨a, k, cont, endState, audit⟩

-- On every prefix, including suspended and cancelled tasks, all pending accesses
-- are valid. Any two outstanding accesses from distinct tasks are race-free.
def WindowSafe (w : Scope H) (s : State H) (q : Watch) :=
  w.dispatch.enabled s.graph →
  ∀ b u, Within w s b u →
    SafeState u q ∧ u.graph.reg = s.graph.reg ∧
    (∀ e, Accept b (.complete e) → ReadyAt u q e) ∧
    (∀ b' v x y a, Within w s b' v → Accept b (.complete x) → Accept b' (.complete y) →
      x.task ≠ y.task → x.f = y.f → u.graph.reg x.x = some a → v.graph.reg y.x = some a →
      x.write = false ∧ y.write = false) ∧
    (∀ r, Joined b r → Quiet b ∧ SafeExit (w.plan r) u q w.domain (target w.parent r))

def Safe (code : Code H) (pc : Nat) (s : State H) (q : Watch) :=
  SafeState s q ∧ match code pc with
    | .stop => Done s
    | .act a _ => SafeStep s q (compile a)
    | .scope w => WindowSafe w s q
    | .trusted api _ => SafeTrace s q api.spec ∧ api.invoke s = some (eval s api.spec)

theorem scopeSafety (h : BaseSound H) (v : WellTyped L code cert)
    (contracts : Contracts L code) (tr : Runs code pc s q) :
    Safe code pc s q := by
  obtain ⟨t, m, valid, sim, rfl⟩ := preservation h v contracts tr
  refine ⟨sim.safe h, ?_⟩
  have ok := v.2 pc t valid
  cases f : code pc with
  | stop => rw [f] at ok; exact finished sim ok
  | act a n =>
    rw [f] at ok
    obtain ⟨_, _, allow, _⟩ := ok
    exact targetReady h sim allow
  | trusted api n =>
    rw [f] at ok
    exact ⟨(traceSafety h sim ok.2).1, contracts _ api n f t s m _ sim ok.2⟩
  | scope w =>
    rw [f] at ok
    intro en b u run
    have steps := scheduled ok run
    obtain ⟨safe, regs, ready, quiet, n, next⟩ := suspensionSafety sim h steps
    refine ⟨safe, regs, ?_, ?_, ?_⟩
    · rintro e ⟨job, registered, pending⟩
      exact (ready _ job e registered pending).2
    · intro b' v x y a other
      exact pendingNoRace sim en steps (scheduled ok other)
    · intro r j
      exact ⟨quiet r j, (exitSafety h next (ok.2.2.2 r)).1⟩

def Pure (code : Code H) := ∀ pc api n, code pc ≠ .trusted api n

theorem safeCore (h : BaseSound H) (v : WellTyped L code cert) (pureCode : Pure code)
    (tr : Runs code pc s q) : Safe code pc s q :=
  scopeSafety h v (fun pc api n eq => (pureCode pc api n eq).elim) tr

-- An apparently effect-free interface can fail. The client-side checks alone
-- cannot establish safety, even for a program that uses no memory of its own.
def faulty (H : Host) : Boundary H := ⟨[], fun _ => none⟩
def unchecked (H : Host) : Code H := fun j => if j = 0 then .trusted (faulty H) 1 else .stop

theorem contractRequired (h : BaseSound H) (L : Layout) :
    WellTyped L (unchecked H) (fun _ t => t = Extension.initial H) ∧
    Runs (unchecked H) 0 (empty H) (fun _ => none) ∧
    ¬ Contracts L (unchecked H) ∧ ¬ Safe (unchecked H) 0 (empty H) (fun _ => none) := by
  refine ⟨⟨rfl, ?_⟩, .init, ?_, ?_⟩
  · rintro j t rfl
    unfold unchecked
    split
    · exact ⟨by simp [faulty], rfl⟩
    · simp [Admits, Extension.initial, Ctx.live, start]
  · intro trusted
    nomatch (trusted 0 (faulty H) 1 rfl _ _ _ (fun _ => True) (beginMatch h L) trivial)
  · intro safe
    nomatch (show none = some (empty H) from safe.2.2)

end ZIL.Domain.Scoped

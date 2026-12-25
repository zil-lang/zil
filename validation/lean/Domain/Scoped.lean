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

inductive Node (H : Host) where
  | stop
  | act (i : Source H) (next : Bool → Nat)
  | scope (w : Scope H)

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
  | step {pc s q a n} (pre : Runs code pc s q) (f : code pc = .act a n) :
      Runs code (n (nextBit s (compile a))) (execute s (compile a)) (event q a)
  | alias {pc s q w} (pre : Runs code pc s q) (f : code pc = .scope w)
      (same : ¬ w.dispatch.enabled s.graph) : Runs code w.onAlias s q
  | leave {pc s q w b u r} (pre : Runs code pc s q) (f : code pc = .scope w)
      (enabled : w.dispatch.enabled s.graph) (run : Within w s b u) (j : Joined b r) :
      Runs code (w.next r) (close w r u) (watch q (w.plan r).before)

-- A single static derivation must cover every permitted worker effect and every exit.
def Admits (L : Layout) (cert : Cert H) (t : Static H) : Node H → Prop
  | .stop => ∀ d, ¬ t.ctx.live d
  | .act a n => ordinary a ∧ ∃ k, Typed L t a k ∧ ∀ hit, cert (n hit) (k hit)
  | .scope w => w.parent = L.parent w.domain ∧
      (∀ e, w.effects e → Allowed L t.ctx w.dispatch e) ∧
      (∀ x y o, w.dispatch = .split o x y → cert w.onAlias t) ∧
      ∀ r, Legal L t (w.plan r) w.domain (target w.parent r) (cert (w.next r))

def WellTyped (L : Layout) (code : Code H) (cert : Cert H) :=
  cert 0 (Extension.initial H) ∧ ∀ pc t, cert pc t → Admits L cert t (code pc)

theorem scheduled (types : Admits L cert t (.scope w)) (tr : Within w s b u) :
    Schedule L t.ctx w.dispatch s b u := by
  induction tr with
  | start => exact .start
  | @step b u z _ ok issued ih =>
    refine .step ih ok ?_
    cases z with
    | issue e => exact types.2.1 e issued
    | _ => trivial

theorem preservation (h : BaseSound H) (v : WellTyped L code cert) (tr : Runs code pc s q) :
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

theorem scopeSafety (h : BaseSound H) (v : WellTyped L code cert) (tr : Runs code pc s q) :
    Safe code pc s q := by
  obtain ⟨t, m, valid, sim, rfl⟩ := preservation h v tr
  refine ⟨sim.safe h, ?_⟩
  have ok := v.2 pc t valid
  cases f : code pc with
  | stop => rw [f] at ok; exact finished sim ok
  | act a n =>
    rw [f] at ok
    obtain ⟨_, _, allow, _⟩ := ok
    exact targetReady h sim allow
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

end ZIL.Domain.Scoped

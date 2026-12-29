import Domain.Composition

namespace ZIL.Domain.Extension

abbrev Program (A : Type) := Nat → Option (A × (Bool → Nat))
abbrev Cert (H : Host) := Nat → Static H → Prop

variable {H : Host}

def Verified (L : Layout) (src : Program (Source H)) (cert : Cert H) :=
  cert 0 (initial H) ∧ ∀ pc t, cert pc t →
    match src pc with
    | none => ∀ d, ¬ t.ctx.live d
    | some (a,n) => ∃ post, Typed L t a post ∧ ∀ b, cert (n b) (post b)

def emit (src : Program (Source H)) : Program (Target H) :=
  fun pc => (src pc).map (fun (a,n) => (compile a,n))

-- History is newest first. Execution never consults its history, a certificate or a monitor.
inductive Runs (code : Program (Target H)) : List Nat → Nat → State H → Prop
  | init : Runs code [] 0 (empty H)
  | step {past pc s a n} (before : Runs code past pc s) (fetch : code pc = some (a,n)) :
      Runs code (pc :: past) (n (nextBit s a)) (execute s a)

def audit (src : Program (Source H)) : List Nat → Watch
  | [] => fun _ => none
  | pc :: past =>
    match src pc with
    | none => audit src past
    | some (a,_) => event (audit src past) a

def Done (s : State H) :=
  (∀ a, s.graph.data a = none) ∧ (∀ x, s.graph.reg x = none) ∧
  (∀ j, s.saved j = none) ∧ (∀ j, s.imports j = none)

def Safe (code : Program (Target H)) (pc : Nat) (s : State H) (q : Watch) :=
  SafeState s q ∧ match code pc with
    | none => Done s
    | some (a,_) => SafeStep s q a

variable {L : Layout} {src : Program (Source H)} {cert : Cert H}
variable {pc : Nat} {past : List Nat} {s : State H}

theorem simulate (h : BaseSound H) (v : Verified L src cert) (runTo : Runs (emit src) past pc s) :
    ∃ t m, cert pc t ∧ Match L t s m ∧ audit src past = observe t.ctx := by
  induction runTo with
  | init => exact ⟨_, blank, v.1, beginMatch h _, rfl⟩
  | @step past pc s a n _ fetch ih =>
    obtain ⟨t, m, typed, sim, q⟩ := ih
    obtain ⟨⟨act,next⟩, e, eq⟩ := Option.map_eq_some_iff.mp fetch
    change (compile act,next) = (a,n) at eq
    cases eq
    have step := v.2 pc t typed
    rw [e] at step
    obtain ⟨post, allowed, succ⟩ := step
    obtain ⟨monitor, u, after⟩ := composeStep h sim allowed
    exact ⟨_, u, succ _, after, by rw [audit, e, q]; exact monitor⟩

theorem finished {t : Static H} {m : Mem} (i : Match L t s m)
    (closed : ∀ d, ¬ t.ctx.live d) : Done s := by
  have noSlot (a : Addr) : m.heap a = none := by
    cases e : m.heap a with
    | none => rfl
    | some v => exact (closed _ (i.inv.resident _ _ e)).elim
  have noReg (x : Reg) : m.reg x = none := by
    cases e : m.reg x with
    | none => rfl
    | some a =>
      obtain ⟨_, _, _, _, live, _⟩ := reachable i.inv (.root a e)
      exact (closed _ live).elim
  refine ⟨fun a => by simp [i.rep, erase, noSlot], fun x => by simp [i.rep, erase, noReg], ?_, ?_⟩
  · intro j
    rw [i.saved]
    cases t.roots j <;> simp [noReg]
  · intro j
    have link := i.links j
    unfold Linked at link
    split at link
    · exact link
    · exact (closed _ link.1).elim

theorem safeAt {t : Static H} {m : Mem} (h : BaseSound H) (v : Verified L src cert)
    (typed : cert pc t) (sim : Match L t s m) : Safe (emit src) pc s (observe t.ctx) := by
  refine ⟨sim.safe h, ?_⟩
  have ok := v.2 pc t typed
  unfold emit
  cases e : src pc with
  | none => rw [e] at ok; exact finished sim ok
  | some pair =>
    obtain ⟨a,n⟩ := pair
    rw [e] at ok
    obtain ⟨_, permit, _⟩ := ok
    exact targetReady h sim permit

-- A safe host remains safe with any interleaving of checked graph instructions and
-- host instructions. Only the graph fragment is lowered here. The host supplies its
-- own compiled semantics and proof, including the lifetime contract for shared inputs.
theorem relativeSafety (h : BaseSound H) (v : Verified L src cert)
    (runTo : Runs (emit src) past pc s) : Safe (emit src) pc s (audit src past) := by
  obtain ⟨t, m, typed, sim, q⟩ := simulate h v runTo
  rw [q]
  exact safeAt h v typed sim

end ZIL.Domain.Extension
